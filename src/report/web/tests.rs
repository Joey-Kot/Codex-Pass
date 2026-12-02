use super::*;
use crate::report::{Completion, Store};
use axum::{body::Body, http::HeaderMap};
use http_body_util::BodyExt;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use tower::ServiceExt;

async fn get(app: &Router, path: &str, host: &str) -> (StatusCode, HeaderMap, String) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = body.collect().await.unwrap().to_bytes();
    (
        parts.status,
        parts.headers,
        String::from_utf8(body.to_vec()).unwrap(),
    )
}

fn page_for(directory: &Path, search: Search) -> Page {
    read_page(
        directory,
        &search,
        search.criteria().unwrap(),
        None,
        &Snapshots::default(),
    )
    .unwrap()
}

// Read the destination and numeric cells for a displayed category, independently
// of the query parameter order and the presentation classes used for the cells.
fn group_row<'a>(html: &'a str, category: &str) -> (String, Vec<&'a str>) {
    let label = page::escape(category);
    let (before, after) = html
        .split_once(&format!(">{label}</a>"))
        .or_else(|| html.split_once(&format!(">{label}</span></a>")))
        .unwrap();
    let href = before
        .rsplit_once("href=\"")
        .unwrap()
        .1
        .split_once('"')
        .unwrap()
        .0;
    let row = after.split_once("</tr>").unwrap().0;
    let cells = row
        .split("<td")
        .skip(1)
        .map(|cell| {
            let content = cell
                .split_once('>')
                .unwrap()
                .1
                .split_once("</td>")
                .unwrap()
                .0;
            content
                .split_once("<strong>")
                .map_or(content, |(_, value)| {
                    value.split_once("</strong>").unwrap().0
                })
        })
        .collect();
    (href.replace("&amp;", "&"), cells)
}

fn grouped_chart_data(html: &str) -> serde_json::Value {
    let (table, charts) = html.split_once(r#"id="grouped-request-charts""#).unwrap();
    assert!(table.contains("</table>"), "charts should follow the table");
    let (_, share) = charts.split_once(r#"id="grouped-request-share""#).unwrap();
    let (_, trend) = share.split_once(r#"id="grouped-chart""#).unwrap();
    assert!(trend.contains("Requests over time"));
    chart_data(charts)
}

fn chart_data(chart: &str) -> serde_json::Value {
    let encoded = chart
        .split_once(r#"data-series=""#)
        .unwrap()
        .1
        .split_once('"')
        .unwrap()
        .0;
    serde_json::from_str(
        &encoded
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
    .unwrap()
}

#[tokio::test]
async fn dashboards_default_to_the_last_24_hours_and_allow_all_time() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let now = Local::now();
    for (sample, hours) in [("recent-sample", 23), ("older-sample", 25)] {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, model, endpoint, outcome)
             VALUES (?1, ?2, ?1, ?1, 'success')",
            rusqlite::params![sample, (now - TimeDelta::hours(hours)).timestamp_millis()],
        )
        .unwrap();
    }
    let app = router(Some(directory.path().into()), None);
    for path in [
        "/usage",
        "/",
        "/endpoints",
        "/models",
        "/outcomes",
        "/performance",
    ] {
        for (query, label, include_old) in
            [("", "Last 24 hours", false), ("?time=", "All time", true)]
        {
            let url = format!("{path}{query}");
            let (status, _, html) = get(&app, &url, "localhost").await;
            assert_eq!(status, StatusCode::OK, "{url}");
            assert!(
                html.contains(&format!(" selected>{label}</option>")),
                "{url}"
            );
            if path == "/outcomes" {
                let (_, counts) = group_row(&html, "Succeeded");
                assert_eq!(counts[0], if include_old { "2" } else { "1" }, "{url}");
                continue;
            }
            let table = html
                .split_once("<tbody>")
                .unwrap()
                .1
                .split_once("</tbody>")
                .unwrap()
                .0;
            assert!(table.contains("recent-sample"), "{url}");
            assert_eq!(table.contains("older-sample"), include_old, "{url}");
            if path == "/" {
                for prefix in ["/export.csv?", "/export.md?"] {
                    let export = html
                        .split('"')
                        .find(|s| s.starts_with(prefix))
                        .unwrap()
                        .replace("&amp;", "&");
                    let (status, _, exported) = get(&app, &export, "localhost").await;
                    assert_eq!(status, StatusCode::OK, "{export}");
                    assert!(exported.contains("recent-sample"), "{export}");
                    assert_eq!(exported.contains("older-sample"), include_old, "{export}");
                }
            }
        }
    }
}

#[tokio::test]
async fn grouped_time_filters_count_outcomes_and_keep_the_drill_down_stable() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let start = Local
        .with_ymd_and_hms(2026, 11, 27, 12, 34, 56)
        .single()
        .unwrap()
        .timestamp_millis();
    let model = "model <A&B>";
    let endpoint = "chat/<A&B>";
    let insert = |id: &str, offset: i64, model: &str, endpoint: &str, outcome: &str| {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, model, endpoint, outcome)
             VALUES (?, ?, ?, ?, ?)",
            rusqlite::params![id, start + offset, model, endpoint, outcome],
        )
        .unwrap();
    };
    for (id, offset, outcome) in [
        ("before", -1, "success"),
        ("first", 0, "success"),
        ("failed", 200, "failure"),
        ("canceled", 800, "canceled"),
        ("last", 999, "in_progress"),
        ("after", 1000, "success"),
    ] {
        insert(id, offset, model, endpoint, outcome);
    }
    insert(
        "independent",
        500,
        "other model",
        "other endpoint",
        "success",
    );
    let app = router(Some(directory.path().into()), None);
    let mut drill_links = Vec::new();
    let query = "?time=custom&from=2026-11-27+12:34:56&to=2026-11-27T12:34:56";
    for (path, category, other, title) in [
        ("/models", model, "other model", "Requests by model"),
        (
            "/endpoints",
            endpoint,
            "other endpoint",
            "Requests by endpoint",
        ),
    ] {
        let (status, _, html) = get(&app, &format!("{path}{query}"), "localhost").await;
        assert_eq!(status, StatusCode::OK);
        let (href, counts) = group_row(&html, category);
        assert_eq!(counts, ["4", "1", "1", "1", "1", "50.00%"]);
        assert!(html.contains(&format!(
            r#"id="grouped-request-share-heading">{title}</h2>"#
        )));
        let chart = grouped_chart_data(&html);
        assert_eq!(chart["buckets"].as_array().unwrap().len(), 1);
        assert_eq!(
            chart["interval"],
            serde_json::json!({"count": 1, "unit": "second"})
        );
        assert_eq!(
            chart["series"],
            serde_json::json!([
                {"name": category, "requests": 4, "points": {"0": 4}},
                {"name": other, "requests": 1, "points": {"0": 1}}
            ])
        );
        drill_links.push((path, href));
    }
    let (_, _, longer) = get(
        &app,
        "/endpoints?time=custom&from=2026-11-27T12:34:56&to=2026-11-27T12:34:58",
        "localhost",
    )
    .await;
    let chart = grouped_chart_data(&longer);
    assert_eq!(chart["buckets"].as_array().unwrap().len(), 3);
    assert_eq!(
        chart["series"][0],
        serde_json::json!({"name": endpoint, "requests": 5, "points": {"0": 4, "1": 1}})
    );

    insert("backfilled", 300, model, endpoint, "success");
    for (path, href) in drill_links {
        let (status, _, logs) = get(&app, &href, "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert!(logs.contains(">4 requests</span>"));
        let form = logs
            .split_once(r#"aria-label="Request filters""#)
            .unwrap()
            .1
            .split_once("</form>")
            .unwrap()
            .0;
        let (before, picker) = form
            .split_once(r#"<select id="endpoint" name="endpoint""#)
            .unwrap();
        let (options, after) = picker.split_once("</select>").unwrap();
        assert!(before.contains(r#"<select id="time""#) && after.contains(r#"<select id="model""#));
        assert_eq!(form.matches(r#"name="endpoint""#).count(), 1);
        assert!(!form.contains("active-filter"));
        assert!(options.contains(r#"value="other endpoint""#));
        let selected = if path == "/endpoints" {
            page::escape(endpoint)
        } else {
            String::new()
        };
        assert!(options.contains(&format!(r#"value="{selected}" selected>"#)));
        for id in ["first", "failed", "canceled", "last"] {
            assert!(logs.contains(&format!("Request ID {id}\"")), "{href}: {id}");
        }
    }
    let (status, _, filtered) = get(&app, &format!("/outcomes{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!filtered.contains(r#"id="grouped-token-charts""#));
    assert!(filtered.contains(r#"id="grouped-request-share-heading">Requests by outcome</h2>"#));
    let (href, counts) = group_row(&filtered, "Succeeded");
    assert_eq!(counts, ["3", "50.00%", "2026-11-27 12:34:56"]);
    assert_eq!(
        grouped_chart_data(&filtered)["series"],
        serde_json::json!([
            {"name": "success", "requests": 3, "points": {"0": 3}},
            {"name": "canceled", "requests": 1, "points": {"0": 1}},
            {"name": "failure", "requests": 1, "points": {"0": 1}},
            {"name": "in_progress", "requests": 1, "points": {"0": 1}}
        ]),
    );
    db.execute(
        "INSERT INTO request_logs (request_id, started_at_ms, endpoint, outcome)
         VALUES ('later-write', ?, 'responses', 'success')",
        [start + 700],
    )
    .unwrap();
    let (status, _, logs) = get(&app, &href, "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(logs.contains(">3 requests</span>") && !logs.contains("Request ID later-write"));
}

#[tokio::test]
async fn grouped_token_charts_sum_reported_usage_within_the_selected_time_buckets() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let start = Local
        .with_ymd_and_hms(2026, 11, 27, 12, 34, 56)
        .single()
        .unwrap()
        .timestamp_millis();
    let model = "model <A&B>";
    let endpoint = "codex/responses";
    for (offset, name, route, input, output) in [
        (-1, Some(model), endpoint, Some(1), Some(1)),
        (0, Some(model), endpoint, Some(i64::MAX), Some(i64::MAX)),
        (300, Some(model), "v1/responses", Some(10), None),
        (1100, None, endpoint, None, Some(5)),
        (2000, Some(model), endpoint, None, None),
        (2600, Some("unreported"), "unreported", None, None),
        (3000, Some("zero"), "zero", Some(0), Some(0)),
        (3999, Some(model), "v1/responses", Some(2), None),
        (4000, Some(model), endpoint, Some(1), Some(1)),
    ] {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, model, endpoint, outcome,
                input_tokens, output_tokens, cache_read_tokens, reasoning_tokens)
             VALUES (?, ?, ?, ?, 'success', ?, ?, ?, ?)",
            rusqlite::params![
                offset.to_string(),
                start + offset,
                name,
                route,
                input,
                output,
                input.map(|n| n.min(100)),
                output.map(|n| n.min(20)),
            ],
        )
        .unwrap();
    }
    let app = router(Some(directory.path().into()), None);
    let query = "?time=custom&from=2026-11-27T12:34:56&to=2026-11-27T12:34:59";
    for (path, title, expected) in [
        (
            "/models",
            "Token usage by model",
            serde_json::json!([
                {"name": model, "total": "18446744073709551626", "points": {"0": "18446744073709551624", "3": "2"}},
                {"name": "(unknown)", "total": "5", "points": {"1": "5"}},
                {"name": "zero", "total": "0", "points": {"3": "0"}}
            ]),
        ),
        (
            "/endpoints",
            "Token usage by endpoint",
            serde_json::json!([
                {"name": endpoint, "total": "18446744073709551619", "points": {"0": "18446744073709551614", "1": "5"}},
                {"name": "v1/responses", "total": "12", "points": {"0": "10", "3": "2"}},
                {"name": "zero", "total": "0", "points": {"3": "0"}}
            ]),
        ),
    ] {
        let (status, _, html) = get(&app, &format!("{path}{query}"), "localhost").await;
        assert_eq!(status, StatusCode::OK);
        let (requests, tokens) = html.split_once(r#"id="grouped-token-charts""#).unwrap();
        assert_eq!(
            grouped_chart_data(requests)["buckets"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        assert!(tokens.find(title).unwrap() < tokens.find("Token usage over time").unwrap());
        assert_eq!(chart_data(tokens), expected, "{path}");
    }
}

#[tokio::test]
async fn model_cache_trend_groups_valid_input_and_cache_pairs_in_the_filtered_buckets() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let start = Local
        .with_ymd_and_hms(2026, 11, 27, 12, 34, 56)
        .single()
        .unwrap()
        .timestamp_millis();
    let model = "model <A&B>";
    for (offset, name, input, cache) in [
        (-1, Some(model), Some(100), Some(100)),
        (0, Some(model), Some(100), Some(50)),
        (500, Some(model), Some(900), Some(900)),
        (700, Some(model), Some(100), None),
        (999, Some(model), None, Some(9)),
        (1000, Some(model), Some(20), Some(21)),
        (1200, Some(model), Some(0), Some(0)),
        (2000, Some(model), Some(20), Some(0)),
        (3100, Some("unreported"), Some(100), None),
        (3500, None, Some(i64::MAX), Some(0)),
        (3999, None, Some(i64::MAX), Some(i64::MAX)),
        (4000, None, Some(100), Some(100)),
    ] {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, model, endpoint, outcome,
                input_tokens, cache_read_tokens)
             VALUES (?, ?, ?, 'codex/responses', 'success', ?, ?)",
            rusqlite::params![offset.to_string(), start + offset, name, input, cache],
        )
        .unwrap();
    }
    let app = router(Some(directory.path().into()), None);
    let query = "?time=custom&from=2026-11-27T12:34:56&to=2026-11-27T12:34:59";
    let (status, _, html) = get(&app, &format!("/models{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    let (previous, chart) = html.split_once(r#"id="model-cache-chart""#).unwrap();
    assert!(previous.contains(r#"id="grouped-token-trend""#));
    assert!(chart.contains("Cache hit rate over time"));
    assert_eq!(
        chart_data(chart),
        serde_json::json!([
            {"name": "(unknown)", "points": {"3": ["9223372036854775807", "18446744073709551614"]}},
            {"name": model, "points": {"0": ["950", "1000"], "2": ["0", "20"]}}
        ])
    );
    let (status, _, html) = get(&app, &format!("/endpoints{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!html.contains(r#"id="model-cache-chart""#));
}

#[tokio::test]
async fn success_rates_only_count_successes_and_failures() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let app = router(Some(directory.path().into()), None);
    let started = Local::now();
    let insert = |id, outcome| {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, endpoint, outcome)
             VALUES (?, ?, 'responses', ?)",
            rusqlite::params![id, started.timestamp_millis(), outcome],
        )
        .unwrap();
    };
    insert("canceled", "canceled");
    insert("pending", "in_progress");
    for (additional, expected) in [
        (&[][..], "—"),
        (&[("failed", "failure")][..], "0.00%"),
        (&[("s1", "success"), ("s2", "success")][..], "66.67%"),
    ] {
        for &(id, outcome) in additional {
            insert(id, outcome);
        }
        let (status, _, logs) = get(&app, "/", "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert!(logs.contains(&format!(">{expected}</strong>")));

        let (status, _, overview) = get(&app, "/overview", "localhost").await;
        assert_eq!(status, StatusCode::OK);
        let (href, counts) = group_row(&overview, "(unknown)");
        assert_eq!(counts[0], expected);
        let (status, _, logs) = get(&app, &href, "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert!(logs.contains(&format!(">{} requests</span>", counts[1])));
    }
}

#[tokio::test]
async fn filtered_summary_matches_on_logs_and_usage_including_pricing() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    for i in 0..11 {
        let outcome = match i {
            9 => "failure",
            10 => "canceled",
            _ => "success",
        };
        let input = if i == 10 { 272001 } else { 272000 };
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, endpoint, model, outcome,
             input_tokens, cache_read_tokens, output_tokens, reasoning_tokens)
             VALUES (?, 1000, 'responses', 'gpt-6-astra', ?, ?, 20000, 1000, 3)",
            rusqlite::params![i.to_string(), outcome, input],
        )
        .unwrap();
    }
    db.execute_batch(
        "INSERT INTO request_logs(request_id, started_at_ms, endpoint, model, outcome)
         VALUES ('pending', 1000, 'responses', 'unpriced', 'in_progress'),
                ('excluded', 1000, 'chat', 'gpt-6-astra', 'success')",
    )
    .unwrap();
    let app = router(Some(directory.path().into()), None);
    let summary = |html: &str| -> String {
        html.split_once(r#"class="metrics summary-metrics""#)
            .unwrap()
            .1
            .split_once("</section>")
            .unwrap()
            .0
            .to_owned()
    };
    let mut summaries = Vec::new();
    for path in [
        "/usage?time=&endpoint=responses",
        "/?time=&endpoint=responses&per_page=10&page=2",
    ] {
        let (status, _, html) = get(&app, path, "localhost").await;
        assert_eq!(status, StatusCode::OK);
        summaries.push(summary(&html));
    }
    assert_eq!(summaries[0], summaries[1]);
    let mut rest = summaries[0].as_str();
    for expected in [
        "Request activity",
        "12",
        "Requests",
        "Succeeded",
        "9",
        "Failed",
        "1",
        "Canceled",
        "1",
        "Unfinished",
        "1",
        "Success rate",
        "90.00%",
        "Input tokens",
        "2.99M",
        "Cached",
        "220.00K",
        "Output tokens",
        "11.00K",
        "Reasoning",
        "33",
        "Amount",
        "$31.055",
        "Partial amount",
        "1 unpriced request",
    ] {
        rest = rest
            .split_once(&format!(">{expected}<"))
            .unwrap_or_else(|| panic!("missing {expected}"))
            .1;
    }
    for (query, expected, note) in [
        ("model=unpriced", "—", "1 unpriced request"),
        ("model=absent", "$0.00", ""),
    ] {
        let (status, _, html) = get(&app, &format!("/?time=&{query}"), "localhost").await;
        assert_eq!(status, StatusCode::OK);
        let amount = html
            .split_once(">Amount</h2>")
            .unwrap()
            .1
            .split_once("</article>")
            .unwrap()
            .0;
        assert!(amount.contains(&format!(">{expected}</strong>")));
        assert_eq!(amount.contains("price-note"), !note.is_empty());
        assert!(amount.contains(note));
    }
}

#[tokio::test]
async fn web_price_cards_share_default_overridden_and_invalid_prices() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    for name in ["gpt-6-astra", "gpt-6.2-sol"] {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, endpoint, model, outcome,
             input_tokens, cache_read_tokens, output_tokens)
             VALUES (?1, ?2, 'responses', ?1, 'success', 100000, 0, 0)",
            rusqlite::params![name, Local::now().timestamp_millis()],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO request_logs(request_id, started_at_ms, endpoint, outcome)
         VALUES ('search', ?, 'codex/alpha/search', 'success')",
        [Local::now().timestamp_millis()],
    )
    .unwrap();
    let patch = directory.path().join("prices.json");
    std::fs::write(
        &patch,
        r#"{"models":{"gpt-6-astra":{"short_context":{"input":0.00002}}},
            "tools":{"web_search":{"per_call":0.03}}}"#,
    )
    .unwrap();
    let missing = directory.path().join("missing.json");
    let client = reqwest::Client::new();
    let pool = Pool::load(&["testdata/mock_auth.json".into()], client.clone()).unwrap();
    for (path, expected) in [
        (None, "USD 1.21"),
        (Some(patch.as_path()), "USD 2.23"),
        (Some(missing.as_path()), "Check the configured price table."),
    ] {
        let settings = OverviewSettings::new(path, pool.clone(), client.clone());
        let app = router_with_overview(Some(directory.path().into()), None, settings);
        for route in ["/overview", "/usage", "/"] {
            let (status, _, body) = get(&app, route, "localhost").await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.contains(expected), "missing {expected} on {route}");
            if path != Some(missing.as_path()) {
                assert!(body.contains(">Partial amount</span>"), "{route}");
            }
        }
    }
}

#[tokio::test]
async fn grouped_time_filters_handle_presets_one_sided_ranges_and_invalid_input() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let now = Local::now();
    for (category, age) in [("recent", 60_000), ("older", 7_200_000)] {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, model, endpoint, outcome)
             VALUES (?1, ?2, ?1, ?1, 'success')",
            rusqlite::params![category, now.timestamp_millis() - age],
        )
        .unwrap();
    }
    let app = router(Some(directory.path().into()), None);
    let cutoff = (now - TimeDelta::minutes(30)).format("%Y-%m-%dT%H:%M:%S");
    for path in ["/models", "/endpoints"] {
        let (status, _, all) = get(&app, path, "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert!(all.contains(">recent</a>") && all.contains(">older</a>"));
        assert!(all.contains(&format!(r#"action="{path}""#)));
        for control in ["time", "from", "to"] {
            assert!(all.contains(&format!(r#"name="{control}""#)), "{path}");
        }
        let (status, _, preset) = get(&app, &format!("{path}?time=1h"), "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!preset.contains(">older</a>"));
        let (href, _) = group_row(&preset, "recent");
        let Query(drill) = Query::<Search>::try_from_uri(&href.parse().unwrap()).unwrap();
        assert_eq!(drill.time.as_deref(), Some("1h"));
        assert!(drill.as_of.is_some());
        let (status, _, six_hours) = get(&app, &format!("{path}?time=6h"), "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert!(six_hours.contains(">older</a>"));
        assert!(six_hours.contains(r#"value="6h" selected>Last 6 hours</option>"#));

        let (status, _, one_sided) = get(
            &app,
            &format!("{path}?time=custom&to={cutoff}"),
            "localhost",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(one_sided.contains(">older</a>") && !one_sided.contains(">recent</a>"));
        let (status, _, empty) = get(
            &app,
            &format!("{path}?time=custom&to=2000-01-01"),
            "localhost",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(empty.contains("empty-state") && !empty.contains(">recent</a>"));
        let chart = grouped_chart_data(&empty);
        assert_eq!(chart["buckets"], serde_json::json!([]));
        assert_eq!(chart["series"], serde_json::json!([]));
        let (status, _, error) = get(
            &app,
            &format!("{path}?time=custom&from=invalid"),
            "localhost",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(error.contains("date-from") && error.contains(r#"value="invalid""#));
    }
}

#[tokio::test]
async fn custom_second_matches_the_same_requests_in_logs_usage_performance_and_csv() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let start = Local
        .with_ymd_and_hms(2026, 11, 27, 14, 7, 9)
        .single()
        .unwrap()
        .timestamp_millis();
    for (id, offset) in [("before", -1), ("first", 0), ("last", 999), ("after", 1000)] {
        db.execute(
            "INSERT INTO request_logs (request_id, started_at_ms, endpoint, model, outcome)
             VALUES (?, ?, 'responses', 'example', 'success')",
            rusqlite::params![id, start + offset],
        )
        .unwrap();
    }
    let search = Search {
        time: Some("custom".into()),
        from: "2026-11-27 14:07:09".into(),
        to: "2026-11-27T14:07:09".into(),
        ..Search::default()
    };
    let page = page_for(directory.path(), search);
    assert_eq!(
        page.entries
            .iter()
            .map(|r| r.request_id.as_str())
            .collect::<Vec<_>>(),
        ["last", "first"]
    );

    let app = router(Some(directory.path().into()), None);
    let query = "?time=custom&from=2026-11-27+14:07:09&to=2026-11-27T14:07:09";
    let (status, _, usage) = get(&app, &format!("/usage{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(usage.contains(r#"data-label="Requests">2</td>"#));
    let (status, _, performance) = get(&app, &format!("/performance{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(performance.contains(r#"href="/performance" aria-current="page""#));
    let encoded = performance
        .split_once(r#"data-series=""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let charts: serde_json::Value = serde_json::from_str(&encoded.replace("&quot;", "\"")).unwrap();
    assert_eq!(charts["overall"]["totals"], serde_json::json!([2, 0, 0]));
    assert_eq!(charts["models"][0], charts["overall"]);
    let (status, _, csv) = get(&app, &format!("/export.csv{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        csv.lines()
            .skip(1)
            .map(|line| line.split(',').next().unwrap())
            .collect::<Vec<_>>(),
        [r#""last""#, r#""first""#]
    );
}

#[test]
fn custom_time_bounds_accept_partial_ranges_and_validate_local_clock_values() {
    let range = |from: &str, to: &str| {
        Search {
            time: Some("custom".into()),
            from: from.into(),
            to: to.into(),
            ..Search::default()
        }
        .criteria()
        .map(|c| (c.time_start, c.time_end))
    };
    let noon = Local
        .with_ymd_and_hms(2026, 1, 12, 12, 34, 0)
        .single()
        .unwrap()
        .timestamp_millis();
    let (day_start, next_day) = time::bounds("2026-01-12,2026-01-12", Local::now())
        .unwrap()
        .unwrap();
    assert_eq!(range("2026-01-12T12:34", "").unwrap(), (Some(noon), None));
    assert_eq!(
        range("", "2026-01-12 12:34").unwrap(),
        (None, Some(noon + 999))
    );
    assert_eq!(
        range("2026-01-12", "2026-01-12T12:34:00").unwrap(),
        (Some(day_start), Some(noon + 999))
    );
    assert_eq!(
        range("2026-01-12 12:34:00", "2026-01-12").unwrap(),
        (Some(noon), Some(next_day - 1))
    );
    assert!(range("2026-01-12 12:34:01", "2026-01-12 12:34:00").is_err());
    assert!(range("", "").is_err());
    for invalid in [
        "2026-02-30",
        "2026-02-30 12:34:00",
        "2026-01-12 24:00:00",
        "2026-01-12 12:15:60",
        "2026-01-12T12:34:00Z",
    ] {
        assert!(range(invalid, "").is_err(), "{invalid}");
    }
    // These clock times are skipped or repeated when run in America/New_York.
    for value in ["2026-03-08 02:15:23", "2026-11-01 01:15:23"] {
        let time = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S").unwrap();
        let expected = Local.from_local_datetime(&time).earliest();
        match expected {
            Some(t) => assert_eq!(
                range(value, value).unwrap(),
                (Some(t.timestamp_millis()), Some(t.timestamp_millis() + 999))
            ),
            None => assert!(range(value, value).is_err()),
        }
    }
}

#[tokio::test]
async fn filters_live_usage_and_escapes_page_content() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let now = Local::now().timestamp_millis();
    let model = "gpt-<example>&other,third";
    for (id, started, model, outcome) in [
        ("selected", now - 1000, model, "success"),
        ("wrong-outcome", now - 1000, model, "failure"),
        ("too-old", now - 14_400_000, model, "success"),
        ("wrong-model", now - 1000, "another", "success"),
    ] {
        let record = store.begin(id, started, id).await.unwrap();
        record
            .finish(
                started + 750,
                Completion {
                    model: model.into(),
                    outcome: outcome.into(),
                    input_tokens: Some(2000),
                    cache_read_tokens: Some(1500),
                    output_tokens: Some(82),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let app = router(Some(directory.path().into()), Some("127.0.0.1:8888"));
    let path = format!(
        "/?time=1h&outcome=success&model={}",
        utf8_percent_encode(model, NON_ALPHANUMERIC)
    );
    let (status, headers, body) = get(&app, &path, "127.0.0.1:8888").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert!(body.contains("75.00%"));
    assert!(body.contains("gpt-&lt;example&gt;&amp;other,third") && !body.contains(model));
    assert!(body.contains(r#"data-id="selected""#));
    for id in ["too-old", "wrong-model", "wrong-outcome"] {
        assert!(!body.contains(&format!(r#"data-id="{id}""#)));
    }
    assert_eq!(
        get(&app, &path, "unrecognized.example").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(&app, "/?time=invalid", "localhost:8888").await.0,
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn repeated_model_parameters_preserve_exact_names_and_accept_old_links() {
    for (uri, expected) in [
        ("/?model=", vec![]),
        ("/?model=gpt-6", vec!["gpt-6"]),
        (
            "/?model=b%2Ca%2B%26&model=&model=b%2Ca%2B%26&model=%28unknown%29",
            vec!["b,a+&", "(unknown)"],
        ),
    ] {
        let Query(search) = Query::<Search>::try_from_uri(&uri.parse().unwrap()).unwrap();
        assert_eq!(search.models, expected);
    }
}

#[tokio::test]
async fn model_selection_is_shared_by_logs_usage_navigation_and_exports() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let special = "b,a+&";
    let insert = |id: &str, model: &str, outcome: &str| {
        db.execute(
            "INSERT INTO request_logs(request_id, started_at_ms, endpoint, model, outcome, input_tokens)
             VALUES(?, 1000, 'responses', ?, ?, 20)",
            rusqlite::params![id, model, outcome],
        ).unwrap();
    };
    for i in 0..10 {
        insert(&format!("first-{i}"), "a", "success");
    }
    insert("second", special, "success");
    insert("wrong-model", "b", "success");
    insert("wrong-outcome", special, "failure");

    let app = router(Some(directory.path().into()), None);
    let query = "?time=&model=a&model=b%2Ca%2B%26&outcome=success&per_page=10&sort=oldest";
    let (status, _, logs) = get(&app, &format!("/{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(logs.contains(">11 requests</span>") && logs.contains("Showing 1–10 of 11"));
    let links: Vec<_> = logs
        .split('"')
        .filter(|s| s.starts_with("/?") || s.starts_with("/export."))
        .map(|s| s.replace("&amp;", "&"))
        .collect();
    for url in &links {
        let Query(search) = Query::<Search>::try_from_uri(&url.parse().unwrap()).unwrap();
        assert_eq!(search.models, ["a", special], "{url}");
        assert_eq!(search.outcome, "success", "{url}");
        assert_eq!(search.time.as_deref(), Some(""), "{url}");
    }
    let next = links
        .iter()
        .find(|s| s.starts_with("/?") && s.contains("page=2"))
        .unwrap();
    let (status, _, second) = get(&app, next, "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(second.contains("Showing 11–11 of 11") && second.contains(r#"data-id="second""#));
    let sorted = links.iter().find(|s| s.contains("sort=newest")).unwrap();
    let (status, _, newest) = get(&app, sorted, "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(newest.contains(r#"data-id="second""#) && !newest.contains(r#"data-id="first-0""#));
    for (prefix, headers) in [("/export.csv?", 1), ("/export.md?", 2)] {
        let url = links.iter().find(|s| s.starts_with(prefix)).unwrap();
        let (status, _, contents) = get(&app, url, "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(contents.lines().count(), 11 + headers);
        assert!(contents.lines().last().unwrap().contains("second"));
    }

    let (status, _, usage) = get(&app, &format!("/usage{query}"), "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(usage.contains(r#"title="220" aria-label="220">220</strong>"#));
    for html in [&logs, &usage] {
        let picker = html.split_once(r#"<select id="model""#).unwrap().1;
        let (attributes, options) = picker.split_once('>').unwrap();
        assert!(attributes.split_whitespace().any(|attr| attr == "multiple"));
        let options = options.split_once("</select>").unwrap().0;
        for model in ["a", special] {
            assert!(options.contains(&format!(r#"value="{}" selected"#, page::escape(model))));
        }
        assert_eq!(options.matches(" selected>").count(), 2);
    }
    let encoded = usage
        .split_once(r#"data-series=""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let charts: serde_json::Value =
        serde_json::from_str(&encoded.replace("&quot;", "\"").replace("&amp;", "&")).unwrap();
    assert_eq!(
        charts["models"],
        serde_json::json!([
            {"name": "a", "requests": 10}, {"name": special, "requests": 1}
        ])
    );
    for (model, count) in [("a", "10"), (special, "1")] {
        let (href, cells) = group_row(&usage, model);
        assert_eq!(cells[0], count);
        let Query(drill) = Query::<Search>::try_from_uri(&href.parse().unwrap()).unwrap();
        assert_eq!(drill.models, [model]);
        assert_eq!(drill.outcome, "success");
    }
}

#[test]
fn pagination_and_totals_use_matching_rows_across_pages() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let model = "alpha&beta";
    for index in 0..30 {
        let outcome = if index % 3 == 0 { "failure" } else { "success" };
        db.execute(
            "INSERT INTO request_logs (request_id,started_at_ms,endpoint,model,outcome) VALUES (?,1000,'responses',?,?)",
            rusqlite::params![format!("request-{index:02}"), model, outcome],
        ).unwrap();
    }
    let first = page_for(directory.path(), Search::default());
    assert_eq!(
        (
            first.summary.usage.requests,
            first.summary.succeeded,
            first.summary.failed,
            first.pages
        ),
        (30, 20, 10, 2)
    );
    assert_eq!(first.filters.models, [model]);
    assert_eq!(first.filters.endpoints, ["responses"]);
    assert_eq!(
        (first.entries.len(), first.entries[0].request_id.as_str()),
        (25, "request-29")
    );
    db.execute("INSERT INTO request_logs (request_id,started_at_ms,endpoint,outcome) VALUES ('new',2000,'chat/completions','in_progress')", []).unwrap();
    for (q, total) in [
        ("Succeeded", 20),
        ("FAILED", 10),
        ("unfinished", 1),
        ("(unknown)", 1),
    ] {
        let result = page_for(
            directory.path(),
            Search {
                q: q.into(),
                ..Search::default()
            },
        );
        assert_eq!(result.summary.usage.requests, total, "{q}");
    }
    let second = page_for(
        directory.path(),
        Search {
            page: 2,
            snapshot: Some(first.snapshot),
            ..Search::default()
        },
    );
    assert_eq!(
        (
            second.summary.usage.requests,
            second.entries.len(),
            second.entries[0].request_id.as_str()
        ),
        (30, 5, "request-04")
    );
    let oldest = page_for(
        directory.path(),
        Search {
            sort: "oldest".into(),
            per_page: 10,
            endpoint: "responses".into(),
            ..Search::default()
        },
    );
    assert_eq!(
        (
            oldest.summary.usage.requests,
            oldest.entries[0].request_id.as_str()
        ),
        (30, "request-00")
    );
    let newest = page_for(
        directory.path(),
        Search {
            models: vec!["(unknown)".into(), "missing".into()],
            page: usize::MAX,
            ..Search::default()
        },
    );
    assert_eq!(
        (
            newest.page,
            newest.summary.usage.requests,
            newest.summary.succeeded,
            newest.summary.failed
        ),
        (1, 1, 0, 0)
    );
    let anchored = Search {
        time: Some("1h".into()),
        as_of: Some(3_601_000),
        ..Search::default()
    };
    assert_eq!(
        page_for(directory.path(), anchored.clone())
            .summary
            .usage
            .requests,
        31
    );
    assert_eq!(
        page_for(
            directory.path(),
            Search {
                page: 2,
                snapshot: Some(first.snapshot),
                ..anchored
            }
        )
        .summary
        .usage
        .requests,
        30
    );
}

#[tokio::test]
async fn paging_and_exports_see_the_same_records_after_a_request_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    for index in 0..12 {
        db.execute(
            "INSERT INTO request_logs (request_id,started_at_ms,endpoint,model,outcome)
             VALUES (?,?,'responses','alpha','success')",
            rusqlite::params![format!("ready-{index:02}"), 3_601_000 + index],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO request_logs (request_id,started_at_ms,endpoint,model,outcome,reasoning_effort)
         VALUES ('pending',3602000,'responses','draft','in_progress','high')",
        [],
    )
    .unwrap();
    let app = router(Some(directory.path().into()), None);
    let filter = "/?time=1h&as_of=7200000&model=alpha&outcome=success&per_page=10";
    let (status, _, first) = get(&app, filter, "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(first.contains(">12 requests</span>"));
    assert!(first.contains("Request ID ready-02\""));
    let attribute = |html: &str, marker: &str| {
        html.rsplit_once(marker)
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0
            .replace("&amp;", "&")
    };
    let next = attribute(
        first.split_once("aria-label=\"Next page\"").unwrap().0,
        "href=\"",
    );
    let csv = attribute(&first, "class=\"icon-button export\" href=\"");
    let markdown = attribute(&first, "data-markdown-url=\"");
    let (_, _, unfinished) = get(&app, "/?time=&model=draft&q=Unfinished", "localhost").await;
    let unfinished_csv = attribute(&unfinished, "class=\"icon-button export\" href=\"");
    assert!(unfinished.contains(">1 request</span>"));

    db.execute(
        "UPDATE request_logs SET outcome='success', finished_at_ms=3603000, model='alpha',
         reasoning_effort='xhigh', output_tokens=100 WHERE request_id='pending'",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO request_logs (request_id, started_at_ms, endpoint, model, outcome)
         VALUES ('backfilled', 3601500, 'responses', 'alpha', 'success')",
        [],
    )
    .unwrap();

    let (status, _, second) = get(&app, &next, "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(second.contains(">12 requests</span>"));
    assert!(second.contains("Request ID ready-00\"") && second.contains("Request ID ready-01\""));
    assert!(!second.contains("Request ID ready-02\""));
    for (route, header_rows) in [(&csv, 1), (&markdown, 2)] {
        let (status, _, body) = get(&app, route, "localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.lines().count(), 12 + header_rows);
        assert!(body.contains("ready-11") && body.contains("ready-00"));
        assert!(!body.contains("pending") && !body.contains("backfilled"));
    }
    let (status, _, unfinished) = get(&app, &unfinished_csv, "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(unfinished.contains(",\"draft\",\"in_progress\",,\"high\","));
    assert!(!unfinished.contains("xhigh"));
    let (_, _, fresh) = get(&app, filter, "localhost").await;
    assert!(fresh.contains(">14 requests</span>") && fresh.contains("Request ID pending\""));

    let restarted = router(Some(directory.path().into()), None);
    let (status, headers, _) = get(&restarted, &next, "localhost").await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let uri = headers[header::LOCATION].to_str().unwrap().parse().unwrap();
    let Query(refreshed) = Query::<Search>::try_from_uri(&uri).unwrap();
    assert_eq!(refreshed.page, 1);
    assert_eq!(refreshed.time.as_deref(), Some("1h"));
    assert_eq!(refreshed.models, ["alpha"]);
    assert_eq!(refreshed.outcome, "success");
    assert!(refreshed.snapshot.is_none() && refreshed.snapshot_id.is_none());
    assert_eq!(get(&restarted, &csv, "localhost").await.0, StatusCode::GONE);
}

#[tokio::test]
async fn a_paused_export_download_does_not_pin_the_sqlite_wal() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    db.execute_batch(
        "PRAGMA wal_autocheckpoint = 0;
         WITH RECURSIVE entry(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM entry WHERE n<4096)
         INSERT INTO request_logs (request_id,started_at_ms,endpoint,model,outcome)
         SELECT printf('entry-%05d', n), n, 'responses', 'model-for-large-export', 'success'
         FROM entry;",
    )
    .unwrap();
    let app = router(Some(directory.path().into()), None);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/export.csv")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    db.busy_timeout(std::time::Duration::ZERO).unwrap();
    db.execute(
        "INSERT INTO request_logs (request_id,started_at_ms,endpoint,outcome)
         VALUES ('after-download-start', 5000, 'responses', 'success')",
        [],
    )
    .unwrap();
    let checkpoint: (i64, i64, i64) = db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    assert_eq!(checkpoint, (0, 0, 0));

    let length: usize = response.headers()[header::CONTENT_LENGTH]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(length > 128 * 1024);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.len(), length);
    let csv = std::str::from_utf8(&body).unwrap();
    assert_eq!(csv.lines().count(), 4097);
    assert!(!csv.contains("after-download-start"));
}

#[tokio::test]
async fn csv_exports_all_filtered_rows_and_quotes_text() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let time = Local
        .with_ymd_and_hms(2026, 1, 12, 23, 59, 59)
        .earliest()
        .unwrap()
        .timestamp_millis();
    for index in 0..35 {
        let error = if index == 0 { "other" } else { "24%_remaining" };
        db.execute(
            "INSERT INTO request_logs (request_id,started_at_ms,endpoint,model,outcome,error_kind)
             VALUES (?,?, 'responses',?,'failure',?)",
            rusqlite::params![format!("r{index:02}"), time, "+Model, \"test\"", error],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO request_logs (request_id,started_at_ms,endpoint,outcome,error_kind)
        VALUES ('later',?,'responses','failure','24%_remaining')",
        [time + 1000],
    )
    .unwrap();
    let app = router(Some(directory.path().into()), None);
    let (status, headers, body) = get(
        &app,
        "/export.csv?time=custom&to=2026-01-12&q=%25_REMAINING&per_page=10&page=2&sort=oldest",
        "localhost",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/csv; charset=utf-8");
    assert_eq!(body.lines().count(), 35);
    assert!(
        body.contains("\"'+Model, \"\"test\"\"\"")
            && body.lines().nth(1).unwrap().starts_with("\"r01\",")
    );
    assert!(!body.contains("\"later\"") && !body.contains("\"r00\""));
    assert_eq!(
        get(&app, "/export.csv?time=custom&from=bad", "localhost")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn markdown_exports_all_matching_rows_in_the_pinned_order() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let insert = |id: &str, start: i64, model: &str, outcome: &str| {
        db.execute(
            "INSERT INTO request_logs (request_id, started_at_ms, endpoint, model, outcome)
             VALUES (?, ?, 'responses', ?, ?)",
            rusqlite::params![id, start, model, outcome],
        )
        .unwrap();
    };
    let start = 3_600_000;
    for index in 0..15 {
        insert(&format!("match-{index:02}"), start, "model", "success");
    }
    insert("match-failed", start, "model", "failure");
    insert("match-other-model", start, "other", "success");
    insert("match-too-early", start - 1, "model", "success");
    insert("excluded-by-search", start, "model", "success");
    let snapshot = db.last_insert_rowid();
    insert("match-backfilled", start, "model", "success");
    let app = router(Some(directory.path().into()), None);
    let path = format!(
        "/export.md?time=1h&as_of=7200000&snapshot={snapshot}&q=match&model=model&outcome=success&page=2&per_page=10&sort=oldest"
    );
    let (status, headers, markdown) = get(&app, &path, "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "text/markdown; charset=utf-8"
    );
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("connect-src 'self'")
    );
    let lines: Vec<_> = markdown.lines().collect();
    assert_eq!(lines.len(), 17);
    for (index, row) in lines[2..].iter().enumerate() {
        assert!(row.starts_with(&format!("| match-{index:02} |")));
    }
    let (status, _, empty) = get(&app, "/export.md?q=missing", "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty.lines().collect::<Vec<_>>(), lines[..2]);
}

#[tokio::test]
async fn measured_and_unmeasured_requests_keep_their_performance_columns_in_exports() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    db.execute_batch(
        "INSERT INTO request_logs(request_id, started_at_ms, finished_at_ms, endpoint, outcome, output_tokens, first_token_ms)
         VALUES ('measured', 1000, 2123, 'responses', 'success', 51, 123),
                ('legacy', 0, 2000, 'responses', 'success', 51, NULL);",
    ).unwrap();
    let app = router(Some(directory.path().into()), None);

    let (status, _, html) = get(&app, "/?time=", "localhost").await;
    assert_eq!(status, StatusCode::OK);
    let (head, body) = html.split_once("</thead>").unwrap();
    let (_, performance_fields) = head.split_once(">Duration</th>").unwrap();
    assert!(
        performance_fields.find(">TPS</th>").unwrap()
            < performance_fields.find(">TTFT (ms)</th>").unwrap()
    );
    assert!(
        performance_fields.find(">TTFT (ms)</th>").unwrap()
            < performance_fields.find(">Input</th>").unwrap()
    );
    assert!(body.contains(r#"data-label="TPS">50.00</td><td class="number log-ttft" data-i18n-attrs="data-label" data-label="TTFT (ms)">123</td>"#));
    assert!(body.contains(r#"data-label="TPS">—</td><td class="number log-ttft" data-i18n-attrs="data-label" data-label="TTFT (ms)">—</td>"#));

    let (status, _, csv) = get(&app, "/export.csv", "localhost").await;
    assert_eq!(status, StatusCode::OK);
    let mut lines = csv.lines();
    assert!(lines.next().unwrap().ends_with(",first_token_ms,tps"));
    assert!(lines.next().unwrap().ends_with(",123,50.00"));
    assert!(lines.next().unwrap().ends_with(",,"));

    let (status, _, markdown) = get(&app, "/export.md", "localhost").await;
    assert_eq!(status, StatusCode::OK);
    assert!(markdown.contains("| Duration | TPS | TTFT (ms) | Input |"));
    assert!(markdown.contains("| 1.12 seconds | 50.00 | 123 |"));
    assert!(markdown.contains("| 2 seconds | - | - |"));
}

#[tokio::test]
async fn markdown_preserves_log_values_inside_table_cells() {
    let directory = tempfile::tempdir().unwrap();
    let db = store::connection(directory.path(), true).unwrap();
    let start = Local
        .with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
        .single()
        .unwrap()
        .timestamp_millis();
    let error = "<x> & *error* `code` [a](b) \\|\r\nline_2";
    db.execute(
        "INSERT INTO request_logs
         (request_id, started_at_ms, finished_at_ms, endpoint, outcome, error_kind, reasoning_effort,
          input_tokens, cache_read_tokens, cache_write_tokens, output_tokens)
         VALUES ('req', ?, ?, 'chat/completions', 'failure', ?, 'high', 100, 50, 0, ?)",
        rusqlite::params![start, start + 830, error, i64::MAX],
    ).unwrap();
    let app = router(Some(directory.path().into()), None);
    let (status, _, markdown) = get(&app, "/export.md", "localhost").await;
    assert_eq!(status, StatusCode::OK);
    let lines: Vec<_> = markdown.lines().collect();
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert_eq!(line.matches('|').count(), 17);
    }
    assert_eq!(
        lines[2],
        concat!(
            "| req | 2026-01-02 03:04:05 | chat/completions | (unknown) | Failed | ",
            r"&lt;x&gt; &amp; \*error\* \`code\` \[a\](b) &#92;&#124;<br>line\_2",
            " | high | 0.83 seconds | - | - | 100 | 50 | 0 | 9223372036854775807 | - | 50.00% |",
        )
    );
}

#[tokio::test]
async fn web_without_usage_config_shows_setup_and_serves_only_web_routes() {
    let app = router(None, Some("[::1]:8888"));
    let (status, headers, page) = get(&app, "/", "[::1]:8888").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("SQLite logging is off") && page.contains("CODEXPASS_SQLITE"));
    assert!(page.contains(r#"id="dashboard-language""#) && page.contains(r#"id="theme-toggle""#));
    // Restore the saved theme before the first paint, even on the SQLite setup screen.
    assert!(
        page.find(r#"src="/preferences.js""#).unwrap() < page.find(r#"href="/style.css""#).unwrap()
    );
    for lang in ["en", "zh-CN", "fr", "de", "it", "ja"] {
        assert!(page.contains(&format!(r#"value="{lang}" lang="{lang}""#)));
    }
    let (status, headers_js, _) = get(&app, "/preferences.js", "[::1]:8888").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers_js[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.contains("img-src 'self'"));
    assert!(policy.contains("font-src 'self'"));
    let (status, _, overview) = get(&app, "/overview", "[::1]:8888").await;
    assert_eq!(status, StatusCode::OK);
    assert!(overview.contains("SQLite logging is off"));
    assert!(overview.contains(r#"href="/overview/quota""#));
    let (status, _, quota) = get(&app, "/overview/quota", "[::1]:8888").await;
    assert_eq!(status, StatusCode::OK);
    assert!(quota.contains("Quota unavailable"));
    for path in ["/favicon.svg", "/favicon-dark.svg"] {
        assert!(page.contains(&format!(r#"href="{path}""#)));
        let (status, headers, _) = get(&app, path, "[::1]:8888").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
    }
    let (status, headers, css) = get(&app, "/style.css", "[::1]:8888").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/css; charset=utf-8");
    for path in [
        "/fonts/rubik.woff2",
        "/fonts/noto-sans.woff2",
        "/fonts/ubuntu-sans.woff2",
    ] {
        assert!(css.contains(path));
        let request = Request::get(path)
            .header(header::HOST, "[::1]:8888")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "font/woff2");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(bytes.starts_with(b"wOF2"));
    }
    assert_eq!(
        get(&app, "/healthz", "[::1]:8888").await.0,
        StatusCode::NOT_FOUND
    );
}
