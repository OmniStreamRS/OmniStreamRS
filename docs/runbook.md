# 故障排查手册

本文按“现象 -> 常见原因 -> 检查命令 -> 处理建议”整理常见问题。

默认地址：

- RTMP：`rtmp://192.168.9.160/live/test`
- RTSP：`rtsp://192.168.9.160:8554/live/test`
- VOD：`record/test`

## RTSP SETUP 461 Unsupported Transport

现象：

```text
method SETUP failed: 461 (Unsupported Transport)
```

常见原因：

- 客户端请求了服务端不支持的 transport。
- RTSP 推流当前只支持 TCP interleaved。
- RTSP 拉流虽然支持 TCP/UDP，但 query 和客户端 `SETUP Transport` 不匹配。

检查命令：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp"
```

```bash
ffplay "rtsp://192.168.9.160:8554/live/test?transport=udp"
```

处理建议：

- 推流使用 `-rtsp_transport tcp`。
- TCP 拉流同时带 `-rtsp_transport tcp` 和 `?transport=tcp`。
- UDP 拉流使用 `?transport=udp`，并确认客户端能接收 UDP 端口。

## RTSP ANNOUNCE 405 Method Not Allowed

现象：

```text
method ANNOUNCE failed: 405 (Method Not Allowed)
```

常见原因：

- 服务端旧版本没有实现 RTSP ANNOUNCE/RECORD。
- 请求打到了错误端口或错误服务。

检查命令：

```bash
ffmpeg -re -i input.mp4 -c:v libx264 -preset veryfast -tune zerolatency -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test
```

处理建议：

- 确认当前进程是最新编译产物。
- 确认 RTSP 端口是 `8554`。
- 看服务端日志是否收到 `ANNOUNCE`。

## RTSP old packet / missed packet

现象：

```text
RTP: dropping old packet received too late
RTP: missed 26 packets
```

常见原因：

- raw RTP snapshot 和实时队列重叠，客户端收到 sequence 回退。
- UDP 网络丢包。
- 客户端 jitter buffer 太小。

检查命令：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp"
```

```bash
ffplay "rtsp://192.168.9.160:8554/live/test?transport=udp"
```

处理建议：

- 如果 TCP 正常、UDP 异常，重点查网络、防火墙、客户端 UDP 端口。
- 如果 TCP 也报 old packet，检查 raw RTP sequence 过滤逻辑是否生效。
- 控制台查看 RTCP fraction lost、jitter、RTT 趋势。

## RTSP 推流转 RTMP 声音卡顿

现象：

```text
DTS ... out of order
audio start time and video start time are far apart
```

常见原因：

- RTSP RTP timestamp 每个 track 有独立随机起点，未归一化就写入 `MediaStreamHub`。
- AAC RTP 一个包里多个 AU，但解包时只取第一个 AU。

检查命令：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop rtmp://192.168.9.160/live/test
```

处理建议：

- 检查 RTSP ingest 是否经过 `RtpMediaClock`。
- 检查 `src/protocols/rtsp/rtp.rs` 是否拆出所有 AAC AU。
- 推流端先用 H.264 + AAC 基线验证。

## RTMP DTS out of order

现象：

```text
[flv] DTS x < y out of order
```

常见原因：

- 输入 `EncodedFrame.dts_ms` 不单调。
- 跨协议输入时间戳没有归一化。
- 视频 B 帧导致 DTS/PTS 关系复杂。

检查命令：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/test
```

处理建议：

- 推流端加 `-bf 0`。
- 确认进入 `MediaStreamHub` 的 DTS 单调。
- RTSP 输入优先检查 `RtpMediaClock`。

## 黑屏或等待很久

常见原因：

- 播放器加入时还没等到关键帧。
- GOP 太长。
- descriptor 缺少 SPS/PPS、VPS/SPS/PPS 或 AAC config。

检查命令：

```bash
ffprobe -hide_banner rtmp://192.168.9.160/live/test
```

```bash
ffprobe -rtsp_transport tcp -hide_banner rtsp://192.168.9.160:8554/live/test
```

处理建议：

- 推流端设置 `-g 30 -bf 0`。
- H.264/AAC 先做基线测试。
- 检查 `StreamDescriptor` 是否有 decoder config。

## UDP SETUP 成功但没画面

常见原因：

- 客户端 UDP 端口被防火墙拦截。
- 服务端和客户端跨 NAT。
- RTP 能到但 RTCP/UDP 丢包严重。

检查命令：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp"
```

```bash
ffplay "rtsp://192.168.9.160:8554/live/test?transport=udp"
```

处理建议：

- 跨 NAT 优先用 TCP interleaved。
- 查看控制台 RTCP 指标。
- 检查客户端机器防火墙。

## 转码请求 415 Unsupported Media Type

常见原因：

- 请求 codec 当前协议不能输出。
- RTSP 当前转码输出支持 H.264/H.265 + AAC/Opus。
- RTMP 输出支持 H.264、Enhanced RTMP H.265/AV1/VP9、AAC、Enhanced RTMP Opus，但播放端也要支持。

检查命令：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&vcodec=h264&acodec=aac"
```

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/test?transport=tcp&vcodec=av1&acodec=mp3"
```

处理建议：

- 先请求 H.264 + AAC。
- 看控制台 `transcodes` 的 `status` 和 `last_error`。

## 转码一直 starting 或 failed

常见原因：

- 源流没有 descriptor。
- ffmpeg 启动失败。
- ffmpeg stdout 没有输出 FLV descriptor。
- 目标 codec 参数不可用。

检查命令：

```bash
ffmpeg -version
```

```bash
ffplay "rtmp://192.168.9.160/live/test?vcodec=h264&acodec=aac"
```

处理建议：

- 控制台查看 `descriptor_ready`、`frames_out`、`bytes_out`、`last_error`。
- 确认源流可直接播放。
- 确认 ffmpeg 在运行环境中可执行。

## VOD 404

常见原因：

- VOD `enable = false`。
- app 不是 `record`。
- 文件不在 `record_dir`。
- 扩展名不在 `supported_extensions`。
- stream name 被安全规则拒绝。

检查命令：

```bash
ls -la ./www/record
```

```bash
ffprobe -hide_banner ./www/record/test.mp4
```

```bash
ffplay rtmp://192.168.9.160/record/test
```

```bash
ffplay -rtsp_transport tcp rtsp://192.168.9.160:8554/record/test
```

处理建议：

- 放入 `./www/record/test.mp4` 后请求 `record/test`。
- 不要把原始文件放在 `_packaged` 目录。

## VOD 打包失败

常见原因：

- ffmpeg 不可执行。
- 输出目录权限不足。
- 多节点 lease 未释放。
- 源文件 codec 或容器异常。

检查命令：

```bash
find ./www/record/_packaged -maxdepth 3 -type f \\( -name '.failed' -o -name '.package-meta' -o -name '.lease' \\) -print
```

```bash
ffprobe -hide_banner ./www/record/test.mp4
```

处理建议：

- 看 `.failed` 和 `.package-meta`。
- filesystem lease 看 `.lease` 的 owner 和 expires_at。

## HLS 播放 404 或一直没 segment

常见原因：

- `[protocols.hls] enable = true` 未开启。
- HLS 服务端口没有监听成功，Linux 下 `port = 80` 可能需要管理员权限。
- 推流源不是 H.264 + AAC，且公共转码启动失败。
- HLS 请求了非 H.264/AAC 的目标 codec。
- 推流 GOP 太长，segmenter 需要等关键帧切出第一个 segment。
- 请求路径不匹配 `path_prefix`。

检查命令：

```bash
curl http://192.168.9.160:80/hls/live/test/index.m3u8
```

```bash
ffprobe -hide_banner http://192.168.9.160:80/hls/live/test/index.m3u8
```

请求 HLS 兼容转码：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:80/hls/live/test/index.m3u8?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k"
```

处理建议：

- 先用 H.264 + AAC 推流验证。
- 推流参数设置 `-g 25 -bf 0 -tune zerolatency`。
- 非 H.264/AAC 源流先检查 `ffmpeg` 是否可执行，并在控制台确认公共转码实例状态。
- 如果端口 80 绑定失败，改成非特权端口，例如 `8082`。
- 修复源文件后触发 retry。

## HLS VOD 播放 202/404/500

常见原因：

- `record_dir` 下没有对应文件，例如请求 `/hls/record/test/index.m3u8` 但没有 `test.mp4`、`test.flv` 等源文件。
- HLS 静态产物还没打包完成，服务会返回 `202 Accepted`。
- `.failed` 存在，表示最近一次打包失败，服务会返回 `500`。
- 请求路径不匹配 HLS 前缀或 VOD app。

检查命令：

```bash
curl -v http://192.168.9.160:8082/hls/record/test/index.m3u8
```

```bash
find ./www/record/_packaged/test -maxdepth 3 -type f -print
```

处理建议：

- 确认 `[protocols.rtmp.vod]` 或 `[protocols.rtsp.vod]` 中 `enable = true`、`auto_package = true`。
- 查看 `_packaged/<stream>/.failed` 和 `.package-meta`。
- 用 `/api/vod/package/retry` 触发失败任务重试。

## HLS VOD 播放出现 H.264 参考帧警告

典型日志：

```text
co located POCs unavailable
mmco: unref short failure
```

常见原因：

- 使用旧版 `-c copy` 打出的 HLS VOD 产物，源文件存在开 GOP/B 帧，分片独立性不足。
- 修改打包策略后没有删除旧 `_packaged/<stream>/hls` 目录，播放器仍在播旧产物。

处理建议：

```bash
rm -rf ./www/record/_packaged/test/hls
```

然后等待自动打包 worker 重新生成 HLS 产物。新产物会重编码为 H.264 + AAC、closed GOP，并使用独立 segment。

## 控制台无下行流量

常见原因：

- 协议发送路径没有调用 `add_subscriber_bytes`。
- 订阅者未成功注册。
- 播放端刚连接但还没等到关键帧。

检查建议：

- 看流的 `online` 是否增加。
- 看订阅者 `bytes_out` 是否增加。
- 看服务端是否实际发送媒体包。
