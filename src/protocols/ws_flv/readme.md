# WebSocket-FLV 设计方案

`src/protocols/ws_flv` 实现 WebSocket-FLV 直播和点播拉流。直播复用 HTTP-FLV 的 FLV tag 编码和公共直播转码逻辑；点播复用 VOD common 生成的静态 FLV 产物，并把 FLV 字节流发送为 WebSocket binary frame。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/ws_flv/server.rs` | WebSocket upgrade、live/VOD session、订阅者统计 |
| `src/protocols/ws_flv/mod.rs` | WebSocket-FLV 模块导出入口 |
| `src/protocols/http/server.rs` | 统一 HTTP/WebSocket 监听、端口分组、前缀分发 |
| `src/protocols/flv/writer.rs` | FLV header 和 FLV tag 编码 |
| `src/protocols/flv/server.rs` | 共享 FLV live 准备逻辑、播放路径解析 |
| `src/media/transcode.rs` | 公共直播转码模块 |
| `www/ws-flv-player.html` | 浏览器验证页，基于 flv.js + MSE 播放 WebSocket-FLV |

## 数据链路

```text
RTMP/RTSP publish
  -> MediaStreamHub
  -> optional public transcode
  -> FLV header + bootstrap tags + GOP cache
  -> WebSocket binary frames
  -> WebSocket-FLV player

record file
  -> VOD package worker
  -> record_dir/_packaged/<stream>/flv/archive.flv
  -> WebSocket binary frames
  -> WebSocket-FLV player
```

## 配置

```toml
[protocols.ws_flv]
enable = true
port = 8082
path_prefix = "/ws-flv"
subscriber_timeout_ms = 15000
ping_interval_ms = 10000
```

`port` 与 HLS/HTTP-FLV/HTTP-TS 相同时复用同一个 listener；不同时由 `src/protocols/http` 按端口分别启动 listener。

## URL

```text
ws://host:port/ws-flv/live/test.flv
ws://host:port/ws-flv/live/test
ws://host:port/ws-flv/live/test.flv?vcodec=h264&acodec=aac
ws://host:port/ws-flv/record/test.flv
ws://host:port/ws-flv/record/test.flv?start_ms=10000
```

## 当前能力

- 支持 WebSocket-FLV live 拉流。
- 支持 WebSocket-FLV VOD 拉流，输入为 VOD `_packaged` FLV 静态产物。
- 支持 WebSocket-FLV VOD `start_ms`/`seek_ms` query，从最近关键帧边界开始发送。
- 每个 FLV header/tag 以 binary frame 发送。
- 支持 GOP cache 快照，连接后立即发送 FLV header、metadata、sequence header 和缓存帧。
- 直接输出支持 H.264 + AAC。
- 非 H.264/AAC 源流会通过公共转码模块生成兼容输出。
- 支持公共转码 query：`profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset`。
- 控制台显示 `protocol=ws-flv`、`transport=websocket` 和下行流量。
- 提供 `www/ws-flv-player.html` 浏览器验证页，支持 live/VOD、转码 query 和 VOD `start_ms`。

## 当前限制

- live 输出 codec 只接受 H.264/AAC。
- VOD 支持连接前 query seek，暂不支持连接后的 WebSocket 控制消息 seek。
- 暂未提供 Origin 校验、鉴权和慢客户端细粒度指标。

## 命令

RTMP 推流，WebSocket-FLV 保存为 FLV：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/test
```

```bash
websocat ws://192.168.9.160:8082/ws-flv/live/test.flv > /tmp/ws-test.flv
```

转码播放保存：

```bash
websocat "ws://192.168.9.160:8082/ws-flv/live/test.flv?profile=ll720p&vbitrate=1800k&abitrate=128k" > /tmp/ws-test-720p.flv
```

验证保存文件：

```bash
ffplay /tmp/ws-test.flv
```

VOD 保存：

```bash
websocat ws://192.168.9.160:8082/ws-flv/record/test.flv > /tmp/ws-record-test.flv
```

VOD 从最近关键帧 seek 后保存：

```bash
websocat "ws://192.168.9.160:8082/ws-flv/record/test.flv?start_ms=10000" > /tmp/ws-record-test-10s.flv
```

验证 VOD 文件：

```bash
ffprobe /tmp/ws-record-test.flv
```

浏览器验证页：

```text
http://192.168.9.160:8081/ws-flv-player.html
```

## 后续计划

1. 增加连接后的 WebSocket 控制消息 seek。
2. 增加浏览器 demo，验证 flv.js 或 MSE 消费 WebSocket binary 数据。
3. 增加 Origin 校验、鉴权、慢客户端指标和主动断开策略。
