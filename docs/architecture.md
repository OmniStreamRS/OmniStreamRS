# 架构总览

本文是 OmniStreamRS 的横向架构说明，用来快速理解 RTMP、RTSP、VOD、Media、Core、API、Console 之间的关系。

## 总体架构

```text
RTMP server
  -> RTMP handshake/chunk/AMF0
  -> media::rtmp adapter
  -> MediaStreamHub

RTSP server
  -> RTSP request/session
  -> SDP / RTP / RTCP
  -> RtpStreamHub       # RTSP->RTSP raw low latency
  -> MediaStreamHub     # cross-protocol

VOD common
  -> find/probe/index/package recordings
  -> RTMP VOD playback
  -> RTSP VOD playback

Media layer
  -> StreamDescriptor + EncodedFrame
  -> MediaStreamHub / RtpStreamHub / shared transcode

Core layer
  -> StreamRegistry
  -> stream/subscriber/traffic/rtcp/transcode state

API + Console
  -> read StreamRegistry
  -> show live/vod/subscribers/transcodes/metrics
```

## 模块职责

| 模块 | 主要职责 | 不负责 |
| --- | --- | --- |
| `protocols/rtmp` | RTMP 握手、chunk、命令、推流、拉流、RTMP VOD | 原始 RTP、RTCP |
| `protocols/rtsp` | RTSP 方法、SDP、RTP/RTCP、RTSP 推拉流、RTSP VOD | RTMP chunk |
| `protocols/vod` | VOD 源文件查找、探测、索引、打包、租约 | 协议播放输出 |
| `media` | 统一媒体模型、Hub、RTMP 适配、公共直播转码 | 协议 socket 管理 |
| `core` | 运行时注册表、流量、订阅者、RTCP、转码状态 | 媒体帧转发 |
| `api` | 暴露运行时状态和控制接口 | 媒体处理 |
| `www/console.html` | 展示流列表、协议、流量、RTCP、转码 | 服务端状态计算 |

## 核心数据模型

`MediaStreamHub` 使用统一媒体模型：

```text
StreamDescriptor
  -> stream_id
  -> tracks
  -> metadata

EncodedFrame
  -> track_id
  -> dts_ms
  -> pts_ms
  -> keyframe
  -> payload
```

关键约定：

- `track_id = 0` 表示视频，`track_id = 1` 表示音频。
- H.264/H.265 payload 使用长度前缀 NALU。
- AAC payload 是裸 AU。
- 写入 `MediaStreamHub` 的时间戳必须已经在同一条媒体时间轴上。
- RTSP RTP timestamp 进入跨协议路径前要归一化，不能把原始随机起点直接写入 `EncodedFrame`。

## 双 Hub 设计

| Hub | 数据格式 | 服务对象 | 目标 |
| --- | --- | --- | --- |
| `RtpStreamHub` | 原始 RTP 包 | RTSP 播放器 | RTSP->RTSP 最低延迟 |
| `MediaStreamHub` | `EncodedFrame` | RTMP/RTSP/HLS/转码/后续协议 | 跨协议复用 |

RTSP 推流会双写：

```text
RTP packet
  -> RtpStreamHub
  -> RtpDepacketizer
  -> RtpMediaClock
  -> MediaStreamHub
```

RTMP 推流只写 `MediaStreamHub`，因为它没有原始 RTP 层。

## 链路矩阵

| 输入 | 输出 | 默认路径 | 是否转码 | 低延迟级别 |
| --- | --- | --- | --- | --- |
| RTMP live | RTMP live | `MediaStreamHub -> RTMP` | 按 query | 中 |
| RTMP live | RTSP live | `MediaStreamHub -> RTP packetizer` | 按 query | 中 |
| RTMP/RTSP live | HLS live | `MediaStreamHub -> MPEG-TS segmenter` | 按 query 或自动 HLS 兼容转码 | 中 |
| RTSP live | RTSP live | `RtpStreamHub -> raw RTP` | 默认不转码 | 高 |
| RTSP live | RTMP live | `MediaStreamHub -> RTMP` | 按 query | 中 |
| VOD file | RTMP VOD | `FFmpeg demux -> RTMP message` | RTMP VOD 专用链路 | 文件 pacing |
| VOD file | RTSP VOD | `FFmpeg demux -> RTP packetizer` | 暂无公共转码 | 文件 pacing |
| VOD file | HLS VOD | `_packaged/<stream>/hls` | 静态打包阶段决定 | 静态文件 |

## RTSP 低延迟路径

RTSP->RTSP 优先选择 raw RTP：

```text
RTSP publisher
  -> ANNOUNCE
  -> SETUP
  -> RECORD
  -> interleaved RTP
  -> RtpStreamHub
  -> RTSP subscriber
```

优化点：

- 不拆 RTP、不重新封 RTP。
- 保留原始 sequence/timestamp/SSRC。
- GOP snapshot 用 H.264 IDR / H.265 IRAP 检测。
- 播放侧过滤 snapshot 与实时队列重叠导致的旧 RTP sequence。

## 跨协议路径

跨协议播放统一走 `MediaStreamHub`：

```text
protocol ingest
  -> descriptor
  -> encoded frames
  -> MediaStreamHub
  -> target protocol adapter
```

RTSP 推流转 RTMP 的关键处理：

- RTP timestamp 每个 track 可能有独立随机起点。
- RTSP ingest 用 `RtpMediaClock` 转为 0 起点毫秒时间。
- DTS 保证单调。
- AAC RTP 多 AU 必须拆成多个 `EncodedFrame`。

## 转码架构

直播公共转码：

```text
source MediaStreamHub
  -> ffmpeg stdin FLV
  -> ffmpeg stdout FLV
  -> output MediaStreamHub
```

实例 key：

```text
source_stream_id + target_video_codec + target_audio_codec
```

RTMP、RTSP 和 HLS 直播请求相同目标 codec 时复用同一个实例。最后一个引用释放后延迟关闭，避免短时间重连反复启动 ffmpeg。

## VOD 架构

VOD common：

```text
record_dir
  -> scan/probe/index
  -> VodSource
  -> protocol VOD player
```

协议播放：

- RTMP VOD：FFmpeg demux 后转 RTMP message，支持 seek/pause/rate。
- RTSP VOD：FFmpeg demux 后转 RTP packetizer，当前支持基础 DESCRIBE/SETUP/PLAY。

## Core 与观测

`StreamRegistry` 聚合运行时状态：

- 流类型：live、vod、custom。
- 源协议、源通道、源 codec。
- 当前输出 codec。
- 发布者和订阅者。
- 上行流量、下行流量。
- RTSP UDP RTCP RR 指标。
- 公共转码实例状态。

Console 不直接推导协议状态，而是通过 API 读取 registry 展示。

## 后续架构方向

1. RTSP UDP 推流 ingest。
2. RTSP VOD 完整 Range/Scale/seek。
3. RTMP VOD 转码迁移到公共转码框架。
4. HLS VOD Range/大文件流式读取和静态产物清理策略。
5. VOD Redis/DB 分布式打包队列。
6. 更完整的链路级 metrics 和 tracing。
