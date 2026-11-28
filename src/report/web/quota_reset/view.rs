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
            <h2 class="qr-account-name" id="qr-account-{n}">{}{}</h2>
            <div class="qr-panels"><section class="results qr-windows" aria-labelledby="qr-windows-{n}">
            <header class="results-header">{}<h3 id="qr-windows-{n}" data-i18n>Quota windows</h3></header>"#,
            icon("person"), phrase("Account {n}", "n", &n.to_string()), icon("gauge")).unwrap();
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
    write!(html, r#"<dialog id="quota-confirm" class="qr-dialog" aria-labelledby="qr-dialog-title" aria-describedby="qr-dialog-description">
        <div class="qr-dialog-body">
          <header><h2 id="qr-dialog-title" data-i18n>Redeem reset credit?</h2>
          <button type="button" class="icon-button" id="quota-confirm-close" aria-label="Close" data-i18n-attrs="aria-label">{}</button></header>
          <p class="qr-dialog-credit"><span id="quota-confirm-account"></span> · <strong id="quota-confirm-credit"></strong></p>
          <p class="qr-dialog-expires"><span data-i18n>Expires</span> <span id="quota-confirm-expires"></span></p>
          <dl id="quota-confirm-remaining" class="qr-confirm-remaining"></dl>
          <p id="qr-dialog-description">{}<span data-i18n>This will use one reset credit.</span></p>
          <p id="quota-confirm-status" role="status"></p>
        </div><div class="qr-dialog-actions">
        <button type="button" class="btn" id="quota-confirm-cancel" autofocus data-i18n>Cancel</button>
        <button type="button" class="btn primary" id="quota-confirm-redeem" data-i18n>Redeem</button>
        </div></dialog>"#, icon("close"), icon("info")).unwrap();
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
    let codex = if window.source == "Codex" {
        " data-codex"
    } else {
        ""
    };
    write!(html, r#"<article class="qr-window"{codex}><header class="qr-window-header"><div>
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
    write!(html, r#"<div class="qr-reset-at"><span>{}<span data-i18n>Next reset</span></span>{}</div></article>"#,
           icon("quota-reset"), full_time(window.resets_at)).unwrap();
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
        let pace = if difference > 0.005 {
            "above"
        } else {
            "on-or-below"
        };
        write!(html, r#"<p class="qr-pace {pace}">{note}</p>"#).unwrap();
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
        {}<h3 id="qr-credits-{n}" data-i18n>Reset credits</h3>"#, icon("ticket")).unwrap();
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
        if !inventory.credits.is_empty() {
            write!(html, r#"<div class="table-scroll" role="region" aria-labelledby="qr-credits-{n}" tabindex="0">
                <table class="qr-credit-table" role="table"><thead><tr><th scope="col" data-i18n>Reset type</th>
                <th scope="col" data-i18n>Granted</th><th scope="col" data-i18n>Expires</th>
                <th scope="col"><span class="sr-only" data-i18n>Redeem</span></th></tr></thead><tbody>"#).unwrap();
            for credit in &inventory.credits {
                render_credit(html, n, credit, now);
            }
            html.push_str("</tbody></table></div>");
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
    write!(html, r#"<tr><th scope="row"><span class="qr-credit-title"><span class="row-icon">{}</span>{heading}</span></th>
        <td data-i18n-attrs="data-label" data-label="Granted">{}</td><td data-i18n-attrs="data-label" data-label="Expires">{}</td><td>"#, icon("quota-reset"), full_time(credit.granted_at), full_time(credit.expires_at)).unwrap();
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
    html.push_str("</td></tr>");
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
