use super::session_state::SessionState;
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};
use utoipa::ToSchema;

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static SESSIONS: Lazy<RwLock<SessionControlRegistry>> =
    Lazy::new(|| RwLock::new(SessionControlRegistry::default()));

#[derive(Default)]
struct SessionControlRegistry {
    sessions: HashMap<u64, mpsc::UnboundedSender<SessionControlCommand>>,
    publishers: HashMap<String, u64>,
    subscribers: HashMap<String, (String, u64)>,
    closed_streams: HashSet<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KickReport {
    pub matched: usize,
    pub message: String,
}

pub(crate) enum SessionControlCommand {
    KickStream {
        stream_id: String,
        include_publisher: bool,
        include_subscribers: bool,
        respond_to: oneshot::Sender<KickReport>,
    },
    KickSubscriber {
        subscriber_id: String,
        respond_to: oneshot::Sender<KickReport>,
    },
    NotifyStreamClosed {
        stream_id: String,
    },
}

pub(crate) fn next_session_id() -> u64 {
    NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn sync_session(
    session_id: u64,
    session: &SessionState,
    sender: mpsc::UnboundedSender<SessionControlCommand>,
) {
    let mut registry = SESSIONS.write();
    registry.sessions.insert(session_id, sender.clone());
    registry
        .publishers
        .retain(|_, owner_session| *owner_session != session_id);
    registry
        .subscribers
        .retain(|_, (_, owner_session)| *owner_session != session_id);

    for state in session.streams.values() {
        if let Some(stream_id) = state.published_stream.as_ref() {
            registry.publishers.insert(stream_id.clone(), session_id);
            registry.closed_streams.remove(stream_id);
        }
        if let (Some(subscriber_id), Some(stream_id)) = (
            state.subscriber_id.as_ref(),
            state.subscribed_stream.as_ref(),
        ) {
            registry
                .subscribers
                .insert(subscriber_id.clone(), (stream_id.clone(), session_id));
            if registry.closed_streams.contains(stream_id) {
                let _ = sender.send(SessionControlCommand::NotifyStreamClosed {
                    stream_id: stream_id.clone(),
                });
            }
        }
    }
}

pub(crate) fn unregister_session(session_id: u64) {
    let mut registry = SESSIONS.write();
    registry.sessions.remove(&session_id);
    registry
        .publishers
        .retain(|_, owner_session| *owner_session != session_id);
    registry
        .subscribers
        .retain(|_, (_, owner_session)| *owner_session != session_id);
}

#[cfg(test)]
pub(crate) fn stream_session_counts(stream_id: &str) -> (bool, usize) {
    let registry = SESSIONS.read();
    let has_publisher = registry.publishers.contains_key(stream_id);
    let subscriber_count = registry
        .subscribers
        .values()
        .filter(|(subscriber_stream_id, _)| subscriber_stream_id == stream_id)
        .count();
    (has_publisher, subscriber_count)
}

pub async fn kick_stream(
    stream_id: String,
    include_publisher: bool,
    include_subscribers: bool,
) -> KickReport {
    let targets = {
        let registry = SESSIONS.read();
        let mut targets = Vec::new();
        if include_publisher {
            if let Some(session_id) = registry.publishers.get(&stream_id) {
                targets.push(*session_id);
            }
        }
        if include_subscribers {
            targets.extend(registry.subscribers.values().filter_map(
                |(subscriber_stream_id, session_id)| {
                    (subscriber_stream_id == &stream_id).then_some(*session_id)
                },
            ));
        }
        targets.sort_unstable();
        targets.dedup();
        targets
            .into_iter()
            .filter_map(|session_id| registry.sessions.get(&session_id).cloned())
            .collect::<Vec<_>>()
    };

    collect_reports(
        targets,
        |respond_to| SessionControlCommand::KickStream {
            stream_id: stream_id.clone(),
            include_publisher,
            include_subscribers,
            respond_to,
        },
        "stream not found",
    )
    .await
}

pub async fn kick_subscriber(subscriber_id: String) -> KickReport {
    let target = {
        let registry = SESSIONS.read();
        registry
            .subscribers
            .get(&subscriber_id)
            .and_then(|(_, session_id)| registry.sessions.get(session_id))
            .cloned()
    };

    let Some(target) = target else {
        return KickReport {
            matched: 0,
            message: "subscriber not found".to_string(),
        };
    };

    collect_reports(
        vec![target],
        |respond_to| SessionControlCommand::KickSubscriber {
            subscriber_id: subscriber_id.clone(),
            respond_to,
        },
        "subscriber not found",
    )
    .await
}

pub(crate) fn notify_stream_closed(stream_id: &str) {
    let targets = {
        let mut registry = SESSIONS.write();
        registry.closed_streams.insert(stream_id.to_string());
        registry
            .subscribers
            .values()
            .filter_map(|(subscriber_stream_id, session_id)| {
                (subscriber_stream_id == stream_id)
                    .then(|| registry.sessions.get(session_id).cloned())
                    .flatten()
            })
            .collect::<Vec<_>>()
    };

    for target in targets {
        let _ = target.send(SessionControlCommand::NotifyStreamClosed {
            stream_id: stream_id.to_string(),
        });
    }
}

async fn collect_reports<F>(
    targets: Vec<mpsc::UnboundedSender<SessionControlCommand>>,
    command: F,
    not_found_message: &str,
) -> KickReport
where
    F: Fn(oneshot::Sender<KickReport>) -> SessionControlCommand,
{
    if targets.is_empty() {
        return KickReport {
            matched: 0,
            message: not_found_message.to_string(),
        };
    }

    let mut receivers = Vec::with_capacity(targets.len());
    for target in targets {
        let (tx, rx) = oneshot::channel();
        if target.send(command(tx)).is_err() {
            continue;
        }
        receivers.push(rx);
    }

    let mut matched = 0usize;
    for rx in receivers {
        if let Ok(report) = rx.await {
            matched += report.matched;
        }
    }

    KickReport {
        matched,
        message: if matched > 0 {
            "kick command delivered".to_string()
        } else {
            not_found_message.to_string()
        },
    }
}
