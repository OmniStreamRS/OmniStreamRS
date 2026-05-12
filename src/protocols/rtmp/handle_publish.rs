use crate::core::registry::StreamRegistry;
use crate::media::{
    get_media_stream_hub, get_or_create_media_stream_hub, maybe_remove_media_stream_hub,
};
use crate::protocols::rtmp::chunk::{send_command_message, send_control_message, OutboundPacket};
use crate::protocols::rtmp::session_control::notify_stream_closed;
use crate::protocols::rtmp::session_state::SessionState;
use crate::protocols::rtmp::streams::{current_online, emit_stream_event};
use crate::protocols::utils::resolve_url::{default_app_name, resolve_stream_id};
use crate::webhook::event::EventData;
use std::net::SocketAddr;
use tokio::sync::mpsc;

pub fn handle_publish_stream(
    session: &mut SessionState,
    message_stream_id: u32,
    stream_name: String,
    publishing_type: String,
    outbound_tx: &mpsc::UnboundedSender<OutboundPacket>,
    peer_addr: Option<SocketAddr>,
) -> anyhow::Result<()> {
    // Publishing stays on the in-memory StreamHub path. Record/append are kept
    // disabled here because this server currently records files out-of-band.
    if message_stream_id == 0 {
        send_command_message::on_status(
            outbound_tx,
            0,
            "error",
            "NetStream.Publish.BadConnection",
            "Publishing requires a valid NetStream.",
        )?;
        return Ok(());
    }

    match publishing_type.to_ascii_lowercase().as_str() {
        "live" => {}
        "record" | "append" => {
            send_command_message::on_status(
                outbound_tx,
                message_stream_id,
                "error",
                "NetStream.Record.NoAccess",
                "Recorded publishing is not supported by this server.",
            )?;
            return Ok(());
        }
        _ => {
            send_command_message::on_status(
                outbound_tx,
                message_stream_id,
                "error",
                "NetStream.Publish.BadName",
                "Unsupported publishing type.",
            )?;
            return Ok(());
        }
    }

    let state = session.streams.entry(message_stream_id).or_default();
    if state.published_stream.is_some() {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "error",
            "NetStream.Publish.BadConnection",
            "A publisher is already active on this NetStream.",
        )?;
        return Ok(());
    }

    let app = default_app_name(session.app.as_deref().unwrap_or("live"));
    let full_stream_id = match resolve_stream_id(app, &stream_name) {
        Some(stream_id) => stream_id,
        None => {
            send_command_message::on_status(
                outbound_tx,
                message_stream_id,
                "error",
                "NetStream.Publish.BadName",
                "Stream name is invalid.",
            )?;
            return Ok(());
        }
    };
    let hub = get_or_create_media_stream_hub(&full_stream_id);
    if !hub.activate_publisher(&full_stream_id, None) {
        send_command_message::on_status(
            outbound_tx,
            message_stream_id,
            "error",
            "NetStream.Publish.BadName",
            "Another publisher is already active for this stream.",
        )?;
        return Ok(());
    }

    StreamRegistry::global().write().publish(
        full_stream_id.clone(),
        peer_addr
            .map(|addr| addr.to_string())
            .unwrap_or_else(|| "rtmp-publisher".to_string()),
    );
    {
        let mut registry = StreamRegistry::global().write();
        registry.update_source_info(&full_stream_id, "rtmp", None, None);
        registry.update_source_transport(&full_stream_id, "tcp");
    }
    state.published_stream = Some(full_stream_id.clone());

    send_control_message::stream_begin(outbound_tx, message_stream_id)?;
    send_command_message::on_status(
        outbound_tx,
        message_stream_id,
        "status",
        "NetStream.Publish.Start",
        "Start publishing.",
    )?;

    emit_stream_event(
        "stream.publish",
        &full_stream_id,
        EventData {
            publisher: peer_addr.map(|addr| addr.to_string()),
            online: Some(current_online(&full_stream_id)),
        },
    );

    Ok(())
}

/// Helper function to unpublish a stream and clean up associated resources.
/// This centralizes unpublish logic used in both close_netstream() and cleanup_session().
pub fn handle_unpublish_stream(stream_id: &str, peer_addr: Option<SocketAddr>) {
    if let Some(hub) = get_media_stream_hub(stream_id) {
        hub.deactivate_publisher();
        maybe_remove_media_stream_hub(stream_id);
    }
    notify_stream_closed(stream_id);
    StreamRegistry::global().write().unpublish(stream_id);
    emit_stream_event(
        "stream.unpublish",
        stream_id,
        EventData {
            publisher: peer_addr.map(|addr| addr.to_string()),
            online: Some(0),
        },
    );
}
