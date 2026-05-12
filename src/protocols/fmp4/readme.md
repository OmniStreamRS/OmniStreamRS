# fMP4 设计方案

`src/protocols/fmp4` 实现 fragmented MP4 输出。当前提供 HTTP-fMP4 live 拉流和 VOD fMP4 静态文件播放；公共 writer 会生成 `ftyp+moov` init segment 和连续 `moof+mdat` media fragment。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/fmp4/writer.rs` | fMP4 box writer，生成 init segment 和 media fragment |
| `src/protocols/fmp4/server.rs` | HTTP-fMP4 live/VOD 路由、Range 文件读取、订阅者统计、公共转码接入 |
| `src/protocols/fmp4/mod.rs` | fMP4 模块导出入口 |
| `src/protocols/http/server.rs` | 统一 HTTP 监听、端口分组、前缀分发 |
| `src/media/transcode.rs` | 公共直播转码模块 |

## 数据链路

```text
RTMP/RTSP publish
  -> MediaStreamHub
  -> optional public transcode
  -> Fmp4Muxer
  -> ftyp + moov + moof/mdat
  -> HTTP player
```

```text
record_dir file
  -> VOD package worker
  -> _packaged/<stream>/fmp4/archive.mp4
  -> HTTP Range reader
  -> HTTP player
```

## 配置

```toml
[protocols.fmp4]
enable = true
port = 8082
path_prefix = "/fmp4"
subscriber_timeout_ms = 15000
```

`port` 与 HLS、HTTP-FLV、WebSocket-FLV、HTTP-TS、WebSocket-TS 相同时复用同一个 listener；不同时由 `src/protocols/http` 按端口分别启动 listener。

## URL

```text
http://host:port/fmp4/live/test.mp4
http://host:port/fmp4/live/test.mp4?vcodec=h264&acodec=aac
http://host:port/fmp4/record/test.mp4
```

## 当前能力

- 支持 HTTP-fMP4 live 拉流。
- 支持 VOD fMP4 静态产物播放，带 `Accept-Ranges: bytes`。
- 输出 `Content-Type: video/mp4`。
- 连接后先发送 init segment，再发送连续 media fragment。
- 直接输出支持 H.264 + AAC。
- 非 H.264/AAC 源流会通过公共转码模块生成兼容输出。
- 支持公共转码 query：`profile`、`vcodec`、`acodec`、`vbitrate`、`abitrate`、`resolution`、`width`、`height`、`fps`、`gop`、`preset`。
- 控制台显示 `protocol=fmp4`、`transport=http` 和下行流量。

## 当前限制

- 第一阶段不支持 WebSocket-fMP4。
- 直接输出 codec 只接受 H.264/AAC。
- 暂不支持 CMAF HLS playlist、DASH MPD 和 partial fragment。

## 命令

RTMP 推流，HTTP-fMP4 播放：

```bash
ffmpeg -stream_loop -1 -re -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f flv rtmp://192.168.9.160/live/test
```

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop http://192.168.9.160:8082/fmp4/live/test.mp4
```

转码播放：

```bash
ffplay -fflags nobuffer -flags low_delay -framedrop "http://192.168.9.160:8082/fmp4/live/test.mp4?vcodec=h264&acodec=aac&vbitrate=1800k&abitrate=128k&fps=25"
```

VOD fMP4 播放：

```bash
ffplay http://192.168.9.160:8082/fmp4/record/test.mp4
```
