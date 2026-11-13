use anyhow::{Context, Result, ensure};
use bigdecimal::{BigDecimal, RoundingMode};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{collections::HashMap, fs, path::Path, str::FromStr};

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

pub(super) struct Prices {
    pub currency: String,
    pub service_tier: String,
    threshold: i64,
    models: HashMap<String, (Rates, Rates)>,
}

impl Prices {
    pub fn load(path: &Path) -> Result<Self> {
        let data =
            fs::read(path).with_context(|| format!("open price table {}", path.display()))?;
        Self::parse(&data).with_context(|| format!("read price table {}", path.display()))
    }

    fn parse(data: &[u8]) -> Result<Self> {
        let f: PriceFile = serde_json::from_slice(data).context("invalid price table JSON")?;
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

    pub fn format(&self, table: &Prices) -> String {
        if self.missing == 0 {
            return table.format(&self.amount);
        }
        if self.priced == 0 {
            return "- (partial)".into();
        }
        format!("{} (partial)", table.format(&self.amount))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const EXAMPLE: &[u8] = include_bytes!("../../prices.example.json");
    #[test]
    fn tier_boundary_cached_rates_and_exact_rounding() {
        let prices = Prices::parse(EXAMPLE).unwrap();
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
        let fixture = std::str::from_utf8(EXAMPLE).unwrap();
        for bad in ["null", "-0.01", r#""0.01""#] {
            assert!(Prices::parse(fixture.replacen("0.00001", bad, 1).as_bytes()).is_err());
        }
        assert!(Prices::parse(fixture.replacen("cached_input", "typo", 1).as_bytes()).is_err());
    }
}
