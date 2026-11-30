//! Account for requests in SQLite and print reports from a single database snapshot.
mod format;
mod price;
mod store;
mod time;
pub mod web;

use crate::cli::ReportOptions;
use anyhow::{Context, Result, ensure};
use chrono::{Local, TimeZone};
use price::{CostEstimate, PriceTotal};
use rusqlite::{Connection, Row, params_from_iter, types::Value};
use std::{collections::BTreeMap, fmt::Write, io::Write as IoWrite};

pub use format::ascii_table;
pub use price::Prices;
pub(crate) use price::PricingUsage;
pub use store::{Completion, Record, Store};

pub fn run(options: &ReportOptions) -> i32 {
    let result = (|| -> Result<_> {
        let range = time::bounds(&options.time_range, Local::now()).context("invalid --time")?;
        let prices = Prices::resolve(options.price_file.as_deref()).context("invalid --price")?;
        let db = store::connection(&options.log_directory, false)?;
        Ok((db, range, prices))
    })();
    let (db, bounds, prices) = match result {
        Ok(parts) => parts,
        Err(err) => {
            eprintln!("error: {err:#}");
            return 2;
        }
    };
    let report = query(&db, bounds, options, &prices).and_then(|data| {
        std::io::stdout()
            .lock()
            .write_all(render(options, data, &prices).as_bytes())
            .context("write report")
    });
    if let Err(err) = report {
        eprintln!("error: {err:#}");
        return 1;
    }
    0
}

#[derive(Default)]
struct Aggregate {
    success: u64,
    failed: u64,
    canceled: u64,
    unfinished: u64,
    input: i128,
    output: i128,
    cache_read: i128,
    cache_write: i128,
    reasoning: i128,
    price: PriceTotal,
}

struct Usage {
    model: String,
    outcome: String,
    input: Option<i64>,
    output: Option<i64>,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
    reasoning: Option<i64>,
    pricing_usage: Option<String>,
    endpoint: String,
}

impl Usage {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            model: row.get(0)?,
            outcome: row.get(1)?,
            input: row.get(2)?,
            output: row.get(3)?,
            cache_read: row.get(4)?,
            cache_write: row.get(5)?,
            reasoning: row.get(6)?,
            pricing_usage: row.get(7)?,
            endpoint: row.get(8)?,
        })
    }
}

impl Aggregate {
    fn add(&mut self, usage: &Usage, cost: Option<&CostEstimate>) -> Result<()> {
        match usage.outcome.as_str() {
            "success" => self.success += 1,
            "failure" => self.failed += 1,
            "canceled" => self.canceled += 1,
            "in_progress" => self.unfinished += 1,
            outcome => anyhow::bail!("invalid stored request outcome: {outcome}"),
        };
        self.input += i128::from(usage.input.unwrap_or(0));
        self.output += i128::from(usage.output.unwrap_or(0));
        self.cache_read += i128::from(usage.cache_read.unwrap_or(0));
        self.cache_write += i128::from(usage.cache_write.unwrap_or(0));
        self.reasoning += i128::from(usage.reasoning.unwrap_or(0));
        self.price.add(cost);
        Ok(())
    }
}

#[derive(Default)]
struct Report {
    total: Aggregate,
    models: BTreeMap<String, Aggregate>,
    details: Vec<Vec<String>>,
}

fn filter_models(models: &[String], conditions: &mut Vec<String>, bindings: &mut Vec<Value>) {
    if models.is_empty() {
        return;
    }
    let marks = vec!["?"; models.len()].join(",");
    let condition = format!("model IN ({marks})");
    conditions.push(if models.iter().any(|s| s == "(unknown)") {
        format!("({condition} OR model IS NULL)")
    } else {
        condition
    });
    bindings.extend(models.iter().cloned().map(Value::Text));
}

fn query(
    db: &Connection,
    bounds: time::Bounds,
    options: &ReportOptions,
    prices: &Prices,
) -> Result<Report> {
    let details = options.command == "req";
    let mut sql = String::from(
        "SELECT COALESCE(model,'(unknown)'),outcome,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,reasoning_tokens,pricing_usage,endpoint",
    );
    if details {
        sql.push_str(",started_at_ms,finished_at_ms");
    }
    sql.push_str(" FROM request_logs");
    let mut conditions = Vec::new();
    let mut bindings = Vec::<Value>::new();
    if let Some((start, end)) = bounds {
        conditions.push("started_at_ms >= ? AND started_at_ms < ?".to_string());
        bindings.extend([start.into(), end.into()]);
    }
    if details {
        filter_models(&options.models, &mut conditions, &mut bindings);
    }
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    if details {
        let dir = if options.ascending { "ASC" } else { "DESC" };
        write!(sql, " ORDER BY started_at_ms {dir}, request_id {dir}").unwrap();
        if let Some(limit) = options.num {
            ensure!(limit > 0, "--num must be a positive integer");
            sql.push_str(" LIMIT ?");
            bindings.push(i64::try_from(limit).context("--num is too large")?.into());
        }
    }
    let mut stmt = db.prepare(&sql).context("prepare request log report")?;
    let mut rows = stmt.query(params_from_iter(bindings))?;
    let mut report = Report::default();
    while let Some(row) = rows.next()? {
        let usage = Usage::from_row(row)?;
        let cost = prices.estimate(
            &usage.endpoint,
            &usage.outcome,
            &usage.model,
            [usage.input, usage.cache_read, usage.output],
            usage.pricing_usage.as_deref(),
        );
        report.total.add(&usage, cost.as_ref())?;
        report
            .models
            .entry(usage.model.clone())
            .or_default()
            .add(&usage, cost.as_ref())?;
        if details {
            report.details.push(detail_row(
                &usage,
                row.get(9)?,
                row.get(10)?,
                options.human,
                prices,
                cost.as_ref(),
            )?);
        }
    }
    Ok(report)
}

fn request_time(start: i64) -> Result<String> {
    Ok(Local
        .timestamp_millis_opt(start)
        .single()
        .context("invalid request start timestamp")?
        .format("%Y-%m-%d %H:%M:%S")
        .to_string())
}

fn cache_hit(input: Option<i64>, cache_read: Option<i64>) -> String {
    match (input, cache_read) {
        (Some(input), Some(cached)) if input > 0 => {
            format!("{:.2}%", cached as f64 / input as f64 * 100.0)
        }
        _ => "-".into(),
    }
}

fn detail_row(
    usage: &Usage,
    start: i64,
    finish: Option<i64>,
    human: bool,
    prices: &Prices,
    cost: Option<&CostEstimate>,
) -> Result<Vec<String>> {
    Ok(vec![
        request_time(start)?,
        format::duration(start, finish),
        usage.model.clone(),
        format::token_pair(usage.input, usage.cache_read, human),
        format::token_pair(usage.output, usage.reasoning, human),
        cache_hit(usage.input, usage.cache_read),
        cost.map(|cost| cost.format(prices))
            .unwrap_or_else(|| "-".into()),
    ])
}

fn render(options: &ReportOptions, data: Report, prices: &Prices) -> String {
    let details = options.command == "req";
    let range = options.time_range.trim();
    let range = if range.is_empty() { "all" } else { range };
    let mut out = if details {
        format!("Request History (Range: {range}")
    } else {
        format!("Usage Summary (Range: {range}")
    };
    if details && !options.models.is_empty() {
        write!(out, ", Models: {}", options.models.join(", ")).unwrap();
    }
    if let (true, Some(n)) = (details, options.num) {
        write!(out, ", Limit: {n}").unwrap();
    }
    out.push_str(")\n\n");
    writeln!(
        out,
        "Pricing: {}, service tier: {}\n",
        prices.currency, prices.service_tier
    )
    .unwrap();
    let models = {
        let mut groups: Vec<_> = data.models.iter().map(|(m, a)| (m.as_str(), a)).collect();
        // Match SQLite's ASCII-only NOCASE ordering.
        groups.sort_by_cached_key(|(m, _)| m.to_ascii_lowercase());
        std::iter::once(("All models", &data.total))
            .chain(groups)
            .collect::<Vec<_>>()
    };
    let tables = |headers: &[&str], counts: bool| {
        let include_price = details || !counts;
        let mut rows = Vec::new();
        for &(model, a) in &models {
            let mut row = vec![model.to_owned()];
            let values = if counts {
                let counts = [a.success, a.failed, a.canceled, a.unfinished];
                let all = counts.iter().sum::<u64>();
                std::iter::once(all)
                    .chain(counts)
                    .map(i128::from)
                    .collect::<Vec<_>>()
            } else {
                vec![
                    a.input + a.output,
                    a.input,
                    a.cache_write,
                    a.cache_read,
                    a.output,
                    a.reasoning,
                ]
            };
            row.extend(values.into_iter().map(|n| format::number(n, options.human)));
            if include_price {
                row.push(a.price.format(prices));
            }
            rows.push(row);
        }
        if include_price {
            table_with_footer(headers, rows, &data.total.price, prices)
        } else {
            ascii_table(headers, &rows)
        }
    };
    out.push_str("Request Counts\n");
    out.push_str(&tables(
        &[
            "Model",
            "Requests",
            "Success",
            "Failed",
            "Canceled",
            "Unfinished",
        ],
        true,
    ));
    if details {
        out.push_str("\nRequest Logs\n");
        out.push_str(&table_with_footer(
            &[
                "Request time",
                "Time taken",
                "Model",
                "Input",
                "Output",
                "Cache hit",
            ],
            data.details,
            &data.total.price,
            prices,
        ));
    } else {
        out.push_str("\nToken Usage\n");
        out.push_str(&tables(
            &[
                "Model",
                "Total",
                "Input",
                "Cache Write",
                "Cache Read",
                "Output",
                "Reasoning",
            ],
            false,
        ));
    }
    if data.total.price.missing > 0 {
        writeln!(
            out,
            "\nPartial prices exclude {} request(s) with missing model rates or missing/invalid usage.",
            data.total.price.missing
        )
        .unwrap();
    }
    if data.total.price.partial > 0 {
        writeln!(
            out,
            "\nEstimates include only the available charges for {} request(s).",
            data.total.price.partial
        )
        .unwrap();
    }
    out
}

fn table_with_footer(
    headers: &[&str],
    mut rows: Vec<Vec<String>>,
    total: &PriceTotal,
    prices: &Prices,
) -> String {
    let mut headers = headers.to_vec();
    headers.push("Price");
    let mut row = vec![String::new(); headers.len()];
    row[0] = "Sum".into();
    *row.last_mut().unwrap() = total.format(prices);
    rows.push(row);
    ascii_table(&headers, &rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn persisted_requests_are_filtered_before_limiting_and_pricing() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let prices = Prices::builtin();
        let options = ReportOptions {
            command: "req".into(),
            log_directory: dir.path().into(),
            time_range: String::new(),
            human: false,
            price_file: None,
            ascending: false,
            num: Some(2),
            models: vec!["gpt-6-astra".into()],
        };
        let mut requests = std::collections::HashMap::new();
        for (id, time, model) in [
            ("a", 1000, "gpt-6-astra"),
            ("b", 2000, "gpt-6-astra"),
            ("c", 2000, "gpt-6-astra"),
            ("d", 3000, "excluded"),
        ] {
            let record = store.begin(id, time, "responses").await.unwrap();
            record.metadata(model, "high").await.unwrap();
            requests.insert(id, record);
        }
        let completion = Completion {
            outcome: "success".into(),
            input_tokens: Some(272001),
            cache_read_tokens: Some(20000),
            output_tokens: Some(1000),
            ..Default::default()
        };
        requests
            .remove("b")
            .unwrap()
            .finish(3450, completion)
            .await
            .unwrap();
        // Use a second connection while the writer is open to verify the persisted schema/WAL.
        let db = store::connection(dir.path(), false).unwrap();
        let data = query(&db, None, &options, &prices).unwrap();
        let groups = &data.models;
        assert_eq!(groups.len(), 1);
        assert_eq!((data.total.success, data.total.unfinished), (1, 1));
        assert_eq!(data.details[0][1], "-");
        assert_eq!(data.details[1][1], "1.45 seconds");
        assert_eq!(data.details[1][3], "272,001 ( 20,000 )");
        let output = render(&options, data, &prices);
        assert!(output.contains("USD 5.155 (partial)"));
        assert!(output.contains("exclude 1 request(s)"));
        assert!(!output.contains("excluded"));

        let mut options = options;
        options.command = "sum".into();
        let data = query(&db, Some((2000, 2001)), &options, &prices).unwrap();
        assert_eq!((data.total.success, data.total.unfinished), (1, 1));
        assert!(data.details.is_empty());
        let output = render(&options, data, &prices);
        assert!(output.contains("273,001"));
        let (counts, tokens) = output.split_once("Token Usage").unwrap();
        assert!(!counts.contains("Price"));
        assert!(tokens.contains("Price") && tokens.contains("USD 5.155 (partial)"));
    }

    #[tokio::test]
    async fn sticky_write_error_and_noncreating_report_open() {
        let temp = tempdir().unwrap();
        assert!(store::connection(temp.path(), false).is_err());
        assert!(!temp.path().join("codex-pass.sqlite").exists());
        let store = Store::open(temp.path()).unwrap();
        let _first = store.begin("same", 0, "responses").await.unwrap();
        assert!(store.begin("same", 1000, "responses").await.is_err());
        assert!(store.check().is_err());
        assert!(store.begin("other", 2000, "responses").await.is_err());
    }

    #[tokio::test]
    async fn reads_archived_v1_log_and_upgrades_it_when_opened_for_writing() {
        let directory = tempdir().unwrap();
        let db = Connection::open(directory.path().join("codex-pass.sqlite")).unwrap();
        // This fixture uses the column names and order of an existing v1 log.
        db.execute_batch(
            "CREATE TABLE request_logs (
                request_id TEXT PRIMARY KEY, started_at_ms INTEGER NOT NULL, finished_at_ms INTEGER,
                endpoint TEXT NOT NULL, model TEXT, input_tokens INTEGER, cache_write_tokens INTEGER,
                cache_read_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER,
                reasoning_effort TEXT, outcome TEXT NOT NULL, error_kind TEXT
            );
            PRAGMA user_version = 1;
            INSERT INTO request_logs VALUES ('old',100,150,'responses','existing',12,NULL,4,6,2,'high','success',NULL);"
        ).unwrap();
        let old_reader = store::read_only(directory.path()).unwrap();
        let old: (i64, String, Option<i64>, Option<String>) = old_reader
            .query_row(
                "SELECT rowid, reasoning_effort, first_token_ms, pricing_usage
                 FROM request_logs WHERE rowid <= 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(old, (1, "high".into(), None, None));
        drop(old_reader);
        drop(store::connection(directory.path(), false).unwrap());
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        let writer = Store::open(directory.path()).unwrap();
        let record = writer.begin("new", 200, "responses").await.unwrap();
        record.metadata("requested", "low").await.unwrap();
        record
            .finish(
                250,
                Completion {
                    model: "actual".into(),
                    outcome: "canceled".into(),
                    error_kind: "upstream_canceled".into(),
                    first_token_ms: Some(12),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let options = ReportOptions {
            command: "req".into(),
            log_directory: directory.path().into(),
            time_range: String::new(),
            human: false,
            price_file: None,
            ascending: true,
            num: None,
            models: vec![],
        };
        let report = query(&db, None, &options, &Prices::builtin()).unwrap();
        assert_eq!((report.total.success, report.total.canceled), (1, 1));
        assert_eq!(report.details[0][3], "12 ( 4 )");
        assert_eq!(report.details[1][2], "actual");
        assert_eq!(report.details[1][3], "- ( - )");
        let version: i64 = db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 3);
        let latencies: Vec<Option<i64>> = db
            .prepare("SELECT first_token_ms FROM request_logs ORDER BY rowid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(latencies, [None, Some(12)]);
    }
}
