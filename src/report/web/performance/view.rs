use super::{data::Report, format_tps, format_ttft};
use crate::report::{format::success_rate, web::page};
use anyhow::Result;
use std::fmt::Write;

const RATE_NOTE: &str = r#"<p class="performance-note" data-i18n>Success and failure rates use succeeded and failed requests. Cancellation rate and pie shares use all finished requests.</p>"#;

pub(in crate::report::web) fn render(html: &mut String, report: &Report) -> Result<()> {
    let charts = serde_json::to_string(&report.charts)?;
    write!(
        html,
        r#"<div id="performance-report" class="performance-report" data-series="{}">"#,
        page::escape(&charts)
    )?;

    let [succeeded, failed, canceled] = report.charts.overall.totals;
    html.push_str(r#"<section class="metrics performance-metrics" aria-label="Request statistics" data-i18n-attrs="aria-label">"#);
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
    html.push_str("</section>");
    html.push_str(RATE_NOTE);
    chart_pair(html, "overall")?;
    model_table(html, report)?;

    write!(
        html,
        r#"<dialog id="performance-dialog" class="performance-dialog" aria-labelledby="performance-dialog-title">
          <header class="results-header"><h2 id="performance-dialog-title" data-dialog-model></h2>
          <button type="button" class="icon-button" data-dialog-close autofocus aria-label="Close" title="Close" data-i18n-attrs="aria-label title">{}</button>
          </header>"#,
        page::icon("close")
    )?;
    html.push_str(RATE_NOTE);
    chart_pair(html, "model")?;
    html.push_str(r#"</dialog></div><script defer src="/performance-charts.js"></script>"#);
    Ok(())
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
          <ul data-trend-legend></ul>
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
    html.push_str(
        r#"<section class="results performance-models" aria-labelledby="performance-models-title">
        <header class="results-header"><h2 id="performance-models-title" data-i18n>Model percentiles</h2></header>
        <div class="table-scroll" role="region" aria-labelledby="performance-models-title" tabindex="0">
        <table class="insight-table performance-table" aria-labelledby="performance-models-title">
          <colgroup span="1"></colgroup><colgroup span="5"></colgroup><colgroup span="5"></colgroup>
          <thead><tr><th rowspan="2" scope="col" data-i18n>Model</th>
          <th colspan="5" scope="colgroup" data-i18n data-i18n-attrs="title" title="Output tokens per second after the first token">TPS</th>
          <th colspan="5" scope="colgroup" data-i18n data-i18n-attrs="title" title="Time to first token in milliseconds">TTFT (ms)</th></tr><tr>"#,
    );
    for percentile in [50, 75, 90, 95, 99].into_iter().cycle().take(10) {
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
            r#"<tr><th scope="row"><button class="performance-model" type="button" data-perf-model="{index}" aria-haspopup="dialog" aria-controls="performance-dialog"{marker}>{}</button></th>"#,
            page::escape(name)
        )?;
        for value in model.tps {
            write!(html, r#"<td class="number">{}</td>"#, format_tps(value))?;
        }
        for value in model.ttft {
            write!(html, r#"<td class="number">{}</td>"#, format_ttft(value))?;
        }
        html.push_str("</tr>");
    }
    if report.models.is_empty() {
        html.push_str(r#"<tr><td class="empty-state" colspan="11" data-i18n>No requests match this time range.</td></tr>"#);
    }
    html.push_str("</tbody></table></div></section>");
    Ok(())
}
