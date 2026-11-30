//! The on-disk layout is shared with existing codex-pass installations.
use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::{
    fs,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

const FILENAME: &str = "codex-pass.sqlite";
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const SCHEMA_VERSION: i64 = 3;
const SCHEMA_V1: &str = "
    CREATE TABLE IF NOT EXISTS request_logs (
        request_id TEXT PRIMARY KEY,
        started_at_ms INTEGER NOT NULL,
        finished_at_ms INTEGER,
        endpoint TEXT NOT NULL,
        model TEXT,
        input_tokens INTEGER,
        cache_write_tokens INTEGER,
        cache_read_tokens INTEGER,
        output_tokens INTEGER,
        reasoning_tokens INTEGER,
        reasoning_effort TEXT,
        outcome TEXT NOT NULL CHECK (outcome IN ('in_progress','success','failure','canceled')),
        error_kind TEXT,
        CHECK (input_tokens IS NULL OR input_tokens >= 0),
        CHECK (cache_write_tokens IS NULL OR cache_write_tokens >= 0),
        CHECK (cache_read_tokens IS NULL OR cache_read_tokens >= 0),
        CHECK (output_tokens IS NULL OR output_tokens >= 0),
        CHECK (reasoning_tokens IS NULL OR reasoning_tokens >= 0)
    );
    CREATE INDEX IF NOT EXISTS request_logs_started_at_idx ON request_logs(started_at_ms);
    CREATE INDEX IF NOT EXISTS request_logs_model_idx ON request_logs(model);";

pub(super) fn connection(directory: &Path, create: bool) -> Result<Connection> {
    ensure!(!directory.as_os_str().is_empty(), "log directory is empty");
    let path = directory.join(FILENAME);
    if create {
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true);
        let mut file = fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            dirs.mode(0o700);
            file.mode(0o600);
        }
        dirs.create(directory).context("create log directory")?;
        // Never open and close a second descriptor for an existing SQLite
        // database: on Unix that can release this process's advisory locks.
        match file.open(&path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).context("create log database"),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                fs::metadata(&path)?.is_file(),
                "log database path is not a file: {}",
                path.display()
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .context("set log database permissions")?;
        }
    } else {
        match fs::metadata(&path) {
            Ok(meta) => ensure!(
                !meta.is_dir(),
                "log database path is a directory: {}",
                path.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                anyhow::bail!("log database does not exist: {}", path.display())
            }
            Err(e) => return Err(e).context("stat log database"),
        }
    }
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .context("open log database")?;
    db.busy_timeout(BUSY_TIMEOUT)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "FULL")?;
    let version = schema_version(&db)?;
    // CLI reports can read existing logs without upgrading them.
    if version == 0 || (create && version < SCHEMA_VERSION) {
        // Another proxy can upgrade the same log between our initial read and this write lock.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = schema_version(&tx)?;
        if version == 0 {
            tx.execute_batch(SCHEMA_V1)
                .context("create request log schema")?;
        }
        if version < 2 {
            tx.execute_batch("ALTER TABLE request_logs ADD COLUMN first_token_ms INTEGER CHECK (first_token_ms >= 0)")
                .context("add first-token latency to request log")?;
        }
        if version < 3 {
            tx.execute_batch("ALTER TABLE request_logs ADD COLUMN pricing_usage TEXT")
                .context("add pricing measurements to request log")?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        tx.commit()?;
    } else if !create {
        expose_legacy_columns(&db, version)?;
    }
    if create {
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS request_logs_endpoint_idx ON request_logs(endpoint)",
        )
        .context("index request log endpoints")?;
    }
    Ok(db)
}

fn schema_version(db: &Connection) -> Result<i64> {
    let version = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        version <= SCHEMA_VERSION,
        "log database schema version {version} is newer than supported version {SCHEMA_VERSION}"
    );
    Ok(version)
}

pub(super) fn read_only(directory: &Path) -> Result<Connection> {
    let db =
        Connection::open_with_flags(directory.join(FILENAME), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .context("open log database for reading")?;
    db.busy_timeout(BUSY_TIMEOUT)?;
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    expose_legacy_columns(&db, version)?;
    Ok(db)
}

fn expose_legacy_columns(db: &Connection, version: i64) -> Result<()> {
    // Preserve rowid for log pagination and exports.
    let fields = match version {
        1 => ", NULL AS first_token_ms, NULL AS pricing_usage",
        2 => ", NULL AS pricing_usage",
        _ => return Ok(()),
    };
    db.execute_batch(&format!(
        "CREATE TEMP VIEW request_logs AS
         SELECT rowid AS rowid, *{fields} FROM main.request_logs"
    ))?;
    Ok(())
}

#[derive(Default, Clone)]
pub struct Completion {
    pub model: String,
    pub reasoning_effort: String,
    pub outcome: String,
    pub error_kind: String,
    pub input_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub first_token_ms: Option<i64>,
    pub pricing_usage: Option<String>,
}

const QUEUE_CAPACITY: usize = 256;

type Ack = oneshot::Sender<Result<()>>;

enum Operation {
    Begin {
        id: String,
        started_ms: i64,
        endpoint: String,
    },
    Metadata {
        id: String,
        model: String,
        effort: String,
    },
    FirstToken {
        id: String,
        elapsed_ms: i64,
    },
    Finish {
        id: String,
        finished_ms: i64,
        result: Completion,
    },
    Flush,
}

impl Operation {
    fn apply(&self, db: &Connection) -> Result<()> {
        match self {
            Self::Begin {
                id,
                started_ms,
                endpoint,
            } => {
                db.execute("INSERT INTO request_logs (request_id,started_at_ms,endpoint,outcome) VALUES (?,?,?,'in_progress')",
                    params![id, started_ms, endpoint]).context("insert request log")?;
            }
            Self::Metadata { id, model, effort } => {
                let n = db.execute("UPDATE request_logs SET model=COALESCE(?,model),reasoning_effort=COALESCE(?,reasoning_effort)
                    WHERE request_id=? AND outcome='in_progress'", params![optional(model), optional(effort), id]).context("update request log metadata")?;
                ensure!(
                    n == 1,
                    "update request log metadata: no in-progress record for {id:?}"
                );
            }
            Self::FirstToken { id, elapsed_ms } => {
                let n = db
                    .execute(
                        "UPDATE request_logs SET first_token_ms=COALESCE(first_token_ms,?)
                     WHERE request_id=? AND outcome='in_progress'",
                        params![elapsed_ms, id],
                    )
                    .context("record first-token latency")?;
                ensure!(
                    n == 1,
                    "record first-token latency: no in-progress record for {id:?}"
                );
            }
            Self::Finish {
                id,
                finished_ms,
                result: c,
            } => {
                ensure!(
                    matches!(c.outcome.as_str(), "success" | "failure" | "canceled"),
                    "invalid request log terminal outcome {:?}",
                    c.outcome
                );
                let n = db.execute("UPDATE request_logs SET finished_at_ms=?,model=COALESCE(?,model),reasoning_effort=COALESCE(?,reasoning_effort),
                        input_tokens=?,cache_write_tokens=?,cache_read_tokens=?,output_tokens=?,reasoning_tokens=?,first_token_ms=COALESCE(first_token_ms,?),outcome=?,error_kind=?,pricing_usage=?
                        WHERE request_id=? AND outcome='in_progress'", params![finished_ms, optional(&c.model), optional(&c.reasoning_effort),
                        c.input_tokens, c.cache_write_tokens, c.cache_read_tokens, c.output_tokens, c.reasoning_tokens, c.first_token_ms, c.outcome,
                        optional(&c.error_kind), c.pricing_usage, id]).context("finish request log")?;
                ensure!(
                    n == 1,
                    "finish request log: no in-progress record for {id:?}"
                );
            }
            Self::Flush => {}
        }
        Ok(())
    }
}

struct Job {
    operation: Operation,
    ack: Option<Ack>,
    // A permit covers an ordinary command until its write completes.
    slot: Option<OwnedSemaphorePermit>,
}

#[derive(Clone)]
pub struct Store {
    // Ordinary pending writes are bounded. A burst of terminal writes can add
    // at most one job per outstanding record (including submitted starts).
    // They share the FIFO so that new starts wait for older terminal writes.
    sender: mpsc::UnboundedSender<Job>,
    command_slots: Arc<Semaphore>,
    first_error: Arc<OnceLock<String>>,
}

fn optional(text: &str) -> Option<&str> {
    (!text.trim().is_empty()).then_some(text)
}

fn worker_lost() -> anyhow::Error {
    anyhow!("request log writer stopped")
}

impl Store {
    pub fn open(directory: &Path) -> Result<Self> {
        let db = connection(directory, true)?;
        let (sender, mut receiver) = mpsc::unbounded_channel::<Job>();
        let first_error = Arc::new(OnceLock::<String>::new());
        let error = Arc::clone(&first_error);
        // A long-lived blocking task owns the connection. Tokio waits for it
        // to drain submitted terminal writes when the runtime shuts down.
        let handle = tokio::runtime::Handle::try_current()
            .context("request log writer requires a Tokio runtime")?;
        handle.spawn_blocking(move || {
            while let Some(job) = receiver.blocking_recv() {
                let result = match error.get() {
                    Some(previous) => Err(anyhow!("{previous}")),
                    None => job.operation.apply(&db),
                };
                if let Err(err) = &result
                    && error.set(format!("{err:#}")).is_ok()
                {
                    eprintln!("request usage log error: {err:#}");
                }
                // Return the write slot before waking the caller that awaits this write.
                drop(job.slot);
                if let Some(ack) = job.ack {
                    let _ = ack.send(result);
                }
            }
        });
        Ok(Self {
            sender,
            first_error,
            command_slots: Arc::new(Semaphore::new(QUEUE_CAPACITY)),
        })
    }

    pub fn check(&self) -> Result<()> {
        if let Some(error) = self.first_error.get() {
            anyhow::bail!("{error}");
        }
        ensure!(!self.sender.is_closed(), "request log writer stopped");
        Ok(())
    }

    async fn submit(&self, operation: Operation) -> Result<oneshot::Receiver<Result<()>>> {
        let slot = self.command_slots.clone().acquire_owned().await?;
        let (ack, done) = oneshot::channel();
        let job = Job {
            operation,
            ack: Some(ack),
            slot: Some(slot),
        };
        self.sender.send(job).map_err(|_| worker_lost())?;
        Ok(done)
    }

    pub async fn begin(&self, id: &str, started_ms: i64, endpoint: &str) -> Result<Record> {
        ensure!(optional(id).is_some(), "request log request ID is empty");
        ensure!(
            optional(endpoint).is_some(),
            "request log endpoint is empty"
        );
        self.check()?;
        let done = self
            .submit(Operation::Begin {
                id: id.into(),
                started_ms,
                endpoint: endpoint.into(),
            })
            .await?;
        // There is no await between enqueueing Begin and arming this guard.
        // Canceling the ack wait enqueues a Finish behind the pending Begin.
        let mut record = Record {
            store: self.clone(),
            id: Some(id.into()),
        };
        match done.await.map_err(|_| worker_lost())? {
            Ok(()) => Ok(record),
            Err(err) => {
                record.id.take();
                Err(err)
            }
        }
    }

    /// Wait for all writes already submitted to this writer, including Drop.
    pub async fn flush(&self) -> Result<()> {
        // Even after a sticky write error this marker must pass earlier jobs
        // before shutdown hands control to the next process.
        self.submit(Operation::Flush)
            .await?
            .await
            .map_err(|_| worker_lost())?
    }
}

pub struct Record {
    store: Store,
    id: Option<String>,
}

impl Record {
    /// Publish the first measurement to live readers without delaying output.
    /// The caller also includes it in Completion in case the writer queue is full.
    pub fn first_token(&self, elapsed_ms: i64) {
        let Some(id) = &self.id else { return };
        let Ok(slot) = self.store.command_slots.clone().try_acquire_owned() else {
            return;
        };
        let _ = self.store.sender.send(Job {
            operation: Operation::FirstToken {
                id: id.clone(),
                elapsed_ms,
            },
            ack: None,
            slot: Some(slot),
        });
    }

    pub async fn metadata(&self, model: &str, effort: &str) -> Result<()> {
        self.store.check()?;
        if optional(model).is_none() && optional(effort).is_none() {
            return Ok(());
        }
        self.store
            .submit(Operation::Metadata {
                id: self
                    .id
                    .as_ref()
                    .context("request log already finished")?
                    .clone(),
                model: model.into(),
                effort: effort.into(),
            })
            .await?
            .await
            .map_err(|_| worker_lost())?
    }

    fn send_finish(
        &mut self,
        finished_ms: i64,
        result: Completion,
        ack: Option<Ack>,
    ) -> Result<()> {
        let Some(id) = self.id.take() else {
            return Ok(());
        };
        let operation = Operation::Finish {
            id,
            finished_ms,
            result,
        };
        self.store
            .sender
            .send(Job {
                operation,
                ack,
                slot: None,
            })
            .map_err(|_| worker_lost())
    }

    pub async fn finish(mut self, finished_ms: i64, completion: Completion) -> Result<()> {
        let (ack, done) = oneshot::channel();
        self.send_finish(finished_ms, completion, Some(ack))?;
        done.await.map_err(|_| worker_lost())?
    }

    pub fn finish_detached(mut self, finished_ms: i64, completion: Completion) {
        if let Err(err) = self.send_finish(finished_ms, completion, None) {
            eprintln!("request usage log error: {err:#}");
        }
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        if self.id.is_some() {
            let completion = Completion {
                outcome: "canceled".into(),
                error_kind: "client_canceled".into(),
                ..Default::default()
            };
            if let Err(err) =
                self.send_finish(chrono::Utc::now().timestamp_millis(), completion, None)
            {
                eprintln!("request usage log error: {err:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::Future,
        task::{Context as TaskContext, Poll, Waker},
    };
    use tempfile::tempdir;
    use tokio::time::{Duration, timeout};

    #[test]
    fn existing_writer_database_gets_a_covering_endpoint_index() {
        let directory = tempdir().unwrap();
        let db = connection(directory.path(), true).unwrap();
        db.execute_batch("DROP INDEX IF EXISTS request_logs_endpoint_idx")
            .unwrap();
        drop(db);
        let reader = connection(directory.path(), false).unwrap();
        let indexed: bool = reader
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='request_logs_endpoint_idx')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!indexed);

        let writer = connection(directory.path(), true).unwrap();
        let plan: Vec<String> = writer
            .prepare(
                "EXPLAIN QUERY PLAN SELECT DISTINCT endpoint FROM request_logs ORDER BY endpoint",
            )
            .unwrap()
            .query_map([], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("COVERING INDEX request_logs_endpoint_idx")),
            "{plan:?}"
        );
        assert!(
            !plan.iter().any(|step| step.contains("TEMP B-TREE")),
            "{plan:?}"
        );
    }

    #[test]
    fn concurrent_writers_upgrade_v1_once() {
        let directory = tempdir().unwrap();
        let original = Connection::open(directory.path().join(FILENAME)).unwrap();
        original.pragma_update(None, "journal_mode", "WAL").unwrap();
        original.execute_batch(SCHEMA_V1).unwrap();
        original.pragma_update(None, "user_version", 1).unwrap();
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    connection(directory.path(), true).unwrap();
                });
            }
        });
        assert_eq!(schema_version(&original).unwrap(), SCHEMA_VERSION);
        let columns: usize = original.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('request_logs') WHERE name='first_token_ms'",
            [], |r| r.get(0),
        ).unwrap();
        assert_eq!(columns, 1);
    }

    #[tokio::test]
    async fn first_token_is_visible_live_and_survives_cancellation_and_backpressure() {
        let directory = tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let reader = read_only(directory.path()).unwrap();
        let read = |id| {
            reader
                .query_row(
                    "SELECT outcome,first_token_ms FROM request_logs WHERE request_id=?",
                    [id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)),
                )
                .unwrap()
        };

        let live = store.begin("live", 100, "responses").await.unwrap();
        live.first_token(12);
        store.flush().await.unwrap();
        assert_eq!(read("live"), ("in_progress".into(), Some(12)));
        drop(live);
        store.flush().await.unwrap();
        assert_eq!(read("live"), ("canceled".into(), Some(12)));

        let delayed = store.begin("delayed", 200, "responses").await.unwrap();
        let slots = store
            .command_slots
            .clone()
            .try_acquire_many_owned(QUEUE_CAPACITY as u32)
            .unwrap();
        delayed.first_token(0);
        assert_eq!(read("delayed"), ("in_progress".into(), None));
        delayed.finish_detached(
            220,
            Completion {
                first_token_ms: Some(0),
                outcome: "canceled".into(),
                ..Default::default()
            },
        );
        drop(slots);
        store.flush().await.unwrap();
        assert_eq!(read("delayed"), ("canceled".into(), Some(0)));
    }

    // Ensure cancellation does not move sqlite access into a Drop path on
    // the runtime thread, nor strand an in-progress row after begin commits.
    #[tokio::test(flavor = "current_thread")]
    async fn cancellation_during_durable_begin_is_drained_in_order() {
        let directory = tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let other = connection(directory.path(), false).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();

        let mut begin = Box::pin(store.begin("cancel-at-begin", 100, "responses"));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert!(matches!(begin.as_mut().poll(&mut cx), Poll::Pending));
        // The start is blocked in SQLite. Dropping this future queues its
        // terminal result immediately without synchronously waiting on SQLite.
        drop(begin);
        let mut barrier = Box::pin(store.flush());
        assert!(matches!(barrier.as_mut().poll(&mut cx), Poll::Pending));
        other.execute_batch("COMMIT").unwrap();
        timeout(Duration::from_secs(2), barrier)
            .await
            .unwrap()
            .unwrap();
        let (outcome, kind): (String, String) = other
            .query_row(
                "SELECT outcome,error_kind FROM request_logs WHERE request_id='cancel-at-begin'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (outcome.as_str(), kind.as_str()),
            ("canceled", "client_canceled")
        );
    }

    #[tokio::test]
    async fn canceling_finish_wait_does_not_overwrite_committed_result() {
        let directory = tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let other = connection(directory.path(), false).unwrap();
        let record = store.begin("completed", 100, "responses").await.unwrap();
        record.metadata("example", "high").await.unwrap();

        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let completion = Completion {
            outcome: "success".into(),
            input_tokens: Some(12),
            ..Default::default()
        };
        let mut finish = Box::pin(record.finish(200, completion));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert!(matches!(finish.as_mut().poll(&mut cx), Poll::Pending));
        drop(finish);
        other.execute_batch("COMMIT").unwrap();
        store.flush().await.unwrap();

        let (outcome,input,finish): (String,i64,i64) = other.query_row(
            "SELECT outcome,input_tokens,finished_at_ms FROM request_logs WHERE request_id='completed'",[],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        ).unwrap();
        assert_eq!((outcome.as_str(), input, finish), ("success", 12, 200));
    }

    #[tokio::test]
    async fn live_records_do_not_occupy_write_queue_slots() {
        let directory = tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let mut live = Vec::new();
        for i in 0..QUEUE_CAPACITY {
            live.push(
                store
                    .begin(&i.to_string(), i as i64, "responses")
                    .await
                    .unwrap(),
            );
        }
        let next = timeout(
            Duration::from_secs(2),
            store.begin("next", 1000, "responses"),
        )
        .await
        .expect("an idle writer should accept another start while older streams remain open")
        .unwrap();
        drop(next);
        drop(live);
        store.flush().await.unwrap();
        let db = connection(directory.path(), false).unwrap();
        let n: usize = db
            .query_row(
                "SELECT COUNT(*) FROM request_logs WHERE outcome='canceled'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, QUEUE_CAPACITY + 1);
    }

    #[tokio::test]
    async fn full_queue_preserves_cancellation_and_backpressures_new_requests() {
        let directory = tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store.command_slots.forget_permits(QUEUE_CAPACITY - 1);
        let db = connection(directory.path(), false).unwrap();
        let record = store.begin("active", 100, "responses").await.unwrap();
        assert_eq!(store.command_slots.available_permits(), 1);
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut metadata = Box::pin(record.metadata("model", "high"));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert!(metadata.as_mut().poll(&mut cx).is_pending());
        assert_eq!(store.command_slots.available_permits(), 0);
        drop(metadata);
        drop(record); // Drop still submits the terminal write when the ordinary queue is full.
        let mut waiting = Box::pin(store.begin("never-admitted", 200, "responses"));
        assert!(waiting.as_mut().poll(&mut cx).is_pending());
        drop(waiting);
        db.execute_batch("COMMIT").unwrap();
        store.flush().await.unwrap();
        let result: (i64, Option<String>, String) = db
            .query_row("SELECT COUNT(*),model,outcome FROM request_logs", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(result, (1, Some("model".into()), "canceled".into()));
    }
}
