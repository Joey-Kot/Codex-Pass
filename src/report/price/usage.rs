use crate::protocol::ImageOperation;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Modality {
    Text,
    Image,
    Audio,
}

impl Modality {
    pub(super) const ALL: [Self; 3] = [Self::Text, Self::Image, Self::Audio];

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Audio => "audio",
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) struct TokenCounts {
    text: i64,
    image: i64,
    audio: i64,
}

impl TokenCounts {
    fn from_details(details: Option<&Value>, total: i64) -> Option<Self> {
        let read = |name| match details.and_then(|details| details.get(name)) {
            Some(value) => value.as_i64().filter(|&n| n >= 0),
            None => Some(0),
        };
        let counts = Self {
            text: read("text_tokens")?,
            image: read("image_tokens")?,
            audio: read("audio_tokens")?,
        };
        (counts.total()? == total).then_some(counts)
    }

    fn only(modality: Modality, count: i64) -> Self {
        let mut counts = Self::default();
        match modality {
            Modality::Text => counts.text = count,
            Modality::Image => counts.image = count,
            Modality::Audio => counts.audio = count,
        }
        counts
    }

    pub(super) fn get(self, modality: Modality) -> i64 {
        match modality {
            Modality::Text => self.text,
            Modality::Image => self.image,
            Modality::Audio => self.audio,
        }
    }

    pub(super) fn total(self) -> Option<i64> {
        self.text.checked_add(self.image)?.checked_add(self.audio)
    }

    fn add(self, other: Self) -> Option<Self> {
        Some(Self {
            text: self.text.checked_add(other.text)?,
            image: self.image.checked_add(other.image)?,
            audio: self.audio.checked_add(other.audio)?,
        })
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) struct TokenUsage {
    pub(super) input: TokenCounts,
    pub(super) cached: TokenCounts,
    pub(super) output: TokenCounts,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) output_only: bool,
}

impl TokenUsage {
    fn output_counts(usage: &Value, modality: Option<Modality>) -> Option<TokenCounts> {
        let total = usage["output_tokens"].as_i64().filter(|&n| n >= 0)?;
        let details = usage
            .get("output_tokens_details")
            .filter(|v| !v.is_null())
            .or_else(|| usage.get("output_token_details").filter(|v| !v.is_null()));
        match (details, modality) {
            (None, Some(modality)) => Some(TokenCounts::only(modality, total)),
            (details, _) => TokenCounts::from_details(details, total),
        }
    }

    fn image(usage: &Value, operation: ImageOperation) -> Option<Self> {
        if let Some(tokens) = operation
            .completed_usage(usage)
            .and_then(|normalized| Self::read(&normalized, Some(Modality::Image)))
        {
            return Some(tokens);
        }
        // An edit can omit the text/image input split while reporting billable output.
        Self::output_counts(usage, Some(Modality::Image))
            .filter(|output| output.total().is_some_and(|n| n > 0))
            .map(|output| Self {
                output,
                output_only: true,
                ..Self::default()
            })
    }

    fn read(usage: &Value, output_modality: Option<Modality>) -> Option<Self> {
        let input_details = usage
            .get("input_tokens_details")
            .filter(|v| !v.is_null())
            .or_else(|| usage.get("input_token_details").filter(|v| !v.is_null()));
        let input = TokenCounts::from_details(input_details, usage["input_tokens"].as_i64()?)?;
        let cached_key = input_details.and_then(|details| details.get("cached_tokens"));
        let cached_total = match cached_key {
            Some(count) => count.as_i64()?,
            // The direct image and transcription results can omit the cache count.
            None if output_modality.is_some() => 0,
            None => return None,
        };
        let cached_details = input_details
            .and_then(|details| details.get("cached_tokens_details"))
            .filter(|v| !v.is_null());
        let cached = if cached_details.is_none() && cached_total > 0 {
            let modality = Modality::ALL
                .into_iter()
                .find(|&modality| Some(input.get(modality)) == input.total())?;
            TokenCounts::only(modality, cached_total)
        } else {
            TokenCounts::from_details(cached_details, cached_total)?
        };
        let output = Self::output_counts(usage, output_modality)?;
        for modality in Modality::ALL {
            if cached.get(modality) > input.get(modality) {
                return None;
            }
        }
        Some(Self {
            input,
            cached,
            output,
            output_only: false,
        })
    }

    fn add(self, other: Self) -> Option<Self> {
        Some(Self {
            input: self.input.add(other.input)?,
            cached: self.cached.add(other.cached)?,
            output: self.output.add(other.output)?,
            output_only: self.output_only || other.output_only,
        })
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct SvgUsage {
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

impl SvgUsage {
    pub(super) fn text_usage(&self) -> TokenUsage {
        TokenUsage {
            input: TokenCounts::only(Modality::Text, self.input_tokens),
            output: TokenCounts::only(Modality::Text, self.output_tokens),
            ..TokenUsage::default()
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct PricingUsage {
    pub(super) tokens: Option<TokenUsage>,
    pub(super) audio_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) other_audio_ms: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) svg: Option<SvgUsage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) partial: bool,
}

impl PricingUsage {
    pub(crate) fn from_response(response: &Value, endpoint: &str) -> Option<Self> {
        let image = ImageOperation::from_path(endpoint.strip_prefix("codex/").unwrap_or(endpoint));
        let usage = &response["usage"];
        let tokens = match image {
            Some(operation) => TokenUsage::image(usage, operation),
            None if endpoint == "audio/transcriptions" => {
                TokenUsage::read(usage, Some(Modality::Text))
            }
            None if endpoint == "realtime" => TokenUsage::read(usage, None),
            _ => return None,
        };
        let audio_ms = if endpoint == "audio/transcriptions" {
            let seconds = if usage["type"] == "duration" {
                usage["seconds"].as_f64()
            } else {
                response["duration"].as_f64()
            };
            seconds
                .filter(|&seconds| seconds.is_finite() && seconds >= 0.0)
                .map(|s| (s * 1000.0).round())
                .filter(|&ms| ms < i64::MAX as f64)
                .map(|ms| ms as i64)
        } else {
            None
        };
        let author = response
            .get("svg_usage")
            .filter(|v| !v.is_null() && image.is_some());
        let svg = author.and_then(|v| {
            Some(SvgUsage {
                model: v["model"]
                    .as_str()
                    .filter(|name| !name.is_empty())?
                    .to_owned(),
                input_tokens: v["input_tokens"].as_i64().filter(|&n| n >= 0)?,
                output_tokens: v["output_tokens"].as_i64().filter(|&n| n >= 0)?,
            })
        });
        let partial = author.is_some() && svg.is_none();
        (tokens.is_some() || audio_ms.is_some() || author.is_some()).then_some(Self {
            tokens,
            audio_ms,
            svg,
            partial,
            ..Self::default()
        })
    }

    pub(crate) fn transcription(model: &str, mut durations: BTreeMap<String, Duration>) -> Self {
        // Sum turns before rounding, including when the client switches away and back.
        let millis = |d: Duration| (d.as_secs_f64() * 1000.0).round() as i64;
        Self {
            audio_ms: durations.remove(model).map(millis),
            other_audio_ms: durations
                .into_iter()
                .map(|(model, d)| (model, millis(d)))
                .collect(),
            ..Self::default()
        }
    }

    pub(crate) fn add_realtime_turn(&mut self, response: &Value) {
        let next = TokenUsage::read(&response["usage"], None).and_then(|turn| {
            self.tokens
                .map_or(Some(turn), |previous| previous.add(turn))
        });
        if let Some(tokens) = next {
            self.tokens = Some(tokens);
        } else {
            self.partial = true;
        }
    }
}
