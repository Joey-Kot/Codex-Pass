mod api;

use std::{
    collections::HashMap,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, Utc};
use reqwest::{Client, redirect::Policy};

use self::api::{AccountApi, Credit, Limit};
use crate::{auth::Pool, report::ascii_table};

pub const MODELS_CLIENT_VERSION: &str = "0.166.0";

pub async fn run(
    command: &str,
    paths: &[PathBuf],
    reset_number: usize,
    client_version: &str,
) -> i32 {
    let client = match Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let pool = match Pool::load(paths, client.clone()) {
        Ok(pool) => pool,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let api = AccountApi {
        pool,
        http: client,
        base: api::BACKEND.parse().expect("valid backend URL"),
    };
    let version = if client_version.is_empty() {
        MODELS_CLIENT_VERSION
    } else {
        client_version
    };
    let mut out = io::stdout().lock();
    let mut err = io::stderr().lock();
    match execute(
        &api,
        command,
        reset_number,
        version,
        &mut io::stdin().lock(),
        &mut out,
        &mut err,
    )
    .await
    {
        Ok(code) => code,
        Err(problem) => {
            let _ = writeln!(err, "error: {problem:#}");
            1
        }
    }
}

fn account_names(pool: &Pool) -> Vec<String> {
    let mut counts = HashMap::new();
    let basenames: Vec<_> = (0..pool.len())
        .map(|i| pool.path(i).file_name().unwrap_or_default())
        .collect();
    for basename in &basenames {
        *counts.entry(*basename).or_insert(0) += 1;
    }
    basenames
        .into_iter()
        .enumerate()
        .map(|(i, basename)| {
            if counts[basename] > 1 {
                pool.path(i).display().to_string()
            } else {
                basename.to_string_lossy().into_owned()
            }
        })
        .collect()
}

async fn execute(
    api: &AccountApi,
    command: &str,
    number: usize,
    version: &str,
    input: &mut impl BufRead,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<i32> {
    let names = account_names(&api.pool);
    if command == "reset" {
        reset(api, &names, number, input, out, err).await?;
        return Ok(0);
    }
    let mut code = 0;
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            writeln!(out)?;
        }
        if names.len() > 1 {
            writeln!(out, "AUTH_FILE {name}")?;
        }
        let result = match command {
            "quota" => quota(api, i, out).await,
            "models" => models(api, i, name, version, out, err).await,
            _ => bail!("unknown account command: {command}"),
        };
        if let Err(e) = result {
            writeln!(err, "error: {name}: {e:#}")?;
            code = 1;
        }
    }
    Ok(code)
}

fn format_time(time: Option<DateTime<Utc>>) -> String {
    time.map(|t| {
        t.with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S %:z")
            .to_string()
    })
    .unwrap_or_else(|| "-".to_owned())
}

fn percent(value: f64) -> String {
    format!(
        "{}%",
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
    )
}

fn weekly_rows(rows: &mut Vec<Vec<String>>, name: &str, limit: Option<Limit>) {
    let Some(limit) = limit else {
        return;
    };
    for window in [limit.primary_window, limit.secondary_window]
        .into_iter()
        .flatten()
    {
        if window.limit_window_seconds != Some(7 * 24 * 3600) {
            continue;
        }
        let (used, remaining) = window
            .used_percent
            .map(|v| (percent(v), percent((100.0 - v).max(0.0))))
            .unwrap_or_else(|| ("-".into(), "-".into()));
        let time = window
            .reset_at
            .filter(|v| *v > 0)
            .and_then(|v| DateTime::from_timestamp(v, 0));
        rows.push(vec![name.into(), used, remaining, format_time(time)]);
    }
}

async fn quota(api: &AccountApi, index: usize, out: &mut impl Write) -> Result<()> {
    let usage = api.usage(index).await?;
    let mut rows = Vec::new();
    weekly_rows(&mut rows, "Codex", usage.rate_limit);
    weekly_rows(&mut rows, "Code review", usage.code_review_rate_limit);
    for extra in usage.additional_rate_limits.into_iter().flatten() {
        let name = extra
            .limit_name
            .filter(|s| !s.is_empty())
            .or(extra.metered_feature)
            .unwrap_or_default();
        weekly_rows(&mut rows, &name, extra.rate_limit);
    }
    let plan = usage
        .plan_type
        .filter(|s| !s.is_empty())
        .map(|v| format!(" ({v})"))
        .unwrap_or_default();
    writeln!(out, "Weekly quota{plan}")?;
    if rows.is_empty() {
        writeln!(out, "The account returned no weekly quota windows.")?;
    } else {
        write!(
            out,
            "{}",
            ascii_table(&["Limit", "Used", "Remaining", "Resets at"], &rows)
        )?;
    }
    Ok(())
}

async fn models(
    api: &AccountApi,
    index: usize,
    name: &str,
    version: &str,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    let catalog = api.models(index, Some(version)).await?;
    let rows: Vec<_> = catalog
        .into_iter()
        .map(|m| {
            vec![
                m.slug.unwrap_or_default(),
                m.display_name.unwrap_or_default(),
                m.visibility.unwrap_or_default(),
            ]
        })
        .collect();
    writeln!(out, "Codex models (client version {version})")?;
    write!(
        out,
        "{}",
        ascii_table(&["Model", "Name", "Visibility"], &rows)
    )?;
    match api.models(index, None).await {
        Ok(catalog) => {
            let rows: Vec<_> = catalog
                .into_iter()
                .map(|m| {
                    let tools = match m.enabled_tools {
                        None => "-",
                        Some(tools) if tools.iter().any(|s| s == "image_gen_tool_enabled") => "yes",
                        Some(_) => "no",
                    };
                    vec![
                        m.slug.unwrap_or_default(),
                        m.title.unwrap_or_default(),
                        tools.into(),
                    ]
                })
                .collect();
            writeln!(out, "\nChatGPT models (ChatGPT catalog)")?;
            write!(
                out,
                "{}",
                ascii_table(&["Model", "Name", "Image tool"], &rows)
            )?;
        }
        Err(e) => writeln!(
            err,
            "warning: could not read ChatGPT model catalog for {name}: {e:#}"
        )?,
    }
    writeln!(
        out,
        "\nCodex image tool\n  gpt-image-2 (documented default, account access unverified)"
    )?;
    Ok(())
}

struct ResetList {
    count: usize,
    available: Vec<(usize, Credit)>,
    incomplete: Vec<String>,
}

impl ResetList {
    async fn read(api: &AccountApi, names: &[String]) -> Result<Self> {
        let mut list = Self {
            count: 0,
            available: vec![],
            incomplete: vec![],
        };
        for (i, name) in names.iter().enumerate() {
            let reply = api
                .credits(i)
                .await
                .with_context(|| format!("read resets for {name}"))?;
            list.count = list
                .count
                .checked_add(reply.available_count)
                .context("reset credit count overflow")?;
            if reply.available_count == 0 {
                continue;
            }
            let mut credits: Vec<_> = reply
                .credits
                .into_iter()
                .flatten()
                .filter(|c| c.status.as_deref() == Some("available"))
                .collect();
            if credits.len() != reply.available_count {
                list.incomplete.push(name.clone());
            }
            credits.sort_by(|a, b| {
                a.granted_at
                    .cmp(&b.granted_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            list.available.extend(credits.into_iter().map(|c| (i, c)));
        }
        Ok(list)
    }

    fn display(&self, names: &[String], out: &mut impl Write) -> Result<()> {
        writeln!(out, "Usage limit resets: {} available", self.count)?;
        let mut rows = Vec::new();
        for (i, (account, credit)) in self.available.iter().enumerate() {
            let number = if self.incomplete.is_empty() {
                (i + 1).to_string()
            } else {
                "-".into()
            };
            let mut expiration = format_time(credit.expires_at);
            if credit.is_supported_by_plan == Some(false) {
                expiration.push_str(" (unavailable on this plan)");
            }
            rows.push(vec![number, names[*account].clone(), expiration]);
        }
        if !rows.is_empty() {
            write!(
                out,
                "{}",
                ascii_table(&["#", "AUTH_FILE", "Expires at"], &rows)
            )?;
        }
        if !self.incomplete.is_empty() {
            writeln!(
                out,
                "Reset numbers require complete credit details for {}.",
                self.incomplete.join(", ")
            )?;
        }
        Ok(())
    }
}

async fn reset(
    api: &AccountApi,
    names: &[String],
    number: usize,
    input: &mut impl BufRead,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    let list = ResetList::read(api, names).await?;
    if number == 0 {
        return list.display(names, out);
    }
    if !list.incomplete.is_empty() {
        bail!(
            "reset credit details are incomplete for {}",
            list.incomplete.join(", ")
        );
    }
    let (account, credit) = list.available.get(number - 1).with_context(|| {
        format!("reset {number} is not in the current list of available credits")
    })?;
    if credit.is_supported_by_plan == Some(false) {
        bail!("reset {number} is unavailable on this plan");
    }
    let title = credit
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(credit.reset_type.as_deref())
        .unwrap_or("");
    let name = &names[*account];
    writeln!(
        out,
        "Reset {number} ({title})\nAUTH_FILE {name}\nGranted at {}\nExpires at {}",
        format_time(credit.granted_at),
        format_time(credit.expires_at)
    )?;
    write!(out, "Redeem this reset? [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    let confirmed = input.take(4096).read_line(&mut answer).is_ok()
        && answer.ends_with('\n')
        && answer.trim().eq_ignore_ascii_case("y");
    writeln!(out)?;
    if !confirmed {
        writeln!(out, "Reset canceled.")?;
        return Ok(());
    }

    let result = api.redeem(*account, credit.id.as_deref().unwrap_or("")).await
        .context("could not verify the redemption result. Check the current reset list before trying again")?;
    match result.code.as_deref() {
        Some("reset") => writeln!(
            out,
            "Usage limit reset {number} redeemed ({} windows reset).",
            result.windows_reset.unwrap_or_default()
        )?,
        Some("already_redeemed") => {
            writeln!(out, "Usage limit reset {number} was already redeemed.")?
        }
        Some("nothing_to_reset") => bail!("no eligible usage window to reset"),
        Some("no_credit") => bail!("the selected reset credit is no longer available"),
        _ => bail!("unknown redemption result. Check the current reset list before trying again"),
    }
    if let Err(e) = quota(api, *account, out).await {
        writeln!(
            err,
            "warning: could not read updated quota for {name}: {e:#}"
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
