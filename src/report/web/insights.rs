use super::{
    Criteria, OUTCOMES, OverviewSettings, Search, available_models, cost, finish, logging_off,
    page,
    performance::{format_tps, format_ttft, tokens_per_second},
    snapshot_rowid, store,
    summary::Summary,
    trend::{TimeBuckets, Trend, Usage, grouped_requests, grouped_usage},
};
use crate::report::{
    Prices,
    format::{number, success_rate},
    request_time,
};
use anyhow::{Context, Result};
use axum::{
    Extension,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, params_from_iter};
use std::{collections::BTreeMap, fmt::Write, path::PathBuf};

pub(super) async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        concat!(
            include_str!("translations.js"),
            "\n",
            include_str!("i18n.js"),
            "\n",
            include_str!("select-menu.js"),
            "\n",
            include_str!("dashboard.js"),
            "\n",
            include_str!("filter-memory.js"),
            "\n",
            include_str!("datetime-picker.js"),
            "\n",
            include_str!("copy-markdown.js")
        ),
    )
}

pub(super) async fn overview(
    State(directory): State<Option<PathBuf>>,
    Extension(settings): Extension<OverviewSettings>,
) -> Response {
    let as_of = chrono::Local::now().timestamp_millis();
    let prices = settings.prices;
    let fallback_prices = prices.clone();
    show_query(
        directory,
        "overview",
        page::header("overview"),
        move |html| super::overview::cards(html, None, None, fallback_prices.as_deref()),
        move |html, db| {
            overview_table(html, db, prices.as_deref(), as_of)?;
            Ok(StatusCode::OK)
        },
    )
    .await
}

pub(super) async fn usage(
    State(directory): State<Option<PathBuf>>,
    Query(search): Query<Search>,
    Extension(settings): Extension<OverviewSettings>,
) -> Response {
    let search = search.with_dashboard_default();
    show_filtered(directory, "usage", search, move |html, db, search| {
        let models = available_models(db)?;
        let endpoints = db
            .prepare("SELECT DISTINCT endpoint FROM request_logs ORDER BY endpoint")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        page::form(html, search, &models, page::FilterView::Usage(&endpoints));
        match search.criteria() {
            Ok(criteria) => {
                usage_table(html, db, search, &criteria, &settings)?;
                Ok(StatusCode::OK)
            }
            Err(error) => {
                page::error(html, &format!("{error:#}"));
                Ok(StatusCode::BAD_REQUEST)
            }
        }
    })
    .await
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub(super) struct TimeQuery {
    time: Option<String>,
    from: String,
    to: String,
}

pub(super) async fn models(
    State(directory): State<Option<PathBuf>>,
    Query(time): Query<TimeQuery>,
) -> Response {
    grouped(directory, "models", "/models", Group::Model, time).await
}

pub(super) async fn endpoints(
    State(directory): State<Option<PathBuf>>,
    Query(time): Query<TimeQuery>,
) -> Response {
    grouped(directory, "endpoints", "/endpoints", Group::Endpoint, time).await
}

async fn grouped(
    directory: Option<PathBuf>,
    view: &'static str,
    action: &'static str,
    group: Group,
    time: TimeQuery,
) -> Response {
    show_timed(
        directory,
        view,
        action,
        time,
        move |html, db, search, criteria| {
            let logs = drill_down(db, search, criteria)?;
            let mut table = String::new();
            let total = breakdown(&mut table, db, group, criteria, logs)?;
            let time = TimeBuckets::for_query(db, criteria)?;
            let dimension = group.dimension();
            let series = grouped_requests(db, criteria, &time, dimension)?;
            let usage = grouped_usage(
                db,
                criteria,
                &time,
                dimension,
                matches!(group, Group::Model),
            )?;
            grouped_results(html, search, action, total, &table);
            let (request_title, token_title) = match group {
                Group::Endpoint => ("Requests by endpoint", "Token usage by endpoint"),
                _ => ("Requests by model", "Token usage by model"),
            };
            page::grouped_request_charts(html, request_title, &series);
            page::grouped_token_charts(html, token_title, &usage.tokens);
            if let Some(cache) = usage.cache {
                page::model_cache_chart(html, &cache);
            }
            Ok(())
        },
    )
    .await
}

pub(super) async fn performance(
    State(directory): State<Option<PathBuf>>,
    Query(time): Query<TimeQuery>,
) -> Response {
    show_timed(
        directory,
        "performance",
        "/performance",
        time,
        |html, db, search, criteria| {
            let report = super::performance::data::analyze(db, criteria)?;
            super::performance::view::render(html, search, &report)
        },
    )
    .await
}

async fn show_timed(
    directory: Option<PathBuf>,
    view: &'static str,
    action: &'static str,
    time: TimeQuery,
    render: impl FnOnce(&mut String, &Connection, &Search, &Criteria) -> Result<()> + Send + 'static,
) -> Response {
    let search = Search {
        time: time
            .time
            .or_else(|| Some(if view == "outcomes" { "" } else { "24h" }.into())),
        from: time.from,
        to: time.to,
        ..Search::default()
    };
    show_filtered(
        directory,
        view,
        search,
        move |html, db, search| match search.criteria() {
            Ok(criteria) => {
                render(html, db, search, &criteria)?;
                Ok(StatusCode::OK)
            }
            Err(error) => {
                page::time_form(html, search, action);
                page::error(html, &format!("{error:#}"));
                Ok(StatusCode::BAD_REQUEST)
            }
        },
    )
    .await
}

pub(super) async fn outcomes(
    State(directory): State<Option<PathBuf>>,
    Query(time): Query<TimeQuery>,
) -> Response {
    show_timed(
        directory,
        "outcomes",
        "/outcomes",
        time,
        |html, db, search, criteria| {
            let logs = drill_down(db, search, criteria)?;
            let mut table = String::new();
            let total = outcomes_table(&mut table, db, criteria, logs)?;
            let time = TimeBuckets::for_query(db, criteria)?;
            let series = grouped_requests(db, criteria, &time, "outcome")?;
            grouped_results(html, search, "/outcomes", total, &table);
            page::grouped_request_charts(html, "Requests by outcome", &series);
            Ok(())
        },
    )
    .await
}

fn grouped_results(html: &mut String, search: &Search, action: &str, count: i64, table: &str) {
    html.push_str(r#"<section class="results grouped-results"><header class="group-toolbar">"#);
    page::request_badge(html, i128::from(count));
    page::time_form(html, search, action);
    html.push_str("</header>");
    html.push_str(table);
    html.push_str("</section>");
}

async fn show_filtered(
    directory: Option<PathBuf>,
    view: &'static str,
    search: Search,
    render: impl FnOnce(&mut String, &Connection, &Search) -> Result<StatusCode> + Send + 'static,
) -> Response {
    show_query(
        directory,
        view,
        page::header(view),
        |_| {},
        move |html, db| render(html, db, &search),
    )
    .await
}

async fn show_query(
    directory: Option<PathBuf>,
    view: &'static str,
    mut html: String,
    unavailable: impl FnOnce(&mut String),
    render: impl FnOnce(&mut String, &Connection) -> Result<StatusCode> + Send + 'static,
) -> Response {
    let Some(directory) = directory else {
        unavailable(&mut html);
        return logging_off(html);
    };
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut db = store::read_only(&directory)?;
        let transaction = db.transaction()?;
        let mut content = String::new();
        let status = render(&mut content, &transaction)?;
        transaction.commit()?;
        Ok((status, content))
    })
    .await
    .context("web report task failed")
    .and_then(|result| result);

    match result {
        Ok((status, content)) => {
            html.push_str(&content);
            finish(status, html)
        }
        Err(error) => {
            eprintln!("web {view} query error: {error:#}");
            unavailable(&mut html);
            page::error(&mut html, "The log database could not be read. Try again.");
            finish(StatusCode::INTERNAL_SERVER_ERROR, html)
        }
    }
}

fn table_start(html: &mut String, kind: &str, title: &str, first: &str, columns: &[&str]) {
    match kind {
        "usage" => write!(html, r#"<section class="results usage-results"><header class="results-header"><span class="mobile-only">{}</span><h2 data-i18n>{title}</h2></header>"#, page::icon("table")).unwrap(),
        "overview-models" => write!(html, r#"<section class="results overview-models-results"><header class="results-header">{}
            <h2 data-i18n>{title}</h2><span class="neutral-badge" data-i18n>Last 24 hours</span></header>"#,
            page::icon("activity")).unwrap(),
        _ => {}
    }
    write!(
        html,
        r#"<div data-i18n-attrs="aria-label" class="table-scroll" role="region" aria-label="{title}" tabindex="0">
        <table class="insight-table {kind}-table" role="table"><thead><tr><th data-i18n scope="col">{first}</th>"#,
    )
    .unwrap();
    for column in columns {
        let description = match *column {
            "Avg TPS" => {
                r#" data-i18n-attrs="title" title="Output tokens per second after the first token""#
            }
            "Avg TTFT (ms)" => {
                r#" data-i18n-attrs="title" title="Time to first token in milliseconds""#
            }
            _ => "",
        };
        let class = match *column {
            "Success rate" | "Share of requests" => "bar-heading",
            _ => "number",
        };
        write!(
            html,
            r#"<th data-i18n scope="col" class="{class}"{description}>{column}</th>"#
        )
        .unwrap();
    }
    html.push_str("</tr></thead><tbody>");
}

fn table_end(html: &mut String, columns: usize, empty_message: Option<&str>) {
    if let Some(message) = empty_message {
        write!(
            html,
            r#"<tr><td data-i18n colspan="{columns}" class="empty-state">{message}</td></tr>"#
        )
        .unwrap();
    }
    html.push_str("</tbody></table></div>");
}

fn group_count(html: &mut String, value: i64, class: &str, label: &str) {
    let class = if value == 0 { "zero" } else { class };
    write!(
        html,
        r#"<td class="number {class}" data-i18n-attrs="data-label" data-label="{label}">{}</td>"#,
        number(value.into(), false)
    )
    .unwrap();
}

fn bar_cell(html: &mut String, class: &str, caption: &str, label: &str, rate: Option<f64>) {
    write!(
        html,
        r#"<td class="bar-cell"><div class="rate-bar {class}" data-i18n-attrs="data-label" data-label="{caption}">"#
    )
    .unwrap();
    page::meter(html, rate);
    write!(html, "<strong>{label}</strong></div></td>").unwrap();
}

fn success_bar(html: &mut String, succeeded: u64, failed: u64) {
    let label = success_rate(succeeded, failed);
    let rate =
        (succeeded + failed > 0).then(|| succeeded as f64 * 100.0 / (succeeded + failed) as f64);
    bar_cell(html, "success", "Success rate", &label, rate);
}

fn empty_time(criteria: &Criteria) -> &'static str {
    if criteria.time_start.is_none() && criteria.time_end.is_none() {
        "No requests recorded yet."
    } else {
        "No requests match this time range."
    }
}

fn overview_table(
    html: &mut String,
    db: &Connection,
    prices: Option<&Prices>,
    as_of: i64,
) -> Result<()> {
    let search = Search {
        time: Some("24h".into()),
        as_of: Some(as_of),
        ..Default::default()
    };
    let criteria = search.criteria()?;
    let logs = drill_down(db, &search, &criteria)?;
    let mut models = String::new();
    let requests = breakdown(&mut models, db, Group::OverviewModel, &criteria, logs)?;
    let since = criteria.time_start.context("Expected a 24-hour window")?;
    let costs = prices
        .map(|prices| cost::totals(db, prices, since, as_of))
        .transpose()?;
    super::overview::cards(html, Some(requests), costs.as_ref(), prices);
    html.push_str(&models);
    Ok(())
}

#[derive(Clone, Copy)]
enum Group {
    OverviewModel,
    Model,
    Endpoint,
}

impl Group {
    fn dimension(self) -> &'static str {
        match self {
            Self::OverviewModel | Self::Model => "COALESCE(model, '(unknown)')",
            Self::Endpoint => "endpoint",
        }
    }
}

fn drill_down(db: &Connection, search: &Search, criteria: &Criteria) -> Result<Search> {
    Ok(Search {
        page: 1,
        as_of: Some(criteria.as_of),
        snapshot: Some(snapshot_rowid(db, search.snapshot)?),
        snapshot_id: None,
        ..search.clone()
    })
}

fn breakdown(
    html: &mut String,
    db: &Connection,
    group: Group,
    criteria: &Criteria,
    mut logs: Search,
) -> Result<i64> {
    let dimension = group.dimension();
    let (label, title) = match group {
        Group::OverviewModel => ("Model", "Model success rates"),
        Group::Model => ("Model", "Requests by model"),
        Group::Endpoint => ("Endpoint", "Requests by endpoint"),
    };
    let sql = format!(
        "SELECT {dimension} AS category, COUNT(*) AS requests,
                COUNT(*) FILTER (WHERE outcome='success'),
                COUNT(*) FILTER (WHERE outcome='failure'),
                COUNT(*) FILTER (WHERE outcome='canceled'),
                COUNT(*) FILTER (WHERE outcome='in_progress')
         FROM request_logs{} GROUP BY category ORDER BY requests DESC, category",
        criteria.clause,
    );
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(&criteria.bindings))?;
    let overview = matches!(group, Group::OverviewModel);
    let (kind, columns): (_, &[&str]) = if overview {
        (
            "overview-models",
            &["Success rate", "Requests", "Succeeded", "Failed"],
        )
    } else {
        (
            "breakdown",
            &[
                "Requests",
                "Succeeded",
                "Failed",
                "Canceled",
                "Unfinished",
                "Success rate",
            ],
        )
    };
    table_start(html, kind, title, label, columns);
    let last_count_column = if overview { 3 } else { 5 };
    let mut total = 0;
    let mut row_index = 0;
    while let Some(row) = rows.next()? {
        let name: Option<String> = row.get(0)?;
        let link = match name {
            Some(name) if !name.is_empty() => {
                let marker = if !matches!(group, Group::Endpoint) && name == "(unknown)" {
                    " data-i18n"
                } else {
                    ""
                };
                let label = page::escape(&name);
                match group {
                    Group::Model | Group::OverviewModel => logs.models = vec![name],
                    Group::Endpoint => logs.endpoint = name,
                }
                let url = page::url("/", &logs);
                let decoration = match group {
                    Group::Model => format!(
                        r#"<span class="model-dot" data-color="{}" aria-hidden="true"></span>"#,
                        row_index % 8 + 1
                    ),
                    Group::Endpoint => format!(
                        r#"<span class="row-icon">{}</span>"#,
                        page::icon("endpoint")
                    ),
                    Group::OverviewModel => String::new(),
                };
                format!(r#"{decoration}<a{marker} href="{url}">{label}</a>"#)
            }
            Some(name) => name,
            None => "<span data-i18n>Unknown</span>".to_owned(),
        };
        write!(html, r#"<tr><th scope="row">{link}</th>"#).unwrap();
        let requests: i64 = row.get(1)?;
        total += requests;
        let (succeeded, failed) = (row.get(2)?, row.get(3)?);
        if overview {
            success_bar(html, succeeded, failed);
        }
        group_count(
            html,
            requests,
            if overview { "" } else { "group-total" },
            "Requests",
        );
        for (index, class, label) in [
            (2, "", "Succeeded"),
            (3, "failure", "Failed"),
            (4, "canceled", "Canceled"),
            (5, "in_progress", "Unfinished"),
        ] {
            if index <= last_count_column {
                group_count(html, row.get(index)?, class, label);
            }
        }
        if !overview {
            success_bar(html, succeeded, failed);
        }
        html.push_str("</tr>");
        row_index += 1;
    }
    table_end(
        html,
        columns.len() + 1,
        (total == 0).then(|| empty_time(criteria)),
    );
    if overview {
        html.push_str("</section>");
    }
    Ok(total)
}

fn outcomes_table(
    html: &mut String,
    db: &Connection,
    criteria: &Criteria,
    mut logs: Search,
) -> Result<i64> {
    let sql = format!(
        "SELECT outcome, COUNT(*) AS requests, SUM(COUNT(*)) OVER (), MAX(started_at_ms)
         FROM request_logs{} GROUP BY outcome ORDER BY requests DESC, outcome",
        criteria.clause,
    );
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(&criteria.bindings))?;
    let columns = ["Requests", "Share of requests", "Most recent request"];
    table_start(html, "outcomes", "Requests by outcome", "Outcome", &columns);
    let mut total = 0;
    while let Some(row) = rows.next()? {
        let outcome: String = row.get(0)?;
        let known = OUTCOMES.into_iter().find(|(key, _)| *key == outcome);
        html.push_str(r#"<tr><th scope="row">"#);
        if let Some((key, label)) = known {
            logs.outcome.clone_from(&outcome);
            write!(
                html,
                r#"<a class="outcome {key}" href="{}">{}<span data-i18n>{label}</span></a>"#,
                page::url("/", &logs),
                page::icon(page::outcome_icon(key))
            )
            .unwrap();
        } else {
            html.push_str(&page::escape(&outcome));
        }
        html.push_str("</th>");
        let requests: i64 = row.get(1)?;
        total = row.get(2)?;
        group_count(html, requests, "group-total", "Requests");
        let rate = 100.0 * requests as f64 / total as f64;
        bar_cell(
            html,
            known.map_or("", |(key, _)| key),
            "Share of requests",
            &format!("{rate:.2}%"),
            Some(rate),
        );
        write!(
            html,
            r#"<td class="number" data-i18n-attrs="data-label" data-label="Most recent request">{}</td></tr>"#,
            request_time(row.get(3)?).unwrap_or_else(|_| "—".into())
        )
        .unwrap();
    }
    table_end(
        html,
        columns.len() + 1,
        (total == 0).then(|| empty_time(criteria)),
    );
    Ok(total)
}

#[derive(Default)]
struct Mean {
    sum: f64,
    samples: usize,
}

impl Mean {
    fn record(&mut self, value: Option<f64>) {
        if let Some(value) = value {
            self.sum += value;
            self.samples += 1;
        }
    }

    fn value(&self) -> Option<f64> {
        (self.samples > 0).then(|| self.sum / self.samples as f64)
    }
}

#[derive(Default)]
struct ModelUsage {
    totals: Usage,
    tps: Mean,
    ttft_ms: Mean,
}

fn usage_table(
    html: &mut String,
    db: &Connection,
    search: &Search,
    criteria: &Criteria,
    settings: &OverviewSettings,
) -> Result<()> {
    // Several valid i64 token counts can overflow SQLite's integer SUM.
    // Accumulate in i128 and preserve missing counts for each metric.
    let sql = format!(
        "SELECT COALESCE(model, '(unknown)'), started_at_ms, input_tokens, cache_read_tokens,
                cache_write_tokens, output_tokens, reasoning_tokens, finished_at_ms, first_token_ms, outcome
         FROM request_logs{}",
        criteria.clause,
    );
    let mut trend = Trend::for_query(db, criteria)?;
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(&criteria.bindings))?;
    let mut models = BTreeMap::<String, ModelUsage>::new();
    let mut summary = Summary::default();
    while let Some(row) = rows.next()? {
        let tokens = [
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ];
        let started = row.get(1)?;
        let finished = row.get(7)?;
        let ttft: Option<i64> = row.get(8)?;
        let name: String = row.get(0)?;
        summary.record(
            &name,
            row.get_ref(9)?.as_str()?,
            tokens,
            settings.prices.as_deref(),
        );
        let model = models.entry(name).or_default();
        model.totals.record(tokens);
        model
            .tps
            .record(tokens_per_second(started, finished, ttft, tokens[3]));
        model
            .ttft_ms
            .record(ttft.filter(|&ms| ms >= 0).map(|ms| ms as f64));
        trend.record(started, tokens);
    }

    page::summary_metrics(html, &summary, settings);
    let columns = [
        "Requests",
        "Input",
        "Cached input",
        "Cache writes",
        "Output",
        "Reasoning",
        "Avg TPS",
        "Avg TTFT (ms)",
    ];
    table_start(html, "usage", "Token usage by model", "Model", &columns);
    let empty = models.is_empty();
    let mut log_query = drill_down(db, search, criteria)?;
    for (model, usage) in &models {
        log_query.models = vec![model.clone()];
        let marker = if model == "(unknown)" {
            " data-i18n"
        } else {
            ""
        };
        let name = page::escape(model);
        write!(
            html,
            r#"<tr><th scope="row"><span aria-hidden="true" class="model-dot" data-model="{name}"></span><a{marker} href="{}">{name}</a></th>"#,
            page::url("/", &log_query)
        )
        .unwrap();
        let counts =
            std::iter::once(Some(usage.totals.requests as i128)).chain(usage.totals.tokens);
        for (label, value) in columns.iter().zip(counts) {
            let (short, exact) = page::usage_count_labels(value);
            write!(
                html,
                r#"<td data-i18n-attrs="data-label title aria-label" class="number" title="{exact}" aria-label="{exact}" data-label="{label}">{short}</td>"#
            )
            .unwrap();
        }
        for (label, value) in [
            ("Avg TPS", format_tps(usage.tps.value())),
            ("Avg TTFT (ms)", format_ttft(usage.ttft_ms.value())),
        ] {
            write!(
                html,
                r#"<td data-i18n-attrs="data-label" class="number" data-label="{label}">{value}</td>"#
            )
            .unwrap();
        }
        html.push_str("</tr>");
    }
    table_end(
        html,
        columns.len() + 1,
        empty.then_some("No requests match these filters."),
    );
    html.push_str("</section>");
    let distribution = models
        .iter()
        .map(|(name, usage)| (name.as_str(), usage.totals.requests));
    page::usage_chart(html, &trend.json(distribution)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drill_down_links_match_the_endpoint_and_outcome() {
        let directory = tempfile::tempdir().unwrap();
        let db = store::connection(directory.path(), true).unwrap();
        let started = chrono::Local::now();
        db.execute(
            "INSERT INTO request_logs (request_id,started_at_ms,endpoint,outcome)
             VALUES ('a',?,'chat/completions','failure')",
            [started.timestamp_millis()],
        )
        .unwrap();

        let mut html = String::new();
        let search = Search::default();
        let criteria = search.criteria().unwrap();
        let logs = drill_down(&db, &search, &criteria).unwrap();
        breakdown(&mut html, &db, Group::Endpoint, &criteria, logs).unwrap();
        assert!(html.contains(r#"href="/?endpoint=chat%2Fcompletions&amp;"#));
        html.clear();
        let logs = drill_down(&db, &search, &criteria).unwrap();
        outcomes_table(&mut html, &db, &criteria, logs).unwrap();
        assert!(html.contains(r#"href="/?outcome=failure&amp;"#));
        assert!(html.contains(">100.00%</strong>"));
    }

    #[test]
    fn overview_uses_one_rolling_window_and_preserves_stats_without_prices() {
        let directory = tempfile::tempdir().unwrap();
        let db = store::connection(directory.path(), true).unwrap();
        let as_of = 1_800_000_012_345_i64;
        let start = as_of - chrono::TimeDelta::hours(24).num_milliseconds();
        for (id, at, model, outcome) in [
            ("older", start - 1, "metered", "success"),
            ("older-only", start - 2, "retired", "success"),
            ("first", start, "metered", "success"),
            ("last", as_of, "metered", "failure"),
            ("dropped", start + 1, "other", "canceled"),
            ("pending", as_of - 1, "other", "in_progress"),
            ("future", as_of + 1, "future-model", "success"),
        ] {
            db.execute(
                "INSERT INTO request_logs(request_id,started_at_ms,model,endpoint,outcome,
                 input_tokens,cache_read_tokens,output_tokens) VALUES (?,?,?,'responses',?,10,0,0)",
                rusqlite::params![id, at, model, outcome],
            )
            .unwrap();
        }
        let rate = serde_json::json!({"input":0.1,"cached_input":0,"output":0});
        let path = directory.path().join("prices.json");
        std::fs::write(&path, serde_json::json!({
            "currency":"USD", "unit":"per_token", "service_tier":"test", "context_threshold":100,
            "models": {"metered":{"short_context":rate,"long_context":rate}}
        }).to_string()).unwrap();
        let prices = Prices::load(&path).unwrap();
        let link = page::url(
            "/",
            &Search {
                models: vec!["metered".into()],
                time: Some("24h".into()),
                as_of: Some(as_of),
                snapshot: Some(db.last_insert_rowid()),
                ..Default::default()
            },
        );
        for table in [Some(&prices), None] {
            let mut html = String::new();
            overview_table(&mut html, &db, table, as_of).unwrap();
            assert!(html.contains(r#"<strong class="overview-request-total">4</strong>"#));
            assert!(
                html.contains(">Model success rates</h2>")
                    && html.contains(">Last 24 hours</span>")
            );
            assert!(html.contains(&format!(r#"href="{link}">metered</a>"#)));
            assert!(html.contains(">50.00%</strong>"));
            assert!(html.contains(">other</a>") && html.contains(">—</strong></div></td>"));
            assert!(!html.contains("future-model") && !html.contains("retired"));
            if table.is_some() {
                assert!(
                    html.contains("USD 2.00") && html.contains("USD 3.00"),
                    "{html}"
                );
                assert!(html.contains("Partial · 2 unpriced requests"));
            } else {
                assert!(html.contains("Check the configured price table."));
            }
        }
    }

    #[test]
    fn usage_preserves_large_counts_missing_values_and_literal_model_names() {
        let directory = tempfile::tempdir().unwrap();
        let db = store::connection(directory.path(), true).unwrap();
        for id in ["a", "b"] {
            db.execute(
                "INSERT INTO request_logs (request_id,started_at_ms,endpoint,model,outcome,input_tokens,output_tokens)
                 VALUES (?,0,'responses','x&<y','success',?,0)",
                rusqlite::params![id, i64::MAX],
            ).unwrap();
        }
        db.execute_batch(
            "INSERT INTO request_logs(request_id,started_at_ms,endpoint,model,outcome)
            VALUES ('c',0,'responses',NULL,'failure'), ('d',0,'responses','small','canceled')",
        )
        .unwrap();
        let mut html = String::new();
        let search = Search::default();
        usage_table(
            &mut html,
            &db,
            &search,
            &search.criteria().unwrap(),
            &OverviewSettings::default(),
        )
        .unwrap();
        assert!(
            html.contains(r#"href="/?model=x%26%3Cy"#) && html.contains(r#"">x&amp;&lt;y</a>"#)
        );
        assert!(html.contains(r#"title="18,446,744,073,709,551,614" aria-label="18,446,744,073,709,551,614" data-label="Input">18446744073.71B</td>"#));
        assert!(html.contains(">—</td>") && html.contains(">0</td>"));
        let distribution = serde_json::json!([
            {"name":"x&<y","requests":2},
            {"name":"(unknown)","requests":1},
            {"name":"small","requests":1}
        ]);
        assert!(html.contains(&page::escape(&distribution.to_string())));
    }

    #[test]
    fn model_performance_averages_only_matching_requests_with_each_measurement() {
        let directory = tempfile::tempdir().unwrap();
        let db = store::connection(directory.path(), true).unwrap();
        db.execute_batch(
            "INSERT INTO request_logs
                (request_id, model, endpoint, outcome, started_at_ms, first_token_ms, finished_at_ms, output_tokens)
             VALUES
                ('fast', 'm', 'responses', 'success', 1000, 400, 5400, 81),
                ('slow', 'm', 'responses', 'success', 1000, 100, 2100, 11),
                ('ttft-only', 'm', 'responses', 'in_progress', 1000, 1000, NULL, NULL),
                ('old', 'm', 'responses', 'success', 1000, NULL, 7000, 50),
                ('excluded', 'm', 'chat', 'success', 1000, 5000, 8000, 99),
                ('old-only', 'legacy', 'responses', 'success', 1000, NULL, 3000, 20);",
        )
        .unwrap();
        let search = Search {
            endpoint: "responses".into(),
            ..Search::default()
        };
        let mut html = String::new();
        usage_table(
            &mut html,
            &db,
            &search,
            &search.criteria().unwrap(),
            &OverviewSettings::default(),
        )
        .unwrap();
        for (model, tps, ttft) in [("m", Some(15.0), Some(500.0)), ("legacy", None, None)] {
            let (_, cells) = html.split_once(&format!(">{model}</a></th>")).unwrap();
            let (cells, _) = cells.split_once("</tr>").unwrap();
            assert!(cells.contains(&format!(r#"data-label="Avg TPS">{}</td>"#, format_tps(tps))));
            assert!(cells.contains(&format!(
                r#"data-label="Avg TTFT (ms)">{}</td>"#,
                format_ttft(ttft)
            )));
        }
    }

    #[tokio::test]
    async fn usage_filters_totals_and_drill_down_share_the_selected_requests() {
        let directory = tempfile::tempdir().unwrap();
        let db = store::connection(directory.path(), true).unwrap();
        let now = chrono::Local::now().timestamp_millis();
        for (id, age, endpoint, model, outcome, input) in [
            ("needle-1", 1, "responses", "model-a", "success", 200),
            ("needle-2", 2, "responses", "model-a", "success", 300),
            (
                "needle-old",
                3_600_001,
                "responses",
                "model-a",
                "success",
                800,
            ),
            ("needle-endpoint", 3, "chat", "model-a", "success", 800),
            ("needle-outcome", 4, "responses", "model-a", "failure", 800),
            ("needle-model", 5, "responses", "model-b", "success", 800),
            ("other-id", 6, "responses", "model-a", "success", 800),
        ] {
            db.execute(
                "INSERT INTO request_logs(request_id, started_at_ms, endpoint, model, outcome, input_tokens)
                 VALUES(?, ?, ?, ?, ?, ?)",
                rusqlite::params![id, now - age, endpoint, model, outcome, input],
            ).unwrap();
        }
        let search = Search {
            time: Some("1h".into()),
            models: vec!["model-a".into()],
            outcome: "success".into(),
            endpoint: "responses".into(),
            q: "needle".into(),
            as_of: Some(now),
            page: 8,
            ..Default::default()
        };
        let show_usage = |search| {
            usage(
                State(Some(directory.path().into())),
                Query(search),
                Extension(OverviewSettings::default()),
            )
        };
        let response = show_usage(search.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains(r#"title="500" aria-label="500">500</strong>"#));
        assert!(html.contains(r#"data-label="Requests">2</td>"#));
        assert!(html.contains(r#"data-label="Input">500</td>"#));
        let chart_json = html
            .split_once(r#"data-series=""#)
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0
            .replace("&quot;", "\"");
        let chart: serde_json::Value = serde_json::from_str(&chart_json).unwrap();
        assert_eq!(
            chart["models"],
            serde_json::json!([{"name":"model-a","requests":2}])
        );
        let points = chart["points"].as_array().unwrap();
        assert_eq!(
            points
                .iter()
                .map(|p| p["requests"].as_u64().unwrap())
                .sum::<u64>(),
            2
        );
        assert_eq!(
            points
                .iter()
                .filter_map(|p| p["tokens"]["input"].as_str())
                .map(|input| input.parse::<i128>().unwrap())
                .sum::<i128>(),
            500
        );
        for title in [
            "Requests by model",
            "Requests over time",
            "Token consumption",
            "Cache hit rate",
        ] {
            assert!(html.find("Token usage by model").unwrap() < html.find(title).unwrap());
        }
        let (url, _) = html
            .split_once(r#"</span><a href=""#)
            .unwrap()
            .1
            .split_once('"')
            .unwrap();
        let uri = url.replace("&amp;", "&").parse().unwrap();
        let Query(drill) = Query::<Search>::try_from_uri(&uri).unwrap();
        assert_eq!(drill.page, 1);
        assert_eq!(drill.as_of, Some(now));
        // Even a backdated write made after rendering must not enter the drill-down.
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, endpoint, model, outcome)
                    VALUES('needle-new', ?, 'responses', 'model-a', 'success')",
            [now - 1],
        )
        .unwrap();
        let logs = super::super::read_page(
            directory.path(),
            &drill,
            drill.criteria().unwrap(),
            None,
            &super::super::Snapshots::default(),
        )
        .unwrap();
        assert_eq!(logs.summary.usage.requests, 2);
        assert_eq!(logs.entries[0].request_id, "needle-1");
        let empty = Search {
            models: vec!["absent".into()],
            ..search.clone()
        };
        let response = show_usage(empty).await;
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            std::str::from_utf8(&body)
                .unwrap()
                .contains("No requests match these filters.")
        );
        let bad = Search {
            time: Some("custom".into()),
            ..search
        };
        let response = show_usage(bad).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = std::str::from_utf8(&body).unwrap();
        assert!(html.contains(r#"<option value="model-b">model-b</option>"#));
        assert!(html.contains(r#"<option value="chat">chat</option>"#));
        assert!(!html.contains("Token usage by model"));
    }
}
