# 转码专题

本文说明直播公共转码模块的设计、生命周期和协议接入方式。

## 当前范围

公共转码模块位于：

```text
src/media/transcode.rs
```

当前用于直播：

- RTMP live 播放请求 codec 与源流不一致时。
- RTSP live DESCRIBE/PLAY 请求 codec 与源流不一致时。
- HLS live 源流非 H.264/AAC，或播放 URL 请求转码变体时。

暂不覆盖：

- RTMP VOD 转码。RTMP VOD 仍使用 `src/protocols/rtmp/transcode.rs`，因为它需要保留 seek、pause、倍速 pacing。
- RTSP VOD 转码。

## 数据流

```text
source MediaStreamHub
  -> bootstrap FLV messages
  -> ffmpeg stdin
  -> ffmpeg stdout FLV
  -> media::rtmp parser
  -> output MediaStreamHub
  -> RTMP / RTSP / HLS playback
```

输入输出都使用 `MediaStreamHub`，所以 RTMP、RTSP 和 HLS 可以复用同一份转码结果。

## 实例 key

实例按以下维度复用：

```text
source_stream_id + target_video_codec + target_audio_codec + profile + resolution + fps + gop + bitrate + preset
```

例如：

```text
live/test|v=AVC/H.264|a=AAC
```

同一个源流、同一个目标 codec，无论 RTMP、RTSP 还是 HLS 客户端请求，都会复用一个 ffmpeg 进程。

## 请求来源

RTMP query：

```text
rtmp://host/live/test?vcodec=h264&acodec=aac
```

RTSP query：

```text
rtsp://host:8554/live/test?transport=tcp&vcodec=h264&acodec=aac
```

HLS query：

```text
http://host/hls/live/test/index.m3u8?vcodec=h264&acodec=aac
```

query key 由 `src/protocols/utils/play_query.rs` 统一解析：

- `vcodec`
- `video_codec`
- `videoCodec`
- `video-codec`
- `acodec`
- `audio_codec`
- `audioCodec`
- `audio-codec`

第三阶段开始，直播公共转码还支持以下公共 query：

- `profile` / `transcode_profile`：`low-latency`、`720p`、`480p`、`1080p`，也支持 `ll720p` 这类别名。
- `vbitrate` / `video_bitrate` / `vb`：视频码率，例如 `1500k` 或 `1500`。
- `abitrate` / `audio_bitrate` / `ab`：音频码率，例如 `128k`。
- `resolution` / `size`：分辨率，例如 `1280x720`。
- `width` / `height`：单独指定宽高。
- `fps` / `framerate`：输出帧率。
- `gop` / `keyint` / `keyframe_interval`：关键帧间隔。
- `preset` / `encoder_preset`：x264/x265 preset，例如 `ultrafast`、`veryfast`、`medium`。

当只指定 profile、分辨率、码率等编码参数但没有指定 codec 时，公共转码默认使用 H.264 + AAC 作为低延迟基线。

## 生命周期

```text
get_or_create_transcoded_stream
  -> ref_count +1
  -> spawn ffmpeg if needed
  -> wait descriptor
  -> playback subscribes output hub
  -> release_transcoded_stream
  -> ref_count -1
  -> idle timeout
  -> shutdown ffmpeg
```

关键策略：

- `ref_count` 管理客户端引用。
- 最后一个引用释放后进入 `idle`。
- idle 10 秒后才停止，避免快速重连反复创建进程。
- 源流关闭或转码任务异常时，输出 Hub 下线并移除实例。

## 状态监测

`TranscodeRuntimeInfo` 写入 `StreamRegistry`：

- `status`
- `ref_count`
- `descriptor_ready`
- `frames_out`
- `bytes_out`
- `profile`
- `video_bitrate`
- `audio_bitrate`
- `width`
- `height`
- `fps`
- `gop`
- `preset`
- `last_error`
- `started_at`
- `updated_at`

公共转码会采集 ffmpeg stderr 的最后几行，写入 `last_error`。当 descriptor 超时、编码器不可用、参数不支持或输出格式异常时，控制台和 API 可以直接看到 ffmpeg 的错误摘要。

## RTMP 接入

RTMP live play：

```text
handle_play
  -> parse play query
  -> compare descriptor codec
  -> get_or_create_transcoded_stream
  -> subscribe output hub
  -> media::rtmp::message_from_frame
```

RTMP 输出支持：

- H.264
- Enhanced RTMP H.265
- Enhanced RTMP AV1/VP9
- AAC
- Enhanced RTMP Opus

播放端需要支持对应 Enhanced RTMP 才能正常播放 H.265/AV1/VP9/Opus。

## RTSP 接入

RTSP DESCRIBE：

```text
DESCRIBE
  -> parse query
  -> if source descriptor mismatch
  -> get_or_create_transcoded_stream
  -> wait output descriptor
  -> build SDP
```

RTSP PLAY：

```text
PLAY
  -> subscribe output hub
  -> RTP packetizer
```

RTSP 当前转码输出限制：

- 视频：H.264、H.265
- 音频：AAC、Opus

其他目标会返回 `415 Unsupported Media Type`。

## 验证命令

推 H.265 + Opus 源：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset veryfast -tune zerolatency -c:a libopus -b:a 128k -f flv rtmp://192.168.9.160/live/trans_src
```

RTMP 请求 H.264 + AAC：

```bash
ffplay "rtmp://192.168.9.160/live/trans_src?vcodec=h264&acodec=aac"
```

RTSP 请求 H.264 + AAC：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/trans_src?transport=tcp&vcodec=h264&acodec=aac"
```

RTMP 请求低延迟 720p：

```bash
ffplay "rtmp://192.168.9.160/live/trans_src?profile=ll720p&vbitrate=1800k&abitrate=128k&fps=25"
```

RTSP 请求低延迟 720p：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/trans_src?transport=tcp&profile=ll720p&vbitrate=1800k&abitrate=128k&fps=25"
```

HLS 请求低延迟 720p：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:80/hls/live/trans_src/index.m3u8?profile=ll720p&vbitrate=1800k&abitrate=128k&fps=25"
```

期望：

- 控制台只有一个相同 key 的公共转码实例。
- `ref_count` 随客户端数量变化。
- `descriptor_ready = true`。
- `frames_out` 和 `bytes_out` 持续增长。

## 常见问题

### descriptor 超时

原因：

- 源流没有 descriptor。
- ffmpeg 没有输出 FLV sequence header。
- 目标 codec 参数不支持。

处理：

- 先直接播放源流。
- 查看 `last_error`。
- 用 H.264 + AAC 目标做基线。

### ref_count 不释放

原因：

- 协议会话断开时没有调用 release。
- PAUSE/TEARDOWN/deleteStream 路径遗漏。

处理：

- 检查 RTMP stop playback。
- 检查 RTSP stop playback、TEARDOWN、连接关闭。

### 频繁启动 ffmpeg

原因：

- idle timeout 太短。
- key 不一致，例如 codec 别名没有归一化。

处理：

- 确认 query 经过 `normalize_codec_name`。
- 当前 idle timeout 是 10 秒。

## 为什么 RTMP VOD 暂不迁移

RTMP VOD 有额外播放控制：

- seek
- pause/resume
- playback rate
- 文件内时间戳 pacing
- 结束状态和 EOF 通知

公共直播转码模块只处理 live stream 的持续输入输出。如果要迁移 RTMP VOD，需要先抽象 VOD frame source、seekable transcode session 和 per-subscriber pacing。

## 后续优化

1. 支持转码失败自动重启和退避。
2. 支持按订阅者能力选择 fallback codec。
3. 抽象 VOD 转码 session。
4. 增加 Prometheus 风格 metrics。
