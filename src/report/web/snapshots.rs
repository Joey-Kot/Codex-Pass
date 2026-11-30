use super::{Criteria, ENTRY_COLUMNS, Search};
use anyhow::Result;
use rusqlite::{Connection, params_from_iter, types::Value};
use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_SNAPSHOTS: usize = 32;
const IDLE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug)]
pub(super) struct Expired;

impl fmt::Display for Expired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("These results expired. Reload the request logs and try again.")
    }
}

impl std::error::Error for Expired {}

#[derive(PartialEq, Eq)]
struct Bounds {
    rowid: i64,
    start: i64,
    end: i64,
}

impl Bounds {
    fn new(criteria: &Criteria, rowid: i64) -> Self {
        Self {
            rowid,
            start: criteria.time_start.unwrap_or(i64::MIN),
            end: criteria.time_end.unwrap_or(i64::MAX),
        }
    }
}

struct Saved {
    id: Uuid,
    touched: Instant,
    bounds: Bounds,
    rows: Arc<Vec<Vec<Value>>>,
}

#[derive(Default)]
pub(super) struct Snapshots(Mutex<VecDeque<Saved>>);

impl Snapshots {
    pub fn capture(
        &self,
        db: &Connection,
        criteria: &Criteria,
        rowid: i64,
    ) -> Result<Option<Uuid>> {
        // The rowid bound excludes later inserts. Only in-progress rows can still
        // change, so keep their old values, including rows that miss the filters.
        let bounds = Bounds::new(criteria, rowid);
        let mut statement = db.prepare(&format!(
            "SELECT rowid, {ENTRY_COLUMNS}, pricing_usage FROM request_logs
             WHERE outcome='in_progress' AND rowid<=?1 AND started_at_ms BETWEEN ?2 AND ?3"
        ))?;
        let columns = statement.column_count();
        let rows = statement
            .query_map([bounds.rowid, bounds.start, bounds.end], |row| {
                (0..columns)
                    .map(|column| row.get(column))
                    .collect::<rusqlite::Result<Vec<Value>>>()
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            return Ok(None);
        }
        let id = Uuid::new_v4();
        let mut cache = self.0.lock().unwrap();
        cache.retain(|saved| saved.touched.elapsed() < IDLE_TTL);
        if cache.len() == MAX_SNAPSHOTS {
            cache.pop_front();
        }
        cache.push_back(Saved {
            id,
            touched: Instant::now(),
            bounds,
            rows: Arc::new(rows),
        });
        Ok(Some(id))
    }

    pub fn restore(
        &self,
        db: &Connection,
        search: &Search,
        criteria: &mut Criteria,
    ) -> Result<Option<Uuid>> {
        let Some(id) = &search.snapshot_id else {
            return Ok(None);
        };
        let id = Uuid::parse_str(id).map_err(|_| Expired)?;
        let bounds = Bounds::new(criteria, search.snapshot.ok_or(Expired)?);
        let rows = {
            let mut cache = self.0.lock().unwrap();
            cache.retain(|saved| saved.touched.elapsed() < IDLE_TTL);
            let index = cache
                .iter()
                .position(|saved| saved.id == id && saved.bounds == bounds)
                .ok_or(Expired)?;
            let mut saved = cache.remove(index).unwrap();
            saved.touched = Instant::now();
            let rows = Arc::clone(&saved.rows);
            cache.push_back(saved);
            rows
        };

        // This overlay lives only on the report connection. Terminal records can
        // still be read from the original database, even for very large histories.
        db.execute_batch(&format!(
            "CREATE TEMP TABLE frozen_log_rows AS
                SELECT rowid AS rowid, {ENTRY_COLUMNS}, pricing_usage FROM request_logs LIMIT 0;
             CREATE UNIQUE INDEX frozen_log_rows_by_rowid ON frozen_log_rows(rowid);
             CREATE TEMP VIEW frozen_request_logs AS
                SELECT rowid AS rowid, {ENTRY_COLUMNS}, pricing_usage FROM request_logs
                WHERE rowid NOT IN (SELECT rowid FROM frozen_log_rows)
                UNION ALL
                SELECT rowid, {ENTRY_COLUMNS}, pricing_usage FROM frozen_log_rows;"
        ))?;
        let marks = vec!["?"; rows[0].len()].join(",");
        let mut insert = db.prepare(&format!("INSERT INTO frozen_log_rows VALUES ({marks})"))?;
        for row in rows.iter() {
            insert.execute(params_from_iter(row))?;
        }
        criteria.table = "frozen_request_logs";
        Ok(Some(id))
    }
}
