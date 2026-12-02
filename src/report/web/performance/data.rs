use super::{tokens_per_second, total_tokens_per_second};
use crate::report::web::{Criteria, trend::TimeBuckets};
use anyhow::Result;
use rusqlite::{Connection, params_from_iter};
use serde::Serialize;
use std::collections::BTreeMap;

pub struct Report {
    pub models: Vec<Model>,
    pub charts: Charts,
}

pub struct Model {
    pub name: Option<String>,
    pub tps: Percentiles,
    pub total_tps: Percentiles,
    pub ttft: Percentiles,
}

pub(super) const PERCENTILES: [u8; 5] = [50, 75, 90, 95, 99];

#[derive(Default)]
pub struct Percentiles {
    pub worst: [Option<f64>; 5],
    pub best: [Option<f64>; 5],
}

enum Better {
    Higher,
    Lower,
}

#[derive(Serialize)]
pub struct Charts {
    pub axis: &'static str,
    pub buckets: Vec<Bucket>,
    pub overall: Series,
    // The index matches the corresponding percentile table row.
    pub models: Vec<Series>,
}

#[derive(Serialize)]
pub struct Bucket {
    pub start: String,
    pub end: String,
}

#[derive(Default, Serialize)]
pub struct Series {
    // Each triplet is [succeeded, failed, canceled]. Unfinished requests have no final outcome.
    pub totals: [u64; 3],
    pub points: BTreeMap<usize, [u64; 3]>,
}

impl Series {
    fn record(&mut self, bucket: usize, outcome: usize) {
        self.points.entry(bucket).or_default()[outcome] += 1;
        self.totals[outcome] += 1;
    }
}

#[derive(Default)]
struct Samples {
    tps: Vec<f64>,
    total_tps: Vec<f64>,
    ttft: Vec<f64>,
    outcomes: Series,
}

fn percentiles(samples: &mut [f64], better: Better) -> Percentiles {
    if samples.is_empty() {
        return Percentiles::default();
    }
    samples.sort_unstable_by(f64::total_cmp);
    let quantile = |p: u8| {
        let rank = (samples.len() - 1) as f64 * f64::from(p) / 100.0;
        let low = samples[rank.floor() as usize];
        let high = samples[rank.ceil() as usize];
        Some(low + (high - low) * rank.fract())
    };
    let lower = PERCENTILES.map(|p| quantile(100 - p));
    let upper = PERCENTILES.map(quantile);
    let (worst, best) = match better {
        Better::Higher => (lower, upper),
        Better::Lower => (upper, lower),
    };
    Percentiles { worst, best }
}

pub(in crate::report::web) fn analyze(db: &Connection, criteria: &Criteria) -> Result<Report> {
    let time = TimeBuckets::for_query(db, criteria)?;
    let mut overall = Series::default();
    let mut samples = BTreeMap::<Option<String>, Samples>::new();
    let mut query = db.prepare(&format!(
        "SELECT NULLIF(model, ''), outcome, started_at_ms, finished_at_ms, first_token_ms, output_tokens
         FROM request_logs{}",
        criteria.clause
    ))?;
    let mut rows = query.query(params_from_iter(&criteria.bindings))?;
    while let Some(row) = rows.next()? {
        let sample = samples.entry(row.get(0)?).or_default();
        let started = row.get(2)?;
        let finished = row.get(3)?;
        let ttft: Option<i64> = row.get(4)?;
        let output = row.get(5)?;
        if let Some(tps) = total_tokens_per_second(started, finished, output) {
            sample.total_tps.push(tps);
        }
        if let Some(ttft) = ttft.filter(|&ms| ms >= 0) {
            sample.ttft.push(ttft as f64);
            if let Some(tps) = tokens_per_second(started, finished, Some(ttft), output) {
                sample.tps.push(tps);
            }
        }
        let outcome = match row.get_ref(1)?.as_str()? {
            "success" => 0,
            "failure" => 1,
            "canceled" => 2,
            _ => continue,
        };
        let bucket = time.index(started);
        sample.outcomes.record(bucket, outcome);
        overall.record(bucket, outcome);
    }

    let (models, outcome_series) = samples
        .into_iter()
        .map(|(name, mut sample)| {
            let row = Model {
                name,
                tps: percentiles(&mut sample.tps, Better::Higher),
                total_tps: percentiles(&mut sample.total_tps, Better::Higher),
                ttft: percentiles(&mut sample.ttft, Better::Lower),
            };
            (row, sample.outcomes)
        })
        .unzip();
    Ok(Report {
        models,
        charts: Charts {
            axis: time.axis,
            buckets: time
                .labels()
                .map(|(start, end)| Bucket { start, end })
                .collect(),
            overall,
            models: outcome_series,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{store, web::Search};

    #[test]
    fn archived_logs_without_first_token_times_keep_outcomes_and_total_throughput() {
        let directory = tempfile::tempdir().unwrap();
        let writer = Connection::open(directory.path().join("codex-pass.sqlite")).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE request_logs(model TEXT, outcome TEXT, started_at_ms INTEGER,
                                       finished_at_ms INTEGER, output_tokens INTEGER);
             PRAGMA user_version=1;
             INSERT INTO request_logs VALUES ('legacy','success',1000,3500,25);",
            )
            .unwrap();
        drop(writer);
        let reader = store::read_only(directory.path()).unwrap();
        let report = analyze(&reader, &Search::default().criteria().unwrap()).unwrap();
        assert_eq!(report.charts.overall.totals, [1, 0, 0]);
        assert_eq!(report.charts.models[0].points[&0], [1, 0, 0]);
        assert_eq!(report.models[0].total_tps.worst, [Some(10.0); 5]);
        assert_eq!(report.models[0].total_tps.best, [Some(10.0); 5]);
        for metric in [&report.models[0].tps, &report.models[0].ttft] {
            assert_eq!(metric.worst, [None; 5]);
            assert_eq!(metric.best, [None; 5]);
        }
        assert_eq!(
            reader
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn percentiles_and_outcomes_respect_time_range_and_independent_samples() {
        let directory = tempfile::tempdir().unwrap();
        let db = store::connection(directory.path(), true).unwrap();
        db.execute_batch(
            "INSERT INTO request_logs
             (request_id,endpoint,model,outcome,started_at_ms,finished_at_ms,first_token_ms,output_tokens)
             VALUES ('a','responses','m','success',1000,1500,0,6),
                    ('b','responses','m','failure',1001,2001,100,19),
                    ('c','responses','m','canceled',3601000,3608000,500,196),
                    ('d','responses','m','in_progress',600000,NULL,200,NULL),
                    ('e','responses','m','success',700000,700500,NULL,10),
                    ('unnamed','responses',NULL,'canceled',1001,1020,0,NULL),
                    ('unfinished','responses','pending','in_progress',800000,NULL,NULL,NULL),
                    ('old','responses','outside','success',999,2400,400,10),
                    ('future','responses','outside','failure',3601001,NULL,NULL,NULL);",
        ).unwrap();
        let criteria = Search {
            time: Some("1h".into()),
            as_of: Some(3_601_000),
            ..Search::default()
        }
        .criteria()
        .unwrap();
        let report = analyze(&db, &criteria).unwrap();
        let names: Vec<_> = report.models.iter().map(|m| m.name.as_deref()).collect();
        assert_eq!(names, [None, Some("m"), Some("pending")]);
        let model = &report.models[1];
        for (measured, expected) in [
            (model.tps.worst, [20.0, 15.0, 12.0, 11.0, 10.2]),
            (model.tps.best, [20.0, 25.0, 28.0, 29.0, 29.8]),
            (model.total_tps.worst, [19.5, 17.25, 14.1, 13.05, 12.21]),
            (model.total_tps.best, [19.5, 22.0, 25.6, 26.8, 27.76]),
            (model.ttft.worst, [150.0, 275.0, 410.0, 455.0, 491.0]),
            (model.ttft.best, [150.0, 75.0, 30.0, 15.0, 3.0]),
        ] {
            for (value, expected) in measured.into_iter().zip(expected) {
                assert!((value.unwrap() - expected).abs() < 1e-9);
            }
        }
        let unnamed = &report.models[0];
        assert_eq!(unnamed.ttft.worst, [Some(0.0); 5]);
        assert_eq!(unnamed.ttft.best, unnamed.ttft.worst);
        assert_eq!(unnamed.tps.worst, [None; 5]);
        assert_eq!(unnamed.tps.best, unnamed.tps.worst);
        assert_eq!(unnamed.total_tps.worst, [None; 5]);
        assert_eq!(unnamed.total_tps.best, unnamed.total_tps.worst);
        assert_eq!(report.models[2].tps.worst, [None; 5]);
        let charts = &report.charts;
        assert_eq!(charts.overall.totals, [2, 1, 2]);
        assert_eq!(charts.models[0].totals, [0, 0, 1]);
        assert_eq!(charts.models[1].totals, [2, 1, 1]);
        assert!(charts.models[2].points.is_empty());
        assert!(charts.buckets.len() > charts.overall.points.len());
        assert_eq!(charts.overall.points[&0], [1, 1, 1]);
        assert_eq!(
            charts.overall.points[&(charts.buckets.len() - 1)],
            [0, 0, 1]
        );
        let json = serde_json::to_value(charts).unwrap();
        assert_eq!(
            json["models"][1]["points"]["0"],
            serde_json::json!([1, 1, 0])
        );
    }
}
