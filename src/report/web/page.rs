use super::{Entry, OUTCOMES, OverviewSettings, Page, Search, performance, summary::Summary};
use crate::report::{Prices, cache_hit, format, price::PriceTotal, request_time};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use std::fmt::Write;

const NAV: [(&str, &str, &str, &str, bool); 8] = [
    ("overview", "Overview", "/overview", "home", false),
    ("usage", "Usage", "/usage", "chart", true),
    ("logs", "Request logs", "/", "list", true),
    ("endpoints", "Endpoints", "/endpoints", "endpoint", true),
    ("models", "Models", "/models", "box", true),
    ("outcomes", "Outcomes", "/outcomes", "activity", true),
    ("performance", "Performance", "/performance", "gauge", true),
    (
        "quota-reset",
        "Quota Reset",
        "/quota-reset",
        "quota-reset",
        false,
    ),
];

pub(super) fn header(view: &str) -> String {
    let mut navigation = String::new();
    let mut title = "Request logs";
    for (key, label, href, symbol, has_time_filter) in NAV {
        let (current, current_icon) = if key == view {
            title = label;
            (r#" aria-current="page""#, icon("check"))
        } else {
            ("", String::new())
        };
        let time_filter = if has_time_filter {
            " data-time-filter"
        } else {
            ""
        };
        write!(
            navigation,
            r#"<a class="nav-link" href="{href}"{current}{time_filter}><span class="nav-symbol">{}</span>
              <span data-i18n>{label}</span><span class="nav-current">{current_icon}</span></a>"#,
            icon(symbol)
        )
        .unwrap();
    }
    format!(
        include_str!("header.html"),
        view = escape(view),
        title = title,
        navigation = navigation,
        brand_icon = include_str!("openai.svg"),
        globe_icon = icon("globe"),
        chevron_icon = icon("chevron-down"),
        moon_icon = icon("moon"),
        sun_icon = icon("sun"),
        menu_icon = icon("menu"),
        close_icon = icon("close"),
    )
}

pub(super) enum FilterView<'a> {
    Logs,
    Usage(&'a [String]),
}

pub(super) fn form(html: &mut String, search: &Search, models: &[String], view: FilterView<'_>) {
    let (action, label, class) = match view {
        FilterView::Logs => ("/", "Request filters", "log-filters"),
        FilterView::Usage(_) => ("/usage", "Usage filters", "usage-filters"),
    };
    write!(
        html,
        r#"<form data-i18n-attrs="aria-label" class="filters {class}" aria-label="{label}" action="{action}" method="get">"#
    )
    .unwrap();
    hidden_inputs(
        html,
        search,
        &[
            "time",
            "from",
            "to",
            "model",
            "endpoint",
            "outcome",
            "page",
            "snapshot",
            "snapshot_id",
            "as_of",
        ],
    );
    time_select(html, search);
    let model_count = models.len();
    let model_word = if model_count == 1 { "model" } else { "models" };
    write!(
        html,
        r#"<div class="field model-field"><label class="sr-only" data-i18n for="model">Models</label>"#
    )
    .unwrap();
    select_start(
        html,
        "model",
        "layers",
        r#"multiple aria-describedby="model-count""#,
    );
    named_options(
        html,
        "All models",
        models,
        &search.models,
        Some("(unknown)"),
    );
    select_end(html);
    write!(html, r#"<small id="model-count">{model_count}<span class="sr-only" data-i18n> {model_word} in the request history</span></small></div>"#).unwrap();
    if let FilterView::Usage(endpoints) = view {
        html.push_str(r#"<div class="field"><label class="sr-only" data-i18n for="endpoint">Endpoint</label>"#);
        select_start(html, "endpoint", "endpoint", "");
        named_options(
            html,
            "All endpoints",
            endpoints,
            std::slice::from_ref(&search.endpoint),
            None,
        );
        select_end(html);
        html.push_str("</div>");
    }
    html.push_str(
        r#"<div class="field"><label class="sr-only" data-i18n for="outcome">Outcome</label>"#,
    );
    select_start(html, "outcome", "activity", "");
    option(html, "", Some("Any outcome"), search.outcome.is_empty());
    for (value, label) in OUTCOMES {
        option(html, value, Some(label), value == search.outcome);
    }
    select_end(html);
    html.push_str("</div>");
    filter_actions(html, action);
    if matches!(view, FilterView::Logs) && !search.endpoint.is_empty() {
        write!(
            html,
            r#"<input type="hidden" name="endpoint" value="{}">"#,
            escape(&search.endpoint)
        )
        .unwrap();
        let cleared = Search {
            endpoint: String::new(),
            page: 1,
            snapshot: None,
            snapshot_id: None,
            as_of: None,
            ..search.clone()
        };
        write!(html, r#"<div class="active-filter"><span data-i18n>Endpoint</span> <strong>{}</strong>
            <a data-i18n-attrs="aria-label title" href="{}" aria-label="Clear endpoint filter" title="Clear endpoint filter">{}</a></div>"#,
            escape(&search.endpoint), url("/", &cleared), icon("close")).unwrap();
    }
    html.push_str("</form>");
}

pub(super) fn time_form(html: &mut String, search: &Search, action: &str) {
    write!(
        html,
        r#"<form data-i18n-attrs="aria-label" class="filters time-filters" aria-label="Time filters" action="{action}" method="get">"#
    )
    .unwrap();
    time_select(html, search);
    filter_actions(html, action);
    html.push_str("</form>");
}

fn time_select(html: &mut String, search: &Search) {
    html.push_str(
        r#"<div class="field time-field"><label class="sr-only" data-i18n for="time">Time range</label>
        <small class="sr-only" data-i18n id="time-zone">Proxy local time</small>"#,
    );
    select_start(html, "time", "calendar", r#"aria-describedby="time-zone""#);
    for (value, label) in [
        ("", "All time"),
        ("1h", "Last 1 hour"),
        ("6h", "Last 6 hours"),
        ("24h", "Last 24 hours"),
        ("7d", "Last 7 days"),
        ("30d", "Last 30 days"),
        ("custom", "Custom range"),
    ] {
        option(
            html,
            value,
            Some(label),
            Some(value) == search.time.as_deref(),
        );
    }
    select_end(html);
    write!(html, r#"<button type="button" class="range-trigger" id="range-trigger" aria-haspopup="dialog"
        aria-expanded="false" aria-describedby="time-zone" hidden>{}<span data-range-value></span></button>"#,
        icon("calendar")).unwrap();
    custom_dates(html, search);
    html.push_str("</div>");
}

fn filter_actions(html: &mut String, action: &str) {
    write!(html, r#"<div class="filter-actions"><button type="submit" class="btn primary">{}<span data-i18n>Apply filters</span></button>
        <a data-i18n class="btn reset" href="{action}">Reset</a></div>"#, icon("filter")).unwrap();
}

fn custom_dates(html: &mut String, search: &Search) {
    write!(
        html,
        r#"<div class="custom-dates" id="custom-dates" data-today="{}">"#,
        chrono::Local::now().date_naive()
    )
    .unwrap();
    for (name, label, value) in [("from", "From", &search.from), ("to", "To", &search.to)] {
        write!(
            html,
            r#"<div class="datetime-field">
              <label data-i18n for="date-{name}">{label}</label>
              <div class="datetime-control">
                <input id="date-{name}" type="text" name="{name}" value="{}" placeholder="YYYY-MM-DD HH:MM:SS" autocomplete="off" spellcheck="false">
              </div>
            </div>"#,
            escape(value),
        ).unwrap();
    }
    write!(
        html,
        r#"<template id="picker-clock">{}</template>"#,
        icon("clock")
    )
    .unwrap();
    html.push_str("</div>");
}

fn named_options(
    html: &mut String,
    all: &str,
    values: &[String],
    selected: &[String],
    placeholder: Option<&str>,
) {
    option(html, "", Some(all), selected.iter().all(String::is_empty));
    for value in values.iter().chain(
        selected
            .iter()
            .filter(|value| !value.is_empty() && !values.contains(value)),
    ) {
        option(
            html,
            value,
            placeholder.filter(|label| *label == value),
            selected.contains(value),
        );
    }
}

fn select_start(html: &mut String, name: &str, symbol: &str, attrs: &str) {
    write!(
        html,
        r#"<span class="select-wrap">{}<select id="{name}" name="{name}" {attrs}>"#,
        icon(symbol)
    )
    .unwrap();
}

fn select_end(html: &mut String) {
    write!(
        html,
        r#"</select><span class="chevron">{}</span></span>"#,
        icon("chevron-down")
    )
    .unwrap();
}

fn option(html: &mut String, value: &str, translated_label: Option<&str>, selected: bool) {
    let marker = if translated_label.is_some() {
        " data-i18n"
    } else {
        ""
    };
    let selected = if selected { " selected" } else { "" };
    write!(
        html,
        r#"<option{marker} value="{}"{selected}>{}</option>"#,
        escape(value),
        escape(translated_label.unwrap_or(value))
    )
    .unwrap();
}

pub(super) fn error(html: &mut String, message: &str) {
    html.push_str(r#"<p class="message error" role="alert">"#);
    for (index, part) in message.split(": ").enumerate() {
        if index != 0 {
            html.push_str(": ");
        }
        write!(html, "<span data-i18n>{}</span>", escape(part)).unwrap();
    }
    html.push_str("</p>");
}

pub(super) fn grouped_request_charts(html: &mut String, title: &str, series: &str) {
    write!(
        html,
        r#"<section class="grouped-charts" id="grouped-request-charts" data-series="{}">"#,
        escape(series)
    )
    .unwrap();
    grouped_share_chart(
        html,
        "grouped-request-share",
        title,
        "Share of requests",
        "grouped-chart",
    );
    grouped_line_chart(
        html,
        "grouped-chart",
        "Requests over time",
        "Visible request lines",
    );
    html.push_str(r#"</section><noscript><p class="message" data-i18n>Enable JavaScript to view the chart.</p></noscript>
      <script defer src="/grouped-chart.js"></script>"#);
}

pub(super) fn grouped_token_charts(html: &mut String, title: &str, series: &str) {
    write!(
        html,
        r#"<section class="grouped-charts" id="grouped-token-charts" data-series="{}">"#,
        escape(series)
    )
    .unwrap();
    grouped_share_chart(
        html,
        "grouped-token-share",
        title,
        "Token shares",
        "grouped-token-trend",
    );
    grouped_line_chart(
        html,
        "grouped-token-trend",
        "Token usage over time",
        "Visible token lines",
    );
    html.push_str("</section>");
}

pub(super) fn model_cache_chart(html: &mut String, series: &str) {
    write!(
        html,
        r#"<section id="model-cache-chart" data-series="{}">"#,
        escape(series),
    )
    .unwrap();
    grouped_line_chart(
        html,
        "model-cache-trend",
        "Cache hit rate over time",
        "Visible cache hit rate lines",
    );
    html.push_str("</section>");
}

fn grouped_share_chart(html: &mut String, id: &str, title: &str, legend: &str, trend_id: &str) {
    write!(html, r#"<article class="results chart-card share-chart" id="{id}" aria-labelledby="{id}-heading">
        <header class="results-header"><h2 data-i18n id="{id}-heading">{title}</h2></header>
        <div class="chart-body pie-body">
          <canvas data-i18n-attrs="aria-label" role="img" tabindex="0" aria-label="{title}" aria-describedby="{trend_id}-instructions"></canvas>
          <div data-i18n-attrs="aria-label" class="pie-legend" role="group" aria-label="{legend}"></div>
          <p class="chart-empty empty-state" hidden></p>
        </div>
        <footer class="chart-footer"><output class="chart-readout" aria-live="off"></output></footer>
      </article>"#).unwrap();
}

fn grouped_line_chart(html: &mut String, id: &str, title: &str, legend: &str) {
    write!(html, r#"<article class="results chart-card grouped-chart" id="{id}" aria-labelledby="{id}-heading">
        <header class="results-header"><h2 data-i18n id="{id}-heading">{title}</h2>
          <span class="chart-scale"><span data-i18n>Interval</span> · <strong class="chart-interval"></strong></span></header>
        <fieldset class="chart-toggles chart-series-toggles" hidden><legend data-i18n class="chart-sr-only">{legend}</legend></fieldset>
        <p data-i18n id="{id}-instructions" class="chart-sr-only">Use the left and right arrow keys to inspect individual values.</p>
        <div class="chart-body"><canvas role="img" tabindex="0" aria-labelledby="{id}-heading" aria-describedby="{id}-instructions"></canvas>
          <p class="chart-empty empty-state" hidden></p></div>
        <footer class="chart-footer"><output class="chart-readout" aria-live="off"></output></footer>
      </article>"#).unwrap();
}

pub(super) fn usage_chart(html: &mut String, series: &str) {
    write!(
        html,
        r#"<section data-i18n-attrs="aria-label" id="usage-chart" class="usage-charts" aria-label="Usage charts" data-series="{}">
        <p data-i18n id="chart-instructions" class="chart-sr-only">Use the left and right arrow keys to inspect individual values.</p>
        <article class="results chart-card share-chart" data-chart="distribution" aria-labelledby="distribution-heading">
          <header class="results-header"><h2 data-i18n id="distribution-heading">Requests by model</h2></header>
          <div class="chart-body pie-body">
            <canvas data-i18n-attrs="aria-label" tabindex="0" role="img" aria-label="Request share by model" aria-describedby="chart-instructions"></canvas>
            <div data-i18n-attrs="aria-label" class="pie-legend" role="group" aria-label="Model shares"></div>
            <p data-i18n class="chart-empty empty-state" hidden>No requests match these filters.</p>
          </div>
          <footer class="chart-footer"><output class="chart-readout" aria-live="off"></output></footer>
        </article>"#,
        escape(series),
    )
    .unwrap();
    for (key, title, description) in [
        ("requests", "Requests over time", ""),
        (
            "tokens",
            "Token consumption",
            "Total combines input and output. Cached tokens are included in input.",
        ),
        (
            "cache-rate",
            "Cache hit rate",
            "Share of input tokens served from cache for requests reporting both counts.",
        ),
    ] {
        write!(
            html,
            r#"<article class="results chart-card" data-line-chart="{key}" aria-labelledby="{key}-heading">
            <header class="results-header"><h2 data-i18n id="{key}-heading">{title}</h2>
            <span class="chart-scale"><span data-i18n>Interval</span> · <strong class="chart-interval"></strong></span></header>"#,
        ).unwrap();
        if !description.is_empty() {
            write!(
                html,
                r#"<p data-i18n class="chart-description">{description}</p>"#
            )
            .unwrap();
        }
        if key == "tokens" {
            html.push_str(r#"<fieldset class="chart-toggles"><legend data-i18n class="chart-sr-only">Visible token lines</legend>"#);
            for (value, label) in [
                ("total", "Total"),
                ("input", "Input"),
                ("cache", "Cache"),
                ("output", "Output"),
            ] {
                write!(html, r#"<label data-i18n class="line-toggle {value}"><input type="checkbox" value="{value}" checked>{label}</label>"#).unwrap();
            }
            html.push_str("</fieldset>");
        }
        write!(
            html,
            r#"<div class="chart-body"><canvas data-i18n-attrs="aria-label" tabindex="0" role="img" aria-label="{title}" aria-describedby="chart-instructions"></canvas>
              <p data-i18n class="chart-empty empty-state" hidden>No requests match these filters.</p></div>
            <footer class="chart-footer"><output class="chart-readout" aria-live="off"></output></footer></article>"#,
        ).unwrap();
    }
    html.push_str(r#"<noscript><p data-i18n class="message">Enable JavaScript to view usage charts.</p></noscript></section><script defer src="/usage-chart.js"></script>"#);
}

pub(super) fn usage_count_labels(value: Option<i128>) -> (String, String) {
    match value {
        Some(value) => (format::usage_count(value), format::number(value, false)),
        None => ("—".into(), "No reported usage".into()),
    }
}

pub(super) fn summary_metrics(html: &mut String, summary: &Summary, settings: &OverviewSettings) {
    let usage = &summary.usage;
    let unfinished = usage.requests as u64 - summary.succeeded - summary.failed - summary.canceled;
    let outcomes = [
        ("success", "Succeeded", summary.succeeded),
        ("failure", "Failed", summary.failed),
        ("canceled", "Canceled", summary.canceled),
        ("in_progress", "Unfinished", unfinished),
    ];
    html.push_str(r#"<section data-i18n-attrs="aria-label" class="metrics summary-metrics" aria-label="Request statistics">
        <article class="summary-activity"><h2 data-i18n>Request activity</h2>
        <div class="activity-content"><div class="activity-ring">
          <svg viewBox="0 0 128 128" aria-hidden="true">
            <circle class="ring-track" cx="64" cy="64" r="56"/>"#);
    let mut offset = 0.0;
    for (class, _, count) in outcomes {
        if count > 0 {
            let share = count as f64 * 100.0 / usage.requests as f64;
            write!(html, r#"<circle class="{class}" cx="64" cy="64" r="56" pathLength="100" stroke-dasharray="{share} 100" stroke-dashoffset="-{offset}"/>"#).unwrap();
            offset += share;
        }
    }
    write!(
        html,
        r#"</svg><div class="activity-total">{}<span data-i18n>Requests</span></div></div>
        <dl class="activity-legend">"#,
        summary_value(Some(usage.requests as i128))
    )
    .unwrap();
    for (class, label, count) in outcomes {
        if class != "in_progress" || count > 0 {
            write!(
                html,
                r#"<div class="{class}"><dt data-i18n>{label}</dt><dd>{}</dd></div>"#,
                summary_value(Some(count.into()))
            )
            .unwrap();
        }
    }
    let rate = format::success_rate(summary.succeeded, summary.failed);
    write!(
        html,
        r#"</dl><div class="activity-rate"><div>{}<span data-i18n>Success rate</span></div>
        <strong>{rate}</strong></div></div></article>
        <article class="summary-tokens"><h2 data-i18n>Token usage</h2>"#,
        icon("check")
    )
    .unwrap();
    for (class, label, main, detail_label, detail, symbol) in [
        (
            "input",
            "Input tokens",
            usage.tokens[0],
            "Cached",
            usage.tokens[1],
            "layers",
        ),
        (
            "output",
            "Output tokens",
            usage.tokens[3],
            "Reasoning",
            usage.tokens[4],
            "brain",
        ),
    ] {
        write!(html, r#"<div class="token-stat {class}"><div class="token-total"><span data-i18n>{label}</span>{}</div>"#,
            summary_value(main)).unwrap();
        let share = detail.zip(main).and_then(|(part, total)| {
            (total > 0 && (0..=total).contains(&part)).then(|| part as f64 * 100.0 / total as f64)
        });
        meter(html, share);
        write!(
            html,
            r#"<div class="token-detail">{}<span data-i18n>{detail_label}</span>{}</div></div>"#,
            icon(symbol),
            summary_value(detail)
        )
        .unwrap();
    }
    html.push_str(r#"</article><article class="summary-amount"><h2 data-i18n>Amount</h2>"#);
    price_display(
        html,
        Some(&summary.amount),
        settings.prices.as_deref(),
        true,
    );
    html.push_str("</article></section>");
}

fn summary_value(value: Option<i128>) -> String {
    let (short, exact) = usage_count_labels(value);
    format!(
        r#"<strong data-i18n-attrs="title aria-label" title="{exact}" aria-label="{exact}">{short}</strong>"#
    )
}

pub(super) fn meter(html: &mut String, value: Option<f64>) {
    if let Some(value) = value {
        write!(
            html,
            r#"<meter class="meter" max="100" value="{value}" aria-hidden="true"></meter>"#
        )
        .unwrap();
    } else {
        html.push_str(r#"<span class="meter" aria-hidden="true"></span>"#);
    }
}

pub(super) fn price_display(
    html: &mut String,
    total: Option<&PriceTotal>,
    prices: Option<&Prices>,
    show_partial: bool,
) {
    let Some((total, prices)) = total.zip(prices) else {
        let message = if prices.is_none() {
            "Check the configured price table."
        } else {
            "SQLite usage unavailable."
        };
        write!(html, r#"<strong class="price-value">—</strong><small class="price-note" data-i18n>{message}</small>"#).unwrap();
        return;
    };
    let currency = escape(&prices.currency);
    if let Some(display) = total.amount_display(prices) {
        let amount = display
            .strip_prefix(&prices.currency)
            .unwrap_or(&display)
            .trim_start();
        let symbol = if prices.currency == "USD" { "$" } else { "" };
        write!(
            html,
            r#"<strong class="price-value" title="{}">{symbol}{}</strong>"#,
            escape(&display),
            escape(amount)
        )
        .unwrap();
    } else {
        html.push_str(r#"<strong class="price-value">—</strong>"#);
    }
    write!(html, r#"<span class="price-currency">{currency}"#).unwrap();
    if show_partial && total.missing > 0 {
        html.push_str(r#" · <span data-i18n>Partial amount</span>"#);
    }
    html.push_str("</span>");
    if total.missing > 0 {
        let template = match (show_partial, total.missing) {
            (true, 1) => "{n} unpriced request",
            (true, _) => "{n} unpriced requests",
            (false, 1) => "Partial · {n} unpriced request",
            (false, _) => "Partial · {n} unpriced requests",
        };
        write!(
            html,
            r#"<small class="price-note">{}{}</small>"#,
            icon("info"),
            phrase(template, "n", &format::number(total.missing.into(), false))
        )
        .unwrap();
    }
}

pub(super) fn request_badge(html: &mut String, count: i128) {
    let noun = if count == 1 {
        "{n} request"
    } else {
        "{n} requests"
    };
    write!(
        html,
        r#"<span class="request-badge">{}{}</span>"#,
        icon("list"),
        phrase(noun, "n", &format::number(count, false))
    )
    .unwrap();
}

pub(super) fn results(
    html: &mut String,
    search: &Search,
    page: &Page,
    settings: &OverviewSettings,
) {
    summary_metrics(html, &page.summary, settings);
    let state = Search {
        page: page.page,
        snapshot: Some(page.snapshot),
        snapshot_id: page.snapshot_id.map(|id| id.to_string()),
        as_of: Some(page.as_of),
        ..search.clone()
    };
    html.push_str(
        r#"<section data-i18n-attrs="aria-label" class="results log-results" aria-label="Results">
      <header class="log-toolbar">"#,
    );
    request_badge(html, page.summary.usage.requests as i128);
    form(html, search, &page.models, FilterView::Logs);
    write!(html, r#"<div class="table-tools"><a data-i18n-attrs="aria-label title" class="icon-button export" href="{}" download="request-logs.csv" title="Export matching requests as CSV" aria-label="Export matching requests as CSV">{}</a>
      <button data-i18n-attrs="aria-label title" class="icon-button copy-markdown" type="button" data-markdown-url="{}" title="Copy as Markdown" aria-label="Copy as Markdown" hidden>{}</button>
      </div></header>
      <div class="copy-status" role="status"></div>
      <dialog class="markdown-dialog" aria-labelledby="markdown-title" aria-describedby="markdown-hint">
        <form method="dialog"><h2 data-i18n id="markdown-title">Copy as Markdown</h2>
          <p data-i18n id="markdown-hint">Use your device’s Copy command to copy the selected text.</p>
          <textarea data-i18n-attrs="aria-label" aria-label="Markdown request logs" readonly spellcheck="false" wrap="off"></textarea>
          <button data-i18n class="btn" type="submit">Done</button>
        </form>
      </dialog>"#, url("/export.csv", &state), icon("download"), url("/export.md", &state), icon("copy")).unwrap();

    let oldest = state.sort == "oldest";
    let toggled_sort = Search {
        sort: if oldest { "newest" } else { "oldest" }.into(),
        page: 1,
        ..state.clone()
    };
    write!(html, r#"<div data-i18n-attrs="aria-label" class="table-scroll" role="region" aria-label="Request log table" tabindex="0">
      <table data-i18n-attrs="aria-label" class="log-table" role="table" aria-label="Request logs"><thead><tr>
      <th scope="col" aria-sort="{}"><a data-i18n data-i18n-attrs="aria-label" class="sort-heading" href="{}" aria-label="Sort by start time, {} first">Started{}</a></th>
      <th data-i18n scope="col">Model</th><th data-i18n scope="col" class="log-outcome-heading">Outcome</th><th data-i18n scope="col">Duration</th>
      <th data-i18n data-i18n-attrs="title" scope="col" class="number" title="Output tokens per second after the first token">TPS</th>
      <th data-i18n data-i18n-attrs="title" scope="col" class="number" title="Time to first token in milliseconds">TTFT (ms)</th>
      <th data-i18n scope="col" class="number">Input</th><th data-i18n scope="col" class="number">Cached input</th>
      <th data-i18n scope="col" class="number">Output</th><th data-i18n scope="col" class="number">Cache hit</th>
      </tr></thead><tbody>"#,
      if oldest { "ascending" } else { "descending" }, url("/", &toggled_sort), toggled_sort.sort,
      icon(if oldest { "arrow-up" } else { "arrow-down" })).unwrap();
    for (index, entry) in page.entries.iter().enumerate() {
        row(html, entry, index);
    }
    html.push_str("</tbody></table></div>");
    if page.entries.is_empty() {
        html.push_str(
            r#"<div class="empty-state"><strong data-i18n>No matching requests</strong></div>"#,
        );
    }
    pagination(html, &state, page);
    html.push_str("</section>");
}

fn pagination(html: &mut String, search: &Search, page: &Page) {
    html.push_str(r#"<footer class="table-footer"><div class="page-info">
        <form class="size-form" action="/" method="get"><label data-i18n for="per_page">Rows per page</label>"#);
    hidden_inputs(html, search, &["page", "per_page"]);
    html.push_str(r#"<span class="select-wrap compact"><select id="per_page" name="per_page" data-autosubmit>"#);
    for size in [10, 25, 50, 100] {
        let selected = if size == search.per_page {
            " selected"
        } else {
            ""
        };
        write!(html, r#"<option value="{size}"{selected}>{size}</option>"#).unwrap();
    }
    select_end(html);
    html.push_str(
        r#"<button data-i18n class="submit-fallback" type="submit">Update</button></form>"#,
    );
    let range = if page.entries.is_empty() {
        "0".to_owned()
    } else {
        let start = (page.page - 1) * search.per_page + 1;
        let end = start + page.entries.len() - 1;
        format!(
            "{}–{}",
            format::number(start as i128, false),
            format::number(end as i128, false)
        )
    };
    write!(
        html,
        r#"<span class="range" data-i18n="Showing {{range}} of {{total}}" data-range="{range}" data-total="{total}">Showing {range} of {total}</span></div>
        <nav data-i18n-attrs="aria-label" class="pagination" aria-label="Request log pages">"#,
        total = format::number(page.summary.usage.requests as i128, false)
    )
    .unwrap();
    page_arrow(
        html,
        search,
        "Previous page",
        "left",
        page.page.checked_sub(1).filter(|&n| n > 0),
    );
    let pages = page.pages.max(1);
    let first = page.page.saturating_sub(1).max(1);
    let last = page.page.saturating_add(1).min(pages);
    let mut previous = 0;
    for n in std::iter::once(1)
        .chain(first..=last)
        .chain(std::iter::once(pages))
    {
        if n <= previous {
            continue;
        }
        if n > previous + 1 {
            html.push_str(r#"<span class="ellipsis" aria-hidden="true">…</span>"#);
        }
        if n == page.page {
            write!(html, r#"<span data-i18n-attrs="aria-label" class="page-button current" aria-current="page" data-i18n-aria-label="Page {{n}}" data-n="{n}" aria-label="Page {n}">{n}</span>"#).unwrap();
        } else {
            let state = Search {
                page: n,
                ..search.clone()
            };
            write!(
                html,
                r#"<a data-i18n-attrs="aria-label" class="page-button" href="{}" data-i18n-aria-label="Page {{n}}" data-n="{n}" aria-label="Page {n}">{n}</a>"#,
                url("/", &state)
            )
            .unwrap();
        }
        previous = n;
    }
    page_arrow(
        html,
        search,
        "Next page",
        "right",
        (page.page < pages).then(|| page.page + 1),
    );
    html.push_str("</nav></footer>");
}

fn page_arrow(html: &mut String, search: &Search, label: &str, symbol: &str, page: Option<usize>) {
    let icon = icon(symbol);
    if let Some(page) = page {
        let state = Search {
            page,
            ..search.clone()
        };
        write!(
            html,
            r#"<a data-i18n-attrs="aria-label" class="page-button" href="{}" aria-label="{label}">{icon}</a>"#,
            url("/", &state)
        )
        .unwrap();
    } else {
        write!(html, r#"<span data-i18n-attrs="aria-label" class="page-button disabled" role="link" aria-disabled="true" aria-label="{label}">{icon}</span>"#).unwrap();
    }
}

pub(super) fn outcome_icon(outcome: &str) -> &'static str {
    match outcome {
        "success" => "check",
        "failure" => "close",
        "in_progress" => "clock",
        _ => "minus",
    }
}

fn row(html: &mut String, entry: &Entry, index: usize) {
    let (outcome, label) = OUTCOMES
        .into_iter()
        .find(|(value, _)| *value == entry.outcome)
        .unwrap_or(("", "Unknown"));
    let effort = entry.effort.as_deref().map(|level| match level {
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" => {
            format!("<span data-i18n>{level} effort</span>")
        }
        _ => phrase("{level} effort", "level", level),
    });
    let token_note = |value: Option<i64>, key, symbol, class| {
        value.map_or_else(String::new, |n| {
            let count = count(Some(n));
            format!(r#"<span class="log-tag {class}">{}<span aria-hidden="true">{count}</span><span class="sr-only">{}</span></span>"#,
                icon(symbol), phrase(key, "n", &count))
        })
    };
    let duration = format::duration(entry.started_at, entry.finished_at);
    let duration = match duration.split_once(' ') {
        Some((n, unit)) => {
            let short = if unit.starts_with("minute") {
                "min"
            } else {
                "s"
            };
            format!(
                r#"<span data-i18n-attrs="title aria-label" data-i18n-title="{{n}} {unit}" data-i18n-aria-label="{{n}} {unit}"
                data-n="{n}" title="{duration}" aria-label="{duration}">{n} {short}</span>"#
            )
        }
        None => "—".to_owned(),
    };
    write!(
        html,
        r#"<tr>
          <td class="log-start"><span class="timestamp" data-i18n-attrs="title" data-i18n-title="Request ID {{id}}" data-id="{request_id}" title="Request ID {request_id}">{started}</span><span class="log-tag log-endpoint">{endpoint_icon}{endpoint}</span></td>
          <td class="log-model"><span class="model"{model_marker}>{model}</span>{effort}</td>
          <td class="log-outcome"><span class="outcome-anchor"><{outcome_tag} class="outcome {outcome}"{described}>{icon}<span data-i18n>{label}</span></{outcome_tag}>{error}</span></td>
          <td class="number duration" data-i18n-attrs="data-label" data-label="Duration">{duration}</td>
          <td class="number log-tps" data-i18n-attrs="data-label" data-label="TPS">{tps}</td><td class="number log-ttft" data-i18n-attrs="data-label" data-label="TTFT (ms)">{ttft}</td>
          <td class="number log-input" data-i18n-attrs="data-label" data-label="Input">{input}</td><td class="number log-cached" data-i18n-attrs="data-label" data-label="Cached input">{cached}{written}</td>
          <td class="number log-output" data-i18n-attrs="data-label" data-label="Output">{output}{reasoning}</td><td class="number log-cache-hit" data-i18n-attrs="data-label" data-label="Cache hit">{hit}</td>
        </tr>"#,
        request_id = escape(&entry.request_id),
        started = request_time(entry.started_at).unwrap_or_else(|_| "-".into()),
        endpoint = escape(&entry.endpoint),
        endpoint_icon = icon("layers"),
        model_marker = if entry.model.is_none() { " data-i18n" } else { "" },
        model = escape(entry.model.as_deref().unwrap_or("(unknown)")),
        effort = effort.map_or_else(String::new, |effort| format!(r#"<span class="log-tag">{}</span>"#, icon("bolt") + &effort)),
        tps = performance::format_tps(entry.tps()),
        ttft = count(entry.first_token_ms.filter(|&ms| ms >= 0)),
        icon = icon(outcome_icon(outcome)),
        outcome_tag = if entry.error.is_some() { "button" } else { "span" },
        described = entry.error.as_ref().map_or_else(String::new, |_| {
            format!(r#" type="button" aria-describedby="outcome-detail-{index}""#)
        }),
        error = entry.error.as_ref().map_or_else(String::new, |error| {
            let error = escape(error);
            format!(r#"<span role="tooltip" id="outcome-detail-{index}" class="outcome-detail">{error}</span>"#)
        }),
        input = count(entry.input),
        cached = count(entry.cached),
        written = token_note(entry.cache_write, "{n} written", "layers", "cache-write"),
        output = count(entry.output),
        reasoning = token_note(entry.reasoning, "{n} reasoning", "brain", "reasoning"),
        hit = match cache_hit(entry.input, entry.cached).as_str() {
            "-" => "—".into(),
            value => value.to_owned(),
        },
    )
    .unwrap();
}

fn count(value: Option<i64>) -> String {
    value.map_or_else(
        || "—".into(),
        |value| format::number(i128::from(value), false),
    )
}

// Templates and parameter names are supplied by the view; values may come from request logs.
pub(super) fn phrase(template: &str, parameter: &str, value: &str) -> String {
    let value = escape(value);
    let rendered = template.replace(&format!("{{{parameter}}}"), &value);
    format!(r#"<span data-i18n="{template}" data-{parameter}="{value}">{rendered}</span>"#)
}

fn parameters(search: &Search) -> Vec<(&'static str, String)> {
    let mut params = Vec::new();
    params.extend(search.models.iter().cloned().map(|model| ("model", model)));
    for (key, value) in [
        ("q", &search.q),
        ("from", &search.from),
        ("to", &search.to),
        ("outcome", &search.outcome),
        ("endpoint", &search.endpoint),
        ("sort", &search.sort),
    ] {
        if !value.is_empty() {
            params.push((key, value.clone()));
        }
    }
    if let Some(time) = &search.time {
        params.push(("time", time.clone()));
    }
    if search.per_page != 25 {
        params.push(("per_page", search.per_page.to_string()));
    }
    if search.page > 1 {
        params.push(("page", search.page.to_string()));
    }
    if let Some(snapshot) = search.snapshot {
        params.push(("snapshot", snapshot.to_string()));
    }
    if let Some(id) = &search.snapshot_id {
        params.push(("snapshot_id", id.clone()));
    }
    if let Some(as_of) = search.as_of {
        params.push(("as_of", as_of.to_string()));
    }
    params
}

fn hidden_inputs(html: &mut String, search: &Search, omit: &[&str]) {
    for (name, value) in parameters(search) {
        if !omit.contains(&name) {
            write!(
                html,
                r#"<input type="hidden" name="{name}" value="{}">"#,
                escape(&value)
            )
            .unwrap();
        }
    }
}

pub(super) fn url(path: &str, search: &Search) -> String {
    escape(&request_url(path, search))
}

pub(super) fn request_url(path: &str, search: &Search) -> String {
    let mut url = path.to_owned();
    for (i, (key, value)) in parameters(search).into_iter().enumerate() {
        let separator = if i == 0 { '?' } else { '&' };
        write!(
            url,
            "{separator}{key}={}",
            utf8_percent_encode(&value, NON_ALPHANUMERIC)
        )
        .unwrap();
    }
    url
}

pub(super) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

pub(super) fn icon(name: &str) -> String {
    let paths = match name {
        "layers" => {
            r#"<path d="m2.4 7.4 9.6-5 9.6 5-9.6 5zM2.4 12l9.6 5 9.6-5M2.4 16.6l9.6 5 9.6-5"/>"#
        }
        "list" => r#"<path d="M8 5h13M8 12h13M8 19h13M3 5h.1M3 12h.1M3 19h.1"/>"#,
        "home" => r#"<path d="m3 10 9-7 9 7M5 9v11h5v-6h4v6h5V9"/>"#,
        "menu" => r#"<path d="M3 6h18M3 12h18M3 18h18"/>"#,
        "table" => {
            r#"<rect x="3" y="4" width="18" height="16" rx="1"/><path d="M3 10h18m-12-6v16m6-16v16"/>"#
        }
        "chart" => r#"<path d="M4 20v-6m5 6V8m5 12V3m5 17V10"/>"#,
        "endpoint" => {
            r#"<rect x="8.5" y="2" width="7" height="5" rx="1"/><path d="M12 7v5M5 16v-4h14v4"/><rect x="2" y="16" width="6" height="5" rx="1"/><rect x="16" y="16" width="6" height="5" rx="1"/>"#
        }
        "box" => r#"<path d="m12 2 9 5v10l-9 5-9-5V7zM3.5 7.2l8.5 4.9 8.5-4.9M12 12v9.5"/>"#,
        "activity" => r#"<path d="M1.5 12h5l3-8 4.4 16 3.2-8h5.4"/>"#,
        "gauge" => {
            r#"<path d="M4.1 18a9 9 0 1 1 15.8 0H4.1ZM12 6v2M6.2 10l1.6 1m9-1.9-4.8 5.1"/><circle cx="12" cy="14.2" r="1"/>"#
        }
        "success" => r#"<circle cx="12" cy="12" r="9.5"/><path d="m7.6 12 3 3.2 5.8-6.2"/>"#,
        "failure" => r#"<circle cx="12" cy="12" r="9.5"/><path d="m8.5 8.5 7 7m0-7-7 7"/>"#,
        "coins" => {
            r#"<ellipse cx="10" cy="6" rx="7" ry="3"/><path d="M3 6v4c0 1.7 3.1 3 7 3s7-1.3 7-3V6M3 10v4c0 1.7 3.1 3 7 3m0 0v-3m0 3c0 1.7 2.5 3 5.5 3s5.5-1.3 5.5-3v-4c0-1.2-1.5-2.3-4-2.8M10 13c0 1.7 2.5 3 5.5 3s5.5-1.3 5.5-3"/>"#
        }
        "info" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-8h.01"/>"#,
        "bolt" => r#"<path d="m13 2-8 12h6l-1 8 9-12h-6z"/>"#,
        "brain" => {
            r#"<path d="M12 4c-2-3-6 0-6 2-4 0-4 7-2 8-1 4 3 6 5 4 1 3 3 2 3 0V4Zm0 0c2-3 6 0 6 2 4 0 4 7 2 8 1 4-3 6-5 4-1 3-3 2-3 0M6 6v3m12-3v3M9 18v-3m6 3v-3"/>"#
        }
        "person" => r#"<circle cx="12" cy="7" r="4"/><path d="M4 21v-2a8 8 0 0 1 16 0v2"/>"#,
        "ticket" => {
            r#"<path d="M3 6h18v3a3 3 0 0 0 0 6v3H3v-3a3 3 0 0 0 0-6V6Zm12 0v1m0 4v2m0 4v1"/>"#
        }
        "calendar" => {
            r#"<rect x="3" y="5" width="18" height="16" rx="2"/><path d="M7.5 2.5v5m9-5v5M3 10h18"/>"#
        }
        "globe" => {
            r#"<circle cx="12" cy="12" r="9"/><ellipse cx="12" cy="12" rx="4" ry="9"/><path d="M3 12h18"/>"#
        }
        "sun" => {
            r#"<circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"/>"#
        }
        "moon" => r#"<path d="M20.2 14.3A8.7 8.7 0 0 1 9.7 3.8a8.7 8.7 0 1 0 10.5 10.5Z"/>"#,
        "filter" => r#"<path d="M2.5 4h19l-7.2 8.7V20l-4.6-2.2v-5.1z"/>"#,
        "download" => {
            r#"<path d="M12 3v12m-4.5-4.5L12 15l4.5-4.5M3 16v3.5A1.5 1.5 0 0 0 4.5 21h15a1.5 1.5 0 0 0 1.5-1.5V16"/>"#
        }
        "copy" => {
            r#"<rect x="8" y="8" width="13" height="13" rx="2"/><path d="M16 8V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h3"/>"#
        }
        "arrow-up" => r#"<path d="M12 20V4m-6.5 6.5L12 4l6.5 6.5"/>"#,
        "arrow-down" => r#"<path d="M12 4v16m-6.5-6.5L12 20l6.5-6.5"/>"#,
        "chevron-down" => r#"<path d="m5.5 9 6.5 6.5L18.5 9"/>"#,
        "left" => r#"<path d="m15 5-7 7 7 7"/>"#,
        "right" => r#"<path d="m9 5 7 7-7 7"/>"#,
        "check" => r#"<path d="m3.5 12 5.8 6L20.5 6.5"/>"#,
        "close" => r#"<path d="m5 5 14 14M19 5 5 19"/>"#,
        "clock" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 6v6l4 2.5"/>"#,
        "quota-reset" => {
            r#"<path d="M3.5 10a8.5 8.5 0 1 1 1.7 7.6M3.5 4.5V10H9M12 7.3V12l3.3 2"/>"#
        }
        _ => r#"<path d="M5 12h14"/>"#,
    };
    format!(
        r#"<svg class="icon" aria-hidden="true" focusable="false" viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">{paths}</svg>"#
    )
}
