use crate::protocols::vod::vod::{
    find_vod_asset, find_vod_source, invalidate_vod_asset_index, load_vod_asset_index,
    package_vod_asset_task, packaged_root, refresh_vod_asset_index, release_vod_package_task_claim,
    request_vod_package_retry, scan_vod_assets, try_claim_vod_package_task, VodDeliveryMode,
    VodPackagingStatus,
};
use crate::utils::config::{VodConfig, VodPackagingBackend};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::Command;

#[test]
fn scan_vod_assets_skips_packaged_outputs_and_reports_static_artifacts() {
    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-scan-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    let packaged = packaged_root(&VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        ..VodConfig::default()
    });

    fs::create_dir_all(record_dir.join("nested")).expect("create record dir");
    fs::create_dir_all(packaged.join("nested").join("clip").join("hls"))
        .expect("create packaged hls dir");
    fs::create_dir_all(packaged.join("nested").join("clip").join("flv"))
        .expect("create packaged flv dir");
    fs::create_dir_all(packaged.join("nested").join("clip").join("ts"))
        .expect("create packaged ts dir");
    fs::create_dir_all(packaged.join("nested").join("clip").join("fmp4"))
        .expect("create packaged fmp4 dir");
    fs::write(
        record_dir.join("nested").join("clip.flv"),
        b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
    )
    .expect("write source");
    fs::write(
        packaged
            .join("nested")
            .join("clip")
            .join("hls")
            .join("index.m3u8"),
        b"#EXTM3U",
    )
    .expect("write playlist");
    fs::write(
        packaged
            .join("nested")
            .join("clip")
            .join("flv")
            .join("archive.flv"),
        b"FLV",
    )
    .expect("write flv");
    fs::write(
        packaged
            .join("nested")
            .join("clip")
            .join("ts")
            .join("archive.ts"),
        [0x47; 188],
    )
    .expect("write ts");
    fs::write(
        packaged
            .join("nested")
            .join("clip")
            .join("fmp4")
            .join("archive.mp4"),
        b"ftyp",
    )
    .expect("write fmp4");
    fs::write(packaged.join("nested").join("archive.mp4"), b"ignore")
        .expect("write packaged source-like file");

    let config = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        ..VodConfig::default()
    };

    let assets = scan_vod_assets(&config).expect("scan assets");
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].stream_name, "nested/clip");
    assert_eq!(assets[0].packaging_status, VodPackagingStatus::Ready);
    assert_eq!(assets[0].playback.hls_mode, VodDeliveryMode::Static);
    assert_eq!(assets[0].playback.flv_mode, VodDeliveryMode::Static);
    assert_eq!(assets[0].playback.ts_mode, VodDeliveryMode::Static);
    assert_eq!(assets[0].playback.fmp4_mode, VodDeliveryMode::Static);

    let _ = fs::remove_dir_all(base);
}

#[test]
fn find_vod_asset_marks_unpackaged_outputs_as_disabled() {
    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-lookup-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    fs::create_dir_all(record_dir.join("nested")).expect("create record dir");
    fs::write(
        record_dir.join("nested").join("clip.flv"),
        b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
    )
    .expect("write source");

    let config = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        ..VodConfig::default()
    };

    let asset = find_vod_asset(&config, "record", "nested/clip").expect("find asset");
    assert_eq!(asset.packaging_status, VodPackagingStatus::SourceOnly);
    assert_eq!(asset.playback.hls_mode, VodDeliveryMode::Disabled);
    assert_eq!(asset.playback.flv_mode, VodDeliveryMode::Disabled);
    assert_eq!(asset.playback.ts_mode, VodDeliveryMode::Disabled);
    assert_eq!(asset.playback.fmp4_mode, VodDeliveryMode::Disabled);

    let _ = fs::remove_dir_all(base);
}

#[test]
fn live_app_does_not_fallback_to_vod_asset_with_same_name() {
    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-live-isolation-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    fs::create_dir_all(&record_dir).expect("create record dir");
    fs::write(
        record_dir.join("test.flv"),
        b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
    )
    .expect("write source");

    let config = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        auto_fallback: true,
        ..VodConfig::default()
    };

    assert!(find_vod_source(&config, "live", "test").is_none());
    assert!(find_vod_source(&config, "live", "live/test").is_none());
    assert!(find_vod_source(&config, "live", "record/test").is_some());
    assert!(find_vod_source(&config, "record", "test").is_some());

    let _ = fs::remove_dir_all(base);
}

#[test]
fn vod_asset_index_caches_until_refreshed() {
    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-index-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    fs::create_dir_all(&record_dir).expect("create record dir");
    fs::write(
        record_dir.join("alpha.flv"),
        b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
    )
    .expect("write first source");

    let config = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        index_cache_ttl_ms: 60_000,
        ..VodConfig::default()
    };

    let snapshot = load_vod_asset_index(&config).expect("load index");
    assert_eq!(snapshot.asset_count, 1);

    fs::write(
        record_dir.join("beta.flv"),
        b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
    )
    .expect("write second source");

    let cached = load_vod_asset_index(&config).expect("load cached index");
    assert_eq!(cached.asset_count, 1);

    let refreshed = refresh_vod_asset_index(&config).expect("refresh index");
    assert_eq!(refreshed.asset_count, 2);

    invalidate_vod_asset_index(&config);
    let _ = fs::remove_dir_all(base);
}

#[tokio::test]
async fn package_vod_asset_task_generates_static_outputs() {
    if !ffmpeg_available().await {
        return;
    }

    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-package-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    fs::create_dir_all(&record_dir).expect("create record dir");
    let source_path = record_dir.join("sample.flv");
    generate_test_flv(&source_path).await;

    let config = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        ..VodConfig::default()
    };

    let asset = find_vod_asset(&config, "record", "sample").expect("find source asset");
    package_vod_asset_task(&config, &asset.package_task)
        .await
        .expect("package asset");

    let refreshed = refresh_vod_asset_index(&config).expect("refresh index");
    let packaged = refreshed
        .assets
        .into_iter()
        .find(|asset| asset.stream_name == "sample")
        .expect("packaged asset");
    assert_eq!(packaged.packaging_status, VodPackagingStatus::Ready);
    assert_eq!(packaged.static_artifacts.len(), 4);
    for artifact in &packaged.static_artifacts {
        assert!(Path::new(&artifact.filesystem_path).is_file());
    }

    invalidate_vod_asset_index(&config);
    let _ = fs::remove_dir_all(base);
}

#[tokio::test]
async fn failed_vod_package_task_persists_retry_metadata_and_allows_manual_retry() {
    if !ffmpeg_available().await {
        return;
    }

    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-package-fail-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    fs::create_dir_all(&record_dir).expect("create record dir");
    fs::write(record_dir.join("broken.flv"), b"broken").expect("write broken source");

    let config = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        package_retry_backoff_ms: 1_000,
        package_retry_backoff_max_ms: 10_000,
        ..VodConfig::default()
    };

    let asset = find_vod_asset(&config, "record", "broken").expect("find broken asset");
    let result = package_vod_asset_task(&config, &asset.package_task).await;
    assert!(result.is_err(), "expected packaging to fail");

    let failed = refresh_vod_asset_index(&config)
        .expect("refresh failed index")
        .assets
        .into_iter()
        .find(|candidate| candidate.asset_id == asset.asset_id)
        .expect("failed asset");
    assert_eq!(failed.packaging_status, VodPackagingStatus::Failed);
    assert_eq!(failed.package_task.retry_count, 1);
    assert!(failed.package_task.last_failure_ms.is_some());
    assert!(failed.package_task.next_retry_at_ms.is_some());
    assert!(Path::new(&failed.package_task.failure_file).is_file());

    let retried_task = request_vod_package_retry(&config, &asset.asset_id)
        .await
        .expect("request retry");
    assert_eq!(retried_task.retry_count, 1);
    assert!(retried_task.next_retry_at_ms.is_some());
    assert!(!Path::new(&retried_task.failure_file).is_file());

    invalidate_vod_asset_index(&config);
    let _ = fs::remove_dir_all(base);
}

#[tokio::test]
async fn filesystem_lease_backend_prevents_duplicate_claims_across_nodes() {
    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-lease-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    fs::create_dir_all(&record_dir).expect("create record dir");
    fs::write(
        record_dir.join("clip.flv"),
        b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
    )
    .expect("write source");

    let config_a = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        package_backend: VodPackagingBackend::FilesystemLease,
        package_node_id: "node-a".to_string(),
        package_lease_ttl_ms: 60_000,
        ..VodConfig::default()
    };
    let config_b = VodConfig {
        package_node_id: "node-b".to_string(),
        ..config_a.clone()
    };

    let asset = find_vod_asset(&config_a, "record", "clip").expect("find asset");
    let claim_a = try_claim_vod_package_task(&config_a, &asset.package_task)
        .await
        .expect("claim from node a")
        .expect("node a should acquire lease");
    let claim_b = try_claim_vod_package_task(&config_b, &asset.package_task)
        .await
        .expect("claim from node b");
    assert!(
        claim_b.is_none(),
        "node b should be blocked by active lease"
    );

    release_vod_package_task_claim(&config_a, &asset.package_task, &claim_a)
        .await
        .expect("release node a claim");
    let claim_b_after_release = try_claim_vod_package_task(&config_b, &asset.package_task)
        .await
        .expect("claim after release")
        .expect("node b should acquire released lease");
    release_vod_package_task_claim(&config_b, &asset.package_task, &claim_b_after_release)
        .await
        .expect("release node b claim");

    invalidate_vod_asset_index(&config_a);
    let _ = fs::remove_dir_all(base);
}

#[tokio::test]
async fn unsupported_queue_backend_returns_clear_claim_error() {
    let base = std::env::temp_dir().join(format!(
        "omnistreamrs-vod-unsupported-backend-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let record_dir = base.join("record");
    fs::create_dir_all(&record_dir).expect("create record dir");
    fs::write(
        record_dir.join("clip.flv"),
        b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00",
    )
    .expect("write source");

    let config = VodConfig {
        enable: true,
        record_dir: record_dir.to_string_lossy().to_string(),
        package_backend: VodPackagingBackend::RedisQueue,
        ..VodConfig::default()
    };

    let asset = find_vod_asset(&config, "record", "clip").expect("find asset");
    let error = try_claim_vod_package_task(&config, &asset.package_task)
        .await
        .expect_err("unsupported backend should fail clearly");
    assert!(error.to_string().contains("not implemented yet"));

    invalidate_vod_asset_index(&config);
    let _ = fs::remove_dir_all(base);
}

async fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

async fn generate_test_flv(output_path: &Path) {
    let status = Command::new("ffmpeg")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-f")
        .arg("lavfi")
        .arg("-i")
        .arg("testsrc=size=64x64:rate=5")
        .arg("-f")
        .arg("lavfi")
        .arg("-i")
        .arg("sine=frequency=1000:sample_rate=44100")
        .arg("-t")
        .arg("1")
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("ultrafast")
        .arg("-tune")
        .arg("zerolatency")
        .arg("-c:a")
        .arg("aac")
        .arg("-f")
        .arg("flv")
        .arg(output_path)
        .status()
        .await
        .expect("spawn ffmpeg");
    assert!(status.success(), "ffmpeg failed to generate test FLV");
}
