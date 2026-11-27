use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local, Months, NaiveDate, NaiveDateTime, TimeDelta, TimeZone};

pub(super) type Bounds = Option<(i64, i64)>; // Inclusive start, exclusive end (Unix milliseconds).

pub(super) fn bounds(value: &str, now: DateTime<Local>) -> Result<Bounds> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if let Some((left, right)) = value.split_once(',') {
        let start = boundary(left.trim(), false).context("parse start time")?;
        let end = boundary(right.trim(), true).context("parse end time")?;
        ensure!(start < end, "end time must be after start time");
        return Ok(Some((start.timestamp_millis(), end.timestamp_millis())));
    }
    let unit = value.chars().last().unwrap();
    let digits = value.strip_suffix(unit).unwrap();
    ensure!(
        matches!(unit, 'm' | 'h' | 'd' | 'w' | 'M' | 'y')
            && !digits.is_empty()
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit()),
        "time range must be START,END or a relative value such as 2m/1h/2d/1w/3M/1y (m: minutes, M: calendar months)"
    );
    let n: i64 = digits.parse().context("parse relative time range")?;
    let start = match unit {
        'M' | 'y' => {
            ensure!(n <= 100_000, "relative time range is too large");
            let months = if unit == 'y' { 12 * n } else { n };
            let time = now
                .naive_local()
                .checked_sub_months(Months::new(months as u32))
                .context("relative time range is too large")?;
            local_time(time)?
        }
        _ => {
            let seconds = match unit {
                'm' => 60,
                'h' => 3600,
                'd' => 86400,
                _ => 604800,
            };
            let nanos = n
                .checked_mul(seconds * 1_000_000_000)
                .context("relative time range is too large")?;
            now.checked_sub_signed(TimeDelta::nanoseconds(nanos))
                .context("relative time range is too large")?
        }
    };
    Ok(Some((start.timestamp_millis(), now.timestamp_millis() + 1)))
}

pub(super) fn boundary(value: &str, end: bool) -> Result<DateTime<Local>> {
    let expected = match value.len() {
        10 => b"0000-00-00".as_slice(),
        16 => b"0000-00-00-00-00".as_slice(),
        _ => bail!("unsupported time {value:?}"),
    };
    ensure!(
        value
            .bytes()
            .zip(expected)
            .all(|(b, &pattern)| if pattern == b'-' {
                b == pattern
            } else {
                b.is_ascii_digit()
            }),
        "unsupported time {value:?}"
    );
    if value.len() == 10 {
        let date = NaiveDate::parse_from_str(value, "%Y-%m-%d")?;
        let date = if end {
            date.succ_opt().context("date is out of range")?
        } else {
            date
        };
        local_time(date.and_hms_opt(0, 0, 0).unwrap())
    } else {
        let t = local_time(NaiveDateTime::parse_from_str(value, "%Y-%m-%d-%H-%M")?)?;
        Ok(if end { t + TimeDelta::minutes(1) } else { t })
    }
}

pub(super) fn local_time(time: NaiveDateTime) -> Result<DateTime<Local>> {
    // Match the previous local-clock rule at DST transitions. Probe the
    // offset at the stated clock time as UTC, then look up the actual offset
    // at that candidate instant. This resolves skipped and repeated minutes.
    let adjusted = |offset: i32| {
        time.checked_sub_signed(TimeDelta::seconds(i64::from(offset)))
            .context("local time is out of range")
    };
    let offset = Local.offset_from_utc_datetime(&time).local_minus_utc();
    let candidate = adjusted(offset)?;
    let actual = Local.offset_from_utc_datetime(&candidate).local_minus_utc();
    Ok(Local.from_utc_datetime(&adjusted(actual)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_units_and_half_open_bounds() {
        let now = Local
            .with_ymd_and_hms(2024, 3, 31, 12, 34, 56)
            .earliest()
            .unwrap();
        let month_start = Local
            .with_ymd_and_hms(2024, 2, 29, 12, 34, 56)
            .earliest()
            .unwrap();
        assert_eq!(
            bounds("1M", now).unwrap(),
            Some((month_start.timestamp_millis(), now.timestamp_millis() + 1))
        );
        assert_eq!(
            bounds("1m", now).unwrap(),
            Some((now.timestamp_millis() - 60_000, now.timestamp_millis() + 1))
        );
        let (start, end) = bounds("2024-03-31-12-34,2024-03-31-12-34", now)
            .unwrap()
            .unwrap();
        assert_eq!(end - start, 60_000);
        assert!(start <= now.timestamp_millis() && end > now.timestamp_millis());
        for invalid in [
            "0m",
            "1H",
            "02d",
            "100001y",
            "2024-3-31,2024-04-01",
            "153722868m",
        ] {
            assert!(bounds(invalid, now).is_err(), "{invalid}");
        }
    }
}
