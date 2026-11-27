pub(super) mod data;
pub(super) mod view;

/// The first token has already arrived at the start of the measured generation interval.
pub(super) fn tokens_per_second(
    started: i64,
    finished: Option<i64>,
    first_token_ms: Option<i64>,
    output: Option<i64>,
) -> Option<f64> {
    let first = first_token_ms.filter(|ms| *ms >= 0)?;
    let tokens = output.filter(|tokens| *tokens > 1)?;
    let generation_ms = i128::from(finished?) - i128::from(started) - i128::from(first);
    (generation_ms > 0).then(|| (tokens - 1) as f64 * 1000.0 / generation_ms as f64)
}

pub(super) fn format_tps(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |tps| format!("{tps:.2}"))
}

pub(super) fn format_ttft(milliseconds: Option<f64>) -> String {
    milliseconds.map_or_else(
        || "—".into(),
        |ms| {
            let rounded = format!("{ms:.2}");
            rounded
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throughput_counts_tokens_after_the_first_and_requires_a_measured_interval() {
        let rate = |end, first, tokens| tokens_per_second(1000, end, first, tokens);
        assert_eq!(rate(Some(2500), Some(500), Some(51)), Some(50.0));
        assert_eq!(rate(Some(2000), Some(0), Some(2)), Some(1.0));
        for first in [None, Some(-1), Some(1000), Some(1500)] {
            assert_eq!(rate(Some(2000), first, Some(51)), None);
        }
        for tokens in [None, Some(0), Some(1)] {
            assert_eq!(rate(Some(2000), Some(500), tokens), None);
        }
        assert_eq!(rate(None, Some(500), Some(51)), None);
        assert_eq!(format_ttft(Some(10.0)), "10");
        assert_eq!(format_ttft(Some(0.0)), "0");
        assert_eq!(format_ttft(Some(10.1251)), "10.13");
    }
}
