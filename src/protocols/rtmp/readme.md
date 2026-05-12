# RTMP / Enhanced RTMP 设计方案

RTMP 模块负责 RTMP 推流、RTMP 拉流、RTMP 点播、协议控制和跨协议媒体分发。当前实现以 `MediaStreamHub` 为中心，把 RTMP 消息标准化为 `StreamDescriptor` + `EncodedFrame`，再分发给 RTMP、RTSP 等播放协议。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/rtmp/server.rs` | RTMP TCP 监听入口 |
| `src/protocols/rtmp/handle_rtmp_client.rs` | 单连接读写循环、chunk reader、消息分发 |
| `src/protocols/rtmp/handshake.rs` | RTMP 握手 |
| `src/protocols/rtmp/chunk.rs` | RTMP chunk 编解码、消息收发 |
| `src/protocols/rtmp/amf0.rs` | AMF0 命令解析和编码 |
| `src/protocols/rtmp/handle_command.rs` | connect/createStream/play/publish 等命令路由 |
| `src/protocols/rtmp/handle_publish.rs` | RTMP 推流发布和下线 |
| `src/protocols/rtmp/handle_play.rs` | RTMP 直播拉流 |
| `src/protocols/rtmp/handle_vod_play.rs` | RTMP 点播启动 |
| `src/protocols/rtmp/vod.rs` | FFmpeg 点播读取、seek、pause、转封装 |
| `src/protocols/rtmp/transcode.rs` | RTMP 点播按需转码 |
| `src/protocols/rtmp/session_state.rs` | RTMP 连接状态 |
| `src/protocols/rtmp/net_stream_state.rs` | NetStream 状态 |
| `src/protocols/rtmp/session_control.rs` | 踢流、会话控制、控制台操作 |
| `src/media/rtmp.rs` | RTMP 消息和统一媒体模型互转 |
| `src/media/hub.rs` | `MediaStreamHub`，跨协议统一分发 |
| `src/media/transcode.rs` | 共享转码模块，输入/输出均为 `MediaStreamHub` |
| `src/core/registry.rs` | 流列表、推流/拉流者、上下行流量统计 |
| `src/protocols/utils/play_query.rs` | RTMP/RTSP 共用的播放 query 解析、codec 归一化、codec 匹配 |

## 设计目标

- 支持 RTMP 和 Enhanced RTMP。
- 支持 H.264、H.265、AAC、Opus 等当前媒体模型中已有编解码。
- 支持 RTMP 直播推流、直播拉流、点播播放。
- RTMP 推流进入统一媒体层，方便 RTSP、HLS 拉流和后续 WebRTC 扩展。
- RTSP 推流进入统一媒体层后，RTMP 拉流依赖 `MediaStreamHub` 中已经归一化的 `EncodedFrame` 时间戳。
- 拉流端可按请求 codec 参数做转码或过滤。
- 控制台可展示推流协议、通道协议、拉流协议、上下行流量和在线订阅者。

## 核心框架

```text
TCP accept
  -> RTMP handshake
  -> ChunkReader
  -> AMF0 command / audio / video / data
  -> SessionState
  -> MediaStreamHub
  -> RTMP playback / RTSP playback / VOD fallback
```

### RTMP 推流路径

```text
RTMP publisher
  -> handshake
  -> connect/createStream/publish
  -> audio/video/data message
  -> media::rtmp::update_descriptor_from_message
  -> media::rtmp::frame_from_message
  -> MediaStreamHub.ingest(EncodedFrame)
  -> StreamRegistry 更新 source_protocol/source_transport/media_info
```

RTMP 推流没有 RTP 层，所以通道协议固定记录为 `tcp`。

### RTMP 拉流路径

```text
RTMP player
  -> connect/createStream/play
  -> 优先直播 MediaStreamHub
  -> 如果直播不存在，按配置尝试 record/ 点播
  -> MediaEvent::Descriptor/Frame
  -> media::rtmp::message_from_frame
  -> RTMP chunk writer
```

### RTMP 点播路径

```text
play(record/xxx 或 live/xxx)
  -> find_vod_source_rtmp
  -> start_vod_play
  -> FFmpeg demux
  -> 按时间戳 pacing
  -> RTMP message
  -> subscriber bytes 统计
```

### 跨协议路径

```text
RTMP 推流
  -> MediaStreamHub(EncodedFrame)
  -> RTMP 拉流：封装成 RTMP/FLV message
  -> RTSP 拉流：封装成 RTP
```

### RTSP 推流转 RTMP 播放

```text
RTSP publisher
  -> RTP over TCP interleaved
  -> RTSP RtpDepacketizer
  -> RtpMediaClock 归一化为 0 起点媒体时间
  -> AAC RTP 多 AU 拆成多个 EncodedFrame
  -> MediaStreamHub
  -> media::rtmp::message_from_frame
  -> RTMP player
```

这条路径的关键点是 RTMP/FLV 需要同一条时间轴上的单调 DTS。RTSP 原始 RTP timestamp 每个 track 都可能有独立随机起点，所以归一化必须在 RTSP ingest 写入 `MediaStreamHub` 前完成，而不是在 RTMP 播放侧临时修补。

## URL 和查询参数

推流地址：

```text
rtmp://host/live/stream
```

拉流地址：

```text
rtmp://host/live/stream
```

拉流 codec 参数示例：

```text
rtmp://host/live/test?vcodec=h265&acodec=opus
rtmp://host/live/test?video_codec=h264&audio_codec=aac
rtmp://host/live/test?videoCodec=hevc&audioCodec=opus
```

拉流转码 profile 示例：

```text
rtmp://host/live/test?profile=ll720p&vbitrate=1800k&abitrate=128k&fps=25
rtmp://host/live/test?resolution=1280x720&vcodec=h264&acodec=aac&gop=30&preset=veryfast
```

拉流倍速参数示例：

```text
rtmp://host/live/test?speed=1.5
rtmp://host/live/test?rate=0.5
rtmp://host/live/test?playback_rate=2
rtmp://host/live/test?playbackRate=2
```

这些参数用于表达拉流端期望 codec、转码 profile 和播放速度。codec/profile query 的解析规则已经抽到公共逻辑，RTMP、RTSP 和 HLS 共用同一套 key、别名和 codec 归一化规则。RTMP 直播使用 `src/media/transcode.rs` 的公共转码实例，RTMP 点播仍使用 `src/protocols/rtmp/transcode.rs` 的点播转码链路以保留 seek、pause 和倍速 pacing。

当前 codec 别名会归一化为：

| Query 值示例 | 归一化 codec |
| --- | --- |
| `h264`, `x264`, `avc`, `avc1` | `AVC/H.264` |
| `h265`, `x265`, `hevc`, `hev1`, `hvc1` | `HEVC/H.265` |
| `aac`, `mp4a` | `AAC` |
| `opus` | `OPUS` |
| `mp3` | `MP3` |
| `av1`, `vp9` | `AV1`, `VP9` |

### 与 RTSP 的 query 对齐

RTMP、RTSP 和 HLS 直播已经复用同一套 codec query 解析能力，并接入公共 `media/transcode.rs`。差异是 RTSP 必须在 `DESCRIBE` 阶段先生成 SDP，所以 RTSP 请求 codec 与源流不一致时会先创建/复用共享转码实例，等待转码后的 `StreamDescriptor`，再生成 SDP；RTMP 在 `play` 阶段根据源流描述决定直连源 `MediaStreamHub`，或切到公共转码输出 `MediaStreamHub`；HLS 在 playlist/segment 请求阶段选择源 Hub 或公共转码输出 Hub，然后封装为 MPEG-TS。公共转码实例带引用计数，最后一个会话释放后会延迟 10 秒关闭，源流关闭时也会清理。

公共转码状态会随流列表 API 返回到 `transcodes` 字段，控制台展示状态、引用数、目标 codec、profile、分辨率、码率、descriptor 是否就绪、输出帧数/字节和最近错误。RTMP、RTSP 和 HLS 直播共享相同目标参数时会复用同一个转码任务。

RTMP 输出侧已经支持 H.264、Enhanced RTMP H.265/AV1/VP9、AAC 和 Enhanced RTMP Opus；因此这轮 RTSP 增加 H.265/Opus 输出后，RTMP 直播不需要再补同类 packetizer，只需要继续复用公共转码输出即可。

## 常用推流命令

下面默认服务器 IP 为 `192.168.9.160`，RTMP 端口为 `1935`。按需替换输入文件和地址。

### 低延迟 H.264 + AAC

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -b:v 2000k -maxrate 2500k -bufsize 1000k -s 1280x720 -r 30 -g 30 -c:a aac -b:a 128k -f flv rtmp://192.168.9.160/live/test_h264
```

### 更低延迟配置

```bash
ffmpeg -re -i input.mp4 -c:v libx264 -preset ultrafast -tune zerolatency -x264-params "keyint=30:min-keyint=30:scenecut=0" -bf 0 -b:v 1800k -maxrate 1800k -bufsize 600k -c:a aac -ar 44100 -b:a 96k -flvflags no_duration_filesize -f flv rtmp://192.168.9.160/live/low_latency
```

### H.265 + AAC

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h265_aac_1080p.mp4 -c:v libx265 -preset veryfast -tune zerolatency -b:v 2500k -maxrate 3000k -bufsize 1200k -s 1920x1080 -r 30 -g 30 -c:a aac -b:a 128k -f flv rtmp://192.168.9.160/live/test_h265
```

### H.265 + Opus

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset veryfast -tune zerolatency -b:v 2200k -maxrate 2600k -bufsize 1000k -s 1280x720 -r 30 -g 30 -c:a libopus -b:a 128k -f flv rtmp://192.168.9.160/live/test_h265_opus
```

### H.263/FLV 视频

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v flv -b:v 1600k -maxrate 2000k -bufsize 800k -s 1280x720 -r 25 -c:a aac -b:a 96k -f flv rtmp://192.168.9.160/live/test_h263
```

### 摄像头推流

Linux v4l2:

```bash
ffmpeg -f v4l2 -framerate 30 -video_size 1280x720 -i /dev/video0 -f alsa -i default -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -b:a 128k -f flv rtmp://192.168.9.160/live/camera
```

Windows dshow:

```bash
ffmpeg -f dshow -i video="Integrated Camera":audio="Microphone Array" -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -b:a 128k -f flv rtmp://192.168.9.160/live/camera
```

### 桌面采集推流

Linux x11grab:

```bash
ffmpeg -f x11grab -framerate 30 -video_size 1920x1080 -i :0.0 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -an -f flv rtmp://192.168.9.160/live/screen
```

Windows gdigrab:

```bash
ffmpeg -f gdigrab -framerate 30 -i desktop -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -an -f flv rtmp://192.168.9.160/live/screen
```

## 常用拉流命令

### ffplay 拉直播

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop rtmp://192.168.9.160/live/test_h264
```

### ffplay 指定期望 codec

```bash
ffplay "rtmp://192.168.9.160/live/test_h264?video_codec=h264&audio_codec=aac"
```

### ffmpeg 转推 RTMP 到另一个服务器

```bash
ffmpeg -i rtmp://192.168.9.160/live/test_h264 -c copy -f flv rtmp://backup.example.com/live/test_h264
```

### RTMP 拉流录制

```bash
ffmpeg -i rtmp://192.168.9.160/live/test_h264 -c copy -f flv ./record/test_h264.flv
```

### RTMP 拉流转 MP4

```bash
ffmpeg -i rtmp://192.168.9.160/live/test_h264 -c copy -movflags +faststart ./record/test_h264.mp4
```

### RTSP 推流后 RTMP 拉流

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/from_rtsp
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop rtmp://192.168.9.160/live/from_rtsp
```

## 点播命令

根据配置，点播文件通常放在 `www/record`。

```bash
ffplay rtmp://192.168.9.160/record/test
```

指定 seek 起点的客户端行为依赖 RTMP 客户端实现；服务端侧支持 `seek/pause` 控制命令。

## 优化建议

### 低延迟推流

- 使用 `-tune zerolatency`。
- 固定 GOP：`-g 30` 或 `-x264-params keyint=30:min-keyint=30:scenecut=0`。
- 禁用 B 帧：`-bf 0`。
- 控制 VBV buffer：`-bufsize` 不要太大。
- 推流输入加 `-re`，避免文件推流过快。

### 稳定性

- 公网不稳定时降低码率、分辨率和 GOP。
- 音频建议 AAC，兼容性最好。
- 如果播放端需要 H.264/AAC，推流端尽量直接推 H.264/AAC，减少转码。

### 控制台观察

控制台会展示：

- 推流协议：`RTMP`
- 通道协议：`TCP`
- 推流流量：`publisher_bytes`
- 拉流流量：`subscriber_bytes`
- 每个拉流者的协议、通道、IP、端口、输出字节数

## 故障排查

### 推流连接失败

- 检查端口：默认 `1935`。
- 检查配置：`config/default.toml` 中 `[protocols.rtmp] enable = true`。
- 检查防火墙是否放行 TCP 1935。

### 播放黑屏

- 确认推流端正在推。
- 尽量用 H.264 + AAC 先验证。
- 等待下一个关键帧；低延迟测试建议 `-g 30`。

### 拉流延迟大

- ffplay 增加 `-fflags nobuffer -flags low_delay -framedrop`。
- 推流端减少 `-bufsize`。
- 推流端禁用 B 帧。

### 跨协议播放异常

- 检查 `MediaStreamHub` 是否有 descriptor。
- 检查控制台源编码和拉流端期望编码是否一致。
- 尽量先用 H.264 + AAC 作为基线。
- RTSP→RTMP 如果出现声音断续，优先检查 RTSP AAC RTP 是否包含多个 AU，以及 `src/protocols/rtsp/rtp.rs` 是否正确拆帧。
- RTSP→RTMP 如果出现 `DTS ... out of order`，优先检查 RTSP ingest 的 RTP 时间戳归一化是否生效。

## 后续优化方向

建议优先级：

1. 评估 RTMP 点播转码迁移到公共 `media/transcode.rs`，前提是保留 seek、pause、倍速 pacing 和按需停止。
2. 为直播转码补集成测试：同一个源流同时 RTMP/RTSP/HLS 请求相同目标 codec 时应复用同一个公共转码实例。
3. 增强 Enhanced RTMP 客户端兼容性测试，覆盖 H.265/AV1/VP9/Opus 的 sequence header 和普通帧。
4. 控制台增加转码实例详情入口，展示输入源、输出流 id、引用会话、运行时长和最近错误。
5. 当播放端请求当前无法输出的 codec 时，返回更明确的错误信息，并在控制台订阅者列表中标记失败原因。
