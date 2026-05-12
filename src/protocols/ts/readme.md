# HTTP-TS 设计方案

`src/protocols/ts` 实现独立 HTTP-TS 拉流播放。它不生成 playlist，也不切 HLS 窗口，而是直接把 MPEG-TS 字节流作为一个 HTTP 响应持续输出；VOD 则读取 VOD common 打包出的单文件 `archive.ts`。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/ts/server.rs` | HTTP-TS live/VOD 路由、TS 流式输出、订阅者统计 |
| `src/protocols/ts/mod.rs` | TS 模块导出入口 |
| `src/protocols/http/server.rs` | 统一 HTTP 监听、端口分组、前缀分发 |
| `src/protocols/hls/mpegts.rs` | 共享 MPEG-TS muxer，输出 PAT/PMT/PES/TS packet |
| `src/protocols/vod/vod.rs` | VOD `archive.ts` 打包产物和资产状态 |
| `src/media/transcode.rs` | 公共直播转码模块 |

## 数据链路

```text
RTMP/RTSP publish
  -> MediaStreamHub
  -> optional public transcode
  -> TsMuxer
  -> HTTP chunked video/mp2t
  -> HTTP-TS player

record file
  -> VOD package worker
  -> record_dir/_packaged/<stream>/ts/archive.ts
  -> HTTP file stream
  -> HTTP-TS player
```

## 配置

```toml
[protocols.ts]
enable = true
port = 8082
path_prefix = "/ts"
subscriber_timeout_ms = 15000
```

`port` 与 HLS、HTTP-FLV、WebSocket-FLV 相同时复用同一个 listener；不同时由 `src/protocols/http` 按端口分别启动 listener。

## URL

```text
http://host:port/ts/live/test.ts
http://host:port/ts/live/test.ts?vcodec=h264&acodec=aac
http://host:port/ts/record/test.ts
```

## 当前能力

- 支持 HTTP-TS live 拉流。
- 支持 HTTP-TS VOD 拉流，输入为 VOD `_packaged/<stream>/ts/archive.ts`。
- VOD 支持 `Range: bytes=` 和大文件分块读取。
- live 输出 `Content-Type: video/mp2t`，采用 HTTP chunked 持续输出。
- 直接输出支持 H.264 + AAC。
- 非 H.264/AAC 源流会通过公共转码模块生成兼容输出。
- 支持公共转码 query：`profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset`。
- 控制台显示 `protocol=ts`、`transport=http` 和下行流量。

## 当前限制

- 不提供 HLS playlist、窗口和 segment 缓存。
- 直接输出 codec 只接受 H.264/AAC。
- 暂不支持 H.265/Opus/AV1 直接 TS 输出。
- VOD 暂不支持按时间 seek，只支持 HTTP byte Range。

## 命令

RTMP 推流，HTTP-TS 播放：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/test
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/ts/live/test.ts
```

RTSP 推 H.265 + Opus，HTTP-TS 转码播放：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset ultrafast -x265-params keyint=30:bframes=0 -c:a libopus -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_ts_transcode
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/ts/live/rtsp_to_ts_transcode.ts?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25"
```

VOD 播放：

```bash
ffplay http://192.168.9.160:8082/ts/record/test.ts
```

VOD Range 验证：

```bash
curl -H "Range: bytes=0-1879" -I http://192.168.9.160:8082/ts/record/test.ts
```
