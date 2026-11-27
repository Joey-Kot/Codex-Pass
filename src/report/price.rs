use anyhow::{Context, Result, ensure};
use bigdecimal::{BigDecimal, RoundingMode};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::{collections::HashMap, fs, path::Path, str::FromStr};

const BUILTIN: &[u8] = include_bytes!("../../prices.example.json");

fn apply_overrides(base: &mut Value, supplied: Value) -> Result<()> {
    match supplied {
        Value::Object(fields) => {
            if !base.is_object() {
                *base = Value::Object(Default::default());
            }
            for (key, value) in fields {
                apply_overrides(&mut base[key], value)?;
            }
        }
        Value::Array(_) => anyhow::bail!("unexpected array in price overrides"),
        value => *base = value,
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PriceFile {
    #[serde(default)]
    currency: String,
    unit: String,
    #[serde(default)]
    service_tier: String,
    context_threshold: Option<i64>,
    models: HashMap<String, ModelFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelFile {
    short_context: Option<RatesFile>,
    long_context: Option<RatesFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RatesFile {
    input: Option<Box<RawValue>>,
    cached_input: Option<Box<RawValue>>,
    output: Option<Box<RawValue>>,
}

#[derive(Debug)]
struct Rates {
    input: BigDecimal,
    cached_input: BigDecimal,
    output: BigDecimal,
}

impl RatesFile {
    fn parse(self, path: &str) -> Result<Rates> {
        let decimal = |raw: Option<Box<RawValue>>, name: &str| {
            raw.and_then(|n| BigDecimal::from_str(n.get()).ok())
                .filter(|n| n >= &BigDecimal::from(0))
                .with_context(|| format!("{path}.{name} must be a non-negative number"))
        };
        Ok(Rates {
            input: decimal(self.input, "input")?,
            cached_input: decimal(self.cached_input, "cached_input")?,
            output: decimal(self.output, "output")?,
        })
    }
}

pub struct Prices {
    pub currency: String,
    pub service_tier: String,
    threshold: i64,
    models: HashMap<String, (Rates, Rates)>,
}

impl Prices {
    pub fn builtin() -> Self {
        Self::parse(None).expect("invalid built-in price table")
    }

    pub fn resolve(path: Option<&Path>) -> Result<Self> {
        match path {
            Some(path) => Self::load(path),
            None => Ok(Self::builtin()),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let data =
            fs::read(path).with_context(|| format!("open price table {}", path.display()))?;
        Self::parse(Some(&data)).with_context(|| format!("read price table {}", path.display()))
    }

    fn parse(overrides: Option<&[u8]>) -> Result<Self> {
        let mut table: Value = serde_json::from_slice(BUILTIN)?;
        if let Some(data) = overrides {
            let patch: Value = serde_json::from_slice(data).context("invalid price table JSON")?;
            ensure!(patch.is_object(), "price overrides must be a JSON object");
            if let Some(currency) = patch["currency"].as_str()
                && Some(currency.trim()) != table["currency"].as_str()
            {
                // Default rates are denominated in the built-in currency.
                table["models"] = Value::Object(Default::default());
            }
            apply_overrides(&mut table, patch)?;
        }
        let f: PriceFile = serde_json::from_value(table).context("invalid price table JSON")?;
        ensure!(!f.currency.trim().is_empty(), "currency is required");
        ensure!(
            f.unit == "per_token",
            "unsupported price unit {:?}: expected per_token",
            f.unit
        );
        ensure!(
            !f.service_tier.trim().is_empty(),
            "service_tier is required"
        );
        let threshold = f
            .context_threshold
            .filter(|v| *v > 0)
            .context("context_threshold must be a positive integer")?;
        ensure!(
            !f.models.is_empty(),
            "models must contain at least one model"
        );
        let mut models = HashMap::new();
        for (name, model) in f.models {
            ensure!(!name.trim().is_empty(), "model name must not be empty");
            let parse = |rates: Option<RatesFile>, kind: &str| {
                let path = format!("{name}.{kind}");
                rates
                    .with_context(|| format!("{path} is required"))?
                    .parse(&path)
            };
            let short = parse(model.short_context, "short_context")?;
            let long = parse(model.long_context, "long_context")?;
            models.insert(name, (short, long));
        }
        Ok(Self {
            currency: f.currency.trim().into(),
            service_tier: f.service_tier.trim().into(),
            threshold,
            models,
        })
    }

    pub fn cost(
        &self,
        model: &str,
        input: Option<i64>,
        cached: Option<i64>,
        output: Option<i64>,
    ) -> Option<BigDecimal> {
        let (input, cached, output) = (input?, cached?, output?);
        if cached < 0 || input < cached || output < 0 {
            return None;
        }
        let (short, long) = self.models.get(model)?;
        let rate = if input > self.threshold { long } else { short };
        Some(
            &rate.input * BigDecimal::from(input - cached)
                + &rate.cached_input * BigDecimal::from(cached)
                + &rate.output * BigDecimal::from(output),
        )
    }

    pub fn format(&self, value: &BigDecimal) -> String {
        let scale = if value < &BigDecimal::from(1) { 5 } else { 3 };
        let rounded = value.with_scale_round(scale, RoundingMode::HalfUp);
        let mut text = rounded.to_plain_string();
        if let Some(dot) = text.find('.') {
            while text.len() > dot + 3 && text.ends_with('0') {
                text.pop();
            }
            while text.len() < dot + 3 {
                text.push('0');
            }
        } else {
            text.push_str(".00");
        }
        format!("{} {text}", self.currency)
    }
}

#[derive(Default)]
pub(super) struct PriceTotal {
    amount: BigDecimal,
    pub missing: u64,
    priced: u64,
}

impl PriceTotal {
    pub fn add(&mut self, cost: Option<&BigDecimal>) {
        if let Some(cost) = cost {
            self.amount += cost;
            self.priced += 1;
        } else {
            self.missing += 1;
        }
    }

    pub fn amount_display(&self, table: &Prices) -> Option<String> {
        (self.priced > 0 || self.missing == 0).then(|| table.format(&self.amount))
    }

    pub fn format(&self, table: &Prices) -> String {
        let mut text = self.amount_display(table).unwrap_or_else(|| "-".into());
        if self.missing > 0 {
            text.push_str(" (partial)");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tier_boundary_cached_rates_and_exact_rounding() {
        let prices = Prices::resolve(None).unwrap();
        for (input, expected) in [(272000, "2.59"), (272001, "5.15502")] {
            assert_eq!(
                prices
                    .cost("gpt-6-astra", Some(input), Some(20000), Some(1000))
                    .unwrap(),
                BigDecimal::from_str(expected).unwrap()
            );
        }
        assert!(
            prices
                .cost("gpt-6-astra", Some(10), Some(11), Some(0))
                .is_none()
        );
        assert!(
            prices
                .cost("gpt-6-astra", Some(10), None, Some(0))
                .is_none()
        );
        for (rate, expected) in [
            ("0", "USD 0.00"),
            ("1e-8", "USD 0.00"),
            ("0.000005", "USD 0.00001"),
            ("0.99999999", "USD 1.00"),
            ("1.2345", "USD 1.235"),
        ] {
            assert_eq!(
                prices.format(&BigDecimal::from_str(rate).unwrap()),
                expected
            );
        }
    }

    #[test]
    fn reject_unknown_and_invalid_rates() {
        let fixture = std::str::from_utf8(BUILTIN).unwrap();
        for bad in ["null", "-0.01", r#""0.01""#] {
            assert!(Prices::parse(Some(fixture.replacen("0.00001", bad, 1).as_bytes())).is_err());
        }
        assert!(
            Prices::parse(Some(fixture.replacen("cached_input", "typo", 1).as_bytes())).is_err()
        );
    }

    #[test]
    fn overrides_change_only_supplied_rates_and_add_complete_models() {
        let defaults = Prices::builtin();
        let data = br#"{
            "context_threshold": 20,
            "models": {
                "gpt-6-astra": {"short_context": {"cached_input": 0.12345678901234567890123456789}},
                "custom": {
                    "short_context": {"input": 1, "cached_input": 0, "output": 3},
                    "long_context": {"input": 4, "cached_input": 0, "output": 6}
                }
            }
        }"#;
        let prices = Prices::parse(Some(data)).unwrap();
        let cost = |table: &Prices, model: &str, input, cache, output| {
            table
                .cost(model, Some(input), Some(cache), Some(output))
                .unwrap()
        };
        assert_eq!(
            cost(&prices, "gpt-6-astra", 2, 1, 1),
            BigDecimal::from_str("0.12351678901234567890123456789").unwrap()
        );
        assert_eq!(
            cost(&prices, "gpt-6-astra", 21, 0, 0),
            BigDecimal::from_str("0.00042").unwrap()
        );
        assert_eq!(
            cost(&prices, "gpt-6-luna", 2, 1, 3),
            cost(&defaults, "gpt-6-luna", 2, 1, 3)
        );
        assert_eq!(cost(&prices, "custom", 21, 1, 2), BigDecimal::from(92));
    }

    #[test]
    fn currency_overrides_require_rates_in_the_new_currency() {
        let data = br#"{"currency":"EUR","models":{"custom":{
            "short_context":{"input":1,"cached_input":0,"output":2},
            "long_context":{"input":3,"cached_input":0,"output":4}
        }}}"#;
        let prices = Prices::parse(Some(data)).unwrap();
        assert_eq!(prices.currency, "EUR");
        assert!(
            prices
                .cost("gpt-6-astra", Some(1), Some(0), Some(0))
                .is_none()
        );
        assert_eq!(
            prices.format(&prices.cost("custom", Some(1), Some(0), Some(2)).unwrap()),
            "EUR 5.00"
        );
        for invalid in [
            r#"{"currency":"EUR"}"#,
            r#"{"currency":"EUR","models":{"gpt-6-astra":{"short_context":{"input":1}}}}"#,
            r#"{"models":{"new":{"short_context":{"input":1}}}}"#,
            r#"{"models":{"gpt-6-astra":{"short_context":[1,2,3]}}}"#,
        ] {
            assert!(
                Prices::parse(Some(invalid.as_bytes())).is_err(),
                "{invalid}"
            );
        }
    }
}
