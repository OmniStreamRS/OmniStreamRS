# HLS 设计方案

`src/protocols/hls` 实现 HTTP HLS 拉流播放。直播输入来自 `MediaStreamHub` 或公共转码输出，VOD 输入来自 VOD common 生成的 `_packaged` 静态产物。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/http/server.rs` | HTTP 媒体统一监听、端口分组、路由分发 |
| `src/protocols/hls/server.rs` | HLS playlist/segment 路由、HLS VOD、订阅者统计 |
| `src/protocols/hls/segmenter.rs` | 订阅 `MediaStreamHub`，按关键帧切 HLS segment |
| `src/protocols/hls/mpegts.rs` | 自实现 MPEG-TS muxer，输出 PAT/PMT/PES/TS packet |
| `src/protocols/hls/playlist.rs` | 生成 live playlist |
| `src/protocols/hls/mod.rs` | HLS 模块导出入口 |

## 数据链路

```text
RTMP/RTSP publish
  -> MediaStreamHub
  -> optional public transcode
  -> HLS live segmenter
  -> m3u8 + ts
  -> HTTP player

record file
  -> VOD package worker
  -> record_dir/_packaged/<stream>/hls
  -> HLS static file server
  -> HTTP player
```

HLS 不接收推流，只提供 HTTP 拉流播放。HTTP 监听由 `src/protocols/http` 统一启动；HLS 与 HTTP-FLV、WebSocket-FLV、HTTP-TS 同端口时复用同一个 listener，不同端口时分别启动 listener。默认使用 `/hls` 前缀分发。拉流请求会注册为控制台订阅者：

```text
protocol = hls
transport = http
```

## 配置

```toml
[protocols.hls]
enable = true
port = 80
path_prefix = "/hls"
segment_duration_ms = 1000
playlist_window = 5
segment_cache_ttl_ms = 30000
subscriber_timeout_ms = 15000
low_latency = false
```

| 字段 | 含义 |
| --- | --- |
| `enable` | 是否启动 HLS HTTP 服务 |
| `port` | HLS HTTP 监听端口；如果其他 HTTP 媒体协议同端口启用，会共同使用一个 listener |
| `path_prefix` | URL 前缀，默认 `/hls` |
| `segment_duration_ms` | 目标分片时长，默认 1000ms |
| `playlist_window` | playlist 保留的 segment 数 |
| `segment_cache_ttl_ms` | segment 缓存保留时间，当前第一阶段按窗口保留 |
| `subscriber_timeout_ms` | HLS 请求超过该时间未刷新后，从控制台订阅者列表移除 |
| `low_latency` | LL-HLS 预留开关，第一阶段暂不启用 partial segment |

## URL

```text
http://host:port/hls/live/test/index.m3u8
http://host:port/hls/live/test/000001.ts
http://host:port/hls/record/test/index.m3u8
http://host:port/hls/record/test/segment-000000.ts
```

## 当前能力

- 支持直播 HLS 拉流。
- 支持 HLS VOD 静态播放，URL 直接映射 VOD `_packaged` HLS 产物。
- HLS 直接输出支持 H.264 + AAC。
- 非 H.264/AAC 源流会通过公共转码模块生成 HLS 兼容输出。
- 支持公共转码 query：`profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset`。
- H.264 AVCC 转 AnnexB。
- AAC raw access unit 补 ADTS。
- 自实现 PAT/PMT/PES/TS packet。
- 控制台显示 HLS 拉流者和下行流量。
- segment 按视频关键帧切分。

## 当前限制

- 第一阶段不支持 HLS 推流。
- 第一阶段不支持 LL-HLS partial segment。
- 第一阶段不支持 H.265、Opus、AV1 直接 HLS 输出。
- HLS 请求的输出 codec 只接受 H.264/AAC，其他目标 codec 会返回 `415 Unsupported Media Type`。
- HLS VOD 当前依赖静态打包产物；未打包时返回 `202 Accepted`，打包失败时返回 `500`。

## 命令

RTMP 推流，HLS 播放：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 25 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/test
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:80/hls/live/test/index.m3u8
```

RTSP 推流，HLS 播放：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 25 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:80/hls/live/test/index.m3u8
```

查看 playlist：

```bash
curl http://192.168.9.160:80/hls/live/test/index.m3u8
```

下载一个 segment：

```bash
curl -o segment.ts http://192.168.9.160:80/hls/live/test/000000.ts
```

请求公共转码变体：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:80/hls/live/test/index.m3u8?profile=ll720p&vbitrate=1800k&abitrate=128k&fps=25"
```

显式请求 HLS 兼容 codec：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:80/hls/live/test/index.m3u8?vcodec=h264&acodec=aac"
```

VOD HLS 播放：

```bash
ffplay http://192.168.9.160:80/hls/record/test/index.m3u8
```

查看 VOD playlist：

```bash
curl http://192.168.9.160:80/hls/record/test/index.m3u8
```

## 低延迟建议

HLS 延迟主要由 GOP、segment 时长和播放器缓冲决定。推荐：

- 推流 GOP 与 `segment_duration_ms` 对齐，例如 25fps 时 `-g 25`。
- 禁用 B 帧：`-bf 0`。
- 使用 `-tune zerolatency`。
- playlist window 不要过大，建议 3 到 5。

## 后续计划

1. 实现 LL-HLS partial segment 和 blocking playlist reload。
2. 增加直播 HLS 磁盘落盘和重启恢复选项。
3. 补充转码变体清理策略和更细粒度状态监测。
4. 为 HLS VOD 增加 Range/大文件流式读取和静态产物清理策略。
