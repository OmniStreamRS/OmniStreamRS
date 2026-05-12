# 配置字段说明

本文说明 `config/default.toml` 中各配置字段的含义。配置结构由 `src/utils/config.rs` 反序列化。

## API

```toml
[api]
enabled = true
secret = "omnistreamrs"
screenshot_path = "./www/screenshot/"
default_screenshot = "./www/logo.png"
```

| 字段 | 含义 |
| --- | --- |
| `enabled` | 是否启动 HTTP API 服务。关闭后控制台依赖的接口也不可用。 |
| `secret` | API 鉴权密钥，供需要鉴权的接口校验使用。 |
| `screenshot_path` | 截图任务输出目录。 |
| `default_screenshot` | 没有截图或截图失败时使用的默认图片。 |

## 日志

```toml
[log]
level = "debug"

[log.console]
enabled = true

[log.file]
enabled = true
directory = "./logs"
rolling = "daily"
```

| 字段 | 含义 |
| --- | --- |
| `log.level` | 日志级别，例如 `debug`、`info`、`warn`、`error`。 |
| `log.console.enabled` | 是否输出日志到控制台。 |
| `log.file.enabled` | 是否输出日志到文件。 |
| `log.file.directory` | 文件日志目录。 |
| `log.file.rolling` | 文件滚动策略，支持 `never`、`minutely`、`hourly`、`daily`。 |

## RTMP

```toml
[protocols.rtmp]
enable = true
port = 1935
```

| 字段 | 含义 |
| --- | --- |
| `enable` | 是否启动 RTMP 服务。 |
| `port` | RTMP 监听端口。默认 `1935`。 |

## RTSP

```toml
[protocols.rtsp]
enable = true
port = 8554
```

| 字段 | 含义 |
| --- | --- |
| `enable` | 是否启动 RTSP 服务。 |
| `port` | RTSP 监听端口。默认 `8554`。 |

## HLS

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
| `enable` | 是否启动 HLS HTTP 拉流服务。 |
| `port` | HLS HTTP 监听端口。Linux 下监听 `80` 通常需要管理员权限。 |
| `path_prefix` | HLS URL 前缀。默认 `/hls`。 |
| `segment_duration_ms` | 目标分片时长，单位毫秒。当前按视频关键帧切片。 |
| `playlist_window` | playlist 中保留的 segment 数。值越小延迟越低，但抗抖动越弱。 |
| `segment_cache_ttl_ms` | segment 缓存保留时间，第一阶段主要由窗口控制。 |
| `subscriber_timeout_ms` | HLS 客户端超过该时间没有继续请求后，从控制台订阅者列表移除。 |
| `low_latency` | LL-HLS 预留开关。第一阶段普通 HLS 使用短分片降延迟。 |

当前 HLS live 直接输出支持 H.264 + AAC。非兼容源流会通过公共转码模块生成 HLS 兼容输出，播放 URL 可携带 `profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset` 等 query 参数。HLS 目标 codec 只接受 H.264/AAC。

## FLV

```toml
[protocols.flv]
enable = true
port = 8082
path_prefix = "/flv"
subscriber_timeout_ms = 15000
```

HTTP-FLV 提供直播和 VOD 拉流，不接收推流。直播输入来自 `MediaStreamHub` 或公共转码输出，VOD 输入来自 `_packaged/<stream>/flv/archive.flv`，支持 `Range: bytes=` 和大文件分块读取。HLS 和 FLV 的 HTTP 监听由 `src/protocols/http` 统一管理；同端口复用 listener，通过 `/hls` 和 `/flv` 前缀分发，不同端口则分别启动 listener。

当前 HTTP-FLV live 直接输出支持 H.264 + AAC。非兼容源流会通过公共转码模块生成 FLV 兼容输出，播放 URL 可携带 `profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset` 等 query 参数。FLV 目标 codec 只接受 H.264/AAC。

## WebSocket-FLV

```toml
[protocols.ws_flv]
enable = true
port = 8082
path_prefix = "/ws-flv"
subscriber_timeout_ms = 15000
ping_interval_ms = 10000
```

WebSocket-FLV 提供直播和 VOD 拉流，不接收推流。直播输入来自 `MediaStreamHub` 或公共转码输出；VOD 输入来自 `_packaged/<stream>/flv/archive.flv`，并可通过 `start_ms`/`seek_ms` query 依赖 `archive.flv.index.json` 从最近关键帧边界开始发送；输出为 WebSocket binary FLV frame。端口与 HLS/HTTP-FLV 相同时复用 listener；不同时由 `src/protocols/http` 分端口启动 listener。

当前 WebSocket-FLV 直接输出支持 H.264 + AAC。非兼容源流会通过公共转码模块生成兼容输出，播放 URL 支持和 HTTP-FLV 相同的转码 query。`ping_interval_ms` 控制服务端 ping 频率，用于探测断开的 WebSocket 连接。

## HTTP-TS

```toml
[protocols.ts]
enable = true
port = 8082
path_prefix = "/ts"
subscriber_timeout_ms = 15000
```

HTTP-TS 提供直播和 VOD 拉流，不接收推流。直播输入来自 `MediaStreamHub` 或公共转码输出，并以 `video/mp2t` 持续输出 MPEG-TS 字节流；VOD 输入来自 `_packaged/<stream>/ts/archive.ts`，支持 `Range: bytes=` 和大文件分块读取。端口与 HLS/HTTP-FLV/WebSocket-FLV 相同时复用 listener；不同时由 `src/protocols/http` 分端口启动 listener。

当前 HTTP-TS 直接输出支持 H.264 + AAC。非兼容源流会通过公共转码模块生成兼容输出，播放 URL 支持公共转码 query。TS 目标 codec 只接受 H.264/AAC。

## WebSocket-TS

```toml
[protocols.ws_ts]
enable = true
port = 8082
path_prefix = "/ws-ts"
subscriber_timeout_ms = 15000
ping_interval_ms = 10000
```

WebSocket-TS 提供直播和 VOD 拉流，不接收推流。直播输入来自 `MediaStreamHub` 或公共转码输出，并以 WebSocket binary frame 发送 MPEG-TS 字节；VOD 输入来自 `_packaged/<stream>/ts/archive.ts`。端口与 HLS/HTTP-FLV/WebSocket-FLV/HTTP-TS 相同时复用 listener；不同时由 `src/protocols/http` 分端口启动 listener。

当前 WebSocket-TS 直接输出支持 H.264 + AAC。非兼容源流会通过公共转码模块生成兼容输出，播放 URL 支持公共转码 query。`ping_interval_ms` 控制服务端 ping 频率，用于探测断开的 WebSocket 连接。

## HTTP-fMP4

```toml
[protocols.fmp4]
enable = true
port = 8082
path_prefix = "/fmp4"
subscriber_timeout_ms = 15000
```

HTTP-fMP4 提供直播和 VOD 拉流，不接收推流。直播输入来自 `MediaStreamHub` 或公共转码输出，并以 `video/mp4` 持续输出 `ftyp+moov` 和 `moof+mdat` fragment；VOD 输入来自 `_packaged/<stream>/fmp4/archive.mp4` 并支持 HTTP Range。端口与 HLS/HTTP-FLV/WebSocket-FLV/HTTP-TS/WebSocket-TS 相同时复用 listener；不同时由 `src/protocols/http` 分端口启动 listener。

当前 HTTP-fMP4 直接输出支持 H.264 + AAC。非兼容源流会通过公共转码模块生成兼容输出，播放 URL 支持公共转码 query。fMP4 目标 codec 只接受 H.264/AAC。

## VOD

RTMP 和 RTSP 各有一份 VOD 配置，字段含义相同：

```toml
[protocols.rtmp.vod]
[protocols.rtsp.vod]
```

| 字段 | 含义 |
| --- | --- |
| `enable` | 是否启用点播能力。关闭后该协议不会查找或播放录制文件。 |
| `app` | 点播 app 名。默认 `record`，例如 `rtmp://host/record/test` 或 `rtsp://host:8554/record/test`。 |
| `record_dir` | 点播文件根目录。请求 `record/test` 会在该目录下查找 `test.mp4`、`test.flv` 等文件。 |
| `auto_fallback` | 直播流不存在时，是否自动尝试同名点播文件。关闭后通常只有请求 VOD app 才会走点播。 |
| `allow_seek` | 是否允许 seek。RTMP 对应 seek 命令，RTSP 对应 `Range: npt=`。 |
| `allow_pause` | 是否允许暂停/恢复。RTMP 对应 pause 命令，RTSP 对应 `PAUSE` 后再次 `PLAY`。 |
| `supported_extensions` | 可被扫描和查找的文件扩展名。默认包含 `flv`、`mp4`、`mov`、`mkv`、`webm`、`m4v`。 |
| `index_cache_ttl_ms` | VOD 资产索引缓存 TTL，单位毫秒。缓存期内重复查询不会频繁扫描目录。 |
| `warm_index_on_start` | 启动时是否预热 VOD 索引。开启后首次查询更快，但启动阶段会增加扫描开销。 |
| `auto_package` | 是否启动自动静态打包 worker，用于生成 HLS/FLV/TS/fMP4 等静态产物。协议服务启动时会为启用的 VOD 配置启动 worker。 |
| `package_poll_interval_ms` | 自动打包 worker 轮询间隔，单位毫秒。 |
| `package_concurrency` | 同时运行的打包任务数量。值越大处理越快，但 CPU/IO 压力也越大。 |
| `package_max_retries` | 单个打包任务失败后的最大重试次数。 |
| `package_retry_backoff_ms` | 打包失败后的初始重试等待时间，单位毫秒。 |
| `package_retry_backoff_max_ms` | 打包失败后的最大退避等待时间，单位毫秒。 |
| `package_backend` | 打包任务协调后端。当前实现重点是 `local` 和 `filesystem_lease`；`redis_queue`、`db_queue` 是预留后端，尚未完整实现。 |
| `package_node_id` | 当前节点 ID。`filesystem_lease` 模式下用于标识租约持有者，避免多节点重复打包同一文件。 |
| `package_lease_ttl_ms` | 打包租约过期时间，单位毫秒。节点异常退出后，超过该时间其他节点可以接手任务。 |

### VOD 配置建议

只做本机点播：

```toml
enable = true
app = "record"
record_dir = "./www/record"
auto_package = false
```

需要控制台快速列出文件：

```toml
index_cache_ttl_ms = 5000
warm_index_on_start = true
```

多节点共享录制目录：

```toml
package_backend = "filesystem_lease"
package_node_id = "omnistreamrs-node-1"
package_lease_ttl_ms = 600000
```

## Webhook

```toml
[webhook]
enable = false
max_retry = 2
timeout_ms = 5000
workers = 2
secret = "omni-stream-webhook-2025"
server_id = "omni-rs-node-01"
endpoints = [
    { url = "https://your-server.com/webhook", headers = { Token = "test123" } }
]
```

| 字段 | 含义 |
| --- | --- |
| `enable` | 是否启用 webhook 事件推送。 |
| `max_retry` | webhook 推送失败后的最大重试次数。 |
| `timeout_ms` | 单次 webhook 请求超时时间，单位毫秒。 |
| `workers` | webhook 异步发送 worker 数量。 |
| `secret` | webhook 签名密钥。接收端可用它校验事件来源和内容完整性。 |
| `server_id` | 当前服务节点 ID，会随事件一起发送，便于多节点定位来源。 |
| `endpoints` | webhook 接收端列表。每项包含 `url` 和自定义 `headers`。 |

## 常见组合

直播服务最小配置：

```toml
[protocols.rtmp]
enable = true
port = 1935

[protocols.rtsp]
enable = true
port = 8554
```

关闭所有 VOD：

```toml
[protocols.rtmp.vod]
enable = false

[protocols.rtsp.vod]
enable = false
```

只启用 RTSP 点播：

```toml
[protocols.rtmp.vod]
enable = false

[protocols.rtsp.vod]
enable = true
app = "record"
record_dir = "./www/record"
```
