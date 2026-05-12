# WebSocket-TS 设计方案

`src/protocols/ws_ts` 实现 WebSocket-TS 直播和点播拉流。直播复用 HTTP-TS 的流准备逻辑和共享 MPEG-TS muxer；点播复用 VOD common 生成的静态 `archive.ts`，并把 TS 字节流发送为 WebSocket binary frame。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/ws_ts/server.rs` | WebSocket upgrade、live/VOD session、订阅者统计 |
| `src/protocols/ws_ts/mod.rs` | WebSocket-TS 模块导出入口 |
| `src/protocols/http/server.rs` | 统一 HTTP/WebSocket 监听、端口分组、前缀分发 |
| `src/protocols/ts/server.rs` | 共享 TS live 准备逻辑、播放路径解析 |
| `src/protocols/hls/mpegts.rs` | 共享 MPEG-TS muxer，输出 PAT/PMT/PES/TS packet |
| `src/protocols/vod/vod.rs` | VOD `archive.ts` 打包产物和资产状态 |
| `src/media/transcode.rs` | 公共直播转码模块 |

## 数据链路

```text
RTMP/RTSP publish
  -> MediaStreamHub
  -> optional public transcode
  -> TsMuxer
  -> WebSocket binary frames
  -> WebSocket-TS player

record file
  -> VOD package worker
  -> record_dir/_packaged/<stream>/ts/archive.ts
  -> WebSocket binary frames
  -> WebSocket-TS player
```

## 配置

```toml
[protocols.ws_ts]
enable = true
port = 8082
path_prefix = "/ws-ts"
subscriber_timeout_ms = 15000
ping_interval_ms = 10000
```

`port` 与 HLS、HTTP-FLV、WebSocket-FLV、HTTP-TS 相同时复用同一个 listener；不同时由 `src/protocols/http` 按端口分别启动 listener。

## URL

```text
ws://host:port/ws-ts/live/test.ts
ws://host:port/ws-ts/live/test.ts?vcodec=h264&acodec=aac
ws://host:port/ws-ts/record/test.ts
```

## 当前能力

- 支持 WebSocket-TS live 拉流。
- 支持 WebSocket-TS VOD 拉流，输入为 VOD `_packaged/<stream>/ts/archive.ts`。
- 每个 TS chunk 以 binary frame 发送。
- 直播开始和关键帧前发送 PAT/PMT。
- 直接输出支持 H.264 + AAC。
- 非 H.264/AAC 源流会通过公共转码模块生成兼容输出。
- 支持公共转码 query：`profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset`。
- 控制台显示 `protocol=ws-ts`、`transport=websocket` 和下行流量。

## 当前限制

- 不提供 HLS playlist、窗口和 segment 缓存。
- 直接输出 codec 只接受 H.264/AAC。
- VOD 暂不支持按时间 seek，只从 `archive.ts` 开头发送。
- 暂未提供浏览器播放器 demo。

## 命令

RTMP 推流，WebSocket-TS 保存：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/test
```

```bash
websocat ws://192.168.9.160:8082/ws-ts/live/test.ts > /tmp/ws-test.ts
```

转码保存：

```bash
websocat "ws://192.168.9.160:8082/ws-ts/live/test.ts?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25" > /tmp/ws-test-transcode.ts
```

验证保存文件：

```bash
ffprobe /tmp/ws-test.ts
```

VOD 保存：

```bash
websocat ws://192.168.9.160:8082/ws-ts/record/test.ts > /tmp/ws-record-test.ts
```
