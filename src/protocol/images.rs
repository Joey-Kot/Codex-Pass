use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageOperation {
    Generate,
    Edit,
}

impl ImageOperation {
    pub(crate) fn from_path(path: &str) -> Option<Self> {
        match path {
            "images/generations" => Some(Self::Generate),
            "images/edits" => Some(Self::Edit),
            _ => None,
        }
    }

    pub(crate) fn path(self) -> &'static str {
        match self {
            Self::Generate => "images/generations",
            Self::Edit => "images/edits",
        }
    }

    pub(crate) fn completed_event(self) -> &'static str {
        match self {
            Self::Generate => "image_generation.completed",
            Self::Edit => "image_edit.completed",
        }
    }

    /// Fill the image usage fields that can be deduced from the upstream totals.
    pub(crate) fn completed_usage(self, raw: &Value) -> Option<Value> {
        #[derive(Default, Deserialize)]
        struct Details {
            text_tokens: Option<u64>,
            image_tokens: Option<u64>,
        }

        let input = raw["input_tokens"].as_u64()?;
        let total = input.checked_add(raw["output_tokens"].as_u64()?)?;
        if !raw["total_tokens"].is_null() && raw["total_tokens"].as_u64() != Some(total) {
            return None;
        }
        let details = raw
            .get("input_tokens_details")
            .filter(|v| !v.is_null())
            .or_else(|| raw.get("input_token_details").filter(|v| !v.is_null()));
        let counts = match details {
            Some(v) if v.is_object() => Details::deserialize(v).ok()?,
            Some(_) => return None,
            None => Details::default(),
        };
        let (text, image) = match (counts.text_tokens, counts.image_tokens) {
            (Some(text), Some(image)) if text.checked_add(image) == Some(input) => (text, image),
            (Some(text), None) => (text, input.checked_sub(text)?),
            (None, Some(image)) => (input.checked_sub(image)?, image),
            (None, None) if input == 0 || self == Self::Generate => (input, 0),
            _ => return None,
        };
        let mut normalized = raw.clone();
        normalized["total_tokens"] = total.into();
        if normalized["input_tokens_details"].is_null() {
            normalized["input_tokens_details"] = details.cloned().unwrap_or(Value::Null);
        }
        normalized["input_tokens_details"]["text_tokens"] = text.into();
        normalized["input_tokens_details"]["image_tokens"] = image.into();
        Some(normalized)
    }
}
