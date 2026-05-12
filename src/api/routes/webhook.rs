use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};
use utoipa::ToSchema;

use crate::{
    api::response::ApiResponse,
    utils::config::WebHookConfig,
    webhook::{
        event::{Event, EventData},
        signature::sign,
    },
};

#[derive(Debug, Clone)]
pub struct WebhookApiConfig {
    pub config: WebHookConfig,
}

#[derive(Debug, Clone)]
pub(crate) struct WebhookApiState {
    config: WebHookConfig,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookEndpointInfo {
    pub url: String,
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookConfigInfo {
    pub enabled: bool,
    pub server_id: String,
    pub timeout_ms: u64,
    pub max_retry: u8,
    pub workers: usize,
    pub endpoint_count: usize,
    pub endpoints: Vec<WebhookEndpointInfo>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct WebhookTestRequest {
    #[schema(example = "stream.publish")]
    pub event: Option<String>,
    #[schema(example = "live/test")]
    pub stream_id: Option<String>,
    #[schema(example = "rtmp-publisher")]
    pub publisher: Option<String>,
    #[schema(example = 1)]
    pub online: Option<usize>,
    #[schema(example = "https://example.com/webhook")]
    pub endpoint_url: Option<String>,
    #[schema(example = true)]
    pub use_configured_endpoints: Option<bool>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookDeliveryResult {
    pub url: String,
    pub success: bool,
    pub status: Option<u16>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WebhookTestResult {
    pub event: Event,
    pub deliveries: Vec<WebhookDeliveryResult>,
}

pub fn router(config: WebhookApiConfig) -> Router {
    Router::new()
        .route("/webhook/config", get(handle_webhook_config))
        .route("/webhook/test", post(handle_webhook_test))
        .with_state(Arc::new(WebhookApiState {
            config: config.config,
        }))
}

#[utoipa::path(
    get,
    path = "/api/webhook/config",
    tag = "webhook",
    responses(
        (status = 200, description = "Webhook 配置信息", body = ApiResponse<WebhookConfigInfo>)
    )
)]
pub async fn handle_webhook_config(
    State(state): State<Arc<WebhookApiState>>,
) -> ApiResponse<WebhookConfigInfo> {
    ApiResponse::success(WebhookConfigInfo {
        enabled: state.config.enable,
        server_id: state.config.server_id.clone(),
        timeout_ms: state.config.timeout_ms,
        max_retry: state.config.max_retry,
        workers: state.config.workers,
        endpoint_count: state.config.endpoints.len(),
        endpoints: state
            .config
            .endpoints
            .iter()
            .map(|endpoint| WebhookEndpointInfo {
                url: endpoint.url.clone(),
                headers: endpoint.headers.clone(),
            })
            .collect(),
    })
}

#[utoipa::path(
    post,
    path = "/api/webhook/test",
    tag = "webhook",
    request_body = WebhookTestRequest,
    responses(
        (status = 200, description = "Webhook 测试投递结果", body = ApiResponse<WebhookTestResult>),
        (status = 400, description = "未提供测试 endpoint", body = ApiResponse<WebhookTestResult>)
    )
)]
pub async fn handle_webhook_test(
    State(state): State<Arc<WebhookApiState>>,
    Json(request): Json<WebhookTestRequest>,
) -> ApiResponse<WebhookTestResult> {
    let mut event = Event::new(
        request.event.as_deref().unwrap_or("webhook.test"),
        &state.config.server_id,
    )
    .with_data(EventData {
        publisher: request.publisher,
        online: request.online,
    });
    if let Some(stream_id) = request
        .stream_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        event = event.with_stream(stream_id.trim());
    }
    let signature = sign(
        &state.config.secret,
        &event.event,
        event.timestamp,
        event.stream_id.as_deref(),
    );
    event = event.with_signature(signature);

    let mut endpoints = Vec::new();
    if request.use_configured_endpoints.unwrap_or(true) {
        endpoints.extend(
            state
                .config
                .endpoints
                .iter()
                .map(|endpoint| (endpoint.url.clone(), endpoint.headers.clone())),
        );
    }
    if let Some(url) = request
        .endpoint_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        endpoints.push((url.to_string(), HashMap::new()));
    }

    if endpoints.is_empty() {
        return ApiResponse::error(400, "endpoint_url or configured endpoints is required");
    }

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(state.config.timeout_ms))
        .build()
    {
        Ok(client) => client,
        Err(error) => return ApiResponse::error(500, format!("build http client failed: {error}")),
    };
    let body = match serde_json::to_string(&event) {
        Ok(body) => body,
        Err(error) => return ApiResponse::error(500, format!("serialize event failed: {error}")),
    };

    let mut deliveries = Vec::new();
    for (url, headers) in endpoints {
        let mut request_builder = client
            .post(&url)
            .body(body.clone())
            .header("Content-Type", "application/json");
        for (key, value) in headers {
            request_builder = request_builder.header(key, value);
        }
        match request_builder.send().await {
            Ok(response) => {
                let status = response.status();
                deliveries.push(WebhookDeliveryResult {
                    url,
                    success: status.is_success(),
                    status: Some(status.as_u16()),
                    error: None,
                });
            }
            Err(error) => deliveries.push(WebhookDeliveryResult {
                url,
                success: false,
                status: None,
                error: Some(error.to_string()),
            }),
        }
    }

    ApiResponse::success(WebhookTestResult { event, deliveries })
}
