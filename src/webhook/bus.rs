//! Async event bus for webhook delivery.

use crate::utils::config::WebHookConfig;
use crate::webhook::client::WebHookClient;
use crate::webhook::event::Event;
use crate::webhook::signature::sign;
use once_cell::sync::OnceCell;
use std::sync::Arc;
use tokio::sync::{
    mpsc::{self, error::TrySendError},
    Mutex,
};

pub static EVENT_BUS: OnceCell<EventBus> = OnceCell::new();
const WEBHOOK_QUEUE_CAPACITY: usize = 128;

#[derive(Clone, Debug)]
pub struct EventBus {
    sender: mpsc::Sender<Event>,
    secret: String,
    server_id: String,
}

impl EventBus {
    pub fn start(cfg: WebHookConfig) -> Self {
        let (sender, receiver) = mpsc::channel(WEBHOOK_QUEUE_CAPACITY);
        let receiver = Arc::new(Mutex::new(receiver));
        let client = WebHookClient::new(cfg.clone());
        let workers = cfg.workers.max(1);

        for worker_id in 0..workers {
            let client = client.clone();
            let receiver = Arc::clone(&receiver);

            tokio::spawn(async move {
                tracing::debug!(worker_id, "webhook worker started");

                loop {
                    let event = {
                        let mut receiver = receiver.lock().await;
                        receiver.recv().await
                    };

                    let Some(event) = event else {
                        tracing::debug!(worker_id, "webhook worker stopped");
                        break;
                    };

                    client.send(event).await;
                }
            });
        }

        let bus = Self {
            sender,
            secret: cfg.secret.clone(),
            server_id: cfg.server_id.clone(),
        };
        let _ = EVENT_BUS.set(bus.clone());
        bus
    }

    pub fn emit(&self, mut event: Event) {
        let signature = sign(
            &self.secret,
            &event.event,
            event.timestamp,
            event.stream_id.as_deref(),
        );
        event = event.with_signature(signature);
        match self.sender.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(event)) => {
                tracing::warn!(
                    event = %event.event,
                    stream_id = ?event.stream_id,
                    "webhook event queue is full, dropping event"
                );
            }
            Err(TrySendError::Closed(event)) => {
                tracing::warn!(
                    event = %event.event,
                    stream_id = ?event.stream_id,
                    "webhook event queue is closed, dropping event"
                );
            }
        }
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }
}
