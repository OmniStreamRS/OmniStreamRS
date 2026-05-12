# OmniStreamRS

OmniStreamRS 是一个 Rust 流媒体服务，当前重点支持 RTMP、RTSP、VOD、跨协议分发、公共直播转码、控制台观测。

## 文档入口

| 文档 | 内容 |
| --- | --- |
| [架构总览](docs/architecture.md) | 总体架构、链路矩阵、Hub 选择、模块边界 |
| [配置字段说明](docs/config-reference.md) | `config/default.toml` 各配置项含义和常见组合 |
| [故障排查手册](docs/runbook.md) | 常见播放、推流、转码、VOD 问题的症状和排查命令 |
| [测试矩阵](docs/test-matrix.md) | 支持矩阵和可复制的推拉流验证命令 |
| [Smoke 脚本](scripts/smoke/README.md) | 可直接执行的 RTMP/RTSP/转码/VOD 人工回归脚本 |
| [API 与控制台](docs/api-console.md) | 流列表字段、上下行流量、RTCP、转码状态说明 |
| [转码专题](docs/transcoding.md) | 公共转码生命周期、引用计数、RTMP/RTSP/HLS 复用逻辑 |
| [VOD 用户手册](docs/vod-user-guide.md) | 点播文件准备、播放、索引、打包、多节点部署 |
| [RTMP 设计](src/protocols/rtmp/readme.md) | RTMP / Enhanced RTMP 实现设计和命令 |
| [RTSP 设计](src/protocols/rtsp/readme.md) | RTSP / RTP / RTCP / RTSP VOD 实现设计和命令 |
| [HTTP 媒体服务](src/protocols/http/readme.md) | HLS/HTTP-FLV/WS-FLV/HTTP-TS/WS-TS/fMP4 统一 HTTP 监听、端口分组、路由分发 |
| [HLS 设计](src/protocols/hls/readme.md) | HLS live/VOD 拉流、MPEG-TS segmenter、播放命令 |
| [HTTP-TS 设计](src/protocols/ts/readme.md) | HTTP-TS live/VOD 拉流、连续 MPEG-TS 输出、播放命令 |
| [HTTP-FLV 设计](src/protocols/flv/readme.md) | HTTP-FLV live/VOD 拉流、FLV tag 输出、播放命令 |
| [fMP4 设计](src/protocols/fmp4/readme.md) | HTTP-fMP4 live 拉流、fragmented MP4 writer、播放命令 |
| [WebSocket-FLV 设计](src/protocols/ws_flv/readme.md) | WebSocket-FLV live/VOD 拉流、binary FLV frame、播放命令 |
| [WebSocket-TS 设计](src/protocols/ws_ts/readme.md) | WebSocket-TS live/VOD 拉流、binary TS frame、播放命令 |
| [VOD 模块设计](src/protocols/vod/readme.md) | VOD common 模块设计、索引、打包、租约 |
| [Media 模块设计](src/media/readme.md) | `MediaStreamHub`、`RtpStreamHub`、媒体模型、公共转码 |
| [Core 模块设计](src/core/readme.md) | `StreamRegistry`、订阅者、流量、RTCP、转码状态 |

## 快速验证

启动服务后，按默认配置可以用以下命令验证基础链路。

RTMP 推流：

```bash
ffmpeg -stream_loop -1 -re -i D:\li\omnistreamrs\record\test.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/test
```

RTMP 播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop rtmp://192.168.9.160/live/test
```

RTSP 推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test
```

RTSP TCP 播放：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp"
```

RTSP UDP 播放：

```bash
ffplay "rtsp://192.168.9.160:8554/live/test?transport=udp"
```

HLS 播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/hls/live/test/index.m3u8
```

HLS 转码播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/hls/live/test/index.m3u8?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k"
```

HTTP-FLV 播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/flv/live/test.flv
```

HTTP-FLV 转码播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/flv/live/test.flv?profile=ll720p&vbitrate=1800k&abitrate=128k"
```

HTTP-TS 播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/ts/live/test.ts
```

HTTP-TS 转码播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/ts/live/test.ts?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k"
```

HTTP-fMP4 播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/fmp4/live/test.mp4
```

HTTP-fMP4 VOD 播放：

```bash
ffplay http://192.168.9.160:8082/fmp4/record/test.mp4
```

WebSocket-FLV 保存：

```bash
websocat ws://192.168.9.160:8082/ws-flv/live/test.flv > /tmp/ws-test.flv
```

WebSocket-FLV 浏览器播放：

```text
http://192.168.9.160:8081/ws-flv-player.html
```

WebSocket-FLV VOD 保存：

```bash
websocat ws://192.168.9.160:8082/ws-flv/record/test.flv > /tmp/ws-record-test.flv
```

WebSocket-TS 保存：

```bash
websocat ws://192.168.9.160:8082/ws-ts/live/test.ts > /tmp/ws-test.ts
```

HLS VOD 播放：

```bash
ffplay http://192.168.9.160:8082/hls/record/test/index.m3u8
```

HTTP-FLV VOD 播放：

```bash
ffplay http://192.168.9.160:8082/flv/record/test.flv
```

HTTP-TS VOD 播放：

```bash
ffplay http://192.168.9.160:8082/ts/record/test.ts
```

WebSocket-TS VOD 保存：

```bash
websocat ws://192.168.9.160:8082/ws-ts/record/test.ts > /tmp/ws-record-test.ts
```

VOD 播放：

```bash
ffplay rtmp://192.168.9.160/record/test
```

```bash
ffplay -rtsp_transport tcp rtsp://192.168.9.160:8554/record/test
```

## 当前设计重点

- RTSP 推流到 RTSP 播放优先走 `RtpStreamHub` 原始 RTP 转发，目标是低延迟。
- RTMP/RTSP/HLS/HTTP-FLV/WebSocket-FLV/HTTP-TS/WebSocket-TS/HTTP-fMP4 跨协议播放走 `MediaStreamHub`，统一为 `EncodedFrame`。
- HLS、HTTP-FLV、WebSocket-FLV、HTTP-TS、WebSocket-TS 和 HTTP-fMP4 的监听与路由由 `src/protocols/http` 统一承载，同端口复用、不同端口分开启动。
- RTSP 推流进入跨协议路径前会做 RTP 时间戳归一化和 AAC 多 AU 拆帧。
- RTMP、RTSP、HLS 直播转码共用 `src/media/transcode.rs`。
- VOD common 负责找文件、探测、索引和打包，RTMP/RTSP 各自负责协议播放。
- HLS VOD 直接映射 VOD common 生成的 `_packaged/<stream>/hls` 静态产物。
- HTTP-fMP4 VOD 直接映射 VOD common 生成的 `_packaged/<stream>/fmp4/archive.mp4` 静态产物。
