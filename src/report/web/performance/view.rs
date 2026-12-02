use super::{
    data::{PERCENTILES, Percentiles, Report},
    format_tps, format_ttft,
};
use crate::report::{
    format::success_rate,
    web::{Search, page},
};
use anyhow::Result;
use std::fmt::Write;

pub(in crate::report::web) fn render(
    html: &mut String,
    search: &Search,
    report: &Report,
) -> Result<()> {
    let charts = serde_json::to_string(&report.charts)?;
    write!(
        html,
        r#"<div id="performance-report" class="performance-report" data-series="{}">"#,
        page::escape(&charts)
    )?;

    let [succeeded, failed, canceled] = report.charts.overall.totals;
    html.push_str(r#"<section class="results performance-summary"><div class="performance-toolbar">
        <div class="metrics performance-metrics" role="group" aria-label="Request statistics" data-i18n-attrs="aria-label">"#);
    for (class, icon, label, rate) in [
        (
            "succeeded",
            "success",
            "Success rate",
            success_rate(succeeded, failed),
        ),
        (
            "failed",
            "failure",
            "Failure rate",
            success_rate(failed, succeeded),
        ),
        (
            "canceled",
            "clock",
            "Cancellation rate",
            success_rate(canceled, succeeded + failed),
        ),
    ] {
        write!(
            html,
            r#"<article class="metric {class}"><span class="metric-icon">{}</span><div>
              <span class="metric-label" data-i18n>{label}</span><strong class="metric-value">{rate}</strong>
              </div></article>"#,
            page::icon(icon)
        )?;
    }
    html.push_str("</div>");
    page::time_form(html, search, "/performance");
    html.push_str("</div>");
    rate_note(html)?;
    html.push_str("</section>");
    chart_pair(html, "overall")?;
    model_table(html, report)?;

    write!(
        html,
        r#"<dialog id="performance-dialog" class="performance-dialog" aria-labelledby="performance-dialog-title">
          <header class="results-header"><span class="section-icon">{}</span><h2 id="performance-dialog-title" data-dialog-model></h2>
          <button type="button" class="icon-button" data-dialog-close autofocus aria-label="Close" title="Close" data-i18n-attrs="aria-label title">{}</button>
          </header>"#,
        page::icon("box"),
        page::icon("close")
    )?;
    rate_note(html)?;
    chart_pair(html, "model")?;
    html.push_str(r#"</dialog></div><script defer src="/performance-charts.js"></script>"#);
    Ok(())
}

fn rate_note(html: &mut String) -> core::fmt::Result {
    write!(
        html,
        r#"<p class="performance-note">{}<span data-i18n>Success and failure rates use succeeded and failed requests. Cancellation rate and pie shares use all finished requests.</span></p>"#,
        page::icon("info")
    )
}

fn chart_pair(html: &mut String, id: &str) -> core::fmt::Result {
    write!(
        html,
        r#"<section class="performance-charts" data-perf-charts>
        <p id="{id}-chart-help" class="chart-sr-only" data-i18n>Use the left and right arrow keys to inspect individual values.</p>
        <article class="results chart-card" data-perf-pie aria-labelledby="{id}-pie-title">
          <header class="results-header"><h2 id="{id}-pie-title" data-i18n>Request outcome share</h2></header>
          <div class="chart-body pie-body">
            <canvas data-pie tabindex="0" role="img" aria-labelledby="{id}-pie-title" aria-describedby="{id}-chart-help"></canvas>
            <ul data-pie-legend></ul>
            <p class="chart-empty empty-state" hidden data-i18n>No completed requests in this time range.</p>
          </div>
          <footer class="chart-footer"><output class="chart-readout" aria-live="off"></output></footer>
        </article>
        <article class="results chart-card" data-perf-trend aria-labelledby="{id}-trend-title">
          <header class="results-header"><h2 id="{id}-trend-title" data-i18n>Outcome rates over time</h2></header>
          <fieldset class="chart-toggles chart-series-toggles" data-trend-legend hidden>
            <legend class="chart-sr-only" data-i18n>Visible outcome rate lines</legend>
          </fieldset>
          <div class="chart-body">
            <canvas data-trend tabindex="0" role="img" aria-labelledby="{id}-trend-title" aria-describedby="{id}-chart-help"></canvas>
            <p class="chart-empty empty-state" hidden data-i18n>No completed requests in this time range.</p>
          </div>
          <footer class="chart-footer"><output class="chart-readout" data-trend-readout aria-live="off"></output></footer>
        </article>
        <noscript><p class="message">Enable JavaScript to view performance charts.</p></noscript>
        </section>"#
    )
}

fn model_table(html: &mut String, report: &Report) -> core::fmt::Result {
    write!(
        html,
        r#"<section class="results performance-models" data-percentile-tail="worst" data-tps-formula="generation" aria-labelledby="performance-models-title">
        <header class="results-header"><span class="mobile-only">{}</span><h2 id="performance-models-title" data-i18n>Model percentiles</h2>
        <div class="percentile-controls">
          <button type="button" class="tps-formula-toggle" aria-controls="performance-table" aria-pressed="false" disabled
            aria-label="Include TTFT in TPS" title="Output tokens per second after the first token" data-i18n-attrs="aria-label title"><span data-formula="generation">− TTFT</span><span data-formula="total">+ TTFT</span></button>
          <button type="button" class="percentile-toggle" aria-controls="performance-table" disabled
            title="Switch between worst and best performance" data-i18n-attrs="title">{}<span data-tail="worst" data-i18n>Worst</span><span data-tail="best" data-i18n>Best</span></button>
        </div></header>
        <div class="table-scroll" role="region" aria-labelledby="performance-models-title" tabindex="0">
        <table id="performance-table" class="insight-table performance-table" role="table" aria-labelledby="performance-models-title">
          <colgroup span="1"></colgroup><colgroup span="5"></colgroup><colgroup span="5"></colgroup>
          <thead><tr><th rowspan="2" scope="col" data-i18n>Model</th>
          <th class="tps-heading" colspan="5" scope="colgroup" data-i18n-attrs="title" title="Output tokens per second after the first token">{}<span data-i18n>TPS</span></th>
          <th class="ttft-heading" colspan="5" scope="colgroup" data-i18n-attrs="title" title="Time to first token in milliseconds">{}<span data-i18n>TTFT (ms)</span></th></tr><tr>"#,
        page::icon("chart"),
        page::icon("arrow-down"),
        page::icon("bolt"),
        page::icon("clock")
    )?;
    for percentile in PERCENTILES.into_iter().chain(PERCENTILES) {
        write!(html, r#"<th class="number" scope="col">P{percentile}</th>"#)?;
    }
    html.push_str("</tr></thead><tbody>");
    for (index, model) in report.models.iter().enumerate() {
        let (name, marker) = match model.name.as_deref() {
            Some(name) if !name.is_empty() => (name, ""),
            _ => ("(unknown)", " data-i18n"),
        };
        write!(
            html,
            r#"<tr data-i18n-attrs="data-tps-label data-ttft-label" data-tps-label="TPS" data-ttft-label="TTFT (ms)"><th scope="row"><button class="performance-model" type="button" data-perf-model="{index}" aria-haspopup="dialog" aria-controls="performance-dialog"><span{marker}>{}</span><span class="mobile-only row-chevron">{}</span></button></th>"#,
            page::escape(name),
            page::icon("right")
        )?;
        for column in 0..PERCENTILES.len() {
            html.push_str(r#"<td class="number"><span data-formula="generation">"#);
            percentile_value(html, &model.tps, column, format_tps)?;
            html.push_str(r#"</span><span data-formula="total">"#);
            percentile_value(html, &model.total_tps, column, format_tps)?;
            html.push_str("</span></td>");
        }
        for column in 0..PERCENTILES.len() {
            html.push_str(r#"<td class="number">"#);
            percentile_value(html, &model.ttft, column, format_ttft)?;
            html.push_str("</td>");
        }
        html.push_str("</tr>");
    }
    if report.models.is_empty() {
        html.push_str(r#"<tr><td class="empty-state" colspan="11" data-i18n>No requests match this time range.</td></tr>"#);
    }
    html.push_str("</tbody></table></div></section>");
    Ok(())
}

fn percentile_value(
    html: &mut String,
    values: &Percentiles,
    column: usize,
    format: fn(Option<f64>) -> String,
) -> core::fmt::Result {
    let worst = values.worst[column];
    let best = values.best[column];
    if worst == best {
        html.push_str(&format(worst));
    } else {
        write!(
            html,
            r#"<span data-tail="worst">{}</span><span data-tail="best">{}</span>"#,
            format(worst),
            format(best)
        )?;
    }
    Ok(())
}
