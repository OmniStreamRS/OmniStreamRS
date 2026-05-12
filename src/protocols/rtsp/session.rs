use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;
use tracing::{info, trace, warn};

use super::media_clock::RtpMediaClock;
use crate::core::registry::{RtcpReceptionInfo, StreamRegistry, SubscriberInfo};
use crate::media::transcode::{self, TranscodeKey, TranscodeRequest};
use crate::media::{
    get_media_stream_hub, get_or_create_media_stream_hub, get_or_create_rtp_stream_hub,
    get_rtp_stream_hub, maybe_remove_media_stream_hub, maybe_remove_rtp_stream_hub, EncodedFrame,
    MediaCodec, MediaEvent, MediaStreamHub, RtpEvent, RtpLivePacket, RtpStreamDescriptor,
    RtpStreamHub, RtpTrackDescriptor, StreamDescriptor,
};
use crate::protocols::rtsp::request::{read_message, RtspMessage, RtspRequest};
use crate::protocols::rtsp::rtcp::{self, RtcpPacketKind};
use crate::protocols::rtsp::rtp::{
    packetize_frame, parse_rtp_packet, send_frame, RtpDepacketizer, RtpTrackState,
};
use crate::protocols::rtsp::sdp::{
    build_sdp, format_npt_range, parse_announce_sdp, supported_tracks, RtspTrack,
};
use crate::protocols::rtsp::transport::{
    client_ports, interleaved_channel, transport_preference_from_uri, RtspTransportPreference,
};
use crate::protocols::rtsp::uri::{
    aggregate_content_base, setup_uri_tail, stream_id_from_uri, track_id_from_uri,
    transcode_request_from_uri,
};
use crate::protocols::rtsp::vod::{
    find_rtsp_vod_source, parse_range_header, parse_scale_header, probe_vod_descriptor,
    spawn_demux_task,
};
use crate::protocols::utils::play_query;
use crate::protocols::vod::vod_source::VodSource;
use crate::utils::config::RtspConfig;

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_RTP_SEED: AtomicU32 = AtomicU32::new(0x1357_2468);
const TRANSCODE_DESCRIPTOR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Debug)]
struct SetupTrack {
    transport: SetupTransport,
    state: RtpTrackState,
    depacketizer: RtpDepacketizer,
}

#[derive(Debug, Clone)]
enum SetupTransport {
    Tcp {
        channel: u8,
    },
    Udp {
        rtp_socket: Arc<UdpSocket>,
        rtcp_socket: Arc<UdpSocket>,
        rtp_peer: SocketAddr,
        rtcp_peer: SocketAddr,
        server_rtp_port: u16,
        server_rtcp_port: u16,
        rtcp_stats: Arc<RtcpSenderStats>,
    },
}

#[derive(Debug)]
struct RtcpSenderStats {
    ssrc: AtomicU32,
    last_rtp_timestamp: AtomicU32,
    packets_sent: AtomicU32,
    octets_sent: AtomicU32,
}

impl RtcpSenderStats {
    fn new(ssrc: u32) -> Self {
        Self {
            ssrc: AtomicU32::new(ssrc),
            last_rtp_timestamp: AtomicU32::new(0),
            packets_sent: AtomicU32::new(0),
            octets_sent: AtomicU32::new(0),
        }
    }

    fn observe_rtp(&self, ssrc: u32, timestamp: u32, octets: usize) {
        self.ssrc.store(ssrc, Ordering::Relaxed);
        self.last_rtp_timestamp.store(timestamp, Ordering::Relaxed);
        self.packets_sent.fetch_add(1, Ordering::Relaxed);
        self.octets_sent
            .fetch_add(octets.min(u32::MAX as usize) as u32, Ordering::Relaxed);
    }
}

pub async fn handle_rtsp_client(socket: TcpStream, config: Arc<RtspConfig>) -> anyhow::Result<()> {
    let peer_addr = socket.peer_addr().ok();
    let (read_half, write_half) = socket.into_split();
    let writer = Arc::new(Mutex::new(write_half));
    let mut session = RtspSession::new(peer_addr, writer, config);
    session.run(read_half).await
}

struct RtspSession {
    id: String,
    peer_addr: Option<SocketAddr>,
    writer: Arc<Mutex<OwnedWriteHalf>>,
    config: Arc<RtspConfig>,
    stream_id: Option<String>,
    descriptor: Option<StreamDescriptor>,
    tracks: Vec<RtspTrack>,
    setup_tracks: HashMap<u8, SetupTrack>,
    subscriber_id: Option<String>,
    play_task: Option<JoinHandle<()>>,
    publishing: bool,
    raw_publishing: bool,
    transport_preference: Option<RtspTransportPreference>,
    requested_video_codec: Option<String>,
    requested_audio_codec: Option<String>,
    playback_media_hub: Option<Arc<MediaStreamHub>>,
    playback_transcode_key: Option<TranscodeKey>,
    vod_source: Option<VodSource>,
    vod_playhead_ms: u32,
    vod_wall_started_at: Option<tokio::time::Instant>,
    vod_playback_rate: f64,
    media_clock: RtpMediaClock,
}

impl RtspSession {
    fn new(
        peer_addr: Option<SocketAddr>,
        writer: Arc<Mutex<OwnedWriteHalf>>,
        config: Arc<RtspConfig>,
    ) -> Self {
        let id = format!("{:016x}", NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed));
        Self {
            id,
            peer_addr,
            writer,
            config,
            stream_id: None,
            descriptor: None,
            tracks: Vec::new(),
            setup_tracks: HashMap::new(),
            subscriber_id: None,
            play_task: None,
            publishing: false,
            raw_publishing: false,
            transport_preference: None,
            requested_video_codec: None,
            requested_audio_codec: None,
            playback_media_hub: None,
            playback_transcode_key: None,
            vod_source: None,
            vod_playhead_ms: 0,
            vod_wall_started_at: None,
            vod_playback_rate: 1.0,
            media_clock: RtpMediaClock::default(),
        }
    }

    async fn run(&mut self, read_half: OwnedReadHalf) -> anyhow::Result<()> {
        let mut reader = BufReader::new(read_half);
        loop {
            let message = match read_message(&mut reader).await {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(error) => {
                    warn!(%error, "failed to read RTSP message");
                    break;
                }
            };

            match message {
                RtspMessage::Request(request) => {
                    trace!(method = %request.method, uri = %request.uri, "RTSP request");
                    let close = self.handle_request(request).await?;
                    if close {
                        break;
                    }
                }
                RtspMessage::Interleaved { channel, payload } => {
                    self.handle_interleaved(channel, &payload).await?;
                }
            }
        }

        self.abort_play_task();
        if self.publishing {
            self.stop_publishing();
        } else if let Some(stream_id) = self.stream_id.as_deref() {
            StreamRegistry::global()
                .write()
                .unsubscribe(stream_id, self.subscriber_id.as_deref());
        }
        info!(peer_addr = ?self.peer_addr, "RTSP connection closed");
        Ok(())
    }

    async fn handle_request(&mut self, request: RtspRequest) -> anyhow::Result<bool> {
        match request.method.as_str() {
            "OPTIONS" => {
                self.send_response(
                    request.cseq(),
                    200,
                    "OK",
                    &[(
                        "Public",
                        "OPTIONS, ANNOUNCE, DESCRIBE, SETUP, RECORD, PLAY, PAUSE, TEARDOWN",
                    )],
                    None,
                )
                .await?;
            }
            "ANNOUNCE" => self.handle_announce(&request).await?,
            "DESCRIBE" => self.handle_describe(&request).await?,
            "SETUP" => self.handle_setup(&request).await?,
            "RECORD" => self.handle_record(&request).await?,
            "PLAY" => self.handle_play(&request).await?,
            "PAUSE" => {
                self.handle_pause(&request).await?;
            }
            "TEARDOWN" => {
                self.stop_playback();
                self.send_response(request.cseq(), 200, "OK", &[], None)
                    .await?;
                return Ok(true);
            }
            _ => {
                self.send_response(request.cseq(), 405, "Method Not Allowed", &[], None)
                    .await?;
            }
        }
        Ok(false)
    }

    async fn handle_pause(&mut self, request: &RtspRequest) -> anyhow::Result<()> {
        if self.vod_source.is_some() && !self.config.vod.allow_pause {
            self.send_response(
                request.cseq(),
                455,
                "Method Not Valid In This State",
                &[],
                None,
            )
            .await?;
            return Ok(());
        }
        self.update_vod_playhead_from_wall_clock();
        self.stop_playback();
        self.send_response(request.cseq(), 200, "OK", &[], None)
            .await
    }

    async fn handle_announce(&mut self, request: &RtspRequest) -> anyhow::Result<()> {
        let Some(stream_id) = stream_id_from_uri(&request.uri) else {
            self.send_response(request.cseq(), 400, "Bad Request", &[], None)
                .await?;
            return Ok(());
        };
        let Ok(sdp) = std::str::from_utf8(&request.body) else {
            self.send_response(request.cseq(), 400, "Bad Request", &[], None)
                .await?;
            return Ok(());
        };
        let Some((descriptor, tracks)) = parse_announce_sdp(&stream_id, sdp) else {
            self.send_response(request.cseq(), 415, "Unsupported Media Type", &[], None)
                .await?;
            return Ok(());
        };

        let hub = get_or_create_media_stream_hub(&stream_id);
        if !hub.activate_publisher(&stream_id, Some(descriptor.clone())) {
            self.send_response(request.cseq(), 409, "Conflict", &[], None)
                .await?;
            return Ok(());
        }

        let publisher = self
            .peer_addr
            .map(|addr| addr.to_string())
            .unwrap_or_else(|| "rtsp-publisher".to_string());
        {
            let media_info = registry_media_info(&descriptor);
            let mut registry = StreamRegistry::global().write();
            registry.register_live(stream_id.clone(), publisher, "rtsp");
            registry.update_media_info(&stream_id, media_info);
            registry.update_source_info(
                &stream_id,
                "rtsp",
                descriptor.video().map(|track| codec_name(track.codec)),
                descriptor.audio().map(|track| codec_name(track.codec)),
            );
            registry.update_source_transport(&stream_id, "tcp");
        }

        self.stream_id = Some(stream_id);
        self.descriptor = Some(descriptor);
        self.tracks = tracks;
        self.publishing = true;
        self.media_clock = RtpMediaClock::default();
        self.send_response(request.cseq(), 200, "OK", &[], None)
            .await
    }

    async fn handle_describe(&mut self, request: &RtspRequest) -> anyhow::Result<()> {
        self.transport_preference = transport_preference_from_uri(&request.uri);
        let transcode_request = transcode_request_from_uri(&request.uri).unwrap_or_default();
        let requested_video_codec = transcode_request.video_codec.clone();
        let requested_audio_codec = transcode_request.audio_codec.clone();
        let Some(stream_id) = stream_id_from_uri(&request.uri) else {
            self.send_response(request.cseq(), 400, "Bad Request", &[], None)
                .await?;
            return Ok(());
        };
        let Some(hub) = get_media_stream_hub(&stream_id).filter(|hub| hub.is_published()) else {
            if let Some(source) = self.resolve_vod_source(&stream_id) {
                let descriptor = match probe_vod_descriptor(&source) {
                    Ok(descriptor) => descriptor,
                    Err(error) => {
                        warn!(%error, stream_id = %stream_id, "failed to probe RTSP VOD source");
                        self.send_response(
                            request.cseq(),
                            415,
                            "Unsupported Media Type",
                            &[],
                            None,
                        )
                        .await?;
                        return Ok(());
                    }
                };
                if transcode::request_needs_transcode(&descriptor, &transcode_request) {
                    self.send_response(request.cseq(), 415, "Unsupported Media Type", &[], None)
                        .await?;
                    return Ok(());
                }
                let content_base = aggregate_content_base(&request.uri);
                let Some((sdp, tracks)) =
                    build_sdp(&descriptor, &content_base, source.duration_ms)
                else {
                    self.send_response(request.cseq(), 415, "Unsupported Media Type", &[], None)
                        .await?;
                    return Ok(());
                };
                {
                    let mut registry = StreamRegistry::global().write();
                    registry.register_vod(
                        source.stream_id.clone(),
                        source.path.to_string_lossy().to_string(),
                        source.duration_ms,
                        "rtsp",
                    );
                    registry.update_media_info(
                        &source.stream_id,
                        source
                            .media_info
                            .clone()
                            .unwrap_or_else(|| registry_media_info(&descriptor)),
                    );
                    registry.update_source_info(
                        &source.stream_id,
                        "file",
                        descriptor.video().map(|track| codec_name(track.codec)),
                        descriptor.audio().map(|track| codec_name(track.codec)),
                    );
                }

                self.stream_id = Some(source.stream_id.clone());
                self.descriptor = Some(descriptor);
                self.tracks = tracks;
                self.requested_video_codec = requested_video_codec;
                self.requested_audio_codec = requested_audio_codec;
                self.playback_media_hub = None;
                self.set_playback_transcode_key(None);
                self.vod_source = Some(source);
                self.vod_playhead_ms = 0;
                self.vod_wall_started_at = None;
                self.send_response(
                    request.cseq(),
                    200,
                    "OK",
                    &[
                        ("Content-Type", "application/sdp"),
                        ("Content-Base", content_base.as_str()),
                    ],
                    Some(sdp.as_bytes()),
                )
                .await?;
                return Ok(());
            }
            self.send_response(request.cseq(), 404, "Not Found", &[], None)
                .await?;
            return Ok(());
        };
        let Some(source_descriptor) = hub.descriptor() else {
            self.send_response(request.cseq(), 404, "Not Found", &[], None)
                .await?;
            return Ok(());
        };
        let (descriptor, playback_media_hub, playback_transcode_key) =
            if !transcode::request_needs_transcode(&source_descriptor, &transcode_request) {
                (source_descriptor, None, None)
            } else {
                if !transcode_request.is_rtsp_supported_target() {
                    self.send_response(request.cseq(), 415, "Unsupported Media Type", &[], None)
                        .await?;
                    return Ok(());
                }
                match prepare_transcoded_playback(&stream_id, transcode_request).await {
                    Ok((descriptor, hub, key)) => (descriptor, Some(hub), Some(key)),
                    Err(error) => {
                        warn!(%error, stream_id = %stream_id, "failed to prepare RTSP transcode");
                        self.send_response(request.cseq(), 503, "Service Unavailable", &[], None)
                            .await?;
                        return Ok(());
                    }
                }
            };

        let content_base = aggregate_content_base(&request.uri);
        let Some((sdp, tracks)) = build_sdp(&descriptor, &content_base, None) else {
            if let Some(key) = playback_transcode_key.as_ref() {
                transcode::release_transcoded_stream(key);
            }
            self.send_response(request.cseq(), 415, "Unsupported Media Type", &[], None)
                .await?;
            return Ok(());
        };

        self.stream_id = Some(stream_id);
        self.descriptor = Some(descriptor);
        self.tracks = tracks;
        self.requested_video_codec = requested_video_codec;
        self.requested_audio_codec = requested_audio_codec;
        self.playback_media_hub = playback_media_hub;
        self.set_playback_transcode_key(playback_transcode_key);
        self.send_response(
            request.cseq(),
            200,
            "OK",
            &[
                ("Content-Type", "application/sdp"),
                ("Content-Base", content_base.as_str()),
            ],
            Some(sdp.as_bytes()),
        )
        .await
    }

    async fn handle_setup(&mut self, request: &RtspRequest) -> anyhow::Result<()> {
        self.ensure_descriptor_for_uri(&request.uri).await?;
        if self.tracks.is_empty() {
            self.send_response(request.cseq(), 454, "Session Not Found", &[], None)
                .await?;
            return Ok(());
        }

        let Some(track) = self.track_for_setup_uri(&request.uri) else {
            self.send_response(request.cseq(), 400, "Bad Request", &[], None)
                .await?;
            return Ok(());
        };
        let preference = transport_preference_from_uri(&request.uri).or(self.transport_preference);
        let Some(transport) = self
            .setup_transport(request.header("transport"), preference)
            .await?
        else {
            self.send_response(request.cseq(), 461, "Unsupported Transport", &[], None)
                .await?;
            return Ok(());
        };
        let transport_header = transport.response_header(self.publishing);

        let seed = NEXT_RTP_SEED.fetch_add(0x10001, Ordering::Relaxed);
        let state = RtpTrackState::new(track, seed);
        if let SetupTransport::Udp { rtcp_stats, .. } = &transport {
            rtcp_stats.ssrc.store(state.ssrc(), Ordering::Relaxed);
        }
        self.setup_tracks.insert(
            state.track.track_id,
            SetupTrack {
                transport,
                state,
                depacketizer: RtpDepacketizer::default(),
            },
        );
        self.send_response(
            request.cseq(),
            200,
            "OK",
            &[
                ("Transport", transport_header.as_str()),
                ("Session", self.id.as_str()),
            ],
            None,
        )
        .await
    }

    async fn handle_record(&mut self, request: &RtspRequest) -> anyhow::Result<()> {
        if !self.publishing || self.setup_tracks.is_empty() {
            self.send_response(
                request.cseq(),
                455,
                "Method Not Valid In This State",
                &[],
                None,
            )
            .await?;
            return Ok(());
        }
        if let Some(stream_id) = self.stream_id.as_deref() {
            let raw_hub = get_or_create_rtp_stream_hub(stream_id);
            if raw_hub.activate_publisher(
                stream_id,
                rtp_descriptor_from_tracks(stream_id, &self.tracks),
            ) {
                self.raw_publishing = true;
            }
            StreamRegistry::global()
                .write()
                .update_source_transport(stream_id, self.active_transport_label());
        }
        self.send_response(
            request.cseq(),
            200,
            "OK",
            &[("Session", self.id.as_str()), ("Range", "npt=0.000-")],
            None,
        )
        .await
    }

    async fn handle_play(&mut self, request: &RtspRequest) -> anyhow::Result<()> {
        let Some(stream_id) = self
            .stream_id
            .clone()
            .or_else(|| stream_id_from_uri(&request.uri))
        else {
            self.send_response(request.cseq(), 400, "Bad Request", &[], None)
                .await?;
            return Ok(());
        };
        let raw_hub = get_rtp_stream_hub(&stream_id).filter(|hub| hub.is_published());
        let media_hub = get_media_stream_hub(&stream_id).filter(|hub| hub.is_published());
        let vod_source = self
            .vod_source
            .clone()
            .or_else(|| self.resolve_vod_source(&stream_id));
        if self.playback_media_hub.is_none()
            && raw_hub.is_none()
            && media_hub.is_none()
            && vod_source.is_none()
        {
            self.send_response(request.cseq(), 404, "Not Found", &[], None)
                .await?;
            return Ok(());
        };
        self.ensure_descriptor_for_uri(&request.uri).await?;
        let transcode_request = transcode_request_from_uri(&request.uri).unwrap_or_default();
        if !transcode_request.is_empty() {
            self.requested_video_codec = transcode_request.video_codec.clone();
            self.requested_audio_codec = transcode_request.audio_codec.clone();
        }
        if vod_source.is_none() && self.playback_media_hub.is_none() {
            let Some(source_descriptor) = media_hub.as_ref().and_then(|hub| hub.descriptor())
            else {
                self.send_response(request.cseq(), 404, "Not Found", &[], None)
                    .await?;
                return Ok(());
            };
            if transcode::request_needs_transcode(&source_descriptor, &transcode_request) {
                if !transcode_request.is_rtsp_supported_target() {
                    self.send_response(request.cseq(), 415, "Unsupported Media Type", &[], None)
                        .await?;
                    return Ok(());
                }
                match prepare_transcoded_playback(&stream_id, transcode_request).await {
                    Ok((descriptor, hub, key)) => {
                        let Some((_, tracks)) = build_sdp(
                            &descriptor,
                            &aggregate_content_base(&request.uri),
                            None,
                        )
                        else {
                            transcode::release_transcoded_stream(&key);
                            self.send_response(
                                request.cseq(),
                                415,
                                "Unsupported Media Type",
                                &[],
                                None,
                            )
                            .await?;
                            return Ok(());
                        };
                        self.descriptor = Some(descriptor);
                        self.tracks = tracks;
                        self.playback_media_hub = Some(hub);
                        self.set_playback_transcode_key(Some(key));
                    }
                    Err(error) => {
                        warn!(%error, stream_id = %stream_id, "failed to prepare RTSP transcode");
                        self.send_response(request.cseq(), 503, "Service Unavailable", &[], None)
                            .await?;
                        return Ok(());
                    }
                }
            }
        }
        if self.setup_tracks.is_empty() {
            self.send_response(
                request.cseq(),
                455,
                "Method Not Valid In This State",
                &[],
                None,
            )
            .await?;
            return Ok(());
        }
        if vod_source.is_some() {
            self.reset_setup_track_states();
        }

        self.update_vod_playhead_from_wall_clock();
        self.stop_playback();
        let playback_stream_id = vod_source
            .as_ref()
            .map(|source| source.stream_id.clone())
            .unwrap_or_else(|| stream_id.clone());
        if let Some(source) = vod_source.clone() {
            let mut registry = StreamRegistry::global().write();
            registry.register_vod(
                source.stream_id.clone(),
                source.path.to_string_lossy().to_string(),
                source.duration_ms,
                "rtsp",
            );
            if let Some(descriptor) = self.descriptor.as_ref() {
                registry.update_media_info(
                    &source.stream_id,
                    source
                        .media_info
                        .clone()
                        .unwrap_or_else(|| registry_media_info(descriptor)),
                );
                registry.update_source_info(
                    &source.stream_id,
                    "file",
                    descriptor.video().map(|track| codec_name(track.codec)),
                    descriptor.audio().map(|track| codec_name(track.codec)),
                );
            }
        }
        let (vod_start_ms, vod_duration_ms, vod_scale) = if vod_source.is_some() {
            if request.header("range").is_some() && !self.config.vod.allow_seek {
                self.send_response(
                    request.cseq(),
                    455,
                    "Method Not Valid In This State",
                    &[],
                    None,
                )
                .await?;
                return Ok(());
            }
            let (range_start_ms, range_duration_ms) = match request.header("range") {
                Some(range) => {
                    let Some(parsed) = parse_range_header(Some(range)) else {
                        self.send_response(request.cseq(), 457, "Invalid Range", &[], None)
                            .await?;
                        return Ok(());
                    };
                    parsed
                }
                None => (self.vod_playhead_ms, None),
            };
            let scale = parse_scale_header(request.header("scale"));
            (range_start_ms, range_duration_ms, scale)
        } else {
            (0, None, 1.0)
        };
        let subscriber = SubscriberInfo::new("rtsp", &playback_stream_id, None, 0, self.peer_addr)
            .with_transport(self.active_transport_label())
            .with_requested_codecs(
                self.requested_video_codec.clone(),
                self.requested_audio_codec.clone(),
            );
        self.subscriber_id = StreamRegistry::global()
            .write()
            .subscribe(&playback_stream_id, subscriber);
        let range_header = if let Some(source) = vod_source.as_ref() {
            format_npt_range(
                vod_start_ms,
                vod_duration_ms.or_else(|| {
                    source
                        .duration_ms
                        .map(|duration| duration.saturating_sub(vod_start_ms))
                }),
            )
        } else {
            format_npt_range(0, None)
        };
        let rtp_info_header = if vod_source.is_some() {
            Some(build_rtp_info_header(
                &self.setup_tracks,
                &aggregate_content_base(&request.uri),
            ))
        } else {
            None
        };

        let mut headers = vec![("Session", self.id.as_str()), ("Range", range_header.as_str())];
        if let Some(rtp_info) = rtp_info_header.as_deref() {
            headers.push(("RTP-Info", rtp_info));
        }

        self.send_response(request.cseq(), 200, "OK", &headers, None).await?;

        if let Some(source) = vod_source {
            self.vod_source = Some(source.clone());
            self.vod_playhead_ms = vod_start_ms;
            self.vod_wall_started_at = Some(tokio::time::Instant::now());
            self.vod_playback_rate = vod_scale;
            self.spawn_vod_playback(
                playback_stream_id,
                source,
                vod_start_ms,
                vod_duration_ms,
                vod_scale,
            );
        } else if let Some(hub) = self.playback_media_hub.clone() {
            self.spawn_playback(playback_stream_id, hub);
        } else if let Some(raw_hub) = raw_hub {
            self.spawn_raw_playback(playback_stream_id, raw_hub);
        } else if let Some(media_hub) = media_hub {
            self.spawn_playback(playback_stream_id, media_hub);
        }
        Ok(())
    }

    async fn ensure_descriptor_for_uri(&mut self, uri: &str) -> anyhow::Result<()> {
        if self.descriptor.is_some() && !self.tracks.is_empty() {
            return Ok(());
        }
        let Some(stream_id) = stream_id_from_uri(uri) else {
            return Ok(());
        };
        let Some(hub) = get_media_stream_hub(&stream_id).filter(|hub| hub.is_published()) else {
            if let Some(source) = self.resolve_vod_source(&stream_id) {
                let Ok(descriptor) = probe_vod_descriptor(&source) else {
                    return Ok(());
                };
                self.tracks = supported_tracks(&descriptor);
                self.descriptor = Some(descriptor);
                self.stream_id = Some(source.stream_id.clone());
                self.vod_source = Some(source);
                self.vod_playhead_ms = 0;
                self.vod_wall_started_at = None;
            }
            return Ok(());
        };
        if let Some(descriptor) = hub.descriptor() {
            self.tracks = supported_tracks(&descriptor);
            self.descriptor = Some(descriptor);
            self.stream_id = Some(stream_id);
        }
        Ok(())
    }

    fn resolve_vod_source(&self, stream_id: &str) -> Option<VodSource> {
        find_rtsp_vod_source(&self.config.vod, stream_id)
    }

    fn reset_setup_track_states(&mut self) {
        for setup in self.setup_tracks.values_mut() {
            let track = setup.state.track.clone();
            let seed = NEXT_RTP_SEED.fetch_add(0x10001, Ordering::Relaxed);
            setup.state = RtpTrackState::new(track, seed);
            if let SetupTransport::Udp { rtcp_stats, .. } = &setup.transport {
                rtcp_stats.ssrc.store(setup.state.ssrc(), Ordering::Relaxed);
            }
        }
    }

    fn spawn_vod_playback(
        &mut self,
        stream_id: String,
        source: VodSource,
        start_ms: u32,
        duration_ms: Option<u32>,
        playback_rate: f64,
    ) {
        let Some(descriptor) = self.descriptor.clone() else {
            return;
        };
        let writer = Arc::clone(&self.writer);
        let mut setup_tracks = self
            .setup_tracks
            .iter()
            .map(|(track_id, setup)| (*track_id, (setup.transport.clone(), setup.state.clone())))
            .collect::<HashMap<_, _>>();
        let subscriber_id = self.subscriber_id.clone();
        let rtcp_cname = format!("omnistreamrs-{}", self.id);
        let (tx, mut rx) = mpsc::channel(128);
        let demux_task = spawn_demux_task(source, tx, start_ms, duration_ms);

        self.play_task = Some(tokio::spawn(async move {
            let started_at = tokio::time::Instant::now();
            let mut rtcp_interval = tokio::time::interval(rtcp::RTCP_REPORT_INTERVAL);
            loop {
                tokio::select! {
                    _ = rtcp_interval.tick() => {
                        send_rtcp_reports_for_encoded_tracks(
                            &setup_tracks,
                            &rtcp_cname,
                            &stream_id,
                            subscriber_id.as_deref(),
                        ).await;
                    }
                    frame = rx.recv() => {
                        let Some(frame) = frame else {
                            break;
                        };
                        let target_ms = (frame.pts_ms as f64 / playback_rate).max(0.0) as u64;
                        let target = std::time::Duration::from_millis(target_ms);
                        let elapsed = started_at.elapsed();
                        if target > elapsed {
                            tokio::time::sleep(target - elapsed).await;
                        }
                        if send_encoded_frame(
                            &writer,
                            &descriptor,
                            &mut setup_tracks,
                            &stream_id,
                            subscriber_id.as_deref(),
                            &frame,
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            demux_task.abort();
        }));
    }

    fn spawn_playback(&mut self, stream_id: String, hub: Arc<MediaStreamHub>) {
        let writer = Arc::clone(&self.writer);
        let mut receiver = hub.subscribe();
        let snapshot = hub.snapshot();
        let mut current_descriptor = snapshot
            .descriptor
            .clone()
            .or_else(|| self.descriptor.clone());
        let mut setup_tracks = self
            .setup_tracks
            .iter()
            .map(|(track_id, setup)| (*track_id, (setup.transport.clone(), setup.state.clone())))
            .collect::<HashMap<_, _>>();
        let subscriber_id = self.subscriber_id.clone();
        let rtcp_cname = format!("omnistreamrs-{}", self.id);

        self.play_task = Some(tokio::spawn(async move {
            if let Some(descriptor) = current_descriptor.as_ref() {
                for frame in snapshot.frames {
                    if send_encoded_frame(
                        &writer,
                        descriptor,
                        &mut setup_tracks,
                        &stream_id,
                        subscriber_id.as_deref(),
                        &frame,
                    )
                    .await
                    .is_err()
                    {
                        return;
                    }
                }
            }

            let mut rtcp_interval = tokio::time::interval(rtcp::RTCP_REPORT_INTERVAL);
            loop {
                tokio::select! {
                    _ = rtcp_interval.tick() => {
                        send_rtcp_reports_for_encoded_tracks(
                            &setup_tracks,
                            &rtcp_cname,
                            &stream_id,
                            subscriber_id.as_deref(),
                        ).await;
                    }
                    event = receiver.recv() => {
                        match event {
                            Ok(MediaEvent::Descriptor(descriptor)) => current_descriptor = Some(descriptor),
                            Ok(MediaEvent::Frame(frame)) => {
                                let Some(descriptor) = current_descriptor.as_ref() else {
                                    continue;
                                };
                                if send_encoded_frame(
                                    &writer,
                                    descriptor,
                                    &mut setup_tracks,
                                    &stream_id,
                                    subscriber_id.as_deref(),
                                    &frame,
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(MediaEvent::Closed) => break,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }));
    }

    fn spawn_raw_playback(&mut self, stream_id: String, hub: Arc<RtpStreamHub>) {
        let writer = Arc::clone(&self.writer);
        let mut receiver = hub.subscribe();
        let snapshot = hub.snapshot();
        let setup_tracks = self
            .setup_tracks
            .iter()
            .map(|(track_id, setup)| (*track_id, setup.transport.clone()))
            .collect::<HashMap<_, _>>();
        let subscriber_id = self.subscriber_id.clone();
        let rtcp_cname = format!("omnistreamrs-{}", self.id);

        self.play_task = Some(tokio::spawn(async move {
            let mut raw_sequences = HashMap::new();
            for packet in snapshot.packets {
                if !should_forward_raw_packet(&mut raw_sequences, &packet) {
                    continue;
                }
                if send_raw_rtp_packet(
                    &writer,
                    &setup_tracks,
                    &stream_id,
                    subscriber_id.as_deref(),
                    &packet,
                )
                .await
                .is_err()
                {
                    return;
                }
            }

            let mut rtcp_interval = tokio::time::interval(rtcp::RTCP_REPORT_INTERVAL);
            loop {
                tokio::select! {
                    _ = rtcp_interval.tick() => {
                        send_rtcp_reports_for_raw_tracks(
                            &setup_tracks,
                            &rtcp_cname,
                            &stream_id,
                            subscriber_id.as_deref(),
                        ).await;
                    }
                    event = receiver.recv() => {
                        match event {
                            Ok(RtpEvent::Packet(packet)) => {
                                if !should_forward_raw_packet(&mut raw_sequences, &packet) {
                                    continue;
                                }
                                if send_raw_rtp_packet(
                                    &writer,
                                    &setup_tracks,
                                    &stream_id,
                                    subscriber_id.as_deref(),
                                    &packet,
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(RtpEvent::Descriptor(_)) => continue,
                            Ok(RtpEvent::Closed) => break,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }));
    }

    fn abort_play_task(&mut self) {
        if let Some(task) = self.play_task.take() {
            task.abort();
        }
    }

    fn stop_playback(&mut self) {
        self.abort_play_task();
        self.playback_media_hub = None;
        self.set_playback_transcode_key(None);
        self.vod_wall_started_at = None;
    }

    fn update_vod_playhead_from_wall_clock(&mut self) {
        let Some(started_at) = self.vod_wall_started_at else {
            return;
        };
        if self.vod_source.is_none() {
            return;
        }
        let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0 * self.vod_playback_rate;
        let next = self
            .vod_playhead_ms
            .saturating_add(elapsed_ms.round().min(u32::MAX as f64) as u32);
        self.vod_playhead_ms = self
            .vod_source
            .as_ref()
            .and_then(|source| source.duration_ms)
            .map(|duration| next.min(duration))
            .unwrap_or(next);
    }

    fn set_playback_transcode_key(&mut self, next: Option<TranscodeKey>) {
        if self.playback_transcode_key == next {
            if let Some(key) = next.as_ref() {
                transcode::release_transcoded_stream(key);
            }
            return;
        }
        if let Some(key) = self.playback_transcode_key.take() {
            transcode::release_transcoded_stream(&key);
        }
        self.playback_transcode_key = next;
    }

    async fn handle_interleaved(&mut self, channel: u8, payload: &[u8]) -> anyhow::Result<()> {
        if !self.publishing {
            return Ok(());
        }
        let Some(stream_id) = self.stream_id.as_deref() else {
            return Ok(());
        };
        let Some(track_setup) =
            self.setup_tracks
                .values_mut()
                .find(|setup| match setup.transport {
                    SetupTransport::Tcp {
                        channel: setup_channel,
                    } => setup_channel == channel,
                    SetupTransport::Udp { .. } => false,
                })
        else {
            return Ok(());
        };
        let track_id = track_setup.state.track.track_id;
        if let Some(raw_hub) = get_rtp_stream_hub(stream_id).filter(|hub| hub.is_published()) {
            raw_hub.ingest(RtpLivePacket {
                track_id,
                packet: Arc::new(payload.to_vec()),
            });
        }
        let Some(packet) = parse_rtp_packet(payload) else {
            return Ok(());
        };
        let frames = track_setup
            .depacketizer
            .push(&track_setup.state.track, packet);
        if frames.is_empty() {
            return Ok(());
        }
        StreamRegistry::global()
            .write()
            .add_publisher_bytes(stream_id, payload.len() as u64);
        let hub = get_or_create_media_stream_hub(stream_id);
        for frame in frames {
            hub.ingest(self.media_clock.normalize(frame));
        }
        Ok(())
    }

    fn stop_publishing(&mut self) {
        let Some(stream_id) = self.stream_id.as_deref() else {
            return;
        };
        if let Some(hub) = get_media_stream_hub(stream_id) {
            hub.deactivate_publisher();
            maybe_remove_media_stream_hub(stream_id);
        }
        if self.raw_publishing {
            if let Some(raw_hub) = get_rtp_stream_hub(stream_id) {
                raw_hub.deactivate_publisher();
                maybe_remove_rtp_stream_hub(stream_id);
            }
        }
        StreamRegistry::global().write().unpublish(stream_id);
        self.publishing = false;
        self.raw_publishing = false;
    }

    fn active_transport_label(&self) -> &'static str {
        if self
            .setup_tracks
            .values()
            .any(|setup| setup.transport.is_udp())
        {
            "udp"
        } else {
            "tcp"
        }
    }

    fn track_for_setup_uri(&self, uri: &str) -> Option<RtspTrack> {
        if let Some(track_id) = track_id_from_uri(uri) {
            return self
                .tracks
                .iter()
                .find(|track| track.track_id == track_id)
                .cloned();
        }

        let tail = setup_uri_tail(uri)?;
        self.tracks
            .iter()
            .find(|track| {
                track.control == tail
                    || track.control.rsplit('/').next() == Some(tail.as_str())
                    || tail.ends_with(&track.control)
            })
            .cloned()
    }

    async fn setup_transport(
        &self,
        transport: Option<&str>,
        preference: Option<RtspTransportPreference>,
    ) -> anyhow::Result<Option<SetupTransport>> {
        let Some(transport) = transport else {
            return Ok(None);
        };
        let lower = transport.to_ascii_lowercase();
        if lower.contains("rtp/avp/tcp") {
            if preference == Some(RtspTransportPreference::Udp) {
                return Ok(None);
            }
            let channel = interleaved_channel(Some(transport)).unwrap_or(0);
            return Ok(Some(SetupTransport::Tcp { channel }));
        }
        if preference == Some(RtspTransportPreference::Tcp) {
            return Ok(None);
        }
        if self.publishing || !lower.contains("rtp/avp") {
            return Ok(None);
        }
        let Some((client_rtp_port, client_rtcp_port)) = client_ports(transport) else {
            return Ok(None);
        };
        let peer_ip = self
            .peer_addr
            .map(|addr| addr.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let rtp_peer = SocketAddr::new(peer_ip, client_rtp_port);
        let rtcp_peer = SocketAddr::new(peer_ip, client_rtcp_port);
        let (rtp_socket, rtcp_socket) = bind_udp_rtp_rtcp_pair().await?;
        let server_rtp_port = rtp_socket.local_addr()?.port();
        let server_rtcp_port = rtcp_socket.local_addr()?.port();
        Ok(Some(SetupTransport::Udp {
            rtp_socket: Arc::new(rtp_socket),
            rtcp_socket: Arc::new(rtcp_socket),
            rtp_peer,
            rtcp_peer,
            server_rtp_port,
            server_rtcp_port,
            rtcp_stats: Arc::new(RtcpSenderStats::new(0)),
        }))
    }

    async fn send_response(
        &self,
        cseq: Option<&str>,
        status: u16,
        reason: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> anyhow::Result<()> {
        let mut writer = self.writer.lock().await;
        write_response(&mut *writer, cseq, status, reason, headers, body).await
    }
}

fn registry_media_info(descriptor: &StreamDescriptor) -> crate::core::registry::MediaInfo {
    let video = descriptor.video();
    let audio = descriptor.audio();
    crate::core::registry::MediaInfo {
        video_codec: video
            .map(|track| codec_name(track.codec))
            .unwrap_or_else(|| "unknown".to_string()),
        audio_codec: audio
            .map(|track| codec_name(track.codec))
            .unwrap_or_else(|| "unknown".to_string()),
        audio_sample_rate: audio.map(|track| track.clock_rate).unwrap_or(0),
        audio_channels: audio.and_then(|track| track.channels).unwrap_or(0),
        width: video.and_then(|track| track.width).unwrap_or_default(),
        height: video.and_then(|track| track.height).unwrap_or_default(),
        fps: video.and_then(|track| track.fps).unwrap_or_default(),
        video_bitrate: video.and_then(|track| track.bitrate).unwrap_or_default(),
        audio_bitrate: audio.and_then(|track| track.bitrate).unwrap_or_default(),
        gop: 0,
    }
}

fn rtp_descriptor_from_tracks(stream_id: &str, tracks: &[RtspTrack]) -> RtpStreamDescriptor {
    RtpStreamDescriptor {
        stream_id: stream_id.to_string(),
        tracks: tracks
            .iter()
            .map(|track| RtpTrackDescriptor {
                track_id: track.track_id,
                kind: track.kind,
                codec: track.codec,
                payload_type: track.payload_type,
                clock_rate: track.clock_rate,
                channels: track.channels,
                control: track.control.clone(),
            })
            .collect(),
    }
}

fn codec_name(codec: MediaCodec) -> String {
    match codec {
        MediaCodec::Avc | MediaCodec::H264 => "AVC/H.264",
        MediaCodec::Aac => "AAC",
        MediaCodec::Hevc => "HEVC/H.265",
        MediaCodec::Opus => "OPUS",
        MediaCodec::Av1 => "AV1",
        MediaCodec::Vp9 => "VP9",
        MediaCodec::SorensonH263 => "Sorenson H.263",
        MediaCodec::ScreenVideo | MediaCodec::ScreenVideoV2 => "ScreenVideo",
        MediaCodec::VP6 | MediaCodec::VP6Alpha => "VP6",
        MediaCodec::LinearPcm => "Linear PCM",
        MediaCodec::Adpcm => "ADPCM",
        MediaCodec::Mp3 => "MP3",
    }
    .to_string()
}

async fn bind_udp_rtp_rtcp_pair() -> anyhow::Result<(UdpSocket, UdpSocket)> {
    for _ in 0..32 {
        let rtp = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).await?;
        let rtp_port = rtp.local_addr()?.port();
        if rtp_port % 2 != 0 {
            continue;
        }
        let Some(rtcp_port) = rtp_port.checked_add(1) else {
            continue;
        };
        match UdpSocket::bind(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            rtcp_port,
        ))
        .await
        {
            Ok(rtcp) => return Ok((rtp, rtcp)),
            Err(_) => continue,
        }
    }
    anyhow::bail!("failed to bind adjacent UDP RTP/RTCP ports")
}

async fn prepare_transcoded_playback(
    stream_id: &str,
    request: TranscodeRequest,
) -> anyhow::Result<(StreamDescriptor, Arc<MediaStreamHub>, TranscodeKey)> {
    let requested_video_codec = request.video_codec.clone();
    let requested_audio_codec = request.audio_codec.clone();
    let stream = transcode::get_or_create_transcoded_stream(stream_id, request)?;
    let descriptor =
        transcode::wait_for_descriptor(&stream.hub, TRANSCODE_DESCRIPTOR_TIMEOUT).await?;
    if !descriptor_matches_requested_codecs(
        &descriptor,
        requested_video_codec.as_deref(),
        requested_audio_codec.as_deref(),
    ) {
        anyhow::bail!("transcoded descriptor does not satisfy requested codecs");
    }
    Ok((descriptor, stream.hub, stream.key))
}

fn descriptor_matches_requested_codecs(
    descriptor: &StreamDescriptor,
    video_codec: Option<&str>,
    audio_codec: Option<&str>,
) -> bool {
    video_codec.is_none_or(|codec| {
        descriptor
            .video()
            .is_some_and(|track| play_query::codec_matches(track.codec, codec))
    }) && audio_codec.is_none_or(|codec| {
        descriptor
            .audio()
            .is_some_and(|track| play_query::codec_matches(track.codec, codec))
    })
}

async fn send_encoded_frame(
    writer: &Arc<Mutex<OwnedWriteHalf>>,
    descriptor: &StreamDescriptor,
    setup_tracks: &mut HashMap<u8, (SetupTransport, RtpTrackState)>,
    stream_id: &str,
    subscriber_id: Option<&str>,
    frame: &EncodedFrame,
) -> anyhow::Result<()> {
    let Some((transport, state)) = setup_tracks.get_mut(&frame.track_id) else {
        return Ok(());
    };
    let written = match transport {
        SetupTransport::Tcp { channel } => {
            let mut writer = writer.lock().await;
            send_frame(&mut *writer, descriptor, state, frame, *channel).await?
        }
        SetupTransport::Udp {
            rtp_socket,
            rtp_peer,
            rtcp_stats,
            ..
        } => {
            let packets = packetize_frame(descriptor, state, frame)?;
            let mut written = 0;
            for packet in packets {
                if let Some((ssrc, timestamp)) = rtp_sender_fields(&packet) {
                    rtcp_stats.observe_rtp(ssrc, timestamp, packet.len());
                } else {
                    rtcp_stats.observe_rtp(state.ssrc(), 0, packet.len());
                }
                written += rtp_socket.send_to(&packet, *rtp_peer).await? as u64;
            }
            written
        }
    };
    StreamRegistry::global()
        .write()
        .add_subscriber_bytes(stream_id, subscriber_id, written);
    Ok(())
}

async fn send_raw_rtp_packet(
    writer: &Arc<Mutex<OwnedWriteHalf>>,
    setup_tracks: &HashMap<u8, SetupTransport>,
    stream_id: &str,
    subscriber_id: Option<&str>,
    packet: &RtpLivePacket,
) -> anyhow::Result<()> {
    let Some(transport) = setup_tracks.get(&packet.track_id) else {
        return Ok(());
    };
    let written = match transport {
        SetupTransport::Tcp { channel } => {
            let mut framed = Vec::with_capacity(packet.packet.len() + 4);
            framed.push(b'$');
            framed.push(*channel);
            framed.extend_from_slice(&(packet.packet.len() as u16).to_be_bytes());
            framed.extend_from_slice(packet.packet.as_slice());
            let mut writer = writer.lock().await;
            writer.write_all(&framed).await?;
            framed.len() as u64
        }
        SetupTransport::Udp {
            rtp_socket,
            rtp_peer,
            rtcp_stats,
            ..
        } => {
            if let Some((ssrc, timestamp)) = rtp_sender_fields(packet.packet.as_slice()) {
                rtcp_stats.observe_rtp(ssrc, timestamp, packet.packet.len());
            }
            rtp_socket
                .send_to(packet.packet.as_slice(), *rtp_peer)
                .await? as u64
        }
    };
    StreamRegistry::global()
        .write()
        .add_subscriber_bytes(stream_id, subscriber_id, written);
    Ok(())
}

fn should_forward_raw_packet(
    last_sequences: &mut HashMap<u8, u16>,
    packet: &RtpLivePacket,
) -> bool {
    let Some(sequence) = rtp_sequence_number(packet.packet.as_slice()) else {
        return true;
    };
    match last_sequences.get(&packet.track_id).copied() {
        Some(last) if !rtp_sequence_is_newer(sequence, last) => false,
        _ => {
            last_sequences.insert(packet.track_id, sequence);
            true
        }
    }
}

fn rtp_sequence_is_newer(sequence: u16, last_sequence: u16) -> bool {
    let delta = sequence.wrapping_sub(last_sequence);
    delta != 0 && delta < 0x8000
}

fn rtp_sequence_number(packet: &[u8]) -> Option<u16> {
    if packet.len() < 4 || packet[0] >> 6 != 2 {
        return None;
    }
    Some(u16::from_be_bytes([packet[2], packet[3]]))
}

async fn send_rtcp_reports_for_encoded_tracks(
    setup_tracks: &HashMap<u8, (SetupTransport, RtpTrackState)>,
    cname: &str,
    stream_id: &str,
    subscriber_id: Option<&str>,
) {
    for (transport, _) in setup_tracks.values() {
        send_rtcp_report(transport, cname, stream_id, subscriber_id).await;
    }
}

async fn send_rtcp_reports_for_raw_tracks(
    setup_tracks: &HashMap<u8, SetupTransport>,
    cname: &str,
    stream_id: &str,
    subscriber_id: Option<&str>,
) {
    for transport in setup_tracks.values() {
        send_rtcp_report(transport, cname, stream_id, subscriber_id).await;
    }
}

async fn send_rtcp_report(
    transport: &SetupTransport,
    cname: &str,
    stream_id: &str,
    subscriber_id: Option<&str>,
) {
    let SetupTransport::Udp {
        rtcp_socket,
        rtcp_peer,
        rtcp_stats,
        ..
    } = transport
    else {
        return;
    };
    let ssrc = rtcp_stats.ssrc.load(Ordering::Relaxed);
    if ssrc == 0 {
        drain_rtcp_socket(rtcp_socket, stream_id, subscriber_id).await;
        return;
    }
    let packet = rtcp::compound_sender_report_sdes(
        ssrc,
        rtcp_stats.last_rtp_timestamp.load(Ordering::Relaxed),
        rtcp_stats.packets_sent.load(Ordering::Relaxed),
        rtcp_stats.octets_sent.load(Ordering::Relaxed),
        cname,
    );
    if let Err(error) = rtcp_socket.send_to(&packet, *rtcp_peer).await {
        trace!(%error, peer = %rtcp_peer, "failed to send RTCP sender report");
    }
    drain_rtcp_socket(rtcp_socket, stream_id, subscriber_id).await;
}

async fn drain_rtcp_socket(socket: &UdpSocket, stream_id: &str, subscriber_id: Option<&str>) {
    let mut buffer = [0u8; 1500];
    loop {
        match socket.try_recv_from(&mut buffer) {
            Ok((len, peer)) => {
                let packet = &buffer[..len];
                let now_compact_ntp = rtcp::compact_ntp_now();
                for block in rtcp::report_blocks(packet) {
                    let rtt_ms = rtcp::rtt_ms(now_compact_ntp, block.lsr, block.dlsr);
                    StreamRegistry::global().write().update_subscriber_rtcp(
                        stream_id,
                        subscriber_id,
                        RtcpReceptionInfo {
                            fraction_lost: block.fraction_lost,
                            cumulative_lost: block.cumulative_lost,
                            jitter: block.jitter,
                            lsr: block.lsr,
                            dlsr: block.dlsr,
                            rtt_ms,
                        },
                    );
                    trace!(
                        %peer,
                        ssrc = block.ssrc,
                        fraction_lost = block.fraction_lost,
                        cumulative_lost = block.cumulative_lost,
                        jitter = block.jitter,
                        rtt_ms = ?rtt_ms,
                        "received RTCP reception report block"
                    );
                }
                for kind in rtcp::packet_kinds(packet) {
                    match kind {
                        RtcpPacketKind::ReceiverReport => {
                            trace!(%peer, "received RTCP receiver report");
                        }
                        RtcpPacketKind::PictureLossIndication => {
                            trace!(%peer, "received RTCP picture loss indication");
                        }
                        RtcpPacketKind::Bye => {
                            trace!(%peer, "received RTCP bye");
                        }
                        _ => {}
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => {
                trace!(%error, "failed to receive RTCP packet");
                break;
            }
        }
    }
}

fn rtp_sender_fields(packet: &[u8]) -> Option<(u32, u32)> {
    if packet.len() < 12 || packet[0] >> 6 != 2 {
        return None;
    }
    let timestamp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    let ssrc = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
    Some((ssrc, timestamp))
}

async fn write_response<W>(
    writer: &mut W,
    cseq: Option<&str>,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let body = body.unwrap_or_default();
    let mut response = format!("RTSP/1.0 {status} {reason}\r\n");
    if let Some(cseq) = cseq {
        response.push_str(&format!("CSeq: {cseq}\r\n"));
    }
    response.push_str("Server: OmniStreamRS\r\n");
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    writer.write_all(response.as_bytes()).await?;
    if !body.is_empty() {
        writer.write_all(body).await?;
    }
    Ok(())
}

fn build_rtp_info_header(
    setup_tracks: &HashMap<u8, SetupTrack>,
    content_base: &str,
) -> String {
    let mut parts = setup_tracks.values().collect::<Vec<_>>();
    parts.sort_by_key(|setup| setup.state.track.track_id);
    let mut entries = Vec::new();
    for setup in parts {
        let url = format!(
            "{}/trackID={}",
            content_base.trim_end_matches('/'),
            setup.state.track.track_id
        );
        entries.push(format!(
            "url={url};seq={};rtptime=0",
            setup.state.initial_seq(),
        ));
    }
    entries.join(",")
}

impl SetupTransport {
    fn is_udp(&self) -> bool {
        matches!(self, SetupTransport::Udp { .. })
    }

    fn response_header(&self, publishing: bool) -> String {
        match self {
            SetupTransport::Tcp { channel } => format!(
                "RTP/AVP/TCP;unicast;interleaved={}-{}{}",
                channel,
                channel.saturating_add(1),
                if publishing { ";mode=record" } else { "" }
            ),
            SetupTransport::Udp {
                rtp_peer,
                rtcp_peer,
                server_rtp_port,
                server_rtcp_port,
                ..
            } => format!(
                "RTP/AVP/UDP;unicast;client_port={}-{};server_port={}-{}",
                rtp_peer.port(),
                rtcp_peer.port(),
                server_rtp_port,
                server_rtcp_port
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_rtp_info_header, descriptor_matches_requested_codecs, rtp_sequence_is_newer,
        rtp_sequence_number, SetupTrack, SetupTransport,
    };
    use crate::media::{
        MediaCodec, StreamDescriptor, TrackDescriptor, TrackKind, AUDIO_TRACK_ID, VIDEO_TRACK_ID,
    };
    use crate::protocols::rtsp::rtp::RtpTrackState;
    use crate::protocols::rtsp::sdp::RtspTrack;
    use std::collections::HashMap;

    #[test]
    fn compares_rtp_sequences_with_wraparound() {
        assert!(rtp_sequence_is_newer(101, 100));
        assert!(!rtp_sequence_is_newer(100, 100));
        assert!(!rtp_sequence_is_newer(99, 100));
        assert!(rtp_sequence_is_newer(0, u16::MAX));
        assert!(!rtp_sequence_is_newer(u16::MAX, 0));
    }

    #[test]
    fn parses_rtp_sequence_number() {
        let packet = [0x80, 96, 0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 2];
        assert_eq!(rtp_sequence_number(&packet), Some(0x1234));
        assert_eq!(rtp_sequence_number(&[0x00, 96, 0x12, 0x34]), None);
    }

    #[test]
    fn validates_requested_codecs_against_descriptor() {
        let descriptor = StreamDescriptor {
            stream_id: "live/test".to_string(),
            tracks: vec![
                TrackDescriptor {
                    track_id: VIDEO_TRACK_ID,
                    kind: TrackKind::Video,
                    codec: MediaCodec::Avc,
                    clock_rate: 90_000,
                    channels: None,
                    width: None,
                    height: None,
                    fps: None,
                    bitrate: None,
                    decoder_config: Vec::new(),
                },
                TrackDescriptor {
                    track_id: AUDIO_TRACK_ID,
                    kind: TrackKind::Audio,
                    codec: MediaCodec::Aac,
                    clock_rate: 44_100,
                    channels: Some(2),
                    width: None,
                    height: None,
                    fps: None,
                    bitrate: None,
                    decoder_config: Vec::new(),
                },
            ],
            ..StreamDescriptor::default()
        };

        assert!(descriptor_matches_requested_codecs(
            &descriptor,
            Some("h264"),
            Some("aac")
        ));
        assert!(!descriptor_matches_requested_codecs(
            &descriptor,
            Some("h265"),
            Some("aac")
        ));
    }

    #[test]
    fn builds_rtp_info_header_for_vod() {
        let track = RtspTrack {
            track_id: 0,
            kind: TrackKind::Video,
            codec: MediaCodec::Avc,
            payload_type: 96,
            clock_rate: 90_000,
            channels: None,
            control: "trackID=0".to_string(),
        };
        let state = RtpTrackState::new(track, 100);
        let setup_track = SetupTrack {
            transport: SetupTransport::Tcp { channel: 0 },
            state,
            depacketizer: Default::default(),
        };
        let mut setup_tracks = HashMap::new();
        setup_tracks.insert(0, setup_track);
        let header = build_rtp_info_header(&setup_tracks, "rtsp://127.0.0.1:8554/record/test/");
        assert!(header.contains("url=rtsp://127.0.0.1:8554/record/test/trackID=0"));
        assert!(header.contains("seq="));
        assert!(header.contains("rtptime=0"));
    }
}
