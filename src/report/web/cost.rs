use crate::report::{Prices, price::PriceTotal};
use anyhow::Result;
use rusqlite::Connection;

#[derive(Default)]
pub(super) struct Costs {
    pub recent: PriceTotal,
    pub historical: PriceTotal,
}

pub(super) fn totals(
    db: &Connection,
    prices: &Prices,
    since_ms: i64,
    as_of_ms: i64,
) -> Result<Costs> {
    // The short/long context threshold applies to each individual request.
    let mut statement = db.prepare(
        "SELECT started_at_ms, COALESCE(model, '(unknown)'), input_tokens, cache_read_tokens, output_tokens,
                pricing_usage, endpoint, outcome
         FROM request_logs WHERE started_at_ms <= ?",
    )?;
    let mut rows = statement.query([as_of_ms])?;
    let mut totals = Costs::default();
    while let Some(row) = rows.next()? {
        let cost = prices.estimate(
            row.get_ref(6)?.as_str()?,
            row.get_ref(7)?.as_str()?,
            row.get_ref(1)?.as_str()?,
            [row.get(2)?, row.get(3)?, row.get(4)?],
            row.get::<_, Option<String>>(5)?.as_deref(),
        );
        totals.historical.add(cost.as_ref());
        if row.get::<_, i64>(0)? >= since_ms {
            totals.recent.add(cost.as_ref());
        }
    }
    Ok(totals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::store;
    use std::path::Path;

    #[test]
    fn costs_respect_both_window_edges_and_price_each_request_before_summing() {
        let directory = tempfile::tempdir().unwrap();
        let db = store::connection(directory.path(), true).unwrap();
        let prices = Prices::load(Path::new("prices.example.json")).unwrap();
        db.execute_batch(
            "INSERT INTO request_logs
               (request_id, started_at_ms, endpoint, outcome, model, input_tokens, cache_read_tokens, output_tokens)
             VALUES
               ('old',   99, 'responses', 'success', 'gpt-6-astra', 272000, 20000, 1000),
               ('start',100, 'responses', 'success', 'gpt-6-astra', 272000, 20000, 1000),
               ('end',  200, 'responses', 'canceled','gpt-6-astra', 272001, 20000, 1000),
               ('later',201, 'responses', 'success', 'gpt-6-astra', 272001, 20000, 1000),
               ('bad',   99, 'responses', 'success', 'gpt-6-astra',      0,     1,    0),
               ('model',180, 'responses', 'success', 'unknown',         10,     0,    0),
               ('null', 180, 'responses', 'failure', 'gpt-6-astra',     10,  NULL,    0);",
        ).unwrap();

        let costs = totals(&db, &prices, 100, 200).unwrap();
        assert_eq!(costs.recent.missing, 2);
        assert_eq!(costs.historical.missing, 3);
        assert_eq!(
            costs.recent.amount_display(&prices).as_deref(),
            Some("USD 7.745")
        );
        assert_eq!(costs.recent.format(&prices), "USD 7.745 (partial)");
        assert_eq!(costs.historical.format(&prices), "USD 10.335 (partial)");

        let costs = totals(&db, &prices, 180, 180).unwrap();
        assert!(costs.recent.amount_display(&prices).is_none());
        assert_eq!(costs.recent.format(&prices), "- (partial)");
        let empty = totals(&db, &prices, 0, 98).unwrap();
        assert_eq!(empty.recent.format(&prices), "USD 0.00");
        assert_eq!(empty.historical.format(&prices), "USD 0.00");
    }
}
