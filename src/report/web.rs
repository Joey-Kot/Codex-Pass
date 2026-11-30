//! Serves the SQLite request history on a separate, optional listener.
mod cost;
mod export;
mod insights;
mod overview;
mod page;
mod performance;
mod quota;
mod quota_reset;
mod snapshots;
mod summary;
mod trend;

use super::{Prices, store, time};
use crate::auth::Pool;
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Router,
    extract::{Query, Request, State},
    http::{StatusCode, header, uri::Authority},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use chrono::{Local, NaiveDateTime, TimeDelta, TimeZone, Timelike};
use rusqlite::{Row, params_from_iter, types::Value};
use serde::Deserialize;
use snapshots::{Expired, Snapshots};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

const OUTCOMES: [(&str, &str); 4] = [
    ("success", "Succeeded"),
    ("failure", "Failed"),
    ("canceled", "Canceled"),
    ("in_progress", "Unfinished"),
];

#[derive(Clone)]
pub struct OverviewSettings {
    prices: Option<Arc<Prices>>,
    quota: Option<Arc<quota::QuotaSource>>,
}

impl Default for OverviewSettings {
    fn default() -> Self {
        Self {
            prices: Some(Arc::new(Prices::builtin())),
            quota: None,
        }
    }
}

impl OverviewSettings {
    pub fn new(price_file: Option<&Path>, pool: Pool, client: reqwest::Client) -> Self {
        let prices = match Prices::resolve(price_file) {
            Ok(table) => Some(Arc::new(table)),
            Err(error) => {
                eprintln!("web price table unavailable: {error:#}");
                None
            }
        };
        Self {
            prices,
            quota: Some(Arc::new(quota::QuotaSource::new(pool, client))),
        }
    }
}

pub fn router(directory: Option<PathBuf>, loopback_listen: Option<&str>) -> Router {
    router_with_overview(directory, loopback_listen, OverviewSettings::default())
}

pub fn router_with_overview(
    directory: Option<PathBuf>,
    loopback_listen: Option<&str>,
    overview: OverviewSettings,
) -> Router {
    let local_host = loopback_listen.map(|address| {
        address
            .parse::<Authority>()
            .map(|authority| authority.host().to_owned())
            .unwrap_or_default()
    });
    Router::new()
        .route("/", get(index))
        .route("/usage", get(insights::usage))
        .route("/overview", get(insights::overview))
        .route("/overview/quota", get(overview::quota_windows))
        .route("/quota-reset", get(quota_reset::show))
        .route(
            "/quota-reset/redeem",
            axum::routing::post(quota_reset::redeem)
                .layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .layer(Extension(overview))
        .route("/quota-reset.js", get(quota_reset::script))
        .route("/export.csv", get(export::csv))
        .route("/export.md", get(export::markdown))
        .route("/models", get(insights::models))
        .route("/endpoints", get(insights::endpoints))
        .route("/outcomes", get(insights::outcomes))
        .route("/performance", get(insights::performance))
        .route("/favicon.svg", get(favicon))
        .route("/favicon-dark.svg", get(dark_favicon))
        .route("/fonts/{file}", get(font_asset))
        .route("/preferences.js", get(preferences_script))
        .route("/dashboard.js", get(insights::script))
        .route("/usage-chart.js", get(usage_chart_script))
        .route("/grouped-chart.js", get(grouped_chart_script))
        .route("/performance-charts.js", get(performance_chart_script))
        .route("/style.css", get(stylesheet))
        .layer(Extension(Arc::new(Snapshots::default())))
        .with_state(directory)
        .layer(middleware::from_fn_with_state(local_host, browser_headers))
}

async fn browser_headers(
    State(local_host): State<Option<String>>,
    request: Request,
    next: Next,
) -> Response {
    // A browser on the same machine can reach a loopback listener. Its Host
    // must still be local, including when a DNS name resolves to loopback.
    let mut response = if let Some(local_host) = local_host
        && !valid_local_host(&request, &local_host)
    {
        (StatusCode::FORBIDDEN, "Unrecognized host\n").into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert_with(|| "no-store".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; img-src 'self'; font-src 'self'; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
            .parse()
            .unwrap(),
    );
    response
}

fn valid_local_host(request: &Request, local_host: &str) -> bool {
    let header_host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Authority>().ok());
    let Some(authority) = request.uri().authority().or(header_host.as_ref()) else {
        return false;
    };
    let host = authority.host().trim_end_matches('.');
    (!local_host.is_empty() && host.eq_ignore_ascii_case(local_host.trim_end_matches('.')))
        || host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

async fn favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml")],
        include_str!("web/openai.svg"),
    )
}

async fn dark_favicon() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml")],
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32" color="white">"#,
            include_str!("web/openai.svg"),
            "</svg>"
        ),
    )
}

async fn font_asset(axum::extract::Path(file): axum::extract::Path<String>) -> Response {
    let (mime, bytes): (&str, &[u8]) = match file.as_str() {
        "rubik.woff2" => ("font/woff2", include_bytes!("web/fonts/rubik.woff2")),
        "rubik-LICENSE.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("web/fonts/rubik-LICENSE.txt"),
        ),
        "noto-sans.woff2" => ("font/woff2", include_bytes!("web/fonts/noto-sans.woff2")),
        "ubuntu-sans.woff2" => ("font/woff2", include_bytes!("web/fonts/ubuntu-sans.woff2")),
        "noto-sans-LICENSE.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("web/fonts/noto-sans-LICENSE.txt"),
        ),
        "ubuntu-sans-LICENSE.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("web/fonts/ubuntu-sans-LICENSE.txt"),
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

async fn preferences_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("web/preferences.js"),
    )
}

async fn stylesheet() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        concat!(
            include_str!("web/style.css"),
            "\n",
            include_str!("web/datetime-picker.css"),
            "\n",
            include_str!("web/select-menu.css"),
            "\n",
            include_str!("web/quota_reset/style.css"),
            "\n",
            include_str!("web/mobile.css")
        ),
    )
}

async fn usage_chart_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        concat!(
            include_str!("web/chart-time.js"),
            "\n",
            include_str!("web/line-chart.js"),
            "\n",
            include_str!("web/share-pie.js"),
            "\n",
            include_str!("web/usage-chart.js")
        ),
    )
}

async fn grouped_chart_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        concat!(
            include_str!("web/chart-time.js"),
            "\n",
            include_str!("web/line-chart.js"),
            "\n",
            include_str!("web/share-pie.js"),
            "\n",
            include_str!("web/grouped-chart.js")
        ),
    )
}

async fn performance_chart_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        concat!(
            include_str!("web/chart-time.js"),
            "\n",
            include_str!("web/performance-charts.js")
        ),
    )
}

#[derive(Clone, Deserialize)]
#[serde(default)]
struct Search {
    q: String,
    // An omitted range gets the page default. An explicit empty value means all time.
    time: Option<String>,
    from: String,
    to: String,
    #[serde(flatten, deserialize_with = "model_selection")]
    models: Vec<String>,
    endpoint: String,
    outcome: String,
    sort: String,
    page: usize,
    per_page: usize,
    snapshot: Option<i64>,
    snapshot_id: Option<String>,
    as_of: Option<i64>,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            q: String::new(),
            time: None,
            from: String::new(),
            to: String::new(),
            models: Vec::new(),
            endpoint: String::new(),
            outcome: String::new(),
            sort: "newest".into(),
            page: 1,
            per_page: 25,
            snapshot: None,
            snapshot_id: None,
            as_of: None,
        }
    }
}

// HTML multi-selects submit one model key per selection. Read those entries
// individually while Serde handles the scalar query fields as usual.
fn model_selection<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    struct Selection;

    impl<'de> serde::de::Visitor<'de> for Selection {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("model query parameters")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut fields: M,
        ) -> Result<Self::Value, M::Error> {
            let mut models = Vec::new();
            while let Some((key, value)) = fields.next_entry::<String, String>()? {
                if key == "model" && !value.is_empty() && !models.contains(&value) {
                    models.push(value);
                }
            }
            Ok(models)
        }
    }

    deserializer.deserialize_map(Selection)
}

struct Criteria {
    table: &'static str,
    clause: String,
    bindings: Vec<Value>,
    order: &'static str,
    as_of: i64,
    // Inclusive bounds used by both the SQLite filter and the usage time axis.
    time_start: Option<i64>,
    time_end: Option<i64>,
}

// All web bounds are inclusive. Date-only links retain their full local day.
fn custom_time_bound(value: &str, end: bool) -> Result<Option<i64>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() == 10 {
        let boundary = time::boundary(value, end)
            .map_err(|_| anyhow::anyhow!("Use YYYY-MM-DD or YYYY-MM-DD HH:MM:SS"))?
            .timestamp_millis();
        return Ok(Some(if end { boundary - 1 } else { boundary }));
    }
    let format = match (value.as_bytes().get(10), value.len()) {
        (Some(b' '), 19) => "%Y-%m-%d %H:%M:%S",
        (Some(b'T'), 19) => "%Y-%m-%dT%H:%M:%S",
        (Some(b' '), 16) => "%Y-%m-%d %H:%M",
        (Some(b'T'), 16) => "%Y-%m-%dT%H:%M",
        _ => anyhow::bail!("Use YYYY-MM-DD or YYYY-MM-DD HH:MM:SS"),
    };
    let local = NaiveDateTime::parse_from_str(value, format).map_err(|_| {
        anyhow::anyhow!("Use a valid local date and time in YYYY-MM-DD HH:MM:SS format")
    })?;
    ensure!(local.nanosecond() == 0, "Seconds must be between 00 and 59");
    // Use the first occurrence for both bounds during a fall-back transition.
    // In particular, an equal From and To always selects exactly one second.
    let instant = Local
        .from_local_datetime(&local)
        .earliest()
        .context("This time does not exist in the proxy’s local time zone")?;
    Ok(Some(instant.timestamp_millis() + if end { 999 } else { 0 }))
}

impl Search {
    fn with_dashboard_default(mut self) -> Self {
        self.time.get_or_insert_with(|| "24h".into());
        self
    }

    fn criteria(&self) -> Result<Criteria> {
        let mut conditions = Vec::new();
        let mut bindings = Vec::<Value>::new();
        let now = Local::now();
        let as_of = self.as_of.unwrap_or(now.timestamp_millis());
        let time = self.time.as_deref().unwrap_or_default();
        let (time_start, time_end) = if time == "custom" {
            let start = custom_time_bound(&self.from, false).context("Invalid start time")?;
            let end = custom_time_bound(&self.to, true).context("Invalid end time")?;
            ensure!(
                start.is_some() || end.is_some(),
                "Choose a start or end time"
            );
            ensure!(
                !matches!((start, end), (Some(start), Some(end)) if start > end),
                "End time must be on or after start time"
            );
            (start, end)
        } else if !time.is_empty() {
            let duration = match time {
                "1h" => TimeDelta::hours(1),
                "6h" => TimeDelta::hours(6),
                "24h" => TimeDelta::hours(24),
                "7d" => TimeDelta::days(7),
                "30d" => TimeDelta::days(30),
                _ => anyhow::bail!("Invalid time range"),
            };
            let start = as_of
                .checked_sub(duration.num_milliseconds())
                .context("Invalid time anchor")?;
            (Some(start), Some(as_of))
        } else {
            (None, None)
        };
        if let Some(start) = time_start {
            conditions.push("started_at_ms >= ?".to_owned());
            bindings.push(start.into());
        }
        if let Some(end) = time_end {
            conditions.push("started_at_ms <= ?".to_owned());
            bindings.push(end.into());
        }
        super::filter_models(&self.models, &mut conditions, &mut bindings);
        if !self.endpoint.is_empty() {
            conditions.push("endpoint = ?".to_owned());
            bindings.push(self.endpoint.clone().into());
        }
        if !self.outcome.is_empty() {
            ensure!(
                OUTCOMES.iter().any(|(value, _)| *value == self.outcome),
                "Invalid request outcome"
            );
            conditions.push("outcome = ?".to_owned());
            bindings.push(self.outcome.clone().into());
        }
        let term = self.q.trim();
        if !term.is_empty() {
            // instr treats wildcard characters as literal search text.
            let mut matches = [
                "request_id",
                "COALESCE(model,'(unknown)')",
                "endpoint",
                "error_kind",
                "outcome",
                "reasoning_effort",
            ]
            .into_iter()
            .map(|field| format!("instr(lower({field}), lower(:term)) > 0"))
            .collect::<Vec<_>>();
            bindings.push(term.to_owned().into());
            let label_term = term.to_ascii_lowercase();
            for (outcome, label) in OUTCOMES {
                if label.to_ascii_lowercase().contains(&label_term) {
                    matches.push("outcome = ?".to_owned());
                    bindings.push(outcome.to_owned().into());
                }
            }
            conditions.push(format!("({})", matches.join(" OR ")));
        }
        if let Some(snapshot) = self.snapshot {
            ensure!(snapshot >= 0, "Invalid pagination snapshot");
            conditions.push("rowid <= ?".to_owned());
            bindings.push(snapshot.into());
        }
        let order = match self.sort.as_str() {
            "newest" => "DESC",
            "oldest" => "ASC",
            _ => anyhow::bail!("Invalid sort order"),
        };
        ensure!(self.page > 0, "Page numbers start at 1");
        ensure!(
            [10, 25, 50, 100].contains(&self.per_page),
            "Invalid page size"
        );
        let clause = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        Ok(Criteria {
            table: "request_logs",
            clause,
            bindings,
            order,
            as_of,
            time_start,
            time_end,
        })
    }
}

const ENTRY_COLUMNS: &str = "request_id,started_at_ms,finished_at_ms,endpoint,model,outcome,error_kind,reasoning_effort,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,reasoning_tokens,first_token_ms";

impl Criteria {
    fn entries_sql(&self) -> String {
        let order = self.order;
        format!(
            "SELECT {ENTRY_COLUMNS} FROM {}{} ORDER BY started_at_ms {order}, request_id {order}",
            self.table, self.clause
        )
    }
}

struct Entry {
    request_id: String,
    started_at: i64,
    finished_at: Option<i64>,
    endpoint: String,
    model: Option<String>,
    outcome: String,
    error: Option<String>,
    effort: Option<String>,
    input: Option<i64>,
    cached: Option<i64>,
    cache_write: Option<i64>,
    output: Option<i64>,
    reasoning: Option<i64>,
    first_token_ms: Option<i64>,
}

impl Entry {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            request_id: row.get(0)?,
            started_at: row.get(1)?,
            finished_at: row.get(2)?,
            endpoint: row.get(3)?,
            model: row.get(4)?,
            outcome: row.get(5)?,
            error: row.get(6)?,
            effort: row.get(7)?,
            input: row.get(8)?,
            cached: row.get(9)?,
            cache_write: row.get(10)?,
            output: row.get(11)?,
            reasoning: row.get(12)?,
            first_token_ms: row.get(13)?,
        })
    }

    fn tps(&self) -> Option<f64> {
        performance::tokens_per_second(
            self.started_at,
            self.finished_at,
            self.first_token_ms,
            self.output,
        )
    }
}

struct Page {
    entries: Vec<Entry>,
    summary: summary::Summary,
    filters: FilterOptions,
    page: usize,
    pages: usize,
    snapshot: i64,
    snapshot_id: Option<Uuid>,
    as_of: i64,
}

fn snapshot_rowid(db: &rusqlite::Connection, requested: Option<i64>) -> Result<i64> {
    let latest: i64 = db.query_row(
        "SELECT COALESCE(MAX(rowid),0) FROM request_logs",
        [],
        |row| row.get(0),
    )?;
    Ok(requested.unwrap_or(latest).min(latest))
}

#[derive(Default)]
struct FilterOptions {
    models: Vec<String>,
    endpoints: Vec<String>,
}

impl FilterOptions {
    fn read(db: &rusqlite::Connection) -> Result<Self> {
        let models = db
            .prepare("SELECT DISTINCT COALESCE(model,'(unknown)') AS name FROM request_logs ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let endpoints = db
            .prepare("SELECT DISTINCT endpoint FROM request_logs ORDER BY endpoint")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self { models, endpoints })
    }
}

fn read_page(
    directory: &Path,
    search: &Search,
    mut criteria: Criteria,
    prices: Option<&Prices>,
    snapshots: &Snapshots,
) -> Result<Page> {
    let mut db = store::read_only(directory)?;
    let tx = db.transaction()?;
    let snapshot = snapshot_rowid(&tx, search.snapshot)?;
    let snapshot_id = match snapshots.restore(&tx, search, &mut criteria)? {
        Some(id) => Some(id),
        None => snapshots.capture(&tx, &criteria, snapshot)?,
    };
    let filters = FilterOptions::read(&tx)?;
    let summary = summary::Summary::read(&tx, &criteria, prices)?;
    let pages = summary.usage.requests.div_ceil(search.per_page).max(1);
    let page = search.page.min(pages);
    let mut sql = criteria.entries_sql();
    sql.push_str(" LIMIT ? OFFSET ?");
    criteria.bindings.extend([
        (search.per_page as i64).into(),
        (((page - 1) * search.per_page) as i64).into(),
    ]);
    let entries = tx
        .prepare(&sql)?
        .query_map(params_from_iter(criteria.bindings), Entry::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.commit()?;
    Ok(Page {
        entries,
        summary,
        filters,
        page,
        pages,
        snapshot,
        snapshot_id,
        as_of: criteria.as_of,
    })
}

async fn index(
    State(directory): State<Option<PathBuf>>,
    Extension(settings): Extension<OverviewSettings>,
    Extension(snapshots): Extension<Arc<Snapshots>>,
    Query(search): Query<Search>,
) -> Response {
    let mut html = page::header("logs");
    let Some(directory) = directory else {
        return logging_off(html);
    };
    let search = search.with_dashboard_default();
    let criteria = match search.criteria() {
        Ok(criteria) => criteria,
        Err(error) => {
            page::form(
                &mut html,
                &search,
                &FilterOptions::default(),
                page::FilterView::Logs,
            );
            page::error(&mut html, &format!("{error:#}"));
            return finish(StatusCode::BAD_REQUEST, html);
        }
    };
    let query = search.clone();
    let prices = settings.prices.clone();
    let result = tokio::task::spawn_blocking(move || {
        read_page(&directory, &query, criteria, prices.as_deref(), &snapshots)
    })
    .await
    .context("web log query task failed")
    .and_then(|result| result);
    match result {
        Ok(results) => {
            page::results(&mut html, &search, &results, &settings);
            finish(StatusCode::OK, html)
        }
        Err(error) if error.is::<Expired>() => {
            let fresh = Search {
                page: 1,
                snapshot: None,
                snapshot_id: None,
                as_of: None,
                ..search
            };
            Redirect::to(&page::request_url("/", &fresh)).into_response()
        }
        Err(error) => {
            eprintln!("web log query error: {error:#}");
            page::error(&mut html, "The log database could not be read. Try again.");
            finish(StatusCode::INTERNAL_SERVER_ERROR, html)
        }
    }
}

fn logging_off(mut html: String) -> Response {
    html.push_str(
        r#"<section class="message"><h2 data-i18n>SQLite logging is off</h2>
        <p data-i18n>Set CODEXPASS_SQLITE or pass --codexpass-sqlite DIR when starting the proxy.</p></section>"#,
    );
    finish(StatusCode::OK, html)
}

fn finish(status: StatusCode, mut html: String) -> Response {
    html.push_str("</main></body></html>");
    (status, Html(html)).into_response()
}

#[cfg(test)]
mod tests;
