# Media 模块设计方案

`src/media` 是协议无关的媒体层。协议模块负责接入各自的网络协议，进入媒体层后统一表达为 `StreamDescriptor` + `EncodedFrame`，再由 RTMP、RTSP、HLS、转码或后续 WebRTC 消费。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/media/hub.rs` | `MediaStreamHub`、`StreamDescriptor`、`TrackDescriptor`、`EncodedFrame`、GOP 缓存 |
| `src/media/rtp_hub.rs` | `RtpStreamHub`，原始 RTP 包低延迟分发 |
| `src/media/rtmp.rs` | RTMP/Enhanced RTMP message 与统一媒体模型互转 |
| `src/media/codecs.rs` | AVCC/HVCC/AAC 配置解析、NALU 切分、codec 辅助函数 |
| `src/media/transcode.rs` | 公共直播转码模块，输入/输出都是 `MediaStreamHub` |
| `src/media/mod.rs` | 媒体层导出入口 |

## 数据模型

### StreamDescriptor

`StreamDescriptor` 描述一条流的媒体结构：

- `stream_id`：统一流 ID，例如 `live/test`。
- `tracks`：视频、音频轨道列表。
- `metadata`：RTMP metadata、宽高、码率等可选信息。

`TrackDescriptor` 是协议间传递 codec 能力的核心字段：

- `track_id`：固定约定 `0=video`，`1=audio`。
- `kind`：`Video` 或 `Audio`。
- `codec`：统一 codec 枚举，例如 H.264、H.265、AAC、Opus。
- `clock_rate`：RTP 或音频采样时钟。
- `decoder_config`：H.264 AVCC、H.265 HVCC、AAC AudioSpecificConfig 等。

### EncodedFrame

`EncodedFrame` 是跨协议分发的最小媒体单位：

- `track_id`：对应 `TrackDescriptor.track_id`。
- `dts_ms`：毫秒级解码时间戳。
- `pts_ms`：毫秒级显示时间戳。
- `keyframe`：视频关键帧标记。
- `payload`：协议无关的编码载荷。

重要约定：

- 进入 `MediaStreamHub` 的时间戳必须是同一条流内可比较的毫秒时间轴。
- RTSP RTP 的随机 timestamp 起点要在 RTSP ingest 侧归一化，不能把原始 RTP timestamp 直接写进 `EncodedFrame`。
- H.264/H.265 frame payload 使用长度前缀 NALU 格式，RTMP 和 RTSP packetizer 都基于这个格式工作。
- AAC frame payload 是裸 AAC AU，不包含 RTP AU header，也不包含 FLV audio tag header。

## MediaStreamHub

`MediaStreamHub` 是跨协议通用 Hub：

```text
protocol ingest
  -> StreamDescriptor
  -> EncodedFrame
  -> MediaStreamHub
  -> RTMP / RTSP / HLS / transcode / future protocols
```

职责：

- 管理发布状态，避免同一 `stream_id` 被多个发布者同时占用。
- 广播 `MediaEvent::Descriptor`、`MediaEvent::Frame`、`MediaEvent::Closed`。
- 维护 GOP cache，拉流者加入时可先拿 snapshot。
- 以关键帧清空旧 GOP，避免新订阅者从过期参考帧开始。

不做的事：

- 不解析网络协议。
- 不执行协议封包。
- 不做转码决策。
- 不保存原始 RTP 包。

## RtpStreamHub

`RtpStreamHub` 是 RTSP 专用的低延迟 raw RTP Hub：

```text
RTSP RTP ingest
  -> RtpStreamHub(RtpLivePacket)
  -> RTSP player raw forwarding
```

职责：

- 缓存和广播完整 RTP 包。
- 使用 H.264 IDR、H.265 IRAP 检测清理 GOP cache。
- 服务 RTSP→RTSP 的最低延迟路径。

它和 `MediaStreamHub` 是互补关系：

| Hub | 存储格式 | 服务对象 | 典型路径 |
| --- | --- | --- | --- |
| `RtpStreamHub` | 原始 RTP 包 | RTSP 播放器 | RTSP 推流 -> RTSP 拉流 |
| `MediaStreamHub` | `EncodedFrame` | 所有协议 | RTSP/RTMP 推流 -> RTMP/RTSP/HLS/转码 |

## RTMP 适配

`src/media/rtmp.rs` 是 RTMP 和统一媒体模型之间的边界：

- `update_descriptor_from_message`：从 metadata、sequence header 更新 `StreamDescriptor`。
- `frame_from_message`：RTMP audio/video message 转 `EncodedFrame`。
- `bootstrap_messages`：从 `StreamDescriptor` 生成 metadata 和 sequence header。
- `message_from_frame`：`EncodedFrame` 转 RTMP/Enhanced RTMP message。

RTMP 输出当前覆盖：

- H.264/AVC
- Enhanced RTMP H.265/HEVC
- Enhanced RTMP AV1/VP9
- AAC
- Enhanced RTMP Opus

## 公共转码

`src/media/transcode.rs` 是直播公共转码模块：

```text
source MediaStreamHub
  -> ffmpeg stdin FLV
  -> ffmpeg stdout FLV
  -> output MediaStreamHub
```

关键设计：

- 按 `source_stream_id + target video codec + target audio codec + profile + resolution + fps + gop + bitrate + preset` 复用实例。
- RTMP、RTSP、HLS 直播共享同一个转码任务。
- 引用计数管理生命周期。
- 最后一个引用释放后延迟 10 秒关闭，快速重连可以复用。
- 输出状态写入 `TranscodeRuntimeInfo`，供 API 和控制台展示。
- 支持公共 query 指定 `profile`、`vbitrate`、`abitrate`、`resolution`、`fps`、`gop`、`preset`。

当前公共转码用于直播。HLS 会在源流不是 H.264/AAC 或 URL query 请求变体时复用该模块，输出 HLS 兼容的 H.264/AAC。RTMP 点播转码仍在 `src/protocols/rtmp/transcode.rs`，因为点播需要保留 seek、pause、倍速 pacing 等播放控制。

## 时间戳规则

媒体层约定 `EncodedFrame.dts_ms/pts_ms` 已经可直接用于目标协议：

- RTMP 推流进入媒体层时使用 RTMP message timestamp。
- RTSP 推流进入媒体层时由 RTSP session 将 RTP timestamp 归一化为 0 起点毫秒时间。
- 同一 track 的 DTS 必须单调递增。
- PTS 不应早于 DTS。
- 跨协议输出不要再次做大幅时间轴重写，只做目标协议要求的封装转换。

## 扩展新协议

接入新推流协议时建议：

1. 解析协议自己的媒体描述，生成 `StreamDescriptor`。
2. 激活 `MediaStreamHub`。
3. 把输入媒体包转换成 `EncodedFrame`。
4. 保证时间戳已归一化，载荷格式符合媒体层约定。
5. 写入 `StreamRegistry` 的 source protocol、transport、media info、上行字节。

接入新拉流协议时建议：

1. 从 `MediaStreamHub` 获取 descriptor 和 snapshot。
2. 等关键帧后开始发送视频。
3. 将 `EncodedFrame` 封装成目标协议格式。
4. 更新 subscriber bytes 和订阅者协议/通道信息。

HLS live 当前也属于拉流协议：它订阅 `MediaStreamHub` 或公共转码输出，把 H.264 + AAC 封装为 MPEG-TS segment，并通过 HTTP 返回 m3u8/ts。

## 常见问题

### RTSP 推流转 RTMP 音频卡顿

优先检查两个点：

- RTSP RTP timestamp 是否在写入 `MediaStreamHub` 前归一化。
- AAC RTP 包是否拆出了所有 AU，而不是只取第一个 AU。

### 新拉流者黑屏

通常是 GOP cache 没有从关键帧开始，或 descriptor 缺少 decoder config。先检查 `StreamDescriptor.video().decoder_config` 和 GOP cache 清理策略。

### 转码状态不更新

检查 `media/transcode.rs` 的 `TranscodeRuntime`，确认 descriptor ready、frames out、bytes out 和 last error 是否写入。
