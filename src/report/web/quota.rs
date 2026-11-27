mod credits;

use crate::{
    account::{AccountApi, Window},
    auth::Pool,
};
use chrono::{DateTime, Local};
use credits::Offers;
pub(super) use credits::{CreditInventory, RedeemResult, ResetCredit};
use futures_util::{StreamExt, stream};
use reqwest::Client;
use std::time::Duration;
use tokio::{sync::Mutex, time::Instant};

const CACHE_TTL: Duration = Duration::from_secs(60);
const ACCOUNT_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone)]
pub(super) struct QuotaWindow {
    pub source: String,
    pub seconds: Option<u64>,
    pub used: Option<f64>,
    pub period: String,
    pub remaining: Option<f64>,
    pub resets_at: Option<DateTime<Local>>,
}

#[derive(Clone)]
pub(super) struct AccountQuota {
    pub number: usize,
    pub windows: Vec<QuotaWindow>,
}

pub(super) struct QuotaAccount {
    pub number: usize,
    pub windows: Vec<QuotaWindow>,
    pub credits: Option<CreditInventory>,
}

#[derive(Clone)]
struct WindowSet {
    account: AccountQuota,
    codex_count: usize,
}

struct Cached {
    stored_at: Instant,
    next_reset: Option<DateTime<Local>>,
    accounts: Vec<WindowSet>,
}

pub struct QuotaSource {
    api: AccountApi,
    cache: Mutex<Option<Cached>>,
    offers: Mutex<Offers>,
}

impl QuotaSource {
    pub fn new(pool: Pool, http: Client) -> Self {
        Self {
            api: AccountApi::new(pool, http).with_request_timeout(ACCOUNT_TIMEOUT),
            cache: Mutex::new(None),
            offers: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_base(pool: Pool, http: Client, base: reqwest::Url) -> Self {
        let mut source = Self::new(pool, http);
        source.api.base = base;
        source
    }

    pub(super) async fn read(&self) -> Vec<AccountQuota> {
        self.windows()
            .await
            .into_iter()
            .map(|mut set| {
                set.account.windows.truncate(set.codex_count);
                set.account
            })
            .collect()
    }

    pub(super) async fn dashboard(&self) -> Vec<QuotaAccount> {
        let (windows, credits) = tokio::join!(self.windows(), self.inventories());
        windows
            .into_iter()
            .zip(credits)
            .map(|(set, credits)| QuotaAccount {
                number: set.account.number,
                windows: set.account.windows,
                credits,
            })
            .collect()
    }

    async fn windows(&self) -> Vec<WindowSet> {
        // Concurrent dashboard visits share one lookup, including failed attempts.
        let mut cache = self.cache.lock().await;
        if let Some(cached) = &*cache
            && cached.stored_at.elapsed() < CACHE_TTL
            && cached.next_reset.is_none_or(|reset| reset > Local::now())
        {
            return cached.accounts.clone();
        }
        let accounts: Vec<_> = stream::iter(0..self.api.pool.len())
            .map(|index| async move {
                let mut windows = Vec::new();
                let mut codex_count = 0;
                if let Ok(usage) = self.api.usage(index).await {
                    let now = Local::now();
                    for (i, (name, limit)) in usage.limits().enumerate() {
                        let Some(limit) = limit else { continue };
                        let name = if name.is_empty() {
                            "Additional limit"
                        } else {
                            &name
                        };
                        for (window, label) in [
                            (limit.primary_window, "Primary"),
                            (limit.secondary_window, "Secondary"),
                        ] {
                            if let Some(window) =
                                window.and_then(|w| quota_window(w, name, label, now))
                            {
                                windows.push(window);
                            }
                        }
                        if i == 0 {
                            codex_count = windows.len();
                        }
                    }
                }
                WindowSet {
                    account: AccountQuota {
                        number: index + 1,
                        windows,
                    },
                    codex_count,
                }
            })
            .buffered(4)
            .collect()
            .await;
        let next_reset = accounts
            .iter()
            .flat_map(|set| &set.account.windows)
            .filter_map(|window| window.resets_at)
            .min();
        *cache = Some(Cached {
            stored_at: Instant::now(),
            next_reset,
            accounts: accounts.clone(),
        });
        accounts
    }
}

fn quota_window(
    window: Window,
    source: &str,
    label: &str,
    now: DateTime<Local>,
) -> Option<QuotaWindow> {
    let resets_at = window
        .reset_at
        .filter(|&seconds| seconds > 0)
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .map(|time| time.with_timezone(&Local));
    if resets_at.is_some_and(|reset| reset <= now) {
        return None;
    }
    let period = match window.limit_window_seconds {
        None | Some(0) => label.to_owned(),
        Some(s) if s.is_multiple_of(86400) => format!("{}d", s / 86400),
        Some(s) if s.is_multiple_of(3600) => format!("{}h", s / 3600),
        Some(s) if s.is_multiple_of(60) => format!("{}m", s / 60),
        Some(s) => format!("{s}s"),
    };
    let used = window
        .used_percent
        .filter(|value| value.is_finite() && *value >= 0.0);
    Some(QuotaWindow {
        period,
        source: source.to_owned(),
        seconds: window.limit_window_seconds,
        used,
        remaining: used.map(|v| (100.0 - v).max(0.0)),
        resets_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::HeaderMap, response::IntoResponse, routing::get};
    use reqwest::StatusCode;
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn expired_windows_are_omitted_and_missing_measurements_stay_unknown() {
        let now = Local::now();
        let window = |used, period, reset| Window {
            used_percent: used,
            limit_window_seconds: period,
            reset_at: reset,
        };
        assert!(
            quota_window(
                window(Some(95.0), Some(3600), Some(now.timestamp())),
                "Codex",
                "Primary",
                now
            )
            .is_none()
        );
        let empty = quota_window(window(None, None, None), "Codex", "Secondary", now).unwrap();
        assert_eq!(empty.period, "Secondary");
        assert!(empty.remaining.is_none() && empty.resets_at.is_none());
        for (used, remaining) in [(0.0, Some(100.0)), (109.0, Some(0.0)), (-1.0, None)] {
            let value = quota_window(
                window(Some(used), Some(5400), None),
                "Codex",
                "Primary",
                now,
            )
            .unwrap();
            assert_eq!(value.period, "90m");
            assert_eq!(value.remaining, remaining);
        }
    }

    #[tokio::test]
    async fn quota_reads_share_cache_and_preserve_separate_accounts_and_windows() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let reset = Local::now().timestamp() + 1800;
        let app = Router::new().route("/wham/usage", get(move |headers: HeaderMap| {
            observed.fetch_add(1, Ordering::Relaxed);
            async move {
                if headers["chatgpt-account-id"] != "first" {
                    return (StatusCode::SERVICE_UNAVAILABLE, "private backend detail").into_response();
                }
                Json(json!({
                    "rate_limit": {
                        "primary_window": {"used_percent": 12.25, "limit_window_seconds": 18000, "reset_at": reset},
                        "secondary_window": {"used_percent": 90, "limit_window_seconds": 604800}
                    },
                    "code_review_rate_limit": {"primary_window": {"used_percent": 5}},
                    "additional_rate_limits": [{"rate_limit": {"primary_window": {"used_percent": 75}}}]
                })).into_response()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = tempfile::tempdir().unwrap();
        let paths = ["first", "second"].map(|id| {
            let path = directory.path().join(id);
            std::fs::write(&path, json!({
                "type":"codex", "accountId":id, "accessToken":"test-access", "refreshToken":"test-refresh"
            }).to_string()).unwrap();
            path
        });
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let pool = Pool::with_endpoint(&paths, http.clone(), &format!("{base}oauth")).unwrap();
        let mut source = QuotaSource::new(pool, http);
        source.api.base = base.parse().unwrap();
        let (first, second) = tokio::join!(source.read(), source.read());
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        for view in [first, second] {
            assert_eq!(view.len(), 2);
            assert_eq!(view[0].number, 1);
            let windows = &view[0].windows;
            assert_eq!(windows.len(), 2);
            assert_eq!(windows[0].period, "5h");
            assert_eq!(windows[0].remaining, Some(87.75));
            assert_eq!(windows[0].resets_at.unwrap().timestamp(), reset);
            assert_eq!(windows[1].period, "7d");
            assert_eq!(windows[1].remaining, Some(10.0));
            assert_eq!(view[1].number, 2);
            assert!(view[1].windows.is_empty());
        }
        let mut cache = source.cache.lock().await;
        assert_eq!(
            cache.as_ref().unwrap().next_reset.unwrap().timestamp(),
            reset
        );
        cache.as_mut().unwrap().next_reset = Some(Local::now());
        drop(cache);
        source.read().await;
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        source.cache.lock().await.as_mut().unwrap().stored_at -= CACHE_TTL;
        source.read().await;
        assert_eq!(calls.load(Ordering::Relaxed), 6);
        server.abort();
    }
}
