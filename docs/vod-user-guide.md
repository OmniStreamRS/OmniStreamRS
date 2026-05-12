# VOD 用户手册

本文从使用角度说明如何准备点播文件、播放、刷新索引和查看打包状态。实现细节见 [VOD 模块设计](../src/protocols/vod/readme.md)。

## 默认目录

默认配置：

```text
record_dir = ./www/record
app = record
```

文件：

```text
./www/record/test.mp4
```

播放地址：

```text
rtmp://192.168.9.160/record/test
rtsp://192.168.9.160:8554/record/test
```

## 支持扩展名

默认支持：

```text
flv, mp4, mov, mkv, webm, m4v
```

请求 `record/test` 时，如果没有扩展名，会按配置扩展名查找本地文件。

## 准备测试文件

生成 H.264 + AAC MP4：

```bash
ffmpeg -y -stream_loop -1 -t 60 -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -g 30 -bf 0 -c:a aac -movflags +faststart ./www/record/test.mp4
```

从 RTMP 直播录制：

```bash
ffmpeg -i rtmp://192.168.9.160/live/test -c copy ./www/record/test.flv
```

从 RTSP 直播录制：

```bash
ffmpeg -rtsp_transport tcp -i rtsp://192.168.9.160:8554/live/test -c copy ./www/record/test.mp4
```

查看文件：

```bash
ffprobe -hide_banner ./www/record/test.mp4
```

## RTMP 点播

播放：

```bash
ffplay rtmp://192.168.9.160/record/test
```

RTMP 点播能力：

- 基础文件播放。
- seek/pause/resume 由 RTMP 客户端命令触发。
- 支持播放 pacing。
- RTMP VOD 转码仍使用 RTMP 专用链路。

## RTSP 点播

TCP 播放：

```bash
ffplay -rtsp_transport tcp rtsp://192.168.9.160:8554/record/test
```

UDP 播放：

```bash
ffplay "rtsp://192.168.9.160:8554/record/test?transport=udp"
```

RTSP 点播当前能力：

- DESCRIBE/SETUP/PLAY。
- TCP interleaved。
- UDP RTP + RTCP SR/SDES。
- H.264/H.265 + AAC/Opus packetizer。
- Range seek。
- Scale。
- Pause/Resume。

## 静态打包

开启 `auto_package = true` 后，worker 会扫描录制文件并生成静态产物。

输出目录：

```text
./www/record/_packaged/<stream_name>/
```

典型结构：

```text
./www/record/_packaged/test/
  hls/
  flv/
  .packaging
  .failed
  .package-meta
  .lease
```

HLS VOD 播放入口：

```bash
ffplay http://192.168.9.160:8082/hls/record/test/index.m3u8
```

其中 `record` 来自 VOD 配置里的 `app`，`test` 对应 `record_dir` 下的 `test.mp4`、`test.flv` 等源文件。HLS 服务会把 `_packaged/test/hls/index.m3u8` 里的 segment URL 重写到 `/hls/record/test/...`。

HLS 静态打包会输出 H.264 + AAC，并强制 closed GOP/固定关键帧间隔，保证每个 HLS segment 可以独立解码。旧版本已经生成过的 HLS 产物不会自动重包；如果播放时看到 `co located POCs unavailable`、`mmco: unref short failure` 这类参考帧警告，删除对应目录后让 worker 重新打包：

```bash
rm -rf ./www/record/_packaged/test/hls
```

查看：

```bash
find ./www/record/_packaged -maxdepth 3 -type f -print
```

## 打包状态

状态文件：

| 文件 | 含义 |
| --- | --- |
| `.packaging` | 正在打包 |
| `.failed` | 最近一次打包失败 |
| `.package-meta` | retry、last error、last success 等元数据 |
| `.lease` | filesystem lease 后端的任务锁 |

如果失败：

```bash
find ./www/record/_packaged -name '.failed' -print
```

```bash
find ./www/record/_packaged -name '.package-meta' -print
```

## API 与控制台

查看 VOD 资产索引：

```bash
curl "http://192.168.9.160:8081/api/vod/assets?protocol=rtmp&page=1&page_size=20"
```

强制刷新索引：

```bash
curl "http://192.168.9.160:8081/api/vod/assets?protocol=rtsp&refresh=true&page=1&page_size=20"
```

查看待打包队列：

```bash
curl "http://192.168.9.160:8081/api/vod/package/tasks?protocol=rtmp"
```

失败后手动重试：

```bash
curl -X POST "http://192.168.9.160:8081/api/vod/package/retry" -H "Content-Type: application/json" -d "{\"protocol\":\"rtmp\",\"asset_id\":\"record__test\"}"
```

控制台入口：

```text
http://192.168.9.160:8081/console.html
```

“VOD 资产” 面板会展示资产数量、待打包数量、HLS/FLV/TS/fMP4 静态产物状态、失败原因和重试按钮。

## 多节点部署

多节点共享同一个 `record_dir` 时建议：

```toml
package_backend = "filesystem_lease"
package_node_id = "omnistreamrs-node-1"
package_lease_ttl_ms = 600000
```

每个节点必须配置不同 `package_node_id`。

filesystem lease 行为：

- worker claim 任务时创建 `.package-lease`。
- lease 包含 owner 和 expires_at。
- 同 owner 可以刷新 lease。
- lease 过期后其他节点可抢占。
- release 时只删除自己 owner 的 lease。

## 索引刷新

索引缓存由 `index_cache_ttl_ms` 控制。启动时可通过 `warm_index_on_start = true` 预热。

排查索引：

- 新文件是否在 `record_dir` 下。
- 是否放进了 `_packaged` 目录。
- 扩展名是否在 `supported_extensions`。
- 是否还在缓存 TTL 内。

## 命名规则

推荐：

```text
./www/record/test.mp4
./www/record/camera-001.flv
./www/record/events/event-2026-05-01.mp4
```

请求：

```text
record/test
record/camera-001
record/events/event-2026-05-01
```

避免：

- 空路径。
- `.` 或 `..`。
- 反斜杠。
- 控制字符。
- 把原始文件放在 `_packaged`。

## 推荐 codec

最稳基线：

- H.264 + AAC
- MP4 或 FLV
- GOP 约 1 秒到 2 秒
- 无 B 帧更利于低延迟播放

生成命令：

```bash
ffmpeg -y -i input.mp4 -c:v libx264 -preset veryfast -g 30 -bf 0 -c:a aac -movflags +faststart ./www/record/test.mp4
```

## 常见问题

### RTMP VOD 能播，RTSP VOD 不能播

可能是文件 codec 暂时不能被 RTSP RTP packetizer 输出。先用 H.264 + AAC 测试。

### RTSP VOD 能 DESCRIBE，但 PLAY 后没画面

检查 codec extradata 和 keyframe。H.264 需要 SPS/PPS，H.265 需要 VPS/SPS/PPS。

### 点播列表没有新文件

检查索引缓存 TTL，或触发刷新索引。

### 打包目录没有产物

检查 `auto_package`、worker 是否启动、`.package-failed` 和 ffmpeg 是否可用。

## 后续能力规划

1. RTSP VOD Range seek。
2. RTSP VOD Scale。
3. HLS/FLV/TS/fMP4 静态产物自动清理策略。
4. 外部 worker 的 Redis/DB 打包队列。
5. 更完整的 VOD 指标和告警。
