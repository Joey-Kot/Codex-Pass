//! Request-correlated JSON Lines diagnostics. Redaction is applied to the log
//! copy only. The bounded queue keeps concurrent records ordered per request.
use anyhow::{Context, Result};
use axum::http::HeaderMap;
use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    sync::{Arc, LazyLock, Mutex, mpsc},
    thread,
};

const HIDDEN: &str = "[REDACTED]";
static JSON_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)("(?:access_token|refresh_token|id_token|(?:openai[_-])?api[_-]key|(?:proxy[_-])?authorization)"\s*:\s*")((?:\\.|[^"\\])*)(")"#).unwrap()
});
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(bearer\s+)[A-Za-z0-9._~+/=\-]+").unwrap());
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:sk-[A-Za-z0-9_-]+|eyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)")
        .unwrap()
});

pub fn redact_text(text: &str) -> String {
    let text = JSON_SECRET.replace_all(text, "${1}[REDACTED]${3}");
    let text = BEARER.replace_all(&text, "${1}[REDACTED]");
    SECRET.replace_all(&text, HIDDEN).into_owned()
}

fn sensitive(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().replace('-', "_").as_str(),
        "authorization"
            | "proxy_authorization"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "api_key"
            | "openai_api_key"
    )
}

fn redact(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_text(text),
        Value::Array(items) => items.iter_mut().for_each(redact),
        Value::Object(map) => {
            // Diff records carry the field name in "path" rather than as a key.
            let secret_diff = map
                .get("path")
                .and_then(Value::as_str)
                .and_then(|s| s.rsplit('.').next())
                .is_some_and(sensitive);
            for (key, item) in map {
                if sensitive(key) || (secret_diff && (key == "before" || key == "after")) {
                    *item = HIDDEN.into();
                } else {
                    redact(item);
                }
            }
        }
        _ => {}
    }
}

pub fn headers(source: &HeaderMap) -> Value {
    Value::Object(
        source
            .keys()
            .map(|key| {
                let values: Vec<_> = source
                    .get_all(key)
                    .iter()
                    .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                    .collect();
                (key.as_str().to_owned(), json!(values))
            })
            .collect(),
    )
}

#[derive(Clone)]
pub struct Logger(Arc<Writer>);
struct Writer {
    sender: Option<mpsc::SyncSender<Value>>,
    thread: Option<thread::JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        drop(self.sender.take()); // drain the queue before the file is closed
        if let Some(worker) = self.thread.take()
            && worker.join().is_err()
        {
            eprintln!("debug log error: writer terminated");
        }
        if let Some(err) = &*self.error.lock().unwrap() {
            eprintln!("debug log error: {err}");
        }
    }
}

impl Logger {
    pub fn open(path: &Path) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path).context("open debug log")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .context("set debug log permissions")?;
        }
        let (sender, rx) = mpsc::sync_channel::<Value>(1024);
        let error = Arc::new(Mutex::new(None));
        let state = error.clone();
        let worker = thread::Builder::new()
            .name("debug-log".into())
            .spawn(move || {
                let remember = |e: std::io::Error| {
                    state.lock().unwrap().get_or_insert_with(|| e.to_string());
                };
                for record in rx {
                    if let Err(e) = write_record(&mut file, &record) {
                        remember(e);
                    }
                }
                if let Err(e) = file.sync_all() {
                    remember(e);
                }
            })
            .context("start debug log writer")?;
        Ok(Self(Arc::new(Writer {
            sender: Some(sender),
            thread: Some(worker),
            error,
        })))
    }

    pub fn log(&self, id: &str, stage: &str, mut fields: Value) {
        redact(&mut fields);
        let mut record = match fields {
            Value::Object(map) => map,
            _ => Default::default(),
        };
        record.insert(
            "timestamp".into(),
            Utc::now()
                .to_rfc3339_opts(SecondsFormat::AutoSi, true)
                .into(),
        );
        record.insert("request_id".into(), id.into());
        record.insert("stage".into(), stage.into());
        if self.0.sender.as_ref().unwrap().send(record.into()).is_err() {
            self.0
                .error
                .lock()
                .unwrap()
                .get_or_insert_with(|| "debug writer stopped".into());
        }
    }

    pub fn is_healthy(&self) -> bool {
        self.0.error.lock().unwrap().is_none()
    }
}

fn write_record(file: &mut File, record: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    file.write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redacts_structured_and_embedded_credentials() {
        let mut v = json!({"Authorization":["a-secret"],"nested":[{"openai-api-key":"b-secret"}],
            "body":r#"{"refresh_token":"c-secret\"d-secret","id_token":"e-secret"}"#,
            "message":"Bearer f-secret sk-g-secret eyJheader.payload.signature",
            "changed_fields":[{"path":"$.tokens.refresh_token","before":"h-secret","after":"i-secret"}]});
        redact(&mut v);
        let result = v.to_string();
        assert!(!result.contains("-secret") && !result.contains("eyJheader"));
        assert!(result.contains(HIDDEN));
    }
    #[test]
    fn concurrent_log_records_survive_close() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("debug.jsonl");
        let logger = Logger::open(&path).unwrap();
        thread::scope(|s| {
            for id in 0..8 {
                let logger = logger.clone();
                s.spawn(move || {
                    for seq in 0..20 {
                        logger.log(&id.to_string(), "UPSTREAM_SSE", json!({"seq":seq}));
                    }
                });
            }
        });
        drop(logger);
        let content = std::fs::read_to_string(&path).unwrap();
        let records: Vec<Value> = content
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(records.len(), 160);
        assert!(
            records
                .iter()
                .all(|r| r["stage"] == "UPSTREAM_SSE" && r["timestamp"].is_string())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
