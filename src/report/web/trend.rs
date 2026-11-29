//! Shared report time buckets and the filtered usage trend. Bounds are inclusive Unix milliseconds.
use super::Criteria;
use crate::report::time::local_time;
use anyhow::Result;
use chrono::{Datelike, Days, Local, Months, NaiveDate, TimeZone};
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde::Serialize;
use std::collections::BTreeMap;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const MAX_POINTS: i64 = 96;

#[derive(Default)]
pub(super) struct Usage {
    pub requests: usize,
    pub tokens: [Option<i128>; 5],
}

impl Usage {
    pub fn record(&mut self, tokens: [Option<i64>; 5]) {
        self.requests += 1;
        for (sum, value) in self.tokens.iter_mut().zip(tokens) {
            if let Some(value) = value {
                *sum.get_or_insert(0) += i128::from(value);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct TimeBuckets {
    // The first and last buckets are clipped to the requested window.
    starts: Vec<i64>,
    end: i64,
    interval: Option<Interval>,
    pub(super) axis: &'static str,
}

pub(super) struct Trend {
    time: TimeBuckets,
    counts: Vec<Bucket>,
}

#[derive(Default)]
struct Bucket {
    usage: Usage,
    cache: CacheCounts,
}

#[derive(Default)]
struct CacheCounts {
    hits: i128,
    inputs: i128,
}

impl CacheCounts {
    fn record(&mut self, input: Option<i64>, cache: Option<i64>) {
        // Both sides of a cache-hit ratio must come from the same requests.
        if let (Some(input), Some(cache)) = (input, cache)
            && input > 0
            && (0..=input).contains(&cache)
        {
            self.hits += i128::from(cache);
            self.inputs += i128::from(input);
        }
    }
}

#[derive(Serialize)]
struct Tokens {
    total: Option<String>,
    input: Option<String>,
    cache: Option<String>,
    output: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Point {
    start: String,
    end: String,
    requests: usize,
    tokens: Tokens,
    cache_hits: Option<String>,
    cache_inputs: Option<String>,
}

#[derive(Serialize)]
struct ModelShare<'a> {
    name: &'a str,
    requests: usize,
}

#[derive(Serialize)]
struct Interval {
    count: u64,
    unit: &'static str,
}

fn timestamp(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map_or_else(
        || format!("{ms} ms"),
        |date| date.format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
    )
}

impl TimeBuckets {
    pub fn for_query(db: &Connection, criteria: &Criteria) -> Result<Self> {
        let edge = |bound: Option<i64>, order: &str| -> Result<Option<i64>> {
            if bound.is_some() {
                return Ok(bound);
            }
            let sql = format!(
                "SELECT started_at_ms FROM request_logs{} ORDER BY started_at_ms {order} LIMIT 1",
                criteria.clause
            );
            Ok(db
                .query_row(&sql, params_from_iter(&criteria.bindings), |row| row.get(0))
                .optional()?)
        };
        let Some(start) = edge(criteria.time_start, "ASC")? else {
            return Ok(Self::default());
        };
        let Some(end) = edge(criteria.time_end, "DESC")? else {
            return Ok(Self::default());
        };
        Ok(Self::new(start, end))
    }

    fn new(start: i64, end: i64) -> Self {
        let span = i128::from(end) - i128::from(start);
        let mut starts = vec![start];
        let (count, unit, axis) = if span <= i128::from(2 * DAY) {
            let (step, count, unit) = if span < 90_000 {
                (1_000, 1, "second")
            } else if span <= i128::from(90 * MINUTE) {
                (MINUTE, 1, "minute")
            } else if span <= i128::from(12 * HOUR) {
                (15 * MINUTE, 15, "minute")
            } else {
                (HOUR, 1, "hour")
            };
            // Use local clock hours even in zones with nonintegral UTC offsets.
            let offset = Local
                .timestamp_millis_opt(start)
                .single()
                .map_or(0, |dt| i64::from(dt.offset().local_minus_utc()) * 1000);
            let remainder = (i128::from(start) + i128::from(offset)).rem_euclid(i128::from(step));
            let mut next = i128::from(start) + i128::from(step) - remainder;
            while next <= i128::from(end) {
                starts.push(next as i64);
                next += i128::from(step);
            }
            let axis = if span >= i128::from(DAY) {
                "dateTime"
            } else if step < MINUTE {
                "seconds"
            } else {
                "time"
            };
            (count, unit, axis)
        } else if let Some(calendar) = calendar_ticks(start, end, &mut starts) {
            calendar
        } else {
            // SQLite accepts timestamps outside chrono's range. Keep their totals
            // chartable and bounded without overflowing either Unix endpoint.
            starts.truncate(1);
            let divisor = i128::from(DAY) * i128::from(MAX_POINTS - 1);
            let days = (span + divisor - 1) / divisor;
            let step = days * i128::from(DAY);
            let mut next = i128::from(start) + step;
            while next <= i128::from(end) {
                starts.push(next as i64);
                next += step;
            }
            (days as u64, "day", "fullDate")
        };
        Self {
            starts,
            end,
            interval: Some(Interval { count, unit }),
            axis,
        }
    }

    // The query producing each timestamp must use the same transaction and criteria as the axis.
    pub fn index(&self, started: i64) -> usize {
        self.starts.partition_point(|&at| at <= started) - 1
    }

    fn bounds(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        self.starts.iter().enumerate().map(|(index, &start)| {
            let end = self.starts.get(index + 1).map_or(self.end, |next| next - 1);
            (start, end)
        })
    }

    pub fn labels(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.bounds()
            .map(|(start, end)| (timestamp(start), timestamp(end)))
    }
}

// The dimension comes from the report's fixed SQL expressions.
pub(super) fn grouped_requests(
    db: &Connection,
    criteria: &Criteria,
    time: &TimeBuckets,
    dimension: &'static str,
) -> Result<String> {
    let join = if criteria.clause.is_empty() {
        "WHERE"
    } else {
        "AND"
    };
    // Aggregate inside SQLite using the timestamp index. Each request belongs to
    // one inclusive interval, and the table and chart read the same snapshot.
    let sql = format!(
        "SELECT {dimension}, COUNT(*) FROM {}{} {join} started_at_ms BETWEEN ? AND ? GROUP BY 1",
        criteria.table, criteria.clause,
    );
    let mut query = db.prepare(&sql)?;
    let mut categories = BTreeMap::<String, BTreeMap<usize, u64>>::new();
    for (index, (start, end)) in time.bounds().enumerate() {
        let params = criteria
            .bindings
            .iter()
            .cloned()
            .chain([start.into(), end.into()]);
        let mut rows = query.query(params_from_iter(params))?;
        while let Some(row) = rows.next()? {
            categories
                .entry(row.get(0)?)
                .or_default()
                .insert(index, row.get(1)?);
        }
    }

    #[derive(Serialize)]
    struct Series {
        name: String,
        requests: u64,
        points: BTreeMap<usize, u64>,
    }
    #[derive(Serialize)]
    struct Chart<'a> {
        interval: Option<&'a Interval>,
        axis: &'a str,
        buckets: Vec<(String, String)>,
        series: Vec<Series>,
    }
    let mut series: Vec<_> = categories
        .into_iter()
        .map(|(name, points)| Series {
            name,
            requests: points.values().sum(),
            points,
        })
        .collect();
    series.sort_unstable_by(|a, b| {
        b.requests
            .cmp(&a.requests)
            .then_with(|| a.name.cmp(&b.name))
    });
    let buckets = if series.is_empty() {
        Vec::new()
    } else {
        time.labels().collect()
    };
    Ok(serde_json::to_string(&Chart {
        interval: time.interval.as_ref(),
        axis: time.axis,
        buckets,
        series,
    })?)
}

pub(super) struct GroupedUsage {
    pub tokens: String,
    pub cache: Option<String>,
}

pub(super) fn grouped_usage(
    db: &Connection,
    criteria: &Criteria,
    time: &TimeBuckets,
    dimension: &'static str,
    include_cache: bool,
) -> Result<GroupedUsage> {
    let join = if criteria.clause.is_empty() {
        "WHERE"
    } else {
        "AND"
    };
    let cache_column = if include_cache {
        "cache_read_tokens"
    } else {
        "NULL"
    };
    let sql = format!(
        "SELECT {dimension}, started_at_ms, input_tokens, output_tokens, {cache_column}
         FROM {}{} {join} (input_tokens IS NOT NULL OR output_tokens IS NOT NULL)",
        criteria.table, criteria.clause,
    );
    let mut query = db.prepare(&sql)?;
    let mut rows = query.query(params_from_iter(&criteria.bindings))?;
    #[derive(Default)]
    struct UsageBucket {
        tokens: i128,
        cache: CacheCounts,
    }
    // Accumulate in i128 and send decimal strings to keep large counts exact in JavaScript.
    let mut categories = BTreeMap::<String, BTreeMap<usize, UsageBucket>>::new();
    while let Some(row) = rows.next()? {
        let index = time.index(row.get(1)?);
        let input: Option<i64> = row.get(2)?;
        let output: Option<i64> = row.get(3)?;
        let bucket = categories
            .entry(row.get(0)?)
            .or_default()
            .entry(index)
            .or_default();
        bucket.tokens += i128::from(input.unwrap_or(0)) + i128::from(output.unwrap_or(0));
        bucket.cache.record(input, row.get(4)?);
    }

    #[derive(Serialize)]
    struct CacheSeries<'a> {
        name: &'a str,
        points: BTreeMap<usize, [String; 2]>,
    }
    let cache = if include_cache {
        let series: Vec<_> = categories
            .iter()
            .filter_map(|(name, buckets)| {
                let points: BTreeMap<_, _> = buckets
                    .iter()
                    .filter(|(_, bucket)| bucket.cache.inputs > 0)
                    .map(|(&index, bucket)| {
                        let cache = &bucket.cache;
                        (index, [cache.hits.to_string(), cache.inputs.to_string()])
                    })
                    .collect();
                (!points.is_empty()).then_some(CacheSeries { name, points })
            })
            .collect();
        Some(serde_json::to_string(&series)?)
    } else {
        None
    };

    #[derive(Serialize)]
    struct Series {
        name: String,
        total: String,
        points: BTreeMap<usize, String>,
    }
    let mut series: Vec<_> = categories
        .into_iter()
        .map(|(name, points)| {
            (
                points.values().map(|bucket| bucket.tokens).sum::<i128>(),
                name,
                points,
            )
        })
        .collect();
    series.sort_unstable_by(|(a, a_name, _), (b, b_name, _)| {
        b.cmp(a).then_with(|| a_name.cmp(b_name))
    });
    let data: Vec<_> = series
        .into_iter()
        .map(|(total, name, points)| Series {
            name,
            total: total.to_string(),
            points: points
                .into_iter()
                .map(|(index, bucket)| (index, bucket.tokens.to_string()))
                .collect(),
        })
        .collect();
    Ok(GroupedUsage {
        tokens: serde_json::to_string(&data)?,
        cache,
    })
}

impl Trend {
    pub fn for_query(db: &Connection, criteria: &Criteria) -> Result<Self> {
        Ok(Self::with_time(TimeBuckets::for_query(db, criteria)?))
    }

    fn with_time(time: TimeBuckets) -> Self {
        let counts = (0..time.starts.len()).map(|_| Bucket::default()).collect();
        Self { time, counts }
    }

    pub fn record(&mut self, started: i64, tokens: [Option<i64>; 5]) {
        let index = self.time.index(started);
        let bucket = &mut self.counts[index];
        bucket.usage.record(tokens);
        bucket.cache.record(tokens[0], tokens[1]);
    }

    pub fn json<'a>(&self, models: impl Iterator<Item = (&'a str, usize)>) -> Result<String> {
        let mut shares = models
            .map(|(name, requests)| ModelShare { name, requests })
            .collect::<Vec<_>>();
        shares
            .sort_unstable_by(|a, b| b.requests.cmp(&a.requests).then_with(|| a.name.cmp(b.name)));

        let mut points = Vec::new();
        if self.counts.iter().any(|bucket| bucket.usage.requests != 0) {
            for (bucket, (start, end)) in self.counts.iter().zip(self.time.labels()) {
                let count = &bucket.usage;
                let [input, cache, _, output, _] = count.tokens;
                let value = |v: Option<i128>| v.map(|v| v.to_string());
                points.push(Point {
                    start,
                    end,
                    requests: count.requests,
                    tokens: Tokens {
                        total: value(input.zip(output).map(|(i, o)| i + o)),
                        input: value(input),
                        cache: value(cache),
                        output: value(output),
                    },
                    cache_hits: (bucket.cache.inputs > 0).then(|| bucket.cache.hits.to_string()),
                    cache_inputs: (bucket.cache.inputs > 0)
                        .then(|| bucket.cache.inputs.to_string()),
                });
            }
        }
        #[derive(Serialize)]
        struct Chart<'a> {
            interval: Option<&'a Interval>,
            axis: &'a str,
            models: Vec<ModelShare<'a>>,
            points: Vec<Point>,
        }
        Ok(serde_json::to_string(&Chart {
            interval: self.time.interval.as_ref(),
            axis: self.time.axis,
            models: shares,
            points,
        })?)
    }
}

fn calendar_ticks(
    start: i64,
    end: i64,
    starts: &mut Vec<i64>,
) -> Option<(u64, &'static str, &'static str)> {
    let local_date = |ms| {
        let dt = Local.timestamp_millis_opt(ms).single()?;
        Some(dt.naive_utc().checked_add_offset(*dt.offset())?.date())
    };
    let first = local_date(start)?;
    let last = local_date(end)?;
    let days = (last - first).num_days() + 1;
    let mut next: Option<NaiveDate>;
    let mut month_step = 0;
    let mut day_step = 0;
    let interval;
    if days <= MAX_POINTS {
        day_step = 1;
        next = first.succ_opt();
        interval = (1, "day", "date");
    } else if days <= 7 * (MAX_POINTS - 1) {
        day_step = 7;
        let until_monday = 7 - u64::from(first.weekday().num_days_from_monday());
        next = first.checked_add_days(Days::new(until_monday));
        interval = (1, "week", "fullDate");
    } else {
        let months =
            (last.year() - first.year()) * 12 + last.month() as i32 - first.month() as i32 + 1;
        if months <= MAX_POINTS as i32 {
            month_step = 1;
            next = first.with_day(1)?.checked_add_months(Months::new(1));
            interval = (1, "month", "month");
        } else {
            let year_count = (last.year() - first.year()) as u32 + 1;
            let years = year_count.div_ceil(MAX_POINTS as u32);
            month_step = years * 12;
            next = NaiveDate::from_ymd_opt(first.year() + years as i32, 1, 1);
            interval = (years.into(), "year", "year");
        }
    }
    while let Some(date) = next.filter(|&date| date <= last) {
        // Match the date filter's handling of skipped and repeated local times.
        let at = local_time(date.and_hms_opt(0, 0, 0)?)
            .ok()?
            .timestamp_millis();
        if at > *starts.last()? && at <= end {
            starts.push(at);
        }
        next = if month_step > 0 {
            date.checked_add_months(Months::new(month_step))
        } else {
            date.checked_add_days(Days::new(day_step))
        };
    }
    Some(interval)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trend_between(start: i64, end: i64) -> Trend {
        Trend::with_time(TimeBuckets::new(start, end))
    }

    fn payload(series: &Trend) -> serde_json::Value {
        serde_json::from_str(&series.json(std::iter::empty()).unwrap()).unwrap()
    }

    #[test]
    fn short_ranges_group_requests_by_second() {
        let mut trend = trend_between(10_000, 12_999);
        for instant in [10_000, 10_999, 12_999] {
            trend.record(instant, [None; 5]);
        }
        let series = payload(&trend);
        assert_eq!(
            series["interval"],
            serde_json::json!({"count": 1, "unit": "second"})
        );
        let points = series["points"].as_array().unwrap();
        assert_eq!(points.len(), 3);
        assert_eq!(points[0]["requests"], 2);
        assert_eq!(points[1]["requests"], 0);
        assert_eq!(points[2]["requests"], 1);
        assert_ne!(points[0]["start"], points[1]["start"]);
    }

    #[test]
    fn chart_keeps_exact_tokens_and_distinguishes_idle_from_unreported() {
        let start = Local
            .with_ymd_and_hms(2026, 11, 27, 12, 0, 0)
            .earliest()
            .unwrap()
            .timestamp_millis();
        let end = start + 2 * MINUTE;
        let mut series = trend_between(start, end);
        assert!(payload(&series)["points"].as_array().unwrap().is_empty());
        series.record(start, [Some(i64::MAX), Some(0), None, Some(5), None]);
        series.record(start + 1, [Some(i64::MAX), None, None, Some(4), None]);
        series.record(end, [None; 5]);
        let chart = payload(&series);
        let points = chart["points"].as_array().unwrap();
        assert_eq!(points.len(), 3);
        assert_eq!(
            points[0]["tokens"],
            serde_json::json!({"input":"18446744073709551614", "cache":"0", "output":"9", "total":"18446744073709551623"})
        );
        assert_eq!(points[0]["cacheHits"], "0");
        assert_eq!(points[0]["cacheInputs"], i64::MAX.to_string());
        assert_eq!(points[1]["requests"], 0);
        assert_eq!(
            points[1]["tokens"],
            serde_json::json!({"input":null, "cache":null, "output":null, "total":null})
        );
        assert!(points[1]["cacheInputs"].is_null());
        assert_eq!(points[2]["requests"], 1);
        assert_eq!(
            points[2]["tokens"],
            serde_json::json!({"input":null, "cache":null, "output":null, "total":null})
        );
    }

    #[test]
    fn cache_rate_pairs_measurements_and_total_requires_both_components() {
        let mut series = trend_between(0, MINUTE * 2);
        for (input, cache, output) in [
            (Some(100), Some(10), None),
            (Some(900), Some(810), None),
            (Some(1000), None, None),
            (None, Some(30), None),
            (Some(0), Some(0), None),
            (Some(1), Some(2), None),
        ] {
            series.record(0, [input, cache, Some(7), output, Some(1)]);
        }
        series.record(2 * MINUTE, [None, None, None, Some(8), Some(6)]);
        let chart = payload(&series);
        let points = &chart["points"];
        assert_eq!(points[0]["cacheHits"], "820");
        assert_eq!(points[0]["cacheInputs"], "1000");
        assert_eq!(
            points[0]["tokens"],
            serde_json::json!({
                "total":null, "input":"2001", "cache":"852", "output":null
            })
        );
        assert_eq!(
            points[2]["tokens"],
            serde_json::json!({
                "total":null, "input":null, "cache":null, "output":"8"
            })
        );
        assert!(points[2]["cacheHits"].is_null());
        assert!(points[2]["cacheInputs"].is_null());
    }

    #[test]
    fn daily_buckets_follow_local_midnight_and_clip_the_endpoints() {
        let at = |day, hour| {
            Local
                .with_ymd_and_hms(2026, 3, day, hour, 0, 0)
                .earliest()
                .unwrap()
                .timestamp_millis()
        };
        let start = at(27, 17);
        let end = at(31, 9);
        let mut series = trend_between(start, end);
        assert_eq!(
            series.time.starts,
            [start, at(28, 0), at(29, 0), at(30, 0), at(31, 0)]
        );
        for t in [start, at(30, 0) - 1, at(30, 0), end] {
            series.record(t, [None; 5]);
        }
        assert_eq!(
            series
                .counts
                .iter()
                .map(|c| c.usage.requests)
                .collect::<Vec<_>>(),
            [1, 0, 1, 1, 1]
        );
    }

    #[test]
    fn open_ranges_use_the_filtered_first_or_last_request() {
        use crate::report::web::Search;
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE request_logs(started_at_ms INTEGER, model TEXT);
            INSERT INTO request_logs VALUES (1,'other'),(5,'sample'),(100,'sample'),(200,'other');",
        )
        .unwrap();
        let mut criteria = Search {
            models: vec!["sample".into()],
            ..Search::default()
        }
        .criteria()
        .unwrap();
        let series = Trend::for_query(&db, &criteria).unwrap();
        assert_eq!((series.time.starts[0], series.time.end), (5, 100));
        criteria.time_end = Some(1000);
        let series = Trend::for_query(&db, &criteria).unwrap();
        assert_eq!((series.time.starts[0], series.time.end), (5, 1000));
        criteria.time_start = Some(0);
        criteria.time_end = None;
        let series = Trend::for_query(&db, &criteria).unwrap();
        assert_eq!((series.time.starts[0], series.time.end), (0, 100));
    }

    #[test]
    fn bins_stay_bounded_across_long_and_out_of_calendar_ranges() {
        for (start, end) in [
            (0, 96 * DAY),
            (0, 1000 * DAY),
            (0, 70_000 * DAY),
            (i64::MIN, i64::MAX),
            (i64::MAX - MINUTE, i64::MAX),
        ] {
            let mut series = trend_between(start, end);
            assert!((1..=MAX_POINTS as usize).contains(&series.time.starts.len()));
            series.record(start, [None; 5]);
            series.record(end, [None; 5]);
            let chart = payload(&series);
            assert_eq!(
                chart["points"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| p["requests"].as_u64().unwrap())
                    .sum::<u64>(),
                2
            );
        }
    }
}
