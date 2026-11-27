mod view;

use super::{OverviewSettings, finish, page, quota::RedeemResult};
use axum::{
    Extension, Json,
    extract::rejection::JsonRejection,
    http::{HeaderMap, StatusCode, Uri, header, uri::Authority},
    response::{IntoResponse, Response},
};
use chrono::Local;
use serde::{Deserialize, Serialize};

pub(super) async fn show(Extension(settings): Extension<OverviewSettings>) -> Response {
    let accounts = match settings.quota {
        Some(source) => source.dashboard().await,
        None => Vec::new(),
    };
    let mut html = page::header("quota-reset");
    view::render(&mut html, &accounts, Local::now());
    html.push_str(r#"<script defer src="/quota-reset.js"></script>"#);
    finish(StatusCode::OK, html)
}

pub(super) async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("quota_reset/actions.js"),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirmation {
    token: String,
}

#[derive(Serialize)]
pub(super) struct Receipt {
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows_reset: Option<i64>,
}

fn same_origin_action(headers: &HeaderMap, uri: &Uri) -> bool {
    if headers.get("x-quota-action").is_none_or(|v| v != "1") {
        return false;
    }
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") || url.origin().ascii_serialization() != origin {
        return false;
    }
    // The browser sets Fetch Metadata before a reverse proxy can rewrite Host.
    if let Some(site) = headers.get("sec-fetch-site") {
        return site == "same-origin";
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<Authority>().ok());
    uri.authority()
        .or(host.as_ref())
        .and_then(|host| reqwest::Url::parse(&format!("{}://{host}", url.scheme())).ok())
        .is_some_and(|public_url| public_url.origin() == url.origin())
}

pub(super) async fn redeem(
    Extension(settings): Extension<OverviewSettings>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Json<Confirmation>, JsonRejection>,
) -> (StatusCode, Json<Receipt>) {
    let reply = |status, code, windows_reset| {
        (
            status,
            Json(Receipt {
                code,
                windows_reset,
            }),
        )
    };
    if !same_origin_action(&headers, &uri) {
        return reply(StatusCode::FORBIDDEN, "forbidden", None);
    }
    let Ok(Json(confirmation)) = body else {
        return reply(StatusCode::BAD_REQUEST, "invalid_request", None);
    };
    let Some(source) = settings.quota else {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "unavailable", None);
    };
    match source.redeem(&confirmation.token).await {
        RedeemResult::Reset(windows) => reply(StatusCode::OK, "reset", windows),
        RedeemResult::AlreadyRedeemed => reply(StatusCode::OK, "already_redeemed", None),
        RedeemResult::NothingToReset => reply(StatusCode::CONFLICT, "nothing_to_reset", None),
        RedeemResult::Unavailable => reply(StatusCode::CONFLICT, "unavailable", None),
        RedeemResult::InvalidTicket => reply(StatusCode::CONFLICT, "invalid_ticket", None),
        RedeemResult::LookupFailed => reply(StatusCode::BAD_GATEWAY, "lookup_failed", None),
        RedeemResult::Uncertain => reply(StatusCode::BAD_GATEWAY, "uncertain", None),
    }
}

#[cfg(test)]
mod tests;
