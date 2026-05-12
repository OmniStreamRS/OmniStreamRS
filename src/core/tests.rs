use crate::core::registry::{MediaInfo, StreamKind, StreamRegistry, SubscriberInfo};

#[test]
fn publish_and_update_media_info() {
    let mut manager = StreamRegistry::new();
    manager.publish("live/main".to_string(), "obs".to_string());
    manager.update_media_info(
        "live/main",
        MediaInfo {
            video_codec: "H.264".into(),
            audio_codec: "AAC".into(),
            audio_sample_rate: 44100,
            audio_channels: 2,
            width: 1920,
            height: 1080,
            fps: 30,
            video_bitrate: 3000,
            audio_bitrate: 128,
            gop: 60,
        },
    );

    let stream = manager.list().pop().expect("stream should exist");
    assert_eq!(stream.publisher, "obs");
    assert_eq!(stream.video_codec.as_deref(), Some("H.264"));
    assert_eq!(stream.audio_codec.as_deref(), Some("AAC"));
    assert_eq!(stream.width, Some(1920));
    assert_eq!(stream.gop, Some(60));
}

#[test]
fn unsubscribe_saturates_at_zero() {
    let mut manager = StreamRegistry::new();
    manager.publish("live/main".to_string(), "obs".to_string());
    manager.unsubscribe("live/main", None);

    let stream = manager.list().pop().expect("stream should exist");
    assert_eq!(stream.online, 0);
}

#[test]
fn subscribe_tracks_client_details() {
    let mut manager = StreamRegistry::new();
    manager.publish("live/main".to_string(), "obs".to_string());
    manager.update_media_info(
        "live/main",
        MediaInfo {
            video_codec: "H264".into(),
            audio_codec: "AAC".into(),
            audio_sample_rate: 44100,
            audio_channels: 2,
            width: 1920,
            height: 1080,
            fps: 30,
            video_bitrate: 3000,
            audio_bitrate: 128,
            gop: 60,
        },
    );

    let subscriber = SubscriberInfo::new(
        "rtmp",
        "live/main",
        Some("live"),
        1,
        Some("127.0.0.1:19350".parse().unwrap()),
    );
    let subscriber_id = manager
        .subscribe("live/main", subscriber)
        .expect("subscriber should be registered");

    let stream = manager.get("live/main").expect("stream should exist");
    assert_eq!(stream.online, 1);
    assert_eq!(stream.subscribers[0].protocol, "rtmp");
    assert_eq!(stream.subscribers[0].ip.as_deref(), Some("127.0.0.1"));
    assert_eq!(stream.subscribers[0].port, Some(19350));
    assert_eq!(stream.subscribers[0].video_codec.as_deref(), Some("H264"));

    manager.unsubscribe("live/main", Some(&subscriber_id));
    let stream = manager.get("live/main").expect("stream should exist");
    assert_eq!(stream.online, 0);
    assert!(stream.subscribers.is_empty());
}

#[test]
fn register_vod_tracks_source_and_removes_when_idle() {
    let mut manager = StreamRegistry::new();
    manager.register_vod(
        "record/main".to_string(),
        "./www/record/main.mp4",
        Some(30_000),
        "rtmp",
    );

    let subscriber = SubscriberInfo::new(
        "rtmp",
        "record/main",
        Some("record"),
        1,
        Some("127.0.0.1:19350".parse().unwrap()),
    );
    let subscriber_id = manager
        .subscribe("record/main", subscriber)
        .expect("subscriber should be registered");

    let stream = manager.get("record/main").expect("stream should exist");
    assert_eq!(stream.stream_kind, StreamKind::Vod);
    assert_eq!(stream.source_protocol.as_deref(), Some("rtmp"));
    assert_eq!(stream.source_path.as_deref(), Some("./www/record/main.mp4"));
    assert_eq!(stream.duration_ms, Some(30_000));
    assert_eq!(stream.online, 1);

    manager.unsubscribe("record/main", Some(&subscriber_id));
    manager.remove_if_idle_transient("record/main");
    assert!(manager.get("record/main").is_none());
}

#[test]
fn register_vod_upsert_keeps_existing_subscribers() {
    let mut manager = StreamRegistry::new();
    manager.register_vod(
        "record/main".to_string(),
        "./www/record/main.mp4",
        Some(30_000),
        "rtmp",
    );
    manager.subscribe(
        "record/main",
        SubscriberInfo::new(
            "rtmp",
            "record/main",
            Some("record"),
            1,
            Some("127.0.0.1:19350".parse().unwrap()),
        ),
    );

    manager.register_vod(
        "record/main".to_string(),
        "./www/record/main.mp4",
        Some(30_000),
        "rtmp",
    );

    let stream = manager.get("record/main").expect("stream should exist");
    assert_eq!(stream.online, 1);
    assert_eq!(stream.subscribers.len(), 1);
}
