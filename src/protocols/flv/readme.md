# HTTP-FLV 设计方案

`src/protocols/flv` 实现 HTTP-FLV 拉流播放。直播输入来自 `MediaStreamHub` 或公共转码输出，VOD 输入来自 VOD common 生成的 `_packaged` 静态 FLV 产物。第一阶段不接收 FLV 推流，只提供 HTTP 拉流。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/flv/server.rs` | FLV HTTP 路由、直播流式响应、VOD 静态文件响应、订阅者统计 |
| `src/protocols/flv/writer.rs` | FLV header 和 FLV tag 编码 |
| `src/protocols/flv/mod.rs` | FLV 模块导出入口 |
| `src/protocols/http/server.rs` | HTTP 媒体统一监听入口，根据 path prefix 分发 |
| `src/media/rtmp.rs` | `StreamDescriptor`/`EncodedFrame` 与 RTMP/FLV message 互转 |
| `src/media/transcode.rs` | 公共直播转码模块，输出 FLV 兼容的 H.264/AAC |
| `src/core/registry.rs` | 订阅者、下行流量和控制台展示 |

## 数据链路

```text
RTMP/RTSP publish
  -> MediaStreamHub
  -> optional public transcode
  -> media::rtmp::bootstrap_messages/message_from_frame
  -> FLV header + tag stream
  -> HTTP player

record file
  -> VOD package worker
  -> record_dir/_packaged/<stream>/flv/archive.flv
  -> HTTP Range/streaming static response
  -> HTTP player
```

拉流请求会注册为控制台订阅者：

```text
protocol = flv
transport = http
```

## 配置

```toml
[protocols.flv]
enable = true
port = 8082
path_prefix = "/flv"
subscriber_timeout_ms = 15000
```

| 字段 | 含义 |
| --- | --- |
| `enable` | 是否启用 HTTP-FLV 拉流 |
| `port` | HTTP-FLV 监听端口；如果其他 HTTP 媒体协议同端口启用，会复用同一个 listener |
| `path_prefix` | URL 前缀，默认 `/flv` |
| `subscriber_timeout_ms` | 预留的订阅者超时配置；长连接断开时会立即移除订阅者 |

当 HLS、FLV、WS-FLV、TS 同时启用时，`src/protocols/http` 会按端口分组启动 axum listener。同端口承载多个前缀；端口不同则分别监听。

## URL

```text
http://host:port/flv/live/test.flv
http://host:port/flv/live/test
http://host:port/flv/record/test.flv
http://host:port/flv/record/test
```

`record` 来自 VOD 配置的 `app`，`test` 对应 `record_dir` 下的源文件和 `_packaged/test/flv/archive.flv`。

## 当前能力

- 支持直播 HTTP-FLV 拉流。
- 支持 FLV VOD 静态播放，URL 映射到 VOD `_packaged` FLV 产物。
- 支持 FLV VOD `Range: bytes=` 请求和大文件分块读取。
- 直接输出支持 H.264 + AAC。
- 非 H.264/AAC 源流会通过公共转码模块生成 FLV 兼容输出。
- 支持公共转码 query：`profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset`。
- 控制台显示 FLV 拉流者和下行流量。

## 当前限制

- 第一阶段不支持 FLV 推流。
- 第一阶段直播输出 codec 只接受 H.264/AAC，其他目标 codec 会返回 `415 Unsupported Media Type`。
- FLV VOD 当前依赖静态打包产物；未打包时返回 `202 Accepted`，打包失败时返回 `500`。

## 命令

RTMP 推流，HTTP-FLV 播放：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/test
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/flv/live/test.flv
```

RTSP 推流，HTTP-FLV 播放：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/flv/live/test.flv
```

请求公共转码变体：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/flv/live/test.flv?profile=ll720p&vbitrate=1800k&abitrate=128k&fps=25"
```

显式请求 FLV 兼容 codec：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/flv/live/test.flv?vcodec=h264&acodec=aac"
```

保存直播 FLV：

```bash
curl -L http://192.168.9.160:8082/flv/live/test.flv -o live-test.flv
```

VOD FLV 播放：

```bash
ffplay http://192.168.9.160:8082/flv/record/test.flv
```

下载 VOD FLV：

```bash
curl -L http://192.168.9.160:8082/flv/record/test.flv -o record-test.flv
```

验证 VOD Range：

```bash
curl -H "Range: bytes=0-1023" -I http://192.168.9.160:8082/flv/record/test.flv
```

## 低延迟建议

- 推流端使用 `-tune zerolatency`。
- 关闭 B 帧：`-bf 0`。
- GOP 控制在 1 秒以内，例如 25fps 用 `-g 25`，30fps 用 `-g 30`。
- 播放端使用 `-fflags nobuffer -flags low_delay -framedrop`。

## 后续计划

1. 补充 HTTP-FLV 独立 subscriber cleanup 和连接级错误指标。
2. 评估 Enhanced FLV 输出 H.265/Opus/AV1/VP9 的播放器兼容性。
