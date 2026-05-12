//! Async HTTP client for webhook delivery.

use crate::utils::config::WebHookConfig;
use crate::webhook::event::Event;
use reqwest::Client;
use std::time::Duration;
use tokio::time::sleep;

const RETRY_BACKOFF_BASE_MS: u64 = 200;
const RETRY_BACKOFF_MAX_MS: u64 = 5_000;

#[derive(Clone)]
pub struct WebHookClient {
    client: Client,
    cfg: WebHookConfig,
}

impl WebHookClient {
    pub fn new(cfg: WebHookConfig) -> Self {
        let client = Client::builder()
            .timeout(std::time::Duration::from_millis(cfg.timeout_ms))
            .build()
            .expect("failed to construct reqwest client");

        Self { client, cfg }
    }

    pub async fn send(&self, event: Event) {
        if !self.cfg.enable {
            return;
        }

        let Ok(body) = serde_json::to_string(&event) else {
            tracing::warn!("failed to serialize webhook event");
            return;
        };

        for endpoint in &self.cfg.endpoints {
            let mut request = self
                .client
                .post(&endpoint.url)
                .body(body.clone())
                .header("Content-Type", "application/json");

            for (key, value) in &endpoint.headers {
                request = request.header(key, value);
            }

            let mut delivered = false;
            for attempt in 0..=self.cfg.max_retry {
                let Some(cloned) = request.try_clone() else {
                    tracing::warn!(url = %endpoint.url, "webhook request could not be cloned");
                    break;
                };

                match cloned.send().await {
                    Ok(response) if response.status().is_success() => {
                        tracing::debug!(
                            url = %endpoint.url,
                            attempt,
                            "webhook delivery succeeded"
                        );
                        delivered = true;
                        break;
                    }
                    Ok(response) => {
                        tracing::warn!(
                            url = %endpoint.url,
                            attempt,
                            status = %response.status(),
                            "webhook delivery returned non-success status"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(
                            url = %endpoint.url,
                            attempt,
                            error = %error,
                            "webhook delivery failed"
                        );
                    }
                }

                if attempt < self.cfg.max_retry {
                    let backoff = retry_backoff(attempt);
                    tracing::debug!(
                        url = %endpoint.url,
                        attempt,
                        backoff_ms = backoff.as_millis(),
                        "webhook delivery retry scheduled"
                    );
                    sleep(backoff).await;
                }
            }

            if !delivered {
                tracing::warn!(
                    url = %endpoint.url,
                    attempts = u16::from(self.cfg.max_retry) + 1,
                    "webhook delivery exhausted retries"
                );
            }
        }
    }
}

fn retry_backoff(attempt: u8) -> Duration {
    let multiplier = 1_u64 << u32::from(attempt.min(8));
    Duration::from_millis((RETRY_BACKOFF_BASE_MS * multiplier).min(RETRY_BACKOFF_MAX_MS))
}
