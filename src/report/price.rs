mod usage;

use anyhow::{Context, Result, ensure};
use bigdecimal::{BigDecimal, RoundingMode};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::{collections::HashMap, fs, path::Path, str::FromStr};

pub(crate) use usage::PricingUsage;
use usage::{Modality, TokenUsage};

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
    tools: Option<ToolRatesFile>,
    models: HashMap<String, ModelFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolRatesFile {
    web_search: Option<WebSearchRateFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebSearchRateFile {
    per_call: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelFile {
    short_context: Option<RatesFile>,
    long_context: Option<RatesFile>,
    modalities: Option<HashMap<Modality, RatesFile>>,
    audio_per_minute: Option<Box<RawValue>>,
    estimated_audio_per_minute: Option<Box<RawValue>>,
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

enum ModelRates {
    Context(Box<[Rates; 2]>),
    Modalities {
        rates: HashMap<Modality, ModalityRates>,
        estimated_audio_per_minute: Option<BigDecimal>,
    },
    AudioDuration(BigDecimal),
}

struct ModalityRates {
    input: Option<BigDecimal>,
    cached_input: Option<BigDecimal>,
    output: Option<BigDecimal>,
}

fn decimal(raw: &RawValue, path: &str) -> Result<BigDecimal> {
    BigDecimal::from_str(raw.get())
        .ok()
        .filter(|n| n >= &BigDecimal::from(0))
        .with_context(|| format!("{path} must be a non-negative number"))
}

impl RatesFile {
    fn parse(self, path: &str) -> Result<Rates> {
        let required = |raw: Option<Box<RawValue>>, name: &str| {
            let path = format!("{path}.{name}");
            decimal(&raw.with_context(|| format!("{path} is required"))?, &path)
        };
        Ok(Rates {
            input: required(self.input, "input")?,
            cached_input: required(self.cached_input, "cached_input")?,
            output: required(self.output, "output")?,
        })
    }

    fn parse_modality(self, path: &str) -> Result<ModalityRates> {
        ensure!(
            self.input.is_some() || self.cached_input.is_some() || self.output.is_some(),
            "{path} must contain at least one rate"
        );
        let optional = |raw: Option<Box<RawValue>>, name: &str| {
            raw.map(|n| decimal(&n, &format!("{path}.{name}")))
                .transpose()
        };
        Ok(ModalityRates {
            input: optional(self.input, "input")?,
            cached_input: optional(self.cached_input, "cached_input")?,
            output: optional(self.output, "output")?,
        })
    }
}

impl ModelFile {
    fn parse(self, name: &str) -> Result<ModelRates> {
        // Custom tables could already supply flat rates for these models.
        if self.short_context.is_some() || self.long_context.is_some() {
            let parse = |rates: Option<RatesFile>, tier| {
                let path = format!("{name}.{tier}");
                rates
                    .with_context(|| format!("{path} is required"))?
                    .parse(&path)
            };
            let short = parse(self.short_context, "short_context")?;
            let long = parse(self.long_context, "long_context")?;
            return Ok(ModelRates::Context(Box::new([short, long])));
        }
        match (
            self.modalities,
            self.audio_per_minute,
            self.estimated_audio_per_minute,
        ) {
            (Some(rates), None, estimated) if !rates.is_empty() => Ok(ModelRates::Modalities {
                rates: rates
                    .into_iter()
                    .map(|(modality, rate)| {
                        let path = format!("{name}.modalities.{}", modality.as_str());
                        Ok((modality, rate.parse_modality(&path)?))
                    })
                    .collect::<Result<_>>()?,
                estimated_audio_per_minute: estimated
                    .map(|rate| decimal(&rate, &format!("{name}.estimated_audio_per_minute")))
                    .transpose()?,
            }),
            (None, Some(rate), None) => Ok(ModelRates::AudioDuration(decimal(
                &rate,
                &format!("{name}.audio_per_minute"),
            )?)),
            _ => {
                anyhow::bail!("{name} requires context rates, modality rates, or audio_per_minute")
            }
        }
    }
}

fn modality_cost(
    rates: &HashMap<Modality, ModalityRates>,
    usage: TokenUsage,
    [input, cached, output]: [Option<i64>; 3],
    subset: bool,
) -> Option<CostEstimate> {
    let matches = |known: i64, total: Option<i64>, allow_subset| match total {
        Some(total) => known == total || (allow_subset && known < total),
        None => allow_subset && known == 0,
    };
    let partial_input = subset || usage.output_only;
    let known_cached = usage.cached.total()?;
    if !matches(usage.input.total()?, input, partial_input)
        || !matches(usage.output.total()?, output, subset)
        || (cached.is_some() && !matches(known_cached, cached, partial_input))
    {
        return None;
    }
    let mut cost = BigDecimal::from(0);
    let mut priced = false;
    let mut partial = usage.output_only;
    for modality in Modality::ALL {
        let input = usage.input.get(modality);
        let cached = usage.cached.get(modality);
        let output = usage.output.get(modality);
        if cached < 0 || input < cached || output < 0 {
            return None;
        }
        let rate = rates.get(&modality);
        for (tokens, rate) in [
            (input - cached, rate.and_then(|r| r.input.as_ref())),
            (cached, rate.and_then(|r| r.cached_input.as_ref())),
            (output, rate.and_then(|r| r.output.as_ref())),
        ] {
            if tokens > 0 {
                if let Some(rate) = rate {
                    cost += rate * BigDecimal::from(tokens);
                    priced = true;
                } else {
                    partial = true;
                }
            }
        }
    }
    (priced || !partial).then_some(CostEstimate {
        amount: cost,
        partial,
    })
}

fn duration_cost(rate: &BigDecimal, millis: Option<i64>) -> Option<BigDecimal> {
    let millis = millis.filter(|&ms| ms >= 0)?;
    Some(rate * BigDecimal::from(millis) / BigDecimal::from(60_000))
}

pub struct Prices {
    pub currency: String,
    pub service_tier: String,
    threshold: i64,
    models: HashMap<String, ModelRates>,
    web_search_per_call: Option<BigDecimal>,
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
                table["tools"] = Value::Object(Default::default());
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
        let web_search_per_call = f
            .tools
            .and_then(|tools| tools.web_search)
            .map(|search| decimal(&search.per_call, "tools.web_search.per_call"))
            .transpose()?;
        ensure!(
            !f.models.is_empty() || web_search_per_call.is_some(),
            "price table must contain at least one model or tool rate"
        );
        let mut models = HashMap::new();
        for (name, model) in f.models {
            ensure!(!name.trim().is_empty(), "model name must not be empty");
            let rates = model.parse(&name)?;
            models.insert(name, rates);
        }
        Ok(Self {
            currency: f.currency.trim().into(),
            service_tier: f.service_tier.trim().into(),
            threshold,
            models,
            web_search_per_call,
        })
    }

    pub fn cost(
        &self,
        model: &str,
        input: Option<i64>,
        cached: Option<i64>,
        output: Option<i64>,
    ) -> Option<BigDecimal> {
        self.cost_with_usage(model, input, cached, output, None)
            .map(|cost| cost.amount)
    }

    fn cost_with_usage(
        &self,
        model: &str,
        input: Option<i64>,
        cached: Option<i64>,
        output: Option<i64>,
        priced_usage: Option<&str>,
    ) -> Option<CostEstimate> {
        let usage: PricingUsage = priced_usage
            .and_then(|data| serde_json::from_str(data).ok())
            .unwrap_or_default();
        let mut cost = self.model_cost(model, [input, cached, output], &usage);
        if let Some(svg) = &usage.svg {
            let author = self.model_cost(
                &svg.model,
                [Some(svg.input_tokens), Some(0), Some(svg.output_tokens)],
                &PricingUsage {
                    tokens: Some(svg.text_usage()),
                    ..Default::default()
                },
            );
            cost = CostEstimate::combine(cost, author);
        }
        for (model, &ms) in &usage.other_audio_ms {
            let audio = PricingUsage {
                audio_ms: Some(ms),
                ..Default::default()
            };
            cost = CostEstimate::combine(cost, self.model_cost(model, [None; 3], &audio));
        }
        let mut cost = cost?;
        cost.partial |= usage.partial;
        Some(cost)
    }

    fn model_cost(
        &self,
        model: &str,
        totals @ [input, cached, output]: [Option<i64>; 3],
        usage: &PricingUsage,
    ) -> Option<CostEstimate> {
        match self.models.get(model)? {
            ModelRates::Context(rates) => {
                let (input, cached, output) = (input?, cached?, output?);
                if cached < 0 || input < cached || output < 0 {
                    return None;
                }
                let rate = &rates[usize::from(input > self.threshold)];
                Some(CostEstimate::full(
                    &rate.input * BigDecimal::from(input - cached)
                        + &rate.cached_input * BigDecimal::from(cached)
                        + &rate.output * BigDecimal::from(output),
                ))
            }
            ModelRates::Modalities {
                rates,
                estimated_audio_per_minute,
            } => {
                let by_token = usage
                    .tokens
                    .and_then(|tokens| modality_cost(rates, tokens, totals, usage.partial));
                if by_token.as_ref().is_some_and(|cost| !cost.partial) {
                    return by_token;
                }
                estimated_audio_per_minute
                    .as_ref()
                    .and_then(|rate| duration_cost(rate, usage.audio_ms))
                    .map(CostEstimate::full)
                    .or(by_token)
            }
            ModelRates::AudioDuration(rate) => {
                duration_cost(rate, usage.audio_ms).map(CostEstimate::full)
            }
        }
    }

    pub(super) fn estimate(
        &self,
        endpoint: &str,
        outcome: &str,
        model: &str,
        [input, cached, output]: [Option<i64>; 3],
        pricing_usage: Option<&str>,
    ) -> Option<CostEstimate> {
        let model_cost = self.cost_with_usage(model, input, cached, output, pricing_usage);
        if outcome != "success" || !matches!(endpoint, "alpha/search" | "codex/alpha/search") {
            return model_cost;
        }
        CostEstimate::combine(
            model_cost,
            self.web_search_per_call.clone().map(CostEstimate::full),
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

pub(super) struct CostEstimate {
    amount: BigDecimal,
    partial: bool,
}

impl CostEstimate {
    fn full(amount: BigDecimal) -> Self {
        Self {
            amount,
            partial: false,
        }
    }

    fn combine(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        match (left, right) {
            (Some(left), Some(right)) => Some(Self {
                amount: left.amount + right.amount,
                partial: left.partial || right.partial,
            }),
            (Some(known), None) | (None, Some(known)) => Some(Self {
                partial: true,
                ..known
            }),
            (None, None) => None,
        }
    }

    pub fn format(&self, table: &Prices) -> String {
        let mut text = table.format(&self.amount);
        if self.partial {
            text.push_str(" (partial)");
        }
        text
    }
}

#[derive(Default)]
pub(super) struct PriceTotal {
    amount: BigDecimal,
    pub missing: u64,
    pub partial: u64,
    priced: u64,
}

impl PriceTotal {
    pub fn add(&mut self, cost: Option<&CostEstimate>) {
        if let Some(cost) = cost {
            self.amount += &cost.amount;
            self.priced += 1;
            self.partial += u64::from(cost.partial);
        } else {
            self.missing += 1;
        }
    }

    pub fn is_partial(&self) -> bool {
        self.missing > 0 || self.partial > 0
    }

    pub fn amount_display(&self, table: &Prices) -> Option<String> {
        (self.priced > 0 || self.missing == 0).then(|| table.format(&self.amount))
    }

    pub fn format(&self, table: &Prices) -> String {
        let mut text = self.amount_display(table).unwrap_or_else(|| "-".into());
        if self.is_partial() {
            text.push_str(" (partial)");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn search_adds_a_call_fee_to_reported_model_usage() {
        let prices = Prices::builtin();
        let tokens = [Some(500), Some(0), Some(10)];
        let model = "gpt-6.2-sol";
        for endpoint in ["alpha/search", "codex/alpha/search"] {
            assert_eq!(
                prices
                    .estimate(endpoint, "success", model, tokens, None)
                    .unwrap()
                    .format(&prices),
                "USD 0.0111"
            );
            assert_eq!(
                prices
                    .estimate(endpoint, "success", "(unknown)", [None; 3], None)
                    .unwrap()
                    .format(&prices),
                "USD 0.01 (partial)"
            );
        }
        for (endpoint, outcome) in [("responses", "success"), ("alpha/search", "failure")] {
            assert_eq!(
                prices
                    .estimate(endpoint, outcome, model, tokens, None)
                    .unwrap()
                    .format(&prices),
                "USD 0.0011"
            );
        }
    }

    #[test]
    fn image_and_realtime_rates_use_each_reported_modality() {
        let prices = Prices::builtin();
        let image = json!({"usage": {
            "input_tokens": 1200,
            "input_tokens_details": {"text_tokens":1000, "image_tokens":200},
            "output_tokens": 400
        }});
        let usage = PricingUsage::from_response(&image, "images/edits").unwrap();
        let usage = serde_json::to_string(&usage).unwrap();
        for model in ["gpt-image-2-2026-04-21", "gpt-image-2.6-sunburst"] {
            assert_eq!(
                prices
                    .cost_with_usage(model, Some(1200), None, Some(400), Some(&usage))
                    .map(|c| c.amount),
                Some(BigDecimal::from_str("0.0186").unwrap())
            );
            assert!(prices.cost(model, Some(1200), Some(0), Some(400)).is_none());
        }

        let mut realtime = json!({"usage": {
            "input_tokens":150,
            "input_token_details":{
                "text_tokens":80, "audio_tokens":60, "image_tokens":10, "cached_tokens":22,
                "cached_tokens_details":{"text_tokens":10, "audio_tokens":10, "image_tokens":2}
            },
            "output_tokens":35,
            "output_token_details":{"text_tokens":15, "audio_tokens":20}
        }});
        let mut usage = PricingUsage::default();
        usage.add_realtime_turn(&realtime);
        usage.add_realtime_turn(&realtime);
        let usage = serde_json::to_string(&usage).unwrap();
        assert_eq!(
            prices
                .cost_with_usage(
                    "gpt-realtime-2.1",
                    Some(300),
                    Some(44),
                    Some(70),
                    Some(&usage),
                )
                .map(|c| c.amount),
            Some(BigDecimal::from_str("0.007138").unwrap())
        );
        realtime["usage"]["input_token_details"]["cached_tokens_details"] = Value::Null;
        assert!(PricingUsage::from_response(&realtime, "realtime").is_none());
    }

    #[test]
    fn image_prices_use_known_inputs_and_keep_unsplit_edits_partial() {
        let prices = Prices::builtin();
        let cost = |endpoint: &str, usage: Value| {
            let totals = [
                usage["input_tokens"].as_i64(),
                None,
                usage["output_tokens"].as_i64(),
            ];
            let data = PricingUsage::from_response(&json!({ "usage": usage }), endpoint)?;
            prices
                .estimate(
                    endpoint,
                    "success",
                    "gpt-image-2",
                    totals,
                    Some(&serde_json::to_string(&data).unwrap()),
                )
                .map(|c| c.format(&prices))
        };
        let totals = json!({"input_tokens":17,"output_tokens":20});
        for endpoint in ["images/generations", "codex/images/generations"] {
            assert_eq!(
                cost(endpoint, totals.clone()).as_deref(),
                Some("USD 0.00069")
            );
        }
        for endpoint in ["images/edits", "codex/images/edits"] {
            assert_eq!(
                cost(endpoint, totals.clone()).as_deref(),
                Some("USD 0.0006 (partial)")
            );
            assert_eq!(
                cost(endpoint, json!({"output_tokens":20})).as_deref(),
                Some("USD 0.0006 (partial)")
            );
            assert!(cost(endpoint, json!({"input_tokens":17,"output_tokens":0})).is_none());
            for (key, split) in [
                ("input_tokens_details", json!({"text_tokens":5})),
                ("input_token_details", json!({"image_tokens":12})),
            ] {
                let mut usage = totals.clone();
                usage[key] = split;
                assert_eq!(cost(endpoint, usage).as_deref(), Some("USD 0.00072"));
            }
        }
        // A flat price table can still price both sides from the aggregate counts.
        let flat = Prices::parse(Some(
            br#"{"models":{"gpt-image-2":{
            "short_context":{"input":1,"cached_input":0,"output":2},
            "long_context":{"input":1,"cached_input":0,"output":2}
        }}}"#,
        ))
        .unwrap();
        let response = json!({"usage":{"input_tokens":17, "input_tokens_details":{"cached_tokens":2}, "output_tokens":20}});
        let usage = PricingUsage::from_response(&response, "images/edits").unwrap();
        let cost = flat
            .estimate(
                "images/edits",
                "success",
                "gpt-image-2",
                [Some(17), Some(2), Some(20)],
                Some(&serde_json::to_string(&usage).unwrap()),
            )
            .unwrap();
        assert_eq!(cost.format(&flat), "USD 55.00");
    }

    #[test]
    fn duration_rates_use_reported_audio_duration_and_preserve_custom_flat_rates() {
        let prices = Prices::builtin();
        let response = json!({"usage":{"type":"duration","seconds":90}});
        let usage = PricingUsage::from_response(&response, "audio/transcriptions").unwrap();
        let usage = serde_json::to_string(&usage).unwrap();
        assert_eq!(
            prices
                .cost_with_usage("gpt-transcribe", None, None, None, Some(&usage))
                .map(|c| c.amount),
            Some(BigDecimal::from_str("0.00675").unwrap())
        );
        assert_eq!(
            prices
                .cost_with_usage("gpt-4o-mini-transcribe", None, None, None, Some(&usage))
                .map(|c| c.amount),
            Some(BigDecimal::from_str("0.0045").unwrap())
        );
        assert!(
            prices
                .cost("gpt-transcribe", Some(90), Some(0), Some(0))
                .is_none()
        );

        let override_rates = br#"{"models":{"gpt-realtime-1.5":{
            "short_context":{"input":1,"cached_input":0,"output":2},
            "long_context":{"input":3,"cached_input":0,"output":4}
        }}}"#;
        let prices = Prices::parse(Some(override_rates)).unwrap();
        assert_eq!(
            prices.cost("gpt-realtime-1.5", Some(1), Some(0), Some(2)),
            Some(BigDecimal::from(5))
        );
    }

    #[test]
    fn incomplete_realtime_turns_preserve_the_cost_of_other_turns() {
        let prices = Prices::builtin();
        let good = json!({"usage":{
            "input_tokens":10,"input_token_details":{"text_tokens":10,"cached_tokens":0},
            "output_tokens":5,"output_token_details":{"text_tokens":5}
        }});
        let incomplete =
            json!({"usage":{"input_tokens":20,"output_tokens":10,"output_token_details":null}});
        let mut usage = PricingUsage::default();
        let cost = |usage: &PricingUsage| {
            prices
                .estimate(
                    "realtime",
                    "success",
                    "gpt-realtime-2.1",
                    [Some(40), Some(0), Some(20)],
                    Some(&serde_json::to_string(usage).unwrap()),
                )
                .map(|c| c.format(&prices))
        };
        usage.add_realtime_turn(&json!({"status":"cancelled"}));
        assert!(cost(&usage).is_none());
        usage.add_realtime_turn(&good);
        usage.add_realtime_turn(&incomplete);
        usage.add_realtime_turn(&good);
        assert_eq!(cost(&usage).as_deref(), Some("USD 0.00032 (partial)"));
    }

    #[test]
    fn transcription_prefers_duration_when_only_some_modalities_have_rates() {
        let prices = Prices::builtin();
        let mut data = json!({"usage":{
            "input_tokens":160,"input_token_details":{"audio_tokens":160},"output_tokens":100
        }});
        let cost = |data: &Value| {
            let usage = PricingUsage::from_response(data, "audio/transcriptions").unwrap();
            prices
                .estimate(
                    "audio/transcriptions",
                    "success",
                    "gpt-4o-mini-transcribe",
                    [Some(160), None, data["usage"]["output_tokens"].as_i64()],
                    Some(&serde_json::to_string(&usage).unwrap()),
                )
                .map(|c| c.format(&prices))
        };
        assert_eq!(cost(&data).as_deref(), Some("USD 0.0005 (partial)"));
        data["duration"] = 60.into();
        assert_eq!(cost(&data).as_deref(), Some("USD 0.003"));
        data["duration"] = Value::Null;
        data["usage"]["output_tokens"] = 0.into();
        assert!(cost(&data).is_none());
    }

    #[test]
    fn svg_author_and_renderer_are_priced_separately_with_nullable_output_details() {
        let prices = Prices::builtin();
        let mut image = json!({
            "usage":{"input_tokens":100, "input_tokens_details":{"text_tokens":100},
                "output_tokens":10, "output_tokens_details":null},
            "svg_usage":{"model":"gpt-6.2-sol","input_tokens":50,"output_tokens":10}
        });
        let cost = |model: &str, image: &Value| {
            let usage = PricingUsage::from_response(image, "images/generations").unwrap();
            prices
                .estimate(
                    "images/generations",
                    "success",
                    model,
                    [Some(100), None, Some(10)],
                    Some(&serde_json::to_string(&usage).unwrap()),
                )
                .map(|c| c.format(&prices))
        };
        assert_eq!(cost("gpt-image-2", &image).as_deref(), Some("USD 0.001"));
        assert_eq!(
            cost("unknown-renderer", &image).as_deref(),
            Some("USD 0.0002 (partial)")
        );
        image["svg_usage"]["model"] = "unknown-author".into();
        assert_eq!(
            cost("gpt-image-2", &image).as_deref(),
            Some("USD 0.0008 (partial)")
        );
        image["svg_usage"]["input_tokens"] = (-1).into();
        assert_eq!(
            cost("gpt-image-2", &image).as_deref(),
            Some("USD 0.0008 (partial)")
        );
        image["svg_usage"] = Value::Null;
        assert_eq!(cost("gpt-image-2", &image).as_deref(), Some("USD 0.0008"));
        image["usage"]["output_token_details"] = json!({"image_tokens":10});
        assert_eq!(cost("gpt-image-2", &image).as_deref(), Some("USD 0.0008"));
        image["usage"]["output_token_details"] = json!({"image_tokens":11});
        assert!(PricingUsage::from_response(&image, "images/generations").is_none());
    }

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
        assert_eq!(
            prices
                .estimate(
                    "alpha/search",
                    "success",
                    "custom",
                    [Some(1), Some(0), Some(2)],
                    None
                )
                .unwrap()
                .format(&prices),
            "EUR 5.00 (partial)"
        );
        let tool_only = br#"{"currency":"EUR","tools":{"web_search":{"per_call":0.02}}}"#;
        let tool_only = Prices::parse(Some(tool_only)).unwrap();
        assert_eq!(
            tool_only
                .estimate("alpha/search", "success", "(unknown)", [None; 3], None)
                .unwrap()
                .format(&tool_only),
            "EUR 0.02 (partial)"
        );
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
            r#"{"tools":{"web_search":{"per_call":-0.01}}}"#,
        ] {
            assert!(
                Prices::parse(Some(invalid.as_bytes())).is_err(),
                "{invalid}"
            );
        }
    }
}
