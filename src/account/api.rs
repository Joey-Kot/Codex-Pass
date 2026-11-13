use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use reqwest::{Client, Method, StatusCode, Url};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::auth::{Pool, Snapshot, bounded_body};

pub(super) const BACKEND: &str = "https://chatgpt.com/backend-api/";
const CREDITS: &str = "wham/rate-limit-reset-credits";

#[derive(Deserialize)]
pub(super) struct Usage {
    pub plan_type: Option<String>,
    pub rate_limit: Option<Limit>,
    pub code_review_rate_limit: Option<Limit>,
    pub additional_rate_limits: Option<Vec<AdditionalLimit>>,
}
#[derive(Deserialize)]
pub(super) struct AdditionalLimit {
    pub limit_name: Option<String>,
    pub metered_feature: Option<String>,
    pub rate_limit: Option<Limit>,
}
#[derive(Deserialize)]
pub(super) struct Limit {
    pub primary_window: Option<Window>,
    pub secondary_window: Option<Window>,
}
#[derive(Deserialize)]
pub(super) struct Window {
    pub used_percent: Option<f64>,
    pub limit_window_seconds: Option<u64>,
    pub reset_at: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct Credits {
    pub available_count: usize,
    pub credits: Option<Vec<Credit>>,
}
#[derive(Deserialize)]
pub(super) struct Credit {
    pub id: Option<String>,
    pub status: Option<String>,
    pub reset_type: Option<String>,
    pub title: Option<String>,
    pub granted_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub is_supported_by_plan: Option<bool>,
}
#[derive(Deserialize)]
pub(super) struct Redemption {
    pub code: Option<String>,
    pub windows_reset: Option<i64>,
}
#[derive(Deserialize)]
pub(super) struct Model {
    pub slug: Option<String>,
    pub display_name: Option<String>,
    pub visibility: Option<String>,
    pub title: Option<String>,
    pub enabled_tools: Option<Vec<String>>,
}
#[derive(Deserialize)]
struct Catalog {
    models: Option<Vec<Model>>,
}

pub(super) struct AccountApi {
    pub pool: Pool,
    pub http: Client,
    pub base: Url,
}

impl AccountApi {
    async fn request<T: DeserializeOwned>(
        &self,
        index: usize,
        path: &str,
        version: Option<&str>,
        body: Option<Value>,
    ) -> Result<T> {
        let mut target = self.base.join(path)?;
        if let Some(version) = version {
            target
                .query_pairs_mut()
                .append_pair("client_version", version);
        }
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        // The request object is rebuilt on a 401, but its redemption ID is generated once.
        let send = |snapshot: &Snapshot| {
            let mut req = self
                .http
                .request(method.clone(), target.clone())
                .bearer_auth(&snapshot.token)
                .header("ChatGPT-Account-ID", &snapshot.account_id)
                .header("Accept", "application/json")
                .header("Originator", "codex-pass")
                .header("User-Agent", "codex-pass/0.1");
            if let Some(payload) = &body {
                req = req.json(payload);
            }
            req.send()
        };
        let snapshot = self
            .pool
            .ensure_fresh(index)
            .await
            .map_err(anyhow::Error::msg)?;
        let mut response = send(&snapshot).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            drop(response);
            let next = self
                .pool
                .refresh(index, &snapshot.token)
                .await
                .map_err(anyhow::Error::msg)?;
            response = send(&next).await?;
        }
        if !response.status().is_success() {
            bail!(
                "{method} /{path} returned HTTP {}",
                response.status().as_u16()
            );
        }
        let bytes = bounded_body(response, 8 << 20)
            .await
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("read /{path} response"))?;
        serde_json::from_slice(&bytes).with_context(|| format!("decode /{path} response"))
    }

    pub async fn usage(&self, index: usize) -> Result<Usage> {
        self.request(index, "wham/usage", None, None).await
    }
    pub async fn credits(&self, index: usize) -> Result<Credits> {
        self.request(index, CREDITS, None, None).await
    }
    pub async fn redeem(&self, index: usize, id: &str) -> Result<Redemption> {
        if id.is_empty() {
            bail!("the selected reset credit has no ID");
        }
        let body = json!({"credit_id": id, "redeem_request_id": uuid::Uuid::new_v4().to_string()});
        self.request(index, &format!("{CREDITS}/consume"), None, Some(body))
            .await
    }
    pub async fn models(&self, index: usize, version: Option<&str>) -> Result<Vec<Model>> {
        let path = if version.is_some() {
            "codex/models"
        } else {
            "models"
        };
        let catalog: Catalog = self.request(index, path, version, None).await?;
        catalog
            .models
            .ok_or_else(|| anyhow!("model catalog response did not contain a models array"))
    }
}
