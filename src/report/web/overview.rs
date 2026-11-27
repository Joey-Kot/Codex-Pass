use super::{OverviewSettings, cost::Costs, page, quota::AccountQuota};
use crate::report::{Prices, format::number};
use axum::{Extension, response::Html};
use std::fmt::Write;

pub(super) fn cards(
    html: &mut String,
    recent_requests: Option<i64>,
    costs: Option<&Costs>,
    prices: Option<&Prices>,
) {
    html.push_str(r#"<section data-i18n-attrs="aria-label" class="metrics overview-metrics" aria-label="Cost and activity">"#);
    for (class, icon, label, total) in [
        (
            "cost-recent",
            "clock",
            "Equivalent cost · last 24 hours",
            costs.map(|c| &c.recent),
        ),
        (
            "cost-history",
            "chart",
            "Equivalent cost · all time",
            costs.map(|c| &c.historical),
        ),
    ] {
        let (amount, note) = page::price_display(total, prices);
        card(html, class, icon, label, &amount, &note);
    }
    let requests = recent_requests.map(|count| number(count.into(), false));
    card(
        html,
        "overview-requests",
        "layers",
        "Requests · last 24 hours",
        requests.as_deref().unwrap_or("—"),
        "",
    );
    html.push_str(
        r#"</section>
<section class="results overview-quota" aria-labelledby="quota-title">
  <header class="results-header"><h2 data-i18n id="quota-title">Remaining quota</h2></header>
  <div id="quota-windows" aria-live="polite">
    <p class="quota-message"><a data-i18n href="/overview/quota">View current reset windows</a></p>
  </div>
</section>"#,
    );
}

fn card(html: &mut String, class: &str, symbol: &str, label: &str, value: &str, note_html: &str) {
    write!(
        html,
        r#"<article class="metric {class}"><span class="metric-icon">{}</span><div>
<span data-i18n class="metric-label">{label}</span><strong class="metric-value">{}</strong>"#,
        page::icon(symbol),
        page::escape(value)
    )
    .unwrap();
    if !note_html.is_empty() {
        write!(html, r#"<small class="metric-note">{note_html}</small>"#).unwrap();
    }
    html.push_str("</div></article>");
}

pub(super) async fn quota_windows(
    Extension(settings): Extension<OverviewSettings>,
) -> Html<String> {
    let accounts = match settings.quota {
        Some(quota) => quota.read().await,
        None => Vec::new(),
    };
    Html(quota_table(&accounts))
}

fn quota_table(accounts: &[AccountQuota]) -> String {
    if accounts.is_empty() {
        return r#"<p data-i18n class="quota-message">Quota unavailable.</p>"#.to_owned();
    }
    let mut html = String::from(
        r#"<div data-i18n-attrs="aria-label" class="table-scroll" role="region" aria-label="Codex quota windows" tabindex="0">
<table class="quota-table"><thead><tr><th data-i18n scope="col">Account</th><th data-i18n scope="col">Window</th>
<th data-i18n scope="col">Remaining</th><th data-i18n scope="col">Next reset (proxy time)</th></tr></thead><tbody>"#,
    );
    for account in accounts {
        if account.windows.is_empty() {
            write!(
                html,
                r#"<tr><th scope="row" data-i18n="Account {{n}}" data-n="{n}">Account {n}</th><td data-i18n colspan="3">Quota unavailable</td></tr>"#,
                n = account.number
            )
            .unwrap();
        }
        for window in &account.windows {
            write!(
                html,
                r#"<tr><th scope="row" data-i18n="Account {{n}}" data-n="{n}">Account {n}</th><td data-i18n>{}</td><td>"#,
                page::escape(&window.period),
                n = account.number
            )
            .unwrap();
            if let Some(percent) = window.remaining {
                write!(html, r#"<span class="quota-remaining"><meter min="0" max="100" value="{percent}" aria-hidden="true"></meter>{percent:.2}%</span>"#).unwrap();
            } else {
                html.push('—');
            }
            html.push_str("</td><td>");
            if let Some(reset) = window.resets_at {
                write!(
                    html,
                    r#"<time datetime="{}">{}</time>"#,
                    reset.to_rfc3339(),
                    reset.format("%Y-%m-%d %H:%M:%S")
                )
                .unwrap();
            } else {
                html.push('—');
            }
            html.push_str("</td></tr>");
        }
    }
    html.push_str("</tbody></table></div>");
    html
}
