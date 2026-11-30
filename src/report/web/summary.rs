use super::{Criteria, trend::Usage};
use crate::report::{Prices, price::PriceTotal};
use anyhow::Result;
use rusqlite::{Connection, params_from_iter};

#[derive(Default)]
pub(super) struct Summary {
    pub usage: Usage,
    pub succeeded: u64,
    pub failed: u64,
    pub canceled: u64,
    pub amount: PriceTotal,
}

impl Summary {
    pub fn record(
        &mut self,
        model: &str,
        outcome: &str,
        endpoint: &str,
        tokens: [Option<i64>; 5],
        pricing_usage: Option<&str>,
        prices: Option<&Prices>,
    ) {
        self.usage.record(tokens);
        match outcome {
            "success" => self.succeeded += 1,
            "failure" => self.failed += 1,
            "canceled" => self.canceled += 1,
            _ => {}
        }
        if let Some(prices) = prices {
            // The context tier is determined by this request's input token count.
            let [input, cached, _, output, _] = tokens;
            self.amount.add(
                prices
                    .estimate(
                        endpoint,
                        outcome,
                        model,
                        [input, cached, output],
                        pricing_usage,
                    )
                    .as_ref(),
            );
        }
    }

    pub fn read(db: &Connection, criteria: &Criteria, prices: Option<&Prices>) -> Result<Self> {
        let sql = format!(
            "SELECT COALESCE(model, '(unknown)'), outcome, input_tokens, cache_read_tokens,
                    cache_write_tokens, output_tokens, reasoning_tokens, pricing_usage, endpoint FROM {}{}",
            criteria.table, criteria.clause
        );
        let mut statement = db.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(&criteria.bindings))?;
        let mut summary = Self::default();
        while let Some(row) = rows.next()? {
            summary.record(
                row.get_ref(0)?.as_str()?,
                row.get_ref(1)?.as_str()?,
                row.get_ref(8)?.as_str()?,
                [
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ],
                row.get::<_, Option<String>>(7)?.as_deref(),
                prices,
            );
        }
        Ok(summary)
    }
}
