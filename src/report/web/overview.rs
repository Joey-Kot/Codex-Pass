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
    write!(html, r#"<div class="overview-grid">
      <section class="results overview-activity" aria-label="Cost and activity" data-i18n-attrs="aria-label">
        <div class="overview-cost"><header class="results-header"><span class="section-icon">{}</span>
          <h2 data-i18n>Equivalent cost</h2>"#, page::icon("coins")).unwrap();
    if let Some(prices) = prices {
        write!(
            html,
            r#"<span class="neutral-badge mobile-only">{}</span>"#,
            page::escape(&prices.currency)
        )
        .unwrap();
    }
    html.push_str(r#"</header><div class="overview-costs">"#);
    for (label, total) in [
        ("Last 24 hours", costs.map(|c| &c.recent)),
        ("All time", costs.map(|c| &c.historical)),
    ] {
        write!(html, r#"<div><h3 data-i18n>{label}</h3>"#).unwrap();
        page::price_display(html, total, prices, false);
        html.push_str("</div>");
    }
    let requests = recent_requests.map_or_else(|| "—".into(), |count| number(count.into(), false));
    write!(html, r#"</div></div>
        <div class="overview-requests"><header class="results-header"><span class="section-icon">{}</span>
          <h2 data-i18n>Requests</h2></header>
          <h3 data-i18n>Last 24 hours</h3><strong class="overview-request-total">{requests}</strong>
        </div>
      </section>
      <section class="results overview-quota" id="quota-windows" aria-labelledby="quota-title" aria-live="polite">
        {}
        <p class="quota-message"><a data-i18n href="/overview/quota">View current reset windows</a></p>
      </section></div>"#, page::icon("list"), quota_heading(None)).unwrap();
}

fn quota_heading(period: Option<&str>) -> String {
    let period = period.map_or_else(String::new, period_badge);
    format!(
        r#"<header class="results-header"><span class="section-icon">{}</span><h2 data-i18n id="quota-title">Remaining quota</h2>{period}</header>"#,
        page::icon("gauge")
    )
}

fn period_badge(period: &str) -> String {
    format!(
        r#"<span class="neutral-badge quota-period">{}<span data-i18n>{}</span></span>"#,
        page::icon("clock"),
        page::escape(period)
    )
}

pub(super) async fn quota_windows(
    Extension(settings): Extension<OverviewSettings>,
) -> Html<String> {
    let accounts = match settings.quota {
        Some(quota) => quota.read().await,
        None => Vec::new(),
    };
    Html(quota_cards(&accounts))
}

fn quota_cards(accounts: &[AccountQuota]) -> String {
    let mut windows = accounts.iter().flat_map(|account| &account.windows);
    let shared_period = windows
        .next()
        .map(|window| window.period.as_str())
        .filter(|&period| windows.all(|window| window.period == period));
    let mut html = quota_heading(shared_period);
    if accounts.is_empty() {
        html.push_str(r#"<p data-i18n class="quota-message">Quota unavailable.</p>"#);
    }
    for account in accounts {
        let class = if shared_period.is_some() && account.windows.len() == 1 {
            "quota-account single-window"
        } else {
            "quota-account"
        };
        write!(
            html,
            r#"<article class="{class}"><h3>{}</h3>"#,
            page::phrase("Account {n}", "n", &account.number.to_string())
        )
        .unwrap();
        if account.windows.is_empty() {
            html.push_str(r#"<p class="quota-message" data-i18n>Quota unavailable.</p>"#);
        }
        for window in &account.windows {
            let period = shared_period
                .is_none()
                .then(|| period_badge(&window.period));
            let remaining = window
                .remaining
                .map_or_else(|| "—".into(), |v| format!("{v:.2}%"));
            write!(html, r#"<div class="quota-window"><div class="quota-value">{}<strong>{remaining}</strong></div>"#, period.as_deref().unwrap_or("")).unwrap();
            page::meter(&mut html, window.remaining);
            write!(
                html,
                r#"<p data-i18n>Remaining</p><div class="quota-next">
                <span>{}<span class="desktop-only" data-i18n>Next reset · proxy time</span><span class="mobile-only" data-i18n>Next reset</span></span>"#,
                page::icon("quota-reset")
            )
            .unwrap();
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
            html.push_str("</div></div>");
        }
        html.push_str("</article>");
    }
    html
}
