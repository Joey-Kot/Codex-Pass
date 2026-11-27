use crate::report::web::{
    page::{escape, icon, phrase},
    quota::{CreditInventory, QuotaAccount, QuotaWindow, ResetCredit},
};
use chrono::{DateTime, Local, TimeDelta};
use std::fmt::Write;

const WEEK_SECONDS: u64 = 7 * 24 * 60 * 60;

pub(super) fn render(html: &mut String, accounts: &[QuotaAccount], now: DateTime<Local>) {
    html.push_str(r#"<div id="quota-feedback" class="qr-feedback" role="status"></div><div id="quota-reset-data">"#);
    if accounts.is_empty() {
        html.push_str(r#"<p class="message" data-i18n>Quota unavailable.</p>"#);
    }
    for account in accounts {
        let n = account.number;
        write!(html, r#"<section class="qr-account" aria-labelledby="qr-account-{n}">
            <h2 class="qr-account-name" id="qr-account-{n}">{}</h2>
            <div class="qr-panels"><section class="results qr-windows" aria-labelledby="qr-windows-{n}">
            <header class="results-header"><h3 id="qr-windows-{n}" data-i18n>Quota windows</h3></header>"#,
            phrase("Account {n}", "n", &n.to_string())).unwrap();
        if account.windows.is_empty() {
            html.push_str(r#"<p class="qr-empty" data-i18n>Quota unavailable.</p>"#);
        }
        for window in &account.windows {
            render_window(html, window, now);
        }
        html.push_str("</section>");
        render_credits(html, n, account.credits.as_ref(), now);
        html.push_str("</div></section>");
    }
    html.push_str("</div>");
    html.push_str(r#"<dialog id="quota-confirm" class="qr-dialog" aria-labelledby="qr-dialog-title" aria-describedby="qr-dialog-description">
        <h2 id="qr-dialog-title" data-i18n>Redeem reset credit?</h2>
        <p id="qr-dialog-description" data-i18n>This will consume one reset credit for the selected account.</p>
        <dl class="qr-credit-details">
          <div><dt data-i18n>Account</dt><dd id="quota-confirm-account"></dd></div>
          <div><dt data-i18n>Reset credit</dt><dd id="quota-confirm-credit"></dd></div>
          <div><dt data-i18n>Expires</dt><dd id="quota-confirm-expires"></dd></div>
        </dl><p id="quota-confirm-status" role="status"></p><div class="qr-dialog-actions">
        <button type="button" class="btn" id="quota-confirm-cancel" autofocus data-i18n>Cancel</button>
        <button type="button" class="btn primary" id="quota-confirm-redeem" data-i18n>Confirm redemption</button>
        </div></dialog>"#);
}

fn render_window(html: &mut String, window: &QuotaWindow, now: DateTime<Local>) {
    let weekly = window.seconds == Some(WEEK_SECONDS);
    let period = if weekly { "Weekly" } else { &window.period };
    let source_i18n = if matches!(window.source.as_str(), "Code review" | "Additional limit") {
        " data-i18n"
    } else {
        ""
    };
    let period_i18n = if weekly || matches!(period, "Secondary" | "Primary") {
        " data-i18n"
    } else {
        ""
    };
    write!(html, r#"<article class="qr-window"><header class="qr-window-header"><div>
          <h4{source_i18n}>{}</h4><span class="qr-period"{period_i18n}>{}</span></div>
          <div class="qr-balance"><span data-i18n>Remaining</span><strong>{}</strong></div></header>"#,
          escape(&window.source), escape(period), percent(window.remaining)).unwrap();

    let start = window
        .resets_at
        .and_then(|end| end.checked_sub_signed(TimeDelta::weeks(1)));
    if weekly && let (Some(start), Some(end)) = (start, window.resets_at) {
        weekly_timeline(html, window.used, now, start, end);
    } else {
        write!(
            html,
            r#"<div class="qr-used"><span data-i18n>Quota used</span><strong>{}</strong></div>"#,
            percent(window.used)
        )
        .unwrap();
        if let Some(used) = window.used {
            write!(html, r#"<meter class="qr-meter" min="0" max="100" value="{}" aria-hidden="true"></meter>"#, used.clamp(0.0, 100.0)).unwrap();
        }
        if weekly {
            html.push_str(r#"<p class="qr-empty" data-i18n>Weekly timeline unavailable.</p>"#);
        }
    }
    write!(html, r#"<div class="qr-reset-at"><span data-i18n>Next reset (proxy time)</span>{}</div></article>"#,
           full_time(window.resets_at)).unwrap();
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |v| format!("{v:.2}%"))
}

fn full_time(value: Option<DateTime<Local>>) -> String {
    value.map_or_else(
        || "—".into(),
        |t| {
            format!(
                r#"<time datetime="{}">{}</time>"#,
                t.to_rfc3339(),
                t.format("%Y-%m-%d %H:%M:%S %:z")
            )
        },
    )
}

fn weekly_timeline(
    html: &mut String,
    used: Option<f64>,
    now: DateTime<Local>,
    start: DateTime<Local>,
    end: DateTime<Local>,
) {
    let elapsed =
        ((now - start).num_seconds() as f64 * 100.0 / WEEK_SECONDS as f64).clamp(0.0, 100.0);
    write!(html, r#"<div class="qr-timeline"><div class="qr-legend">
        <span class="qr-actual"><span data-i18n>Quota used</span> <strong>{}</strong></span>
        <span class="qr-elapsed"><span data-i18n>Week elapsed</span> <strong>{elapsed:.2}%</strong></span></div>
        <svg class="qr-track" width="100%" height="20" aria-hidden="true">
        <rect class="qr-track-bg" x="0" y="6" width="100%" height="8" rx="4"/>"#, percent(used)).unwrap();
    if let Some(used) = used {
        write!(
            html,
            r#"<rect class="qr-track-used" x="0" y="6" width="{:.3}%" height="8" rx="4"/>"#,
            used.clamp(0.0, 100.0)
        )
        .unwrap();
    }
    for day in 1..7 {
        let x = f64::from(day) * 100.0 / 7.0;
        write!(
            html,
            r#"<line class="qr-track-day" x1="{x:.3}%" x2="{x:.3}%" y1="6" y2="14"/>"#
        )
        .unwrap();
    }
    write!(
        html,
        r#"<line class="qr-track-now" x1="{elapsed:.3}%" x2="{elapsed:.3}%" y1="1" y2="19"/></svg>
        <div class="qr-axis"><time datetime="{}">{}</time><time datetime="{}">{}</time></div>"#,
        start.to_rfc3339(),
        start.format("%Y-%m-%d"),
        end.to_rfc3339(),
        end.format("%Y-%m-%d")
    )
    .unwrap();
    if let Some(used) = used {
        let difference = used - elapsed;
        let note = if difference.abs() < 0.005 {
            "<span data-i18n>On pace</span>".to_string()
        } else {
            let template = if difference > 0.0 {
                "Above pace by {n} pp"
            } else {
                "Below pace by {n} pp"
            };
            phrase(template, "n", &format!("{:.2}", difference.abs()))
        };
        write!(html, r#"<p class="qr-pace">{note}</p>"#).unwrap();
    }
    html.push_str("</div>");
}

fn render_credits(
    html: &mut String,
    n: usize,
    inventory: Option<&CreditInventory>,
    now: DateTime<Local>,
) {
    write!(html, r#"<section class="results qr-credits" aria-labelledby="qr-credits-{n}"><header class="results-header">
        <h3 id="qr-credits-{n}" data-i18n>Reset credits</h3>"#).unwrap();
    if let Some(inventory) = inventory {
        write!(
            html,
            r#"<span class="qr-count">{}</span>"#,
            phrase("{n} available", "n", &inventory.count.to_string())
        )
        .unwrap();
    }
    html.push_str("</header>");
    if let Some(inventory) = inventory {
        if inventory.count == 0 {
            html.push_str(r#"<p class="qr-empty" data-i18n>No reset credits available.</p>"#);
        }
        for credit in &inventory.credits {
            render_credit(html, n, credit, now);
        }
        if inventory.count > inventory.credits.len() {
            html.push_str(
                r#"<p class="qr-empty" data-i18n>Some credit details are unavailable.</p>"#,
            );
        }
        if inventory
            .credits
            .iter()
            .any(|credit| credit.ticket.is_some())
        {
            html.push_str(r#"<noscript><p class="qr-empty" data-i18n>Enable JavaScript to redeem a reset credit.</p></noscript>"#);
        }
    } else {
        html.push_str(r#"<p class="qr-empty" data-i18n>Reset credits unavailable.</p>"#);
    }
    html.push_str("</section>");
}

fn render_credit(html: &mut String, n: usize, credit: &ResetCredit, now: DateTime<Local>) {
    let title = escape(&credit.title);
    let heading = if title.is_empty() {
        "<span data-i18n>Reset credit</span>"
    } else {
        &title
    };
    write!(html, r#"<article class="qr-credit"><div class="qr-credit-title"><span class="qr-credit-icon">{}</span><h4>{heading}</h4></div>
        <dl class="qr-credit-details"><div><dt data-i18n>Granted</dt><dd>{}</dd></div>
        <div><dt data-i18n>Expires</dt><dd>{}</dd></div></dl>"#, icon("calendar"),full_time(credit.granted_at),full_time(credit.expires_at)).unwrap();
    if let Some(ticket) = &credit.ticket {
        let expires = credit.expires_at.map_or_else(
            || "—".to_string(),
            |t| t.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
        );
        write!(html, r#"<button type="button" class="btn qr-redeem" aria-haspopup="dialog" aria-controls="quota-confirm" data-account="{n}" data-ticket="{}" data-title="{title}" data-expires="{expires}" hidden data-i18n>Redeem</button>"#,escape(ticket)).unwrap();
    } else {
        let status = if !credit.supported {
            "Unavailable on this plan"
        } else if credit.expires_at.is_some_and(|t| t <= now) {
            "Expired"
        } else {
            "Unavailable"
        };
        write!(
            html,
            r#"<span class="qr-credit-status" data-i18n>{status}</span>"#
        )
        .unwrap();
    }
    html.push_str("</article>");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekly_pace_compares_measured_quota_with_time_since_the_window_opened() {
        let now = DateTime::from_timestamp(1_800_000_000, 0)
            .unwrap()
            .with_timezone(&Local);
        let start = now - TimeDelta::hours(42);
        let end = start + TimeDelta::weeks(1);
        let mut html = String::new();
        for (used, expected) in [
            (Some(12.5), "Below pace by 12.50 pp"),
            (Some(25.0), "On pace"),
            (Some(37.0), "Above pace by 12.00 pp"),
            (None, ">—</strong>"),
        ] {
            html.clear();
            weekly_timeline(&mut html, used, now, start, end);
            assert!(html.contains("25.00%</strong>"));
            assert!(html.contains(expected));
            assert!(html.contains(&start.to_rfc3339()) && html.contains(&end.to_rfc3339()));
            assert_eq!(html.contains("qr-track-used"), used.is_some());
            assert_eq!(html.contains("qr-pace"), used.is_some());
        }
    }
}
