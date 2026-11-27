use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::Mutex;

const REFRESH_URL: &str = "https://auth.openai.com/oauth/token";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

/// The bearer token must never be recorded in diagnostics.
pub struct Snapshot {
    pub token: String,
    pub account_id: String,
    pub format: &'static str,
}

#[derive(serde::Deserialize)]
struct RefreshResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
}

struct Tokens {
    format: &'static str,
    root: Value,
    access: String,
    refresh: String,
    account_id: String,
}

fn token_alias(object: &Value, keys: &[&str]) -> Result<String, String> {
    let mut values = keys.iter().filter_map(|key| object[*key].as_str());
    let Some(value) = values.next().filter(|v| !v.trim().is_empty()) else {
        return Err(format!("requires non-empty {}", keys.join(" or ")));
    };
    if values.any(|v| v != value) {
        return Err(format!("conflicting values for {}", keys.join(", ")));
    }
    Ok(value.to_owned())
}

impl Tokens {
    fn read(path: &Path) -> Result<Self, String> {
        let data = fs::read(path).map_err(|e| format!("read auth file {path:?}: {e}"))?;
        let root: Value = serde_json::from_slice(&data)
            .map_err(|e| format!("parse auth file {path:?} as JSON: {e}"))?;
        let official = root["auth_mode"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("chatgpt"));
        let flat = root["type"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("codex"));
        let (format, access, refresh, account_id) = if official {
            let tokens = &root["tokens"];
            if !tokens.is_object() {
                return Err(format!(
                    "official auth file {path:?} requires an object at tokens"
                ));
            }
            let read = |key| {
                token_alias(tokens, &[key])
                    .map_err(|e| format!("official auth file {path:?}: tokens {e}"))
            };
            (
                "official",
                read("access_token")?,
                read("refresh_token")?,
                read("account_id")?,
            )
        } else if flat {
            let read = |keys: &[&str]| {
                token_alias(&root, keys).map_err(|e| format!("flattened auth file {path:?}: {e}"))
            };
            (
                "flattened",
                read(&["access_token", "accessToken"])?,
                read(&["refresh_token", "refreshToken"])?,
                read(&["account_id", "chatgpt_account_id", "accountId"])?,
            )
        } else {
            return Err(format!(
                "auth file {path:?} has an unknown format: expected official auth_mode=chatgpt with tokens, or flattened type=codex"
            ));
        };
        Ok(Self {
            format,
            root,
            access,
            refresh,
            account_id,
        })
    }

    fn needs_refresh(&self, now: DateTime<Utc>) -> bool {
        if let Some(expiry) = jwt_expiry(&self.access) {
            return expiry <= now.timestamp() + 300;
        }
        self.root["last_refresh"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|time| time < now - chrono::Duration::days(8))
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            token: self.access.clone(),
            account_id: self.account_id.clone(),
            format: self.format,
        }
    }

    fn persist(mut self, path: &Path, response: RefreshResponse) -> Result<Self, String> {
        let access = response
            .access_token
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or("token refresh response did not contain access_token")?;
        let refresh = response.refresh_token.as_deref().filter(|s| !s.is_empty());
        let id_token = response.id_token.as_deref().filter(|s| !s.is_empty());

        let tokens = if self.format == "official" {
            let tokens = &mut self.root["tokens"];
            tokens["access_token"] = Value::from(access);
            if let Some(refresh) = refresh {
                tokens["refresh_token"] = Value::from(refresh);
            }
            tokens
        } else {
            for (names, value) in [
                (["access_token", "accessToken"], Some(access)),
                (["refresh_token", "refreshToken"], refresh),
            ] {
                if let Some(value) = value {
                    for name in names {
                        if self.root[name].is_string() {
                            self.root[name] = Value::from(value);
                        }
                    }
                }
            }
            &mut self.root
        };
        if let Some(id) = id_token {
            tokens["id_token"] = Value::from(id);
        }
        self.root["last_refresh"] =
            Value::from(Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true));
        replace_auth_file(path, &self.root).map_err(|e| format!("persist refreshed token: {e}"))?;
        self.access = access.to_owned();
        if let Some(value) = refresh {
            self.refresh = value.to_owned();
        }
        Ok(self)
    }
}

fn replace_auth_file(path: &Path, root: &Value) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("auth file requires a parent directory"))?;
    let mut file = tempfile::Builder::new()
        .prefix(".codex-pass-auth-")
        .tempfile_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer_pretty(file.as_file_mut(), root)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn jwt_expiry(token: &str) -> Option<i64> {
    let mut parts = token.split('.');
    let payload = parts.nth(1)?;
    parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: Value = serde_json::from_slice(&payload).ok()?;
    claims["exp"]
        .as_i64()
        .or_else(|| claims["exp"].as_str()?.parse().ok())
}

struct Credential {
    path: PathBuf,
    resolved: PathBuf,
    tokens: Arc<Mutex<Tokens>>,
}

#[derive(Clone)]
pub struct Pool {
    credentials: Arc<Vec<Credential>>,
    client: Client,
    endpoint: String,
}

impl Pool {
    pub fn load(paths: &[PathBuf], client: Client) -> Result<Self, String> {
        Self::with_endpoint(paths, client, REFRESH_URL)
    }

    pub fn with_endpoint(
        paths: &[PathBuf],
        client: Client,
        endpoint: &str,
    ) -> Result<Self, String> {
        if paths.is_empty() {
            return Err("at least one Codex auth file is required".into());
        }
        let mut seen = HashSet::new();
        let mut seen_paths = HashSet::new();
        let mut credentials = Vec::new();
        for path in paths {
            let resolved =
                fs::canonicalize(path).map_err(|e| format!("resolve auth file {path:?}: {e}"))?;
            if !seen_paths.insert(resolved.clone()) {
                continue;
            }
            let handle = same_file::Handle::from_path(&resolved)
                .map_err(|e| format!("stat auth file {path:?}: {e}"))?;
            if seen.insert(handle) {
                credentials.push(Credential {
                    tokens: Arc::new(Mutex::new(Tokens::read(&resolved)?)),
                    path: path.clone(),
                    resolved,
                });
            }
        }
        Ok(Self {
            credentials: Arc::new(credentials),
            client,
            endpoint: endpoint.into(),
        })
    }

    pub fn len(&self) -> usize {
        self.credentials.len()
    }
    pub fn is_empty(&self) -> bool {
        self.credentials.is_empty()
    }

    pub fn path(&self, index: usize) -> &Path {
        &self.credentials[index].path
    }

    pub fn select(&self, cache_key: &str, session_id: &str) -> usize {
        let (prefix, key) = if !cache_key.is_empty() {
            ("cache:", cache_key)
        } else if !session_id.is_empty() {
            ("session:", session_id)
        } else {
            return 0;
        };
        // Use FNV-1a to retain existing account affinity across upgrades.
        let hash = prefix
            .bytes()
            .chain(key.bytes())
            .fold(0xcbf29ce484222325u64, |hash, b| {
                (hash ^ u64::from(b)).wrapping_mul(0x100000001b3)
            });
        (hash % self.len() as u64) as usize
    }

    pub async fn ensure_fresh(&self, index: usize) -> Result<Snapshot, String> {
        self.fresh_snapshot(index, None).await
    }

    pub async fn refresh(&self, index: usize, rejected_token: &str) -> Result<Snapshot, String> {
        self.fresh_snapshot(index, Some(rejected_token)).await
    }

    async fn fresh_snapshot(
        &self,
        index: usize,
        rejected: Option<&str>,
    ) -> Result<Snapshot, String> {
        let credential = &self.credentials[index];
        let mut current = credential.tokens.clone().lock_owned().await;
        if rejected.is_none() && !current.needs_refresh(Utc::now()) {
            return Ok(current.snapshot());
        }

        let lock = lock_file(&credential.resolved).await?;
        let latest = Tokens::read(&credential.resolved)?;
        if latest.account_id != current.account_id {
            return Err(format!(
                "account_id changed in auth file {:?}",
                credential.path
            ));
        }
        let rejected = rejected.map(|s| {
            if s.is_empty() {
                current.access.as_str()
            } else {
                s
            }
        });
        if latest.needs_refresh(Utc::now()) || rejected == Some(&latest.access) {
            let client = self.client.clone();
            let endpoint = self.endpoint.clone();
            let path = credential.resolved.clone();
            // The OAuth exchange can rotate the refresh token before the reply arrives.
            // Keep both locks and finish persisting it even if the caller disconnects.
            return tokio::spawn(async move {
                let response = client
                    .post(endpoint)
                    .json(&json!({
                        "grant_type": "refresh_token",
                        "client_id": CLIENT_ID,
                        "refresh_token": latest.refresh
                    }))
                    .send()
                    .await
                    .map_err(|e| format!("send token refresh request: {e}"))?;
                if !response.status().is_success() {
                    // OAuth error bodies sometimes echo credentials.
                    return Err(format!(
                        "token refresh returned HTTP {}: OAuth endpoint rejected the refresh request",
                        response.status().as_u16()
                    ));
                }
                let bytes = bounded_body(response, 1 << 20).await?;
                let response = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("parse token refresh response: {e}"))?;
                *current = tokio::task::spawn_blocking(move || {
                    let _lock = lock;
                    latest.persist(&path, response)
                })
                .await
                .map_err(|e| format!("persist refreshed token: {e}"))??;
                Ok(current.snapshot())
            })
            .await
            .map_err(|e| format!("token refresh task failed: {e}"))?;
        }
        *current = latest;
        Ok(current.snapshot())
    }
}

// A stable sibling file coordinates refreshes even as the auth file itself is replaced.
async fn lock_file(resolved: &Path) -> Result<File, String> {
    let mut path = resolved.as_os_str().to_owned();
    path.push(".codex-pass.lock");
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .map_err(|e| format!("open auth refresh lock: {e}"))?;
    let acquire = async {
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("acquire auth refresh lock {path:?}: {e}")),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), acquire)
        .await
        .map_err(|_| format!("wait for auth refresh lock {path:?}: timed out"))?
}

pub(crate) async fn bounded_body(
    mut response: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("read response: {e}"))?
    {
        if chunk.len() > max - buf.len() {
            return Err(format!("response exceeds {max} bytes"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[cfg(test)]
mod tests;
