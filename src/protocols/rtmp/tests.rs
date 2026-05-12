use super::chunk;
use crate::protocols::rtmp::amf0::{parse_command_message, Amf0Value, Command};
use crate::protocols::rtmp::chunk::{OutboundPacket, MSG_COMMAND_AMF0};
use crate::protocols::rtmp::server::RtmpServer;
use crate::protocols::rtmp::session_control::{kick_stream, stream_session_counts};
use std::collections::HashMap;
use std::net::TcpListener as StdTcpListener;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command as TokioCommand;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Duration};

fn encode_payload(values: &[Amf0Value]) -> Vec<u8> {
    crate::protocols::rtmp::amf0::encode_values(values)
}

#[test]
fn parse_connect_command() {
    let payload = encode_payload(&[
        Amf0Value::String("connect".into()),
        Amf0Value::Number(1.0),
        Amf0Value::Object(HashMap::from([(
            "app".into(),
            Amf0Value::String("live".into()),
        )])),
    ]);
    assert_eq!(
        parse_command_message(MSG_COMMAND_AMF0, &payload),
        Some(Command::Connect {
            transaction_id: 1.0,
            app: "live".into(),
        })
    );
}

#[test]
fn parse_publish_command() {
    let payload = encode_payload(&[
        Amf0Value::String("publish".into()),
        Amf0Value::Number(5.0),
        Amf0Value::Null,
        Amf0Value::String("main".into()),
        Amf0Value::String("live".into()),
    ]);
    assert_eq!(
        parse_command_message(MSG_COMMAND_AMF0, &payload),
        Some(Command::Publish {
            transaction_id: 5.0,
            stream_name: "main".into(),
            stream_query: None,
            publishing_type: "live".into(),
        })
    );
}

#[test]
fn parse_play_command() {
    let payload = encode_payload(&[
        Amf0Value::String("play".into()),
        Amf0Value::Number(8.0),
        Amf0Value::Null,
        Amf0Value::String("main".into()),
    ]);
    assert_eq!(
        parse_command_message(MSG_COMMAND_AMF0, &payload),
        Some(Command::Play {
            transaction_id: 8.0,
            stream_name: "main".into(),
            stream_query: None,
            start: None,
            duration: None,
            reset: None,
        })
    );
}

#[test]
fn parse_optional_commands() {
    let payload = encode_payload(&[
        Amf0Value::String("receiveAudio".into()),
        Amf0Value::Number(7.0),
        Amf0Value::Null,
        Amf0Value::Boolean(false),
    ]);
    assert_eq!(
        parse_command_message(MSG_COMMAND_AMF0, &payload),
        Some(Command::ReceiveAudio { enabled: false })
    );
}

#[test]
fn parse_delete_stream_command() {
    let payload = encode_payload(&[
        Amf0Value::String("deleteStream".into()),
        Amf0Value::Number(0.0),
        Amf0Value::Null,
        Amf0Value::Number(3.0),
    ]);
    assert_eq!(
        parse_command_message(MSG_COMMAND_AMF0, &payload),
        Some(Command::DeleteStream { stream_id: Some(3) })
    );
}

#[test]
fn parse_pause_command() {
    let payload = encode_payload(&[
        Amf0Value::String("pause".into()),
        Amf0Value::Number(0.0),
        Amf0Value::Null,
        Amf0Value::Boolean(true),
        Amf0Value::Number(2500.0),
    ]);
    assert_eq!(
        parse_command_message(MSG_COMMAND_AMF0, &payload),
        Some(Command::Pause {
            pause: true,
            position_ms: 2500,
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_live_publish_and_play() {
    let port = {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    };

    let server = tokio::spawn(async move {
        let _ = RtmpServer::start(port).await;
    });

    sleep(Duration::from_millis(100)).await;

    let stream = format!("main-{port}");
    let mut publisher = connect_test_client(port).await;
    send_connect(&publisher.tx, "live");
    send_create_stream(&publisher.tx);
    send_publish(&publisher.tx, 1, &stream);
    wait_for_on_status(&mut publisher, b"NetStream.Publish.Start").await;

    let mut player = connect_test_client(port).await;
    send_connect(&player.tx, "live");
    send_create_stream(&player.tx);
    send_play(&player.tx, 1, &stream);

    wait_for_on_status(&mut player, b"NetStream.Play.Start").await;

    send_video(
        &publisher.tx,
        1,
        42,
        vec![0x17, 0x01, 0x00, 0x00, 0x00, 0xAA, 0xBB, 0xCC],
    );

    let video = wait_for_video(&mut player).await;
    assert_eq!(video.timestamp, 42);
    assert_eq!(
        video.payload,
        vec![0x17, 0x01, 0x00, 0x00, 0x00, 0xAA, 0xBB, 0xCC]
    );

    publisher.writer.abort();
    player.writer.abort();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_kick_stream_disconnects_publisher_and_player() {
    let port = {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    };

    let server = tokio::spawn(async move {
        let _ = RtmpServer::start(port).await;
    });

    sleep(Duration::from_millis(100)).await;

    let stream = format!("kick-{port}");
    let full_stream_id = format!("live/{stream}");
    let mut publisher = connect_test_client(port).await;
    send_connect(&publisher.tx, "live");
    send_create_stream(&publisher.tx);
    send_publish(&publisher.tx, 1, &stream);
    wait_for_on_status(&mut publisher, b"NetStream.Publish.Start").await;

    let mut player = connect_test_client(port).await;
    send_connect(&player.tx, "live");
    send_create_stream(&player.tx);
    send_play(&player.tx, 1, &stream);
    wait_for_on_status(&mut player, b"NetStream.Play.Start").await;
    wait_for_session_control_stream(&full_stream_id, true, 1).await;

    let report = kick_stream(full_stream_id, true, true).await;
    assert!(
        report.matched >= 1,
        "kick command should match at least one active RTMP session"
    );

    wait_for_disconnect(&mut publisher).await;
    wait_for_disconnect(&mut player).await;

    publisher.writer.abort();
    player.writer.abort();
    server.abort();
}

async fn wait_for_session_control_stream(
    stream_id: &str,
    expect_publisher: bool,
    expect_subscribers: usize,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (has_publisher, subscriber_count) = stream_session_counts(stream_id);
        if (!expect_publisher || has_publisher) && subscriber_count >= expect_subscribers {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session control registry did not observe {stream_id}: publisher={has_publisher}, subscribers={subscriber_count}"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_receive_video_toggle_replays_snapshot() {
    let port = {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    };

    let server = tokio::spawn(async move {
        let _ = RtmpServer::start(port).await;
    });

    sleep(Duration::from_millis(100)).await;

    let stream = format!("toggle-{port}");
    let mut publisher = connect_test_client(port).await;
    send_connect(&publisher.tx, "live");
    send_create_stream(&publisher.tx);
    send_publish(&publisher.tx, 1, &stream);
    wait_for_on_status(&mut publisher, b"NetStream.Publish.Start").await;

    let mut player = connect_test_client(port).await;
    send_connect(&player.tx, "live");
    send_create_stream(&player.tx);
    send_play(&player.tx, 1, &stream);

    wait_for_on_status(&mut player, b"NetStream.Play.Start").await;

    send_receive_video(&player.tx, 1, false);
    sleep(Duration::from_millis(50)).await;
    send_video(
        &publisher.tx,
        1,
        100,
        vec![0x17, 0x01, 0x00, 0x00, 0x00, 0x10],
    );
    expect_no_video(&mut player, Duration::from_millis(250)).await;

    send_receive_video(&player.tx, 1, true);
    sleep(Duration::from_millis(50)).await;
    let replayed = wait_for_video(&mut player).await;
    assert_eq!(replayed.timestamp, 100);

    publisher.writer.abort();
    player.writer.abort();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_delete_stream_notifies_player_eof() {
    let port = {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    };

    let server = tokio::spawn(async move {
        let _ = RtmpServer::start(port).await;
    });

    sleep(Duration::from_millis(100)).await;

    let stream = format!("close-{port}");
    let mut publisher = connect_test_client(port).await;
    send_connect(&publisher.tx, "live");
    send_create_stream(&publisher.tx);
    send_publish(&publisher.tx, 1, &stream);
    wait_for_on_status(&mut publisher, b"NetStream.Publish.Start").await;

    let mut player = connect_test_client(port).await;
    send_connect(&player.tx, "live");
    send_create_stream(&player.tx);
    send_play(&player.tx, 1, &stream);

    wait_for_on_status(&mut player, b"NetStream.Play.Start").await;

    send_delete_stream(&publisher.tx, 1);
    wait_for_user_control(&mut player, chunk::USER_CONTROL_STREAM_EOF).await;

    publisher.writer.abort();
    player.writer.abort();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_ping_request_gets_response() {
    let port = {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    };

    let server = tokio::spawn(async move {
        let _ = RtmpServer::start(port).await;
    });

    sleep(Duration::from_millis(100)).await;

    let mut client = connect_test_client(port).await;
    send_ping_request(&client.tx, 0x1234_5678);
    let payload = wait_for_user_control(&mut client, chunk::USER_CONTROL_PING_RESPONSE).await;
    assert_eq!(&payload[2..6], &0x1234_5678u32.to_be_bytes());

    client.writer.abort();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_recorded_playback_streams_media() {
    if !Path::new("record/test.mp4").is_file() || !ffmpeg_available().await {
        return;
    }

    let port = {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    };

    let server = tokio::spawn(async move {
        let _ = RtmpServer::start(port).await;
    });

    sleep(Duration::from_millis(100)).await;

    let mut player = connect_test_client(port).await;
    send_connect(&player.tx, "record");
    send_create_stream(&player.tx);
    send_play_at(&player.tx, 1, "test", 1_000.0);

    let first_media = wait_for_message(&mut player, |message| {
        matches!(
            message.message_type_id,
            chunk::MSG_DATA_AMF0 | chunk::MSG_AUDIO | chunk::MSG_VIDEO
        )
    })
    .await;
    assert!(matches!(
        first_media.message_type_id,
        chunk::MSG_DATA_AMF0 | chunk::MSG_AUDIO | chunk::MSG_VIDEO
    ));

    send_seek(&player.tx, 1, 3_000.0);
    let seek_notify = wait_for_message(&mut player, |message| {
        message.message_type_id == chunk::MSG_COMMAND_AMF0
            && payload_contains(&message.payload, b"NetStream.Seek.Notify")
    })
    .await;
    assert!(payload_contains(
        &seek_notify.payload,
        b"NetStream.Seek.Notify"
    ));

    player.writer.abort();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtmp_recorded_playback_sends_complete_stop_and_eof() {
    if !Path::new("record/test.mp4").is_file() || !ffmpeg_available().await {
        return;
    }

    let port = {
        let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        port
    };

    let server = tokio::spawn(async move {
        let _ = RtmpServer::start(port).await;
    });

    sleep(Duration::from_millis(100)).await;

    let mut player = connect_test_client(port).await;
    send_connect(&player.tx, "record");
    send_create_stream(&player.tx);
    send_play_range(&player.tx, 1, "test", 0.0, 100.0);

    wait_for_on_status(&mut player, b"NetStream.Play.Complete").await;
    wait_for_on_status(&mut player, b"NetStream.Play.Stop").await;
    wait_for_user_control(&mut player, chunk::USER_CONTROL_STREAM_EOF).await;

    player.writer.abort();
    server.abort();
}

async fn connect_test_client(port: u16) -> TestClient {
    let mut socket = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to test server");
    client_handshake(&mut socket).await;
    let (reader_half, writer_half) = socket.into_split();
    let (tx, rx) = mpsc::unbounded_channel();
    let writer = tokio::spawn(chunk::writer_task(writer_half, rx));
    TestClient {
        tx,
        reader: chunk::ChunkReader::new(reader_half),
        writer,
    }
}

async fn client_handshake(socket: &mut TcpStream) {
    let mut c0c1 = vec![0u8; 1537];
    c0c1[0] = 3;
    socket.write_all(&c0c1).await.expect("write c0c1");

    let mut s0s1s2 = vec![0u8; 3073];
    socket.read_exact(&mut s0s1s2).await.expect("read s0s1s2");
    socket.write_all(&s0s1s2[1..1537]).await.expect("write c2");
    socket.flush().await.expect("flush c2");
}

fn send_connect(tx: &mpsc::UnboundedSender<OutboundPacket>, app: &str) {
    let payload = encode_payload(&[
        Amf0Value::String("connect".into()),
        Amf0Value::Number(1.0),
        Amf0Value::Object(HashMap::from([
            ("app".into(), Amf0Value::String(app.into())),
            (
                "tcUrl".into(),
                Amf0Value::String(format!("rtmp://127.0.0.1/{app}")),
            ),
        ])),
    ]);
    let _ = tx.send(command_packet(0, payload));
}

fn send_create_stream(tx: &mpsc::UnboundedSender<OutboundPacket>) {
    let payload = encode_payload(&[
        Amf0Value::String("createStream".into()),
        Amf0Value::Number(2.0),
        Amf0Value::Null,
    ]);
    let _ = tx.send(command_packet(0, payload));
}

fn send_publish(tx: &mpsc::UnboundedSender<OutboundPacket>, stream_id: u32, stream: &str) {
    let payload = encode_payload(&[
        Amf0Value::String("publish".into()),
        Amf0Value::Number(3.0),
        Amf0Value::Null,
        Amf0Value::String(stream.into()),
        Amf0Value::String("live".into()),
    ]);
    let _ = tx.send(command_packet(stream_id, payload));
}

fn send_play(tx: &mpsc::UnboundedSender<OutboundPacket>, stream_id: u32, stream: &str) {
    send_play_at(tx, stream_id, stream, -2.0);
}

fn send_play_at(
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    stream_id: u32,
    stream: &str,
    start: f64,
) {
    let payload = encode_payload(&[
        Amf0Value::String("play".into()),
        Amf0Value::Number(4.0),
        Amf0Value::Null,
        Amf0Value::String(stream.into()),
        Amf0Value::Number(start),
    ]);
    let _ = tx.send(command_packet(stream_id, payload));
}

fn send_play_range(
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    stream_id: u32,
    stream: &str,
    start: f64,
    duration: f64,
) {
    let payload = encode_payload(&[
        Amf0Value::String("play".into()),
        Amf0Value::Number(4.0),
        Amf0Value::Null,
        Amf0Value::String(stream.into()),
        Amf0Value::Number(start),
        Amf0Value::Number(duration),
    ]);
    let _ = tx.send(command_packet(stream_id, payload));
}

fn send_seek(tx: &mpsc::UnboundedSender<OutboundPacket>, stream_id: u32, offset_ms: f64) {
    let payload = encode_payload(&[
        Amf0Value::String("seek".into()),
        Amf0Value::Number(0.0),
        Amf0Value::Null,
        Amf0Value::Number(offset_ms),
    ]);
    let _ = tx.send(command_packet(stream_id, payload));
}

fn send_receive_video(tx: &mpsc::UnboundedSender<OutboundPacket>, stream_id: u32, enabled: bool) {
    let payload = encode_payload(&[
        Amf0Value::String("receiveVideo".into()),
        Amf0Value::Number(0.0),
        Amf0Value::Null,
        Amf0Value::Boolean(enabled),
    ]);
    let _ = tx.send(command_packet(stream_id, payload));
}

fn send_delete_stream(tx: &mpsc::UnboundedSender<OutboundPacket>, stream_id: u32) {
    let payload = encode_payload(&[
        Amf0Value::String("deleteStream".into()),
        Amf0Value::Number(0.0),
        Amf0Value::Null,
        Amf0Value::Number(stream_id as f64),
    ]);
    let _ = tx.send(command_packet(stream_id, payload));
}

fn send_ping_request(tx: &mpsc::UnboundedSender<OutboundPacket>, timestamp: u32) {
    let mut payload = chunk::USER_CONTROL_PING_REQUEST.to_be_bytes().to_vec();
    payload.extend_from_slice(&timestamp.to_be_bytes());
    let _ = tx.send(OutboundPacket {
        chunk_stream_id: 2,
        timestamp: 0,
        message_type_id: chunk::MSG_USER_CONTROL,
        message_stream_id: 0,
        payload,
    });
}

fn send_video(
    tx: &mpsc::UnboundedSender<OutboundPacket>,
    stream_id: u32,
    timestamp: u32,
    payload: Vec<u8>,
) {
    let _ = tx.send(OutboundPacket {
        chunk_stream_id: 6,
        timestamp,
        message_type_id: chunk::MSG_VIDEO,
        message_stream_id: stream_id,
        payload,
    });
}

fn command_packet(message_stream_id: u32, payload: Vec<u8>) -> OutboundPacket {
    OutboundPacket {
        chunk_stream_id: 3,
        timestamp: 0,
        message_type_id: MSG_COMMAND_AMF0,
        message_stream_id,
        payload,
    }
}

async fn wait_for_video(client: &mut TestClient) -> chunk::RtmpMessage {
    wait_for_message(client, |message| {
        message.message_type_id == chunk::MSG_VIDEO
    })
    .await
}

async fn wait_for_user_control(client: &mut TestClient, event_type: u16) -> Vec<u8> {
    wait_for_message(client, |message| {
        message.message_type_id == chunk::MSG_USER_CONTROL
            && message.payload.len() >= 2
            && u16::from_be_bytes([message.payload[0], message.payload[1]]) == event_type
    })
    .await
    .payload
}

async fn wait_for_on_status(client: &mut TestClient, code: &[u8]) -> chunk::RtmpMessage {
    wait_for_message(client, |message| {
        message.message_type_id == chunk::MSG_COMMAND_AMF0
            && payload_contains(&message.payload, code)
    })
    .await
}

async fn expect_no_video(client: &mut TestClient, duration: Duration) {
    let result = timeout(duration, async {
        loop {
            let message = next_message(client).await;
            if message.message_type_id == chunk::MSG_VIDEO {
                return message;
            }
        }
    })
    .await;
    assert!(result.is_err(), "unexpected video frame received");
}

async fn wait_for_message<F>(client: &mut TestClient, mut predicate: F) -> chunk::RtmpMessage
where
    F: FnMut(&chunk::RtmpMessage) -> bool,
{
    timeout(Duration::from_secs(5), async {
        loop {
            let message = next_message(client).await;
            if predicate(&message) {
                return message;
            }
        }
    })
    .await
    .expect("timed out waiting for RTMP message")
}

async fn next_message(client: &mut TestClient) -> chunk::RtmpMessage {
    loop {
        match client
            .reader
            .read_message()
            .await
            .expect("read RTMP message")
        {
            Some(message) => {
                if message.message_type_id == chunk::MSG_SET_CHUNK_SIZE {
                    if let Some(size) = chunk::read_media_message::chunk_size(&message.payload) {
                        client.reader.set_in_chunk_size(size as usize);
                    }
                }
                return message;
            }
            None => continue,
        }
    }
}

async fn wait_for_disconnect(client: &mut TestClient) {
    timeout(Duration::from_secs(5), async {
        loop {
            match client
                .reader
                .read_message()
                .await
                .expect("read RTMP message")
            {
                Some(message) if message.message_type_id == chunk::MSG_SET_CHUNK_SIZE => {
                    if let Some(size) = chunk::read_media_message::chunk_size(&message.payload) {
                        client.reader.set_in_chunk_size(size as usize);
                    }
                }
                Some(_) => {}
                None => return,
            }
        }
    })
    .await
    .expect("timed out waiting for RTMP disconnect");
}

struct TestClient {
    tx: mpsc::UnboundedSender<OutboundPacket>,
    reader: chunk::ChunkReader,
    writer: JoinHandle<anyhow::Result<()>>,
}

async fn ffmpeg_available() -> bool {
    TokioCommand::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

fn payload_contains(payload: &[u8], needle: &[u8]) -> bool {
    payload.windows(needle.len()).any(|window| window == needle)
}
