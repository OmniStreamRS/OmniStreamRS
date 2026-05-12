# 测试矩阵

本文列出当前推荐验证矩阵和可复制命令。命令均为单行。

默认地址：

- RTMP：`rtmp://192.168.9.160/live/<stream>`
- RTSP：`rtsp://192.168.9.160:8554/live/<stream>`
- VOD：`./www/record/<name>.<ext>`

## 协议链路矩阵

| 场景 | 输入 | 输出 | 期望路径 | 状态 |
| --- | --- | --- | --- | --- |
| RTMP -> RTMP | RTMP H.264/AAC | RTMP | `MediaStreamHub` | 支持 |
| RTMP -> RTSP TCP | RTMP H.264/AAC | RTSP TCP | `MediaStreamHub -> RTP` | 支持 |
| RTMP -> RTSP UDP | RTMP H.264/AAC | RTSP UDP | `MediaStreamHub -> RTP/RTCP` | 支持 |
| RTSP -> RTSP TCP | RTSP H.264/AAC | RTSP TCP | `RtpStreamHub raw RTP` | 支持 |
| RTSP -> RTSP UDP | RTSP H.264/AAC | RTSP UDP | `RtpStreamHub raw RTP + RTCP` | 支持 |
| RTSP -> RTMP | RTSP H.264/AAC | RTMP | `MediaStreamHub -> RTMP` | 支持 |
| RTMP/RTSP -> HLS | H.264/AAC | HLS | `MediaStreamHub -> MPEG-TS` | 支持 |
| RTMP/RTSP -> HLS 转码 | H.265/Opus 等 | HLS H.264/AAC | `MediaStreamHub -> transcode -> MPEG-TS` | 支持 |
| RTMP/RTSP -> HTTP-TS | H.264/AAC | TS | `MediaStreamHub -> MPEG-TS` | 支持 |
| RTMP/RTSP -> HTTP-TS 转码 | H.265/Opus 等 | TS H.264/AAC | `MediaStreamHub -> transcode -> MPEG-TS` | 支持 |
| RTMP/RTSP -> WebSocket-TS | H.264/AAC | WS-TS | `MediaStreamHub -> MPEG-TS` | 支持 |
| RTMP/RTSP -> WebSocket-TS 转码 | H.265/Opus 等 | WS-TS H.264/AAC | `MediaStreamHub -> transcode -> MPEG-TS` | 支持 |
| RTMP/RTSP -> HTTP-fMP4 | H.264/AAC | fMP4 | `MediaStreamHub -> fMP4` | 支持 |
| RTMP/RTSP -> HTTP-fMP4 转码 | H.265/Opus 等 | fMP4 H.264/AAC | `MediaStreamHub -> transcode -> fMP4` | 支持 |
| VOD -> RTMP | file | RTMP | `RTMP VOD demux` | 支持 |
| VOD -> RTSP TCP | file | RTSP TCP | `RTSP VOD demux -> RTP` | 基础支持 |
| VOD -> RTSP UDP | file | RTSP UDP | `RTSP VOD demux -> RTP/RTCP` | 基础支持 |
| VOD -> HLS | packaged file | HLS | `_packaged/<stream>/hls` | 支持 |
| VOD -> HTTP-TS | packaged file | TS | `_packaged/<stream>/ts/archive.ts` | 支持 |
| VOD -> WebSocket-TS | packaged file | WS-TS | `_packaged/<stream>/ts/archive.ts` | 支持 |

## Codec 矩阵

| Codec | RTMP ingest | RTMP output | RTSP ingest | RTSP output | VOD probe |
| --- | --- | --- | --- | --- | --- |
| H.264 | 支持 | 支持 | 支持 | 支持 | 支持 |
| H.265 | Enhanced RTMP | Enhanced RTMP | 支持 | 支持 | 支持 |
| AAC | 支持 | 支持 | 支持，含多 AU 拆帧 | 支持 | 支持 |
| Opus | Enhanced RTMP | Enhanced RTMP | 支持 | 支持 | 支持 |
| AV1 | Enhanced RTMP | Enhanced RTMP | 暂未重点支持 ingest | 暂未支持 RTP 输出 | 探测支持 |
| VP9 | Enhanced RTMP | Enhanced RTMP | 暂未重点支持 ingest | 暂未支持 RTP 输出 | 探测支持 |
| MP3 | 解析/探测部分支持 | 非推荐 | 非推荐 | 不作为 RTSP 输出目标 | 探测支持 |

## 基线素材

准备 H.264 + AAC 文件：

```bash
ffmpeg -y -stream_loop -1 -t 60 -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -g 30 -bf 0 -c:a aac -movflags +faststart ./www/record/test.mp4
```

查看文件：

```bash
ffprobe -hide_banner ./www/record/test.mp4
```

## RTMP -> RTMP

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_rtmp
```

播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop rtmp://192.168.9.160/live/rtmp_to_rtmp
```

期望：

- 控制台显示源协议 RTMP、通道 TCP。
- 上行和下行流量增长。
- 无 DTS out of order。

## RTMP -> RTSP TCP

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_rtsp
```

播放：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/rtmp_to_rtsp?transport=tcp"
```

期望：

- 走 `MediaStreamHub -> RTP packetizer`。
- 控制台拉流协议 RTSP、通道 TCP。

## RTMP -> RTSP UDP

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_rtsp_udp
```

播放：

```bash
ffplay "rtsp://192.168.9.160:8554/live/rtmp_to_rtsp_udp?transport=udp"
```

## RTMP -> HLS

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 25 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_hls
```

播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/hls/live/rtmp_to_hls/index.m3u8
```

查看 playlist：

```bash
curl http://192.168.9.160:8082/hls/live/rtmp_to_hls/index.m3u8
```

期望：

- 控制台显示 HLS/HTTP 订阅者。
- `subscriber_bytes` 增长。

## RTSP -> HLS 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset ultrafast -x265-params keyint=25:bframes=0 -c:a libopus -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_hls_transcode
```

播放 HLS H.264 + AAC：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/hls/live/rtsp_to_hls_transcode/index.m3u8?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25"
```

期望：

- 控制台显示公共转码实例。
- HLS 输出 codec 为 H.264/AAC。
- HLS/HTTP 订阅者下行流量增长。

## RTMP -> HTTP-FLV

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_flv
```

播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/flv/live/rtmp_to_flv.flv
```

下载片段验证：

```bash
timeout 5 curl -L http://192.168.9.160:8082/flv/live/rtmp_to_flv.flv -o /tmp/rtmp_to_flv.flv
```

期望：

- 控制台显示 FLV/HTTP 订阅者。
- `subscriber_bytes` 增长。

## RTSP -> HTTP-FLV 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset ultrafast -x265-params keyint=30:bframes=0 -c:a libopus -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_flv_transcode
```

播放 HTTP-FLV H.264 + AAC：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/flv/live/rtsp_to_flv_transcode.flv?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25"
```

期望：

- 控制台显示公共转码实例。
- FLV 输出 codec 为 H.264/AAC。
- FLV/HTTP 订阅者下行流量增长。

## RTMP -> HTTP-TS

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_ts
```

播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/ts/live/rtmp_to_ts.ts
```

保存片段验证：

```bash
timeout 5 curl -L http://192.168.9.160:8082/ts/live/rtmp_to_ts.ts -o /tmp/rtmp_to_ts.ts
```

期望：

- 控制台显示 TS/HTTP 订阅者。
- `subscriber_bytes` 增长。
- 保存文件可被 `ffprobe` 识别为 MPEG-TS。

## RTSP -> HTTP-TS 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset ultrafast -x265-params keyint=30:bframes=0 -c:a libopus -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_ts_transcode
```

播放 HTTP-TS H.264 + AAC：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/ts/live/rtsp_to_ts_transcode.ts?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25"
```

期望：

- 控制台显示公共转码实例。
- TS 输出 codec 为 H.264/AAC。
- TS/HTTP 订阅者下行流量增长。

## RTMP -> HTTP-fMP4

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_fmp4
```

播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/fmp4/live/rtmp_to_fmp4.mp4
```

保存片段验证：

```bash
timeout 5 curl -L http://192.168.9.160:8082/fmp4/live/rtmp_to_fmp4.mp4 -o /tmp/rtmp_to_fmp4.mp4
```

期望：

- 控制台显示 FMP4/HTTP 订阅者。
- `subscriber_bytes` 增长。
- 保存文件可被 `ffprobe` 识别为 fragmented MP4。

## RTSP -> HTTP-fMP4 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset ultrafast -x265-params keyint=30:bframes=0 -c:a libopus -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_fmp4_transcode
```

播放 HTTP-fMP4 H.264 + AAC：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/fmp4/live/rtsp_to_fmp4_transcode.mp4?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25"
```

期望：

- 控制台显示公共转码实例。
- fMP4 输出 codec 为 H.264/AAC。
- FMP4/HTTP 订阅者下行流量增长。

## RTMP -> WebSocket-FLV

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_ws_flv
```

保存 WebSocket-FLV：

```bash
timeout 5 websocat ws://192.168.9.160:8082/ws-flv/live/rtmp_to_ws_flv.flv > /tmp/rtmp_to_ws_flv.flv
```

验证文件：

```bash
ffprobe /tmp/rtmp_to_ws_flv.flv
```

浏览器播放：

```text
http://192.168.9.160:8081/ws-flv-player.html
```

期望：

- 控制台显示 WS-FLV/WebSocket 订阅者。
- `subscriber_bytes` 增长。
- 保存文件可被 `ffprobe` 识别为 FLV。

## RTSP -> WebSocket-FLV 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset ultrafast -x265-params keyint=30:bframes=0 -c:a libopus -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_ws_flv_transcode
```

保存 WebSocket-FLV H.264 + AAC：

```bash
timeout 5 websocat "ws://192.168.9.160:8082/ws-flv/live/rtsp_to_ws_flv_transcode.flv?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25" > /tmp/rtsp_to_ws_flv_transcode.flv
```

期望：

- 控制台显示公共转码实例。
- WS-FLV 输出 codec 为 H.264/AAC。
- WS-FLV/WebSocket 订阅者下行流量增长。

## RTMP -> WebSocket-TS

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/rtmp_to_ws_ts
```

保存 WebSocket-TS：

```bash
timeout 5 websocat ws://192.168.9.160:8082/ws-ts/live/rtmp_to_ws_ts.ts > /tmp/rtmp_to_ws_ts.ts
```

验证文件：

```bash
ffprobe /tmp/rtmp_to_ws_ts.ts
```

期望：

- 控制台显示 WS-TS/WebSocket 订阅者。
- `subscriber_bytes` 增长。
- 保存文件可被 `ffprobe` 识别为 MPEG-TS。

## RTSP -> WebSocket-TS 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset ultrafast -x265-params keyint=30:bframes=0 -c:a libopus -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_ws_ts_transcode
```

保存 WebSocket-TS H.264 + AAC：

```bash
timeout 5 websocat "ws://192.168.9.160:8082/ws-ts/live/rtsp_to_ws_ts_transcode.ts?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25" > /tmp/rtsp_to_ws_ts_transcode.ts
```

期望：

- 控制台显示公共转码实例。
- WS-TS 输出 codec 为 H.264/AAC。
- WS-TS/WebSocket 订阅者下行流量增长。

## VOD -> HLS

准备文件：

```bash
cp ./www/test-media/h264_aac_720p.mp4 ./www/record/test.mp4
```

等待自动打包或查看产物：

```bash
find ./www/record/_packaged/test/hls -maxdepth 1 -type f -print
```

播放：

```bash
ffplay http://192.168.9.160:8082/hls/record/test/index.m3u8
```

期望：

- playlist 中 segment URL 带 `/hls/record/test/` 前缀。
- 控制台显示 VOD/HLS 订阅者。
- 下行流量增长。

## VOD -> HTTP-FLV

准备文件：

```bash
cp ./www/test-media/h264_aac_720p.mp4 ./www/record/test.mp4
```

等待自动打包或查看产物：

```bash
find ./www/record/_packaged/test/flv -maxdepth 1 -type f -print
```

播放：

```bash
ffplay http://192.168.9.160:8082/flv/record/test.flv
```

验证 Range：

```bash
curl -H "Range: bytes=0-1023" -I http://192.168.9.160:8082/flv/record/test.flv
```

期望：

- Range 请求返回 `206 Partial Content`、`Accept-Ranges: bytes` 和 `Content-Range`。
- 控制台显示 VOD/FLV 订阅者。
- 下行流量增长。

## VOD -> HTTP-TS

准备文件：

```bash
cp ./www/test-media/h264_aac_720p.mp4 ./www/record/test.mp4
```

等待自动打包或查看产物：

```bash
find ./www/record/_packaged/test/ts -maxdepth 1 -type f -print
```

播放：

```bash
ffplay http://192.168.9.160:8082/ts/record/test.ts
```

验证 Range：

```bash
curl -H "Range: bytes=0-1879" -I http://192.168.9.160:8082/ts/record/test.ts
```

期望：

- Range 请求返回 `206 Partial Content`、`Accept-Ranges: bytes` 和 `Content-Range`。
- 控制台显示 VOD/TS 订阅者。
- 下行流量增长。

## VOD -> WebSocket-FLV

准备文件：

```bash
cp ./www/test-media/h264_aac_720p.mp4 ./www/record/test.mp4
```

等待自动打包或查看产物：

```bash
find ./www/record/_packaged/test/flv -maxdepth 1 -type f -print
```

保存 WebSocket-FLV VOD：

```bash
websocat ws://192.168.9.160:8082/ws-flv/record/test.flv > /tmp/ws_record_test.flv
```

从最近关键帧 seek 后保存：

```bash
websocat "ws://192.168.9.160:8082/ws-flv/record/test.flv?start_ms=10000" > /tmp/ws_record_test_10s.flv
```

验证文件：

```bash
ffprobe /tmp/ws_record_test.flv
```

期望：

- 控制台显示 VOD/WS-FLV 订阅者。
- 下行流量增长。
- 保存文件可被 `ffprobe` 识别为 FLV。
- `start_ms` 请求会优先发送 FLV bootstrap，再从不晚于目标时间的最近关键帧 offset 发送。

## VOD -> WebSocket-TS

准备文件：

```bash
cp ./www/test-media/h264_aac_720p.mp4 ./www/record/test.mp4
```

等待自动打包或查看产物：

```bash
find ./www/record/_packaged/test/ts -maxdepth 1 -type f -print
```

保存 WebSocket-TS VOD：

```bash
websocat ws://192.168.9.160:8082/ws-ts/record/test.ts > /tmp/ws_record_test.ts
```

验证文件：

```bash
ffprobe /tmp/ws_record_test.ts
```

期望：

- 控制台显示 VOD/WS-TS 订阅者。
- 下行流量增长。
- 保存文件可被 `ffprobe` 识别为 MPEG-TS。

## RTSP -> RTSP TCP

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_rtsp
```

播放：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/rtsp_to_rtsp?transport=tcp"
```

期望：

- 优先走 `RtpStreamHub` raw RTP。
- 不应持续出现 `dropping old packet`。

## RTSP -> RTSP UDP

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_rtsp_udp
```

播放：

```bash
ffplay "rtsp://192.168.9.160:8554/live/rtsp_to_rtsp_udp?transport=udp"
```

期望：

- 优先走 `RtpStreamHub` raw RTP。
- 控制台显示 RTCP RR 指标。

## RTSP -> RTMP

推流：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_to_rtmp
```

播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop rtmp://192.168.9.160/live/rtsp_to_rtmp
```

期望：

- 音频不卡顿。
- 无 `DTS ... out of order`。
- 视频和音频 start time 不应明显错开。

## RTSP query 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset veryfast -tune zerolatency -x265-params "keyint=30:min-keyint=30:scenecut=0" -bf 0 -c:a libopus -b:a 128k -f rtsp -rtsp_transport tcp rtsp://192.168.9.160:8554/live/rtsp_transcode_src
```

请求 H.264 + AAC：

```bash
ffplay -rtsp_transport tcp "rtsp://192.168.9.160:8554/live/rtsp_transcode_src?transport=tcp&vcodec=h264&acodec=aac"
```

期望：

- 控制台 `transcodes` 出现 running。
- descriptor ready 为 true。
- frames out 和 bytes out 增长。

## RTMP query 转码

推 H.265 + Opus：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx265 -preset veryfast -tune zerolatency -c:a libopus -b:a 128k -f flv rtmp://192.168.9.160/live/rtmp_transcode_src
```

请求 H.264 + AAC：

```bash
ffplay "rtmp://192.168.9.160/live/rtmp_transcode_src?vcodec=h264&acodec=aac"
```

期望：

- 与 RTSP 请求同目标时可复用公共转码实例。

## RTMP VOD

播放：

```bash
ffplay rtmp://192.168.9.160/record/test
```

期望：

- 支持基本播放。
- RTMP 客户端 seek/pause 由协议命令控制。

## RTSP VOD TCP

播放：

```bash
ffplay -rtsp_transport tcp rtsp://192.168.9.160:8554/record/test
```

期望：

- DESCRIBE 返回 SDP。
- SETUP/PLAY 成功。
- `ffplay -ss 10` 这类客户端 seek 会触发 RTSP `Range`，服务端从对应位置附近开始输出。

## RTSP VOD UDP

播放：

```bash
ffplay "rtsp://192.168.9.160:8554/record/test?transport=udp"
```

期望：

- UDP RTP 输出。
- RTCP SR/SDES 保活。

## RTSP VOD Range

播放 10 秒附近内容：

```bash
ffplay -rtsp_transport tcp -ss 10 rtsp://192.168.9.160:8554/record/test
```

期望：

- `PLAY` 携带 `Range: npt=10.000-` 时服务端返回同起点 Range。
- 服务端按相对时间重新 pacing RTP 输出。

## 回归测试命令

人工 smoke 脚本：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke ./scripts/smoke/publish-rtsp-tcp.sh
```

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke ./scripts/smoke/play-rtsp-tcp.sh
```

更多脚本见 `scripts/smoke/README.md`。

Rust 单元测试：

```bash
cargo test rtmp
```

```bash
cargo test rtsp
```

```bash
cargo test transcode
```

```bash
cargo test rtp_hub
```

格式检查：

```bash
cargo fmt --check
```
