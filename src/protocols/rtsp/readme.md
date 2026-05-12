# RTSP / RTP 设计方案

RTSP 模块负责 RTSP 推流、RTSP 拉流、SDP 生成/解析、RTP over TCP、RTP over UDP，以及低延迟 RTP 原始转发。当前设计以两个 Hub 协同工作：

- `RtpStreamHub`：缓存和广播原始 RTP 包，服务 RTSP→RTSP 低延迟路径。
- `MediaStreamHub`：缓存和广播 `EncodedFrame`，服务跨协议分发。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/rtsp/server.rs` | RTSP TCP 监听入口 |
| `src/protocols/rtsp/session.rs` | RTSP 会话状态、OPTIONS/ANNOUNCE/DESCRIBE/SETUP/PLAY/RECORD/TEARDOWN |
| `src/protocols/rtsp/uri.rs` | RTSP URI、trackID、Content-Base、codec query 解析 |
| `src/protocols/rtsp/transport.rs` | Transport header 辅助解析、TCP/UDP query 偏好、client_port/interleaved 解析 |
| `src/protocols/rtsp/media_clock.rs` | RTSP 推流进入跨协议路径前的 RTP 媒体时间归一化 |
| `src/protocols/rtsp/request.rs` | RTSP 文本请求和 interleaved RTP 读取 |
| `src/protocols/rtsp/sdp.rs` | SDP 生成和 ANNOUNCE SDP 解析 |
| `src/protocols/rtsp/rtp.rs` | RTP 解析、H.264/AAC/Opus 解包、AAC 多 AU 拆帧、H.264/H.265/AAC/Opus RTP 重新封包 |
| `src/protocols/rtsp/vod.rs` | RTSP 点播源文件探测、FFmpeg demux、按时间戳 pacing 输出 RTP |
| `src/protocols/rtsp/rtcp.rs` | 自实现 RTCP SR/SDES 构造、RR report block 解析和 RR/PLI/BYE 类型识别 |
| `src/media/rtp_hub.rs` | `RtpStreamHub`，原始 RTP 低延迟分发 |
| `src/media/hub.rs` | `MediaStreamHub`，统一帧跨协议分发 |
| `src/media/transcode.rs` | 共享转码模块，按目标 codec 创建/复用转码后的 `MediaStreamHub` |
| `src/core/registry.rs` | 控制台流列表、上下行流量、推拉流协议和通道协议 |
| `src/protocols/utils/play_query.rs` | RTMP/RTSP 共用的播放 query 解析、codec 归一化、codec 匹配 |

## 设计目标

- RTSP→RTSP 以低延迟为优先，优先走原始 RTP 转发。
- RTSP→RTMP/其他协议保留统一 `EncodedFrame` 跨协议能力。
- 支持 RTSP TCP interleaved 推流。
- 支持 RTSP TCP interleaved 拉流。
- 支持 RTSP UDP 拉流。
- 支持 UDP 拉流侧 RTCP Sender Report + SDES CNAME 保活，并解析客户端 RR report block、识别 RR/PLI/BYE。
- 支持 URL query 指定拉流通道偏好：`transport=tcp|udp`。
- 支持 RTMP 同款 codec query 解析和校验：`vcodec`/`video_codec`、`acodec`/`audio_codec` 等。
- 支持 DESCRIBE 阶段启动共享转码实例，当前 RTSP 转码输出支持 H.264/H.265 + AAC/Opus。
- 支持基础 RTSP 点播：`record` app 文件探测、DESCRIBE/SETUP/PLAY、TCP/UDP RTP 输出。
- RTSP→跨协议路径会把 RTP 时间戳归一化为从 0 开始的单调媒体时间，避免 RTMP/FLV DTS 回退和音视频起点错位。
- RTSP→RTSP raw RTP 播放会过滤 snapshot 与实时队列重叠导致的旧 sequence，避免播放器收到回退包。
- 当前媒体支持重点是 H.264/AVC、H.265/HEVC、AAC、Opus。

## 核心框架

```text
RTSP TCP accept
  -> request.rs 读取 RTSP 请求或 $ interleaved RTP
  -> uri.rs / transport.rs 解析 URI、query、Transport
  -> session.rs 编排 RTSP 方法和会话状态
  -> sdp.rs 建立媒体描述
  -> rtp.rs 解析/封包 RTP
  -> media_clock.rs 归一化跨协议时间戳
  -> RtpStreamHub / MediaStreamHub
```

## 双 Hub 架构

### RtpStreamHub

`RtpStreamHub` 存储原始 RTP 包，主要服务 RTSP 播放器。

```text
RTSP 推流 RTP
  -> RtpStreamHub.ingest(RtpLivePacket)
  -> RTSP 拉流直接发送原始 RTP
```

优势：

- 少一次 RTP 解包和重新封包。
- 保留原始 RTP timestamp、sequence、payload。
- RTSP→RTSP 延迟更低、CPU 更低。
- 原始 RTP GOP snapshot 支持 H.264 IDR 和 H.265 IRAP 关键帧检测。

### MediaStreamHub

`MediaStreamHub` 存储统一编码帧，服务跨协议分发。

```text
RTSP 推流 RTP
  -> RtpDepacketizer
  -> RtpMediaClock 归一化 DTS/PTS
  -> EncodedFrame
  -> MediaStreamHub.ingest(frame)
  -> RTMP/RTSP/HLS/后续 WebRTC
```

优势：

- 协议无关。
- 可被 RTMP、RTSP、转码、统计等复用。
- RTMP 推流转 RTSP 播放也依赖它。
- RTSP 推流转 RTMP 播放依赖它的标准化时间戳和完整 AAC AU 拆帧。

## 推流路径

### RTSP 推流

```text
ffmpeg
  -> ANNOUNCE SDP
  -> SETUP track
  -> RECORD
  -> $ interleaved RTP
  -> RtpStreamHub 原始 RTP
  -> RtpDepacketizer
  -> MediaStreamHub EncodedFrame
```

当前 RTSP 推流建议使用 TCP interleaved：

```bash
ffmpeg -re -i input.mp4 -c:v libx264 -preset veryfast -tune zerolatency -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test
```

### 推流双写机制

RTSP 推流收到 RTP 包后：

```text
原始 RTP 包
  -> RtpStreamHub       # RTSP 低延迟播放
  -> RtpDepacketizer
  -> EncodedFrame
  -> MediaStreamHub     # 跨协议播放
```

跨协议写入 `MediaStreamHub` 前会做两件事：

- `RtpMediaClock` 按 track 记录首帧 RTP 时间，输出从 0 开始的 `dts_ms/pts_ms`，并保证 DTS 单调递增。
- AAC RTP 包会按 AU headers 拆成多个 `EncodedFrame`。如果一个 RTP 包内携带多个 AAC AU，后续 AU 按 1024 samples 递增时间戳，避免 RTSP→RTMP 时丢音频帧。

## 拉流路径

### RTSP 拉 RTSP 推流

```text
RTSP player
  -> DESCRIBE
  -> SETUP TCP/UDP
  -> PLAY
  -> 优先 RtpStreamHub
  -> 原始 RTP 直接发送
```

### RTSP 拉非 RTSP 推流

例如 RTMP 推流转 RTSP 播放：

```text
RTSP player
  -> DESCRIBE
  -> SETUP TCP/UDP
  -> PLAY
  -> RtpStreamHub 不存在
  -> 回退 MediaStreamHub
  -> EncodedFrame 重新封装 RTP
```

### RTSP 点播

RTSP 点播复用公共 VOD 配置，默认 app 为 `record`，文件目录为 `./www/record`。

```text
RTSP player
  -> DESCRIBE rtsp://host:8554/record/name
  -> find_vod_source
  -> probe_vod_descriptor
  -> SETUP TCP/UDP
  -> PLAY
  -> FFmpeg demux
  -> EncodedFrame
  -> RTP packetizer
```

当前阶段支持基础播放、TCP/UDP RTP 输出、`Range: npt=` seek、`Scale` 倍速 pacing，以及 `PAUSE` 后再次 `PLAY` 从暂停点继续。

## RTSP 方法支持

| 方法 | 作用 | 状态 |
| --- | --- | --- |
| `OPTIONS` | 返回支持的方法 | 支持 |
| `ANNOUNCE` | 推流端提交 SDP | 支持 |
| `DESCRIBE` | 拉流端获取 SDP | 支持 |
| `SETUP` | 建立 RTP 通道 | 支持 TCP/UDP 拉流，TCP 推流 |
| `RECORD` | 开始 RTSP 推流 | 支持 |
| `PLAY` | 开始 RTSP 直播或点播拉流 | 支持 |
| `PAUSE` | 暂停播放任务，RTSP VOD 记录暂停点 | 支持 |
| `TEARDOWN` | 关闭会话 | 支持 |

## 传输模式

### 推流

| 推流方式 | 状态 |
| --- | --- |
| RTSP over TCP interleaved | 支持 |
| RTSP over UDP ingest | 暂未支持 |

### 拉流

| 拉流方式 | 状态 |
| --- | --- |
| RTSP over TCP interleaved | 支持 |
| RTSP over UDP | 支持，带 RTCP SR/SDES 保活 |

URL query 支持：

```text
?transport=tcp
?transport=udp
?rtsp_transport=tcp
?rtsp_transport=udp
?vcodec=h264
?acodec=aac
?vcodec=h265
?acodec=opus
?video_codec=h264
?audio_codec=aac
?videoCodec=avc1
?audioCodec=mp4a
?profile=ll720p
?resolution=1280x720
?vbitrate=1800k
?abitrate=128k
?fps=25
?gop=30
?preset=veryfast
```

注意：RTSP 的 TCP/UDP 最终由客户端 `SETUP Transport` 头协商。query 参数用于服务端约束偏好，客户端也要配合发送对应 transport。

codec query 与 RTMP 共用 `src/protocols/utils/play_query.rs`：

| Query key | 作用 |
| --- | --- |
| `vcodec`, `video_codec`, `videoCodec`, `video-codec` | 请求视频 codec |
| `acodec`, `audio_codec`, `audioCodec`, `audio-codec` | 请求音频 codec |
| `profile`, `transcode_profile` | 请求公共转码模板，例如 `low-latency`、`ll720p` |
| `vbitrate`, `video_bitrate`, `vb` | 请求视频码率 |
| `abitrate`, `audio_bitrate`, `ab` | 请求音频码率 |
| `resolution`, `size`, `width`, `height` | 请求输出分辨率 |
| `fps`, `framerate` | 请求输出帧率 |
| `gop`, `keyint`, `keyframe_interval` | 请求 GOP |
| `preset`, `encoder_preset` | 请求编码器 preset |

当前行为：

- RTSP 会在 `DESCRIBE`/`PLAY` 解析这些 query。
- 请求 codec 与源流一致时继续播放，并在控制台订阅者信息里记录请求 codec。
- 请求 codec 与源流不一致且目标是 H.264/H.265 + AAC/Opus 时，走 `MediaStreamHub -> ffmpeg -> MediaStreamHub -> RTSP RTP packetizer`。
- 请求当前 RTSP 还不能输出的目标 codec，例如 AV1/VP9/MP3，会返回 `415 Unsupported Media Type`。
- 转码实例按 `stream_id + target video codec + target audio codec + profile + resolution + fps + gop + bitrate + preset` 共享，多个 RTSP 客户端请求同一目标时复用同一个 ffmpeg。
- 转码实例带引用计数。RTSP 会话在切换目标、PAUSE、TEARDOWN 或连接断开时释放引用；最后一个引用释放后延迟 10 秒关闭 ffmpeg，快速重连会复用原实例。
- 源流关闭或转码输出异常时，转码输出 `MediaStreamHub` 会下线，并从实例表中移除。
- 流列表 API 的 `transcodes` 字段和控制台会展示转码状态：`starting/running/idle/stopping/failed`、引用数、目标 codec、descriptor 就绪状态、输出帧数/字节和最近错误。
- 只指定 profile、分辨率、码率等编码参数但不指定 codec 时，公共转码默认使用 H.264 + AAC。

## 常用推流命令

下面默认服务器 IP 为 `192.168.9.160`，RTSP 端口为 `8554`。

### H.264 + AAC 推流

```bash
ffmpeg -re -i input.mp4 -c:v libx264 -preset veryfast -tune zerolatency -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test
```

### 循环推测试文件

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -b:a 128k -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test_loop
```

### 更低延迟推流

```bash
ffmpeg -re -i input.mp4 -c:v libx264 -preset ultrafast -tune zerolatency -x264-params "keyint=30:min-keyint=30:scenecut=0" -bf 0 -b:v 1800k -maxrate 1800k -bufsize 500k -c:a aac -ar 44100 -b:a 96k -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/low_latency
```

### H.265 + Opus 推流

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset veryfast -tune zerolatency -x265-params "keyint=30:min-keyint=30:scenecut=0" -bf 0 -c:a libopus -b:a 128k -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test_h265_opus
```

### 只推视频

```bash
ffmpeg -re -i input.mp4 -an -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/video_only
```

### 摄像头推流

Linux v4l2:

```bash
ffmpeg -f v4l2 -framerate 30 -video_size 1280x720 -i /dev/video0 -f alsa -i default -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -b:a 128k -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/camera
```

Windows dshow:

```bash
ffmpeg -f dshow -i video="Integrated Camera":audio="Microphone Array" -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -b:a 128k -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/camera
```

### 桌面采集推流

Windows:

```bash
ffmpeg -f gdigrab -framerate 30 -i desktop -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -an -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/screen
```

Linux:

```bash
ffmpeg -f x11grab -framerate 30 -video_size 1920x1080 -i :0.0 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -an -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/screen
```

## 常用拉流命令

### 默认拉流

ffplay 默认通常会尝试 UDP：

```bash
ffplay rtsp://192.168.9.160:8554/live/test
```

### 点播拉流

```bash
ffplay -rtsp_transport tcp rtsp://192.168.9.160:8554/record/test
```

```bash
ffplay "rtsp://192.168.9.160:8554/record/test?transport=udp"
```

点播 seek 到 10 秒附近：

```bash
ffplay -rtsp_transport tcp -ss 10 rtsp://192.168.9.160:8554/record/test
```

使用 ffmpeg 明确发送 RTSP `Range`：

```bash
ffmpeg -rtsp_transport tcp -ss 10 -i rtsp://192.168.9.160:8554/record/test -t 5 -c copy -f null -
```

倍速播放时客户端可通过 RTSP `Scale` 协商，服务端会按 `0.25..4.0` 限制进行 pacing。

### UDP 拉流

```bash
ffplay "rtsp://192.168.9.160:8554/live/test?transport=udp"
```

UDP 拉流时服务端会同时打开 RTP/RTCP 端口，周期发送 RTCP Sender Report + SDES CNAME，并读取客户端 Receiver Report、PLI、BYE。Receiver Report 的 fraction lost、cumulative lost、jitter、LSR、DLSR 会写入订阅者信息，并基于 `A - LSR - DLSR` 计算 RTT。每个 UDP 订阅者会保留最近 30 个 RTCP 采样点，控制台可查看最近一次上报、样本数量和 RTT/jitter/loss 趋势图。

### TCP interleaved 拉流

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp"
```

### 指定期望 codec 拉流

请求 H.264 + AAC，源流本身已经是 H.264 + AAC 时会直接播放：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&vcodec=h264&acodec=aac"
```

使用长 key：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&video_codec=avc1&audio_codec=mp4a"
```

请求源流不同 codec 时转成 H.264 + AAC：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&vcodec=h264&acodec=aac"
```

请求转成 H.265 + Opus：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&vcodec=h265&acodec=opus"
```

请求低延迟 720p：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&profile=ll720p&vbitrate=1800k&abitrate=128k&fps=25"
```

请求当前还不能输出的转码目标会返回 `415`：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&vcodec=av1&acodec=mp3"
```

### 低延迟 ffplay

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp"
```

UDP 低延迟：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "rtsp://192.168.9.160:8554/live/test?transport=udp"
```

### VLC 播放

```bash
vlc rtsp://192.168.9.160:8554/live/test
```

### 拉流录制

TCP：

```bash
ffmpeg -rtsp_transport tcp -i rtsp://192.168.9.160:8554/live/test -c copy ./record/rtsp_test.mp4
```

UDP：

```bash
ffmpeg -i "rtsp://192.168.9.160:8554/live/test?transport=udp" -c copy ./record/rtsp_test.mp4
```

### RTSP 转推 RTMP

```bash
ffmpeg -rtsp_transport tcp -i rtsp://192.168.9.160:8554/live/test -c copy -f flv rtmp://192.168.9.160/live/from_rtsp
```

### RTSP 转推另一个 RTSP 服务

```bash
ffmpeg -rtsp_transport tcp -i rtsp://192.168.9.160:8554/live/test -c copy -f rtsp -rtsp_transport tcp rtsp://backup.example.com:8554/live/test
```

## 推拉组合场景

### RTSP 推流，RTSP TCP 拉流

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_tcp
```

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/rtsp_tcp?transport=tcp"
```

这一场景优先走 `RtpStreamHub` 原始 RTP 转发。

### RTSP 推流，RTSP UDP 拉流

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_udp
```

```bash
ffplay "rtsp://192.168.9.160:8554/live/rtsp_udp?transport=udp"
```

这一场景也优先走 `RtpStreamHub`，只是发送端从 TCP interleaved 换成 UDP socket。

### RTMP 推流，RTSP 拉流

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/from_rtmp
```

```bash
ffplay -rtsp_transport tcp rtsp://192.168.9.160:8554/live/from_rtmp
```

这一场景没有原始 RTP，所以回退 `MediaStreamHub` 重新封包 RTP。

### RTSP 推流，RTMP 拉流

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/for_rtmp
```

```bash
ffplay rtmp://192.168.9.160/live/for_rtmp
```

这一场景使用 `MediaStreamHub` 跨协议分发。

## 低延迟优化建议

### 推流端

- 使用 H.264 + AAC 作为基线。
- `-tune zerolatency`
- `-bf 0`
- 固定 GOP：`-g 30`
- 关闭 scenecut：`-x264-params "keyint=30:min-keyint=30:scenecut=0"`
- 减少 VBV：`-bufsize 500k` 或按码率调整。

### 拉流端

- TCP 稳定优先：`-rtsp_transport tcp`
- UDP 低延迟优先：`?transport=udp`
- ffplay 低延迟参数：`-fflags nobuffer -flags low_delay -framedrop`

### 服务端路径选择

| 输入 | RTSP 输出 | 路径 |
| --- | --- | --- |
| RTSP 推流 | RTSP 拉流 | `RtpStreamHub` 原始转发 |
| RTSP 推流 | RTMP 拉流 | `MediaStreamHub` 跨协议 |
| RTMP 推流 | RTSP 拉流 | `MediaStreamHub` 重新封 RTP |

## 控制台观测

控制台会展示：

- 推流协议：`RTSP`
- 推流通道：`TCP`
- 拉流协议：`RTSP`
- 拉流通道：`TCP` 或 `UDP`
- 上行流量：推流输入字节数
- 下行流量：拉流输出字节数
- 转码状态：目标 codec、引用数、输出帧数/字节、最近错误
- RTCP 指标：UDP 拉流者最近一次 fraction lost、jitter、RTT、更新时间、最近 30 个采样点和趋势图

## 故障排查

### SETUP 461 Unsupported Transport

客户端请求了服务端不支持的 transport。

推流侧目前使用：

```bash
-rtsp_transport tcp
```

拉流侧 TCP：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp"
```

拉流侧 UDP：

```bash
ffplay "rtsp://192.168.9.160:8554/live/test?transport=udp"
```

### DESCRIBE 404 Not Found

- 没有推流。
- stream id 不匹配。
- 推流还没有完成 ANNOUNCE/RECORD。

### 黑屏或等待很久

- 等待下一个 IDR。
- 推流端设置 `-g 30 -bf 0`。
- H.264 确认 SPS/PPS 出现在 SDP 中；H.265 确认 VPS/SPS/PPS 出现在 SDP 中。

### UDP 能 SETUP 但没画面

- 检查防火墙是否允许客户端 UDP 端口。
- 客户端和服务端跨 NAT 时建议使用 TCP interleaved。
- 先用 `ffplay -rtsp_transport tcp` 验证媒体本身。

### RTSP 推流后 RTMP 拉流异常

- 先用 H.264 + AAC 作为基线确认链路。
- 如果使用 H.265/Opus，确认 RTMP 播放端支持 Enhanced RTMP。
- 检查 `MediaStreamHub` 是否产生 descriptor。
- 控制台查看源编码、上行流量、下行流量。
- 如果 ffplay 出现 `DTS ... out of order` 或音频明显卡顿，重点检查 RTSP ingest 的 `RtpMediaClock` 归一化和 AAC 多 AU 解包是否生效。

## 后续优化方向

建议优先级：

1. 支持 RTSP UDP 推流 ingest，补齐 RTSP 推流 transport 能力。
2. 为 RTCP 趋势图增加阈值着色和异常提示。
3. Raw RTP 路径按订阅数量智能启停，没人 RTSP 拉原始 RTP 时少缓存一份原始包。
4. 为 raw RTP snapshot 增加更严格的 VPS/SPS/PPS/IDR 缓存策略，优化新客户端秒开。
5. 支持 RTSP AV1/VP9 输出，需要补对应 SDP 和 RTP payload packetizer。
6. 评估 RTMP 点播转码是否迁移到公共 `media/transcode.rs`；重点是保留 seek、pause、倍速 pacing。
