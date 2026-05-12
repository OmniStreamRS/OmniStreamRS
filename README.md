# OmniStreamRS

**OmniStreamRS** is an AI-native, multi-protocol streaming server written in Rust, focused on RTMP, RTSP, VOD, cross-protocol distribution, shared live transcoding, and operational visibility.

**中文简介：** OmniStreamRS 是一个用 Rust 编写的多协议流媒体服务器，当前重点覆盖 RTMP、RTSP、VOD、跨协议分发、公共直播转码，以及面向运维的可观测能力。

## Why OmniStreamRS

OmniStreamRS follows a practical design similar in spirit to projects such as [SRS](https://github.com/ossrs/srs) and [ZLMediaKit](https://github.com/ZLMediaKit/ZLMediaKit): keep the server easy to run, make the protocol story explicit, and provide a direct path from ingest to playback, debugging, and operations.

Its current implementation is centered on:

- RTMP and RTSP live ingest and playback
- Cross-protocol fanout to HLS, HTTP-FLV, WebSocket-FLV, HTTP-TS, WebSocket-TS, and HTTP-fMP4
- Shared FFmpeg-based live transcoding
- RTMP VOD and RTSP VOD backed by local recordings
- Static VOD packaging for HLS, FLV, TS, and fMP4
- Built-in HTTP API, Swagger UI, console pages, media job tracking, and webhook delivery

**中文说明：** 这个项目的方向接近 SRS 和 ZLMediaKit 的 README 风格，但实现重点更偏向当前仓库已经完成的 Rust 版本能力，而不是泛泛罗列未来协议。

## Feature Overview

### Protocol Matrix

| Protocol | Ingest | Live Playback | VOD Playback | Notes |
| --- | --- | --- | --- | --- |
| RTMP | Yes | Yes | Yes | Primary live ingest and playback path |
| RTSP | Yes | Yes | Yes | Raw RTP low-latency path for RTSP to RTSP |
| HLS | No | Yes | Yes | Live output plus static VOD packaging |
| HTTP-FLV | No | Yes | Yes | Live output plus packaged FLV VOD |
| WebSocket-FLV | No | Yes | Yes | Browser-friendly FLV over WebSocket |
| HTTP-TS | No | Yes | Yes | Continuous MPEG-TS output |
| WebSocket-TS | No | Yes | Yes | TS over WebSocket |
| HTTP-fMP4 | No | Yes | Yes | Fragmented MP4 live output and packaged MP4 VOD |

### Architecture Highlights

- `RtpStreamHub` keeps RTSP to RTSP playback on a raw RTP path for lower latency.
- `MediaStreamHub` normalizes cross-protocol distribution around `EncodedFrame`.
- Live transcode jobs are shared across RTMP, RTSP, HLS, FLV, TS, WebSocket, and fMP4 consumers when the requested target profile matches.
- VOD indexing, probing, packaging, and lease-based coordination live in a shared common layer, while RTMP and RTSP keep their own playback implementations.

**中文说明：** 这个架构的核心不是“所有协议都走同一条链路”，而是区分了 RTSP 的原始 RTP 低延迟路径和跨协议的统一媒体帧路径。

## Quick Start

### 1. Prerequisites

- Rust stable toolchain
- FFmpeg runtime and development libraries
- OpenSSL development headers
- `clang`, `libclang`, and `pkg-config`

Example for Ubuntu:

```bash
sudo apt-get update
sudo apt-get install -y \
  clang \
  libclang-dev \
  pkg-config \
  libssl-dev \
  ffmpeg \
  libavcodec-dev \
  libavformat-dev \
  libavutil-dev \
  libswscale-dev \
  libswresample-dev \
  libavdevice-dev \
  libavfilter-dev \
  libpostproc-dev
```

**中文说明：** 如果你只是想先跑起来，优先准备好 Rust 和 FFmpeg 相关依赖；这个项目当前依赖 `ffmpeg-next`，所以 Linux 下需要对应的开发库。

### 2. Build and Run

```bash
cargo run -- -c config/default.toml
```

By default, the sample configuration enables:

- RTMP on `:1935`
- RTSP on `:554`
- HTTP media services on `:8082`
- HTTP API and static console on `:8081`

Useful pages:

- Console: `http://<server-ip>:8081/console.html`
- Player page: `http://<server-ip>:8081/player.html`
- Webhook test page: `http://<server-ip>:8081/webhook-test.html`
- Swagger UI: `http://<server-ip>:8081/doc`

**中文说明：** 启动命令很简单，核心是 `cargo run -- -c config/default.toml`。默认示例配置里 RTMP、RTSP、HTTP 媒体服务和 API 都会同时启动。

### 3. Publish a Live Stream

RTMP publish:

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 \
  -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 \
  -c:a aac \
  -f flv rtmp://127.0.0.1/live/test
```

RTSP publish:

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 \
  -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 \
  -c:a aac \
  -f rtsp -rtsp_transport tcp rtsp://127.0.0.1:554/live/test
```

### 4. Play the Stream

RTMP:

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop rtmp://127.0.0.1/live/test
```

RTSP TCP:

```bash
ffplay -rtsp_transport tcp "rtsp://127.0.0.1:554/live/test?transport=tcp"
```

HLS:

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop \
  http://127.0.0.1:8082/hls/live/test/index.m3u8
```

HTTP-FLV:

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop \
  http://127.0.0.1:8082/flv/live/test.flv
```

HTTP-TS:

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop \
  http://127.0.0.1:8082/ts/live/test.ts
```

HTTP-fMP4:

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop \
  http://127.0.0.1:8082/fmp4/live/test.mp4
```

WebSocket-FLV save to file:

```bash
websocat ws://127.0.0.1:8082/ws-flv/live/test.flv > /tmp/ws-test.flv
```

WebSocket-TS save to file:

```bash
websocat ws://127.0.0.1:8082/ws-ts/live/test.ts > /tmp/ws-test.ts
```

**中文说明：** 上面的命令只覆盖最短验证路径。完整推拉流矩阵、转码示例和 VOD 示例请直接看 `docs/test-matrix.md`。

## VOD

OmniStreamRS currently provides:

- RTMP VOD from local recordings
- RTSP VOD from local recordings
- Static packaging for HLS, HTTP-FLV, HTTP-TS, WebSocket-FLV, WebSocket-TS, and HTTP-fMP4
- VOD asset index, packaging queue, retry API, and console visibility

The default VOD app is `record`, backed by `./www/record`.

Examples:

RTMP VOD:

```bash
ffplay rtmp://127.0.0.1/record/test
```

RTSP VOD:

```bash
ffplay -rtsp_transport tcp rtsp://127.0.0.1:554/record/test
```

HLS VOD:

```bash
ffplay http://127.0.0.1:8082/hls/record/test/index.m3u8
```

HTTP-fMP4 VOD:

```bash
ffplay http://127.0.0.1:8082/fmp4/record/test.mp4
```

**中文说明：** VOD 并不是简单读文件就结束了。当前实现包含文件发现、探测、索引、静态打包和失败重试，这部分能力在控制台和 API 里都能看到。

## Transcoding

Live transcoding is shared by design. When multiple consumers request the same target codec/profile, OmniStreamRS reuses the same FFmpeg pipeline instead of spawning one process per viewer.

Typical query examples:

HLS transcode:

```bash
ffplay "http://127.0.0.1:8082/hls/live/test/index.m3u8?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k"
```

HTTP-FLV transcode:

```bash
ffplay "http://127.0.0.1:8082/flv/live/test.flv?profile=ll720p&vbitrate=1800k&abitrate=128k"
```

HTTP-TS transcode:

```bash
ffplay "http://127.0.0.1:8082/ts/live/test.ts?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k"
```

**中文说明：** 当前转码重点是“直播公共转码复用”，也就是多个拉流协议尽可能复用同一个 FFmpeg 实例。

## API and Console

The built-in control plane includes:

- Stream list and protocol-aware visibility
- Live and VOD separation
- Subscriber, traffic, RTCP, and transcode status
- Record and screenshot jobs
- VOD asset and packaging task inspection
- Webhook configuration and test delivery
- Swagger-generated API docs

Key routes:

- `GET /api/system/info`
- `GET /api/stream/list`
- `GET /api/stream/live/list`
- `GET /api/stream/vod/list`
- `POST /api/stream/kick`
- `GET /api/media/jobs`
- `POST /api/media/jobs/cancel`
- `GET /api/vod/assets`
- `GET /api/vod/package/tasks`
- `POST /api/vod/package/retry`
- `GET /api/webhook/config`
- `POST /api/webhook/test`

**中文说明：** 这个项目不只是“媒体协议服务”，还带了一个可直接运行的控制台和 API 层，方便联调、排障和观察运行时状态。

## Documentation

### Core Docs

| Document | Description |
| --- | --- |
| [Architecture Overview](docs/architecture.md) | System architecture, routing paths, hub choices, and module boundaries |
| [Configuration Reference](docs/config-reference.md) | `config/default.toml` explained |
| [Runbook](docs/runbook.md) | Troubleshooting for push, play, transcode, and VOD issues |
| [Test Matrix](docs/test-matrix.md) | Reproducible publish/play/convert/VOD verification commands |
| [Smoke Scripts](scripts/smoke/README.md) | Shell scripts for manual regression |
| [API and Console](docs/api-console.md) | Field-level explanation for API and console views |
| [Transcoding](docs/transcoding.md) | Shared transcoding lifecycle and debugging notes |
| [VOD User Guide](docs/vod-user-guide.md) | Recording preparation, playback, indexing, packaging, and multi-node notes |

### Protocol and Module Design Docs

| Document | Description |
| --- | --- |
| [RTMP Design](src/protocols/rtmp/readme.md) | RTMP / Enhanced RTMP behavior, commands, and design |
| [RTSP Design](src/protocols/rtsp/readme.md) | RTSP / RTP / RTCP / RTSP VOD design |
| [HTTP Media Service](src/protocols/http/readme.md) | Unified HTTP media server for HLS/FLV/TS/WebSocket/fMP4 |
| [HLS Design](src/protocols/hls/readme.md) | Live and VOD HLS behavior |
| [HTTP-FLV Design](src/protocols/flv/readme.md) | Live and VOD FLV output |
| [HTTP-TS Design](src/protocols/ts/readme.md) | Live and VOD TS output |
| [fMP4 Design](src/protocols/fmp4/readme.md) | Fragmented MP4 live output and VOD mapping |
| [WebSocket-FLV Design](src/protocols/ws_flv/readme.md) | FLV over WebSocket |
| [WebSocket-TS Design](src/protocols/ws_ts/readme.md) | TS over WebSocket |
| [VOD Module Design](src/protocols/vod/readme.md) | Shared VOD indexing, probing, packaging, and leases |
| [Media Module Design](src/media/readme.md) | `MediaStreamHub`, `RtpStreamHub`, frame model, shared transcode |
| [Core Module Design](src/core/readme.md) | `StreamRegistry`, subscribers, traffic, RTCP, transcode status |

**中文说明：** 项目文档已经按“运维文档”和“协议/模块设计文档”拆开了，README 只保留入口，不把所有细节堆在首页。

## Current Notes

- The sample config currently uses RTSP port `554`.
- Some older scripts or historical notes may still show `8554`; use the config as the source of truth.
- The API and console are enabled by `api.enabled = true` and currently listen on port `8081`.
- HTTP media outputs share a unified server implementation and can reuse the same listener when configured on the same port.
- Live HTTP outputs are primarily optimized for H.264 + AAC. Other source combinations may require live transcoding.

**中文说明：** 这一节专门用来避免 README 和代码现实脱节，尤其是端口、控制台入口、以及“哪些路径直出、哪些路径需要转码”这类容易误解的地方。

## Operational Cautions

- Review API exposure before putting the server on a public network.
- Recording directories, screenshot paths, and webhook endpoints should be treated as deployment-time configuration.
- FFmpeg availability is part of the runtime contract for transcoding, screenshot, recording, and packaging workflows.

**中文说明：** 当前仓库已经具备可运行链路，但如果要直接上公网或做生产部署，建议先补齐访问控制、部署约束和运维策略。

## License

MIT

## Acknowledgement

The README structure and presentation style were inspired by the official project pages of SRS and ZLMediaKit:

- SRS: https://github.com/ossrs/srs
- ZLMediaKit: https://github.com/ZLMediaKit/ZLMediaKit

**中文说明：** 这里参考的是它们的 README 组织方式和项目说明节奏，不代表 OmniStreamRS 的功能范围与它们完全一致。
