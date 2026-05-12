# API 与控制台字段说明

本文说明流列表 API 与控制台展示字段的含义。字段主要来自 `src/core/registry.rs`。

## 数据来源

```text
protocols/rtmp
  -> StreamRegistry

protocols/rtsp
  -> StreamRegistry

media/transcode
  -> TranscodeRuntimeInfo

api routes
  -> read StreamRegistry
  -> console
```

控制台不直接读取媒体 Hub，而是通过 API 获取 `StreamInfo`。

VOD 资产状态来自 `src/api/routes/vod.rs`，它读取 `src/protocols/vod/vod.rs` 的资产索引和打包队列。

## StreamInfo

| 字段 | 含义 |
| --- | --- |
| `app_id` | app 名，例如 `live`、`record` |
| `stream_id` | app 内流名 |
| `stream_kind` | `live`、`vod`、`custom` |
| `publisher` | 发布者标识，直播通常是 peer addr 或协议名 |
| `source_protocol` | 源协议，例如 `rtmp`、`rtsp`、`file` |
| `source_transport` | 源通道，例如 `tcp`、`udp` |
| `source_video_codec` | 源视频 codec |
| `source_audio_codec` | 源音频 codec |
| `source_path` | VOD 源文件路径 |
| `source_url` | 外部源 URL，预留 |
| `duration_ms` | VOD 时长 |
| `online` | 当前订阅者数量 |
| `subscribers` | 在线拉流者列表 |
| `created_at` | 创建时间，毫秒时间戳 |
| `video_codec` | 当前流媒体信息中的视频 codec |
| `audio_codec` | 当前流媒体信息中的音频 codec |
| `width` / `height` | 视频宽高 |
| `fps` | 帧率 |
| `video_bitrate` / `audio_bitrate` | 码率，kbps |
| `gop` | GOP 信息 |
| `publisher_bytes` | 上行字节数 |
| `subscriber_bytes` | 下行字节数总和 |
| `transcodes` | 公共转码实例状态 |

## 协议和通道

控制台里“协议”和“通道”是两个概念：

| 概念 | 示例 | 含义 |
| --- | --- | --- |
| 推流协议 | `RTMP`、`RTSP`、`FILE` | 媒体从哪里进来 |
| 推流通道 | `TCP`、`UDP` | 推流使用的传输方式 |
| 拉流协议 | `RTMP`、`RTSP` | 客户端用什么协议播放 |
| 拉流通道 | `TCP`、`UDP` | RTSP 拉流 RTP 传输方式，RTMP 固定 TCP |
| HLS 拉流 | `HLS` / `HTTP` | HLS playlist/segment 请求会作为软在线订阅者展示 |
| HTTP-TS 拉流 | `TS` / `HTTP` | 独立 TS HTTP 响应会作为在线订阅者展示 |
| WebSocket-TS 拉流 | `WS-TS` / `WEBSOCKET` | WebSocket binary TS frame 响应会作为在线订阅者展示 |

示例：

- RTSP 推流、RTMP 播放：源协议 RTSP，源通道 TCP，订阅者协议 RTMP，订阅者通道 TCP。
- RTMP 推流、RTSP UDP 播放：源协议 RTMP，源通道 TCP，订阅者协议 RTSP，订阅者通道 UDP。
- RTMP 推流、HLS 播放：源协议 RTMP，订阅者协议 HLS，订阅者通道 HTTP。
- RTMP 推流、HTTP-TS 播放：源协议 RTMP，订阅者协议 TS，订阅者通道 HTTP。
- RTMP 推流、WebSocket-TS 播放：源协议 RTMP，订阅者协议 WS-TS，订阅者通道 WEBSOCKET。

## 流量字段

| 字段 | 统计口径 |
| --- | --- |
| `publisher_bytes` | 协议 ingest 侧已接收并处理的媒体字节数 |
| `subscriber_bytes` | 所有订阅者写出的媒体字节数汇总 |
| `SubscriberInfo.bytes_out` | 单个订阅者写出的媒体字节数 |

注意：

- 这些不是网卡总流量。
- RTMP 统计的是 RTMP media payload 相关字节。
- RTSP TCP raw 统计 interleaved RTP 写出字节。
- RTSP UDP 统计 RTP socket 写出字节。
- HLS 统计 playlist 和 TS segment HTTP 响应字节。
- HTTP-TS 统计连续 TS HTTP 响应字节。
- WebSocket-TS 统计 binary frame 写出字节。

## SubscriberInfo

| 字段 | 含义 |
| --- | --- |
| `id` | 订阅者 ID |
| `stream_id` | 订阅的完整流 ID |
| `protocol` | `rtmp`、`rtsp` |
| `transport` | `tcp`、`udp` |
| `app` | RTMP app 等协议上下文 |
| `ip` / `port` | 客户端地址拆分 |
| `client_addr` | 客户端完整地址 |
| `message_stream_id` | RTMP message stream id，RTSP 可为 0 |
| `requested_video_codec` | query 请求的视频 codec |
| `requested_audio_codec` | query 请求的音频 codec |
| `video_codec` | 实际或继承得到的视频 codec |
| `audio_codec` | 实际或继承得到的音频 codec |
| `bytes_out` | 该订阅者下行字节 |
| `created_at` | 订阅创建时间 |

## RTCP 字段

RTSP UDP 拉流订阅者可能有 RTCP reception report：

| 字段 | 含义 |
| --- | --- |
| `rtcp_fraction_lost` | 最近 RR fraction lost |
| `rtcp_cumulative_lost` | 累计丢包 |
| `rtcp_jitter` | RTP jitter |
| `rtcp_lsr` | last sender report |
| `rtcp_dlsr` | delay since last sender report |
| `rtcp_rtt_ms` | 根据 compact NTP 估算的 RTT |
| `rtcp_updated_at` | 最近 RTCP 更新时间 |
| `rtcp_samples` | 最近 30 个采样点 |

控制台可用这些字段展示：

- loss 趋势
- jitter 趋势
- RTT 趋势
- 最近上报时间

## TranscodeRuntimeInfo

| 字段 | 含义 |
| --- | --- |
| `key` | 转码实例 key |
| `output_stream_id` | 输出 Hub ID |
| `video_codec` | 目标视频 codec |
| `audio_codec` | 目标音频 codec |
| `status` | `starting`、`running`、`idle`、`stopping`、`failed` |
| `ref_count` | 当前引用数 |
| `descriptor_ready` | 输出 descriptor 是否就绪 |
| `frames_out` | 输出帧数 |
| `bytes_out` | 输出字节数 |
| `started_at` | 启动时间 |
| `updated_at` | 最近更新时间 |
| `last_error` | 最近错误 |

状态解释：

- `starting`：实例已创建，等待 ffmpeg 输出 descriptor。
- `running`：正在被订阅者使用。
- `idle`：无引用，等待延迟关闭。
- `stopping`：即将停止 ffmpeg。
- `failed`：转码任务异常退出。

## 控制台展示建议

流卡片：

- 第一行展示协议、流名、源地址。
- 协议 badge 颜色按协议固定，RTMP 和 RTSP 要保持全局一致。
- 源协议和订阅者协议分开展示。
- 上行流量和下行流量同时展示。

订阅者：

- 展示协议、通道、客户端地址、请求 codec、输出字节数。
- RTSP UDP 展示 RTCP 最新指标和趋势。

转码：

- 展示目标 codec、状态、引用数、descriptor ready、输出帧/字节、last error。

VOD 资产：

- 展示 RTMP/RTSP 两份 VOD 配置对应的资产索引。
- 展示 `source_only`、`packaging`、`partial_ready`、`ready`、`failed`。
- 展示 HLS/FLV/TS/fMP4 静态产物是否就绪。
- 失败资产可通过控制台触发重新入队。

## VOD API

### 获取资产索引

```text
GET /api/vod/assets?protocol=rtmp&page=1&page_size=20
GET /api/vod/assets?protocol=rtsp&refresh=true&page=1&page_size=20
```

Query：

| 字段 | 含义 |
| --- | --- |
| `protocol` | `rtmp` 或 `rtsp`，决定读取哪份 VOD 配置 |
| `refresh` | 是否绕过缓存刷新索引 |
| `page` / `page_size` | 分页参数 |

返回核心字段：

| 字段 | 含义 |
| --- | --- |
| `cache_key` | 索引缓存 key，通常包含 record dir 和 app |
| `refreshed_at_ms` | 索引刷新时间 |
| `asset_count` | 全部资产数量 |
| `pending_package_count` | 待打包资产数量 |
| `list[].packaging_status` | 静态打包状态 |
| `list[].playback` | HLS/FLV/TS/fMP4 播放 URL 和模式 |
| `list[].static_artifacts` | 静态产物路径、URL、ready 状态 |
| `list[].package_task` | 打包任务元数据、失败原因和 lease 信息 |

### 获取打包队列

```text
GET /api/vod/package/tasks?protocol=rtmp
```

返回当前仍需打包的任务列表，适合外部监控或后续接入独立 worker。

### 手动重试打包

```text
POST /api/vod/package/retry
Content-Type: application/json

{"protocol":"rtmp","asset_id":"record__test"}
```

该接口会清理失败标记并更新重试时间，自动打包 worker 下次轮询时会重新处理。

## 常见排查

### 在线人数不对

检查协议层是否在播放开始调用 `subscribe`，在断开、TEARDOWN、deleteStream 时调用 `unsubscribe`。

### 下行流量不涨

检查实际发送媒体包后是否调用 `add_subscriber_bytes`。

### codec 显示不对

检查 `update_media_info`、`update_source_info`、订阅者 requested codec 是否按顺序更新。

### 转码状态不出现

检查 `media/transcode.rs` 是否创建公共转码实例，以及 registry 是否写入 `transcodes`。
