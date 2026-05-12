# VOD 模块设计方案

`src/protocols/vod` 是 RTMP 和 RTSP 点播共用的基础层，负责录制文件发现、媒体信息探测、资产索引、静态打包任务和分布式打包租约。它不直接向客户端发送媒体包，真正的协议播放由 RTMP/RTSP 各自模块完成。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/vod/vod.rs` | VOD 主模块：源文件查找、索引、探测、打包、时间戳换算 |
| `src/protocols/vod/vod_source.rs` | `VodSource`，协议播放层拿到的点播源描述 |
| `src/protocols/vod/vod_backend.rs` | 打包任务 claim/release 后端，当前支持 local 和 filesystem lease |
| `src/protocols/vod/seek_out_come.rs` | 点播 seek 结果枚举 |
| `src/protocols/vod/test.rs` | VOD 模块测试 |
| `src/protocols/vod/mod.rs` | VOD 模块导出入口 |
| `src/api/routes/vod.rs` | VOD 资产索引、打包队列、手动重试 API |
| `www/console.html` | 控制台 VOD 资产状态与重试入口 |
| `src/protocols/rtmp/vod.rs` | RTMP 点播实际播放实现：FFmpeg demux、seek、pause、倍速 pacing、RTMP message 输出 |
| `src/protocols/rtsp/vod.rs` | RTSP 点播实际播放实现：FFmpeg demux、RTP packetizer 输出 |

## 模块边界

```text
VOD common
  -> locate/probe/index/package local recordings
  -> return VodSource / VodAssetRecord / VodPackageTask
  -> protocol-specific VOD playback
```

VOD common 负责：

- 查找 `record_dir` 下的录制文件。
- 规范化 app、stream name 和相对路径。
- 使用 FFmpeg 探测时长、codec、宽高、fps、码率、extradata。
- 构建资产索引和打包队列。
- 为 HLS/FLV/TS/fMP4 静态产物执行 FFmpeg 打包。
- 在多节点部署下用租约避免重复打包同一资产。

VOD common 不负责：

- RTMP chunk 输出。
- RTSP RTP 输出。
- RTMP seek/pause 命令处理。
- RTSP Range/Scale 精确控制。
- 直播转码。直播转码在 `src/media/transcode.rs`。

## 配置

RTMP 和 RTSP 各有一份 VOD 配置，结构相同：

```toml
[protocols.rtmp.vod]
enable = true
app = "record"
record_dir = "./www/record"
auto_fallback = false
allow_seek = true
allow_pause = true
supported_extensions = ["flv", "mp4", "mov", "mkv", "webm", "m4v"]
index_cache_ttl_ms = 5000
warm_index_on_start = true
auto_package = true
package_poll_interval_ms = 2000
package_concurrency = 2
package_max_retries = 6
package_retry_backoff_ms = 5000
package_retry_backoff_max_ms = 300000
package_backend = "filesystem_lease"
package_node_id = "omnistreamrs-node-1"
package_lease_ttl_ms = 600000
```

```toml
[protocols.rtsp.vod]
enable = true
app = "record"
record_dir = "./www/record"
auto_fallback = false
allow_seek = true
allow_pause = true
supported_extensions = ["flv", "mp4", "mov", "mkv", "webm", "m4v"]
index_cache_ttl_ms = 5000
warm_index_on_start = true
auto_package = true
package_poll_interval_ms = 2000
package_concurrency = 2
package_max_retries = 6
package_retry_backoff_ms = 5000
package_retry_backoff_max_ms = 300000
package_backend = "filesystem_lease"
package_node_id = "omnistreamrs-node-1"
package_lease_ttl_ms = 600000
```

关键字段：

| 字段 | 作用 |
| --- | --- |
| `enable` | 是否启用点播 |
| `app` | 点播 app 名，默认 `record` |
| `record_dir` | 录制文件根目录 |
| `auto_fallback` | 直播不存在时是否自动尝试点播 fallback |
| `allow_seek` | 协议层是否允许 seek |
| `allow_pause` | 协议层是否允许 pause |
| `supported_extensions` | 可被扫描和查找的文件扩展名 |
| `index_cache_ttl_ms` | VOD 资产索引缓存 TTL |
| `warm_index_on_start` | 启动时是否预热索引 |
| `auto_package` | 是否启动自动静态打包 worker |
| `package_backend` | 打包任务 claim 后端：`local`、`filesystem_lease`、`redis_queue`、`db_queue` |
| `package_node_id` | filesystem lease 的节点 ID |
| `package_lease_ttl_ms` | 打包租约过期时间 |

当前 `redis_queue` 和 `db_queue` 是预留后端，尚未实现。

## 源文件查找

入口：

```text
find_vod_source(config, app, stream_name) -> Option<VodSource>
```

查找流程：

```text
request app/stream
  -> normalize_app_name(config.app)
  -> vod_lookup_allowed
  -> stream_name_candidates
  -> locate_recording(record_dir + supported_extensions)
  -> VodSource
```

`VodSource` 包含：

- `stream_id`：例如 `record/test`。
- `path`：本地文件路径。
- `duration_ms`：缓存或探测得到的时长。
- `media_info`：给 `StreamRegistry` 使用的媒体信息。

查找规则要点：

- `stream_name` 会做安全清理，拒绝空路径、控制字符、反斜杠、`.`、`..`。
- 如果请求不带扩展名，会按 `supported_extensions` 依次尝试。
- `_packaged` 目录不会作为原始录制文件扫描。
- 命中缓存时优先复用索引中的 duration/media info。

## 媒体信息探测

入口：

```text
probe_media_info(path)
probe_media_info_from_input(input)
registry_media_info_from_probe(media)
```

探测内容：

- 视频 codec：H.264、H.265、AV1、VP9 等已识别 codec。
- 音频 codec：AAC、Opus、MP3 等已识别 codec。
- 宽高、fps、码率。
- 音频采样率、声道、码率。
- extradata：AVCC/HVCC/AAC AudioSpecificConfig 等。
- duration。

RTMP/RTSP 点播播放层会基于这些信息生成各自的输出描述：

- RTMP 点播生成 metadata、sequence header、FLV/RTMP message。
- RTSP 点播生成 SDP、RTP track、RTP packetizer 状态。

## 资产索引

入口：

```text
scan_vod_assets(config)
load_vod_asset_index(config)
refresh_vod_asset_index(config)
invalidate_vod_asset_index(config)
find_vod_asset(config, app, stream_name)
```

索引结构：

- `VodAssetIndexSnapshot`
- `VodAssetRecord`
- `VodPackageTask`

资产索引用于：

- API/控制台展示录制文件列表。
- 快速查找点播文件。
- 构建静态打包队列。
- 记录打包状态和错误。

索引缓存由 `index_cache_ttl_ms` 控制。启动预热由 `warm_index_on_start` 控制。

## API 与控制台

VOD 状态 API 位于 `src/api/routes/vod.rs`：

```text
GET  /api/vod/assets?protocol=rtmp&page=1&page_size=20
GET  /api/vod/assets?protocol=rtsp&refresh=true&page=1&page_size=20
GET  /api/vod/package/tasks?protocol=rtmp
POST /api/vod/package/retry
```

`protocol` 选择读取哪份 VOD 配置：

- `rtmp`：读取 `[protocols.rtmp.vod]`
- `rtsp`：读取 `[protocols.rtsp.vod]`

`/api/vod/assets` 返回：

- 索引缓存 key 和刷新时间。
- 资产总数、待打包任务数。
- 每个资产的源文件、codec、分辨率、时长、打包状态。
- HLS/FLV/TS/fMP4 静态产物路径和就绪状态。
- 最近一次打包错误、重试次数、下次重试时间、lease owner。

`/api/vod/package/retry` 请求体：

```json
{"protocol":"rtmp","asset_id":"record__test"}
```

它会清理失败标记、更新 `.package-meta` 的 `next_retry_at_ms`，然后刷新索引，让自动打包 worker 尽快重新处理。

控制台 `www/console.html` 的 “VOD 资产” 面板会展示：

- RTMP/RTSP VOD 配置切换。
- 每个资产的打包状态、大小、时长、音视频 codec。
- HLS/FLV/TS/fMP4 静态产物入口。
- 失败原因和手动重试按钮。

## 静态打包

VOD 模块支持把原始录制文件打包为静态产物：

- HLS
- FLV
- TS
- fMP4
- FLV 关键帧索引 `archive.flv.index.json`

HLS 静态产物会重编码为 H.264 + AAC，并使用 closed GOP、固定关键帧间隔和 `independent_segments`，避免直接 `copy` 开 GOP/B 帧源文件时出现分片参考帧不完整。

TS 静态产物会输出单文件 `archive.ts`，同样重编码为 H.264 + AAC，供独立 HTTP-TS VOD 直接读取。

fMP4 静态产物会输出单文件 `archive.mp4`，使用 `frag_keyframe + empty_moov + default_base_moof`，供 HTTP-fMP4 VOD 直接读取并支持浏览器/播放器 Range 请求。

输出目录：

```text
record_dir/_packaged/<stream_name>/
```

典型产物和状态文件：

```text
_packaged/test/
  hls/
  flv/
    archive.flv
    archive.flv.index.json
  ts/
    archive.ts
  fmp4/
    archive.mp4
  .packaging
  .failed
  .package-meta
  .lease
```

`archive.flv.index.json` 记录 FLV bootstrap 结束位置和视频关键帧 byte offset/timestamp，供 WebSocket-FLV VOD 的 `start_ms`/`seek_ms` query 从关键帧边界开始发送。旧产物缺少索引时，WebSocket-FLV 会在首次 seek 请求时懒生成一次。

打包 worker：

```text
start_vod_packaging_worker(config)
  -> refresh_vod_asset_index
  -> filter assets needing package
  -> try_claim_vod_package_task
  -> package_vod_asset_task
  -> release_vod_package_task_claim
```

失败处理：

- 失败写入 `.package-failed`。
- `.package-meta` 记录 retry count、last error、last failure、next retry。
- 重试退避由 `package_retry_backoff_ms` 和 `package_retry_backoff_max_ms` 控制。
- `request_vod_package_retry` 可清理失败状态并重新入队。

状态监测：

| 状态 | 含义 |
| --- | --- |
| `source_only` | 只有原始录制文件，HLS/FLV/TS/fMP4 静态产物都未生成 |
| `packaging` | worker 正在打包，存在 `.packaging` |
| `partial_ready` | 部分产物已生成，例如 HLS 已就绪但 FLV 未就绪 |
| `ready` | HLS、FLV、TS 和 fMP4 静态产物都已就绪 |
| `failed` | 最近一次打包失败，存在失败标记和错误元数据 |

## 打包后端

`vod_backend.rs` 抽象了打包任务的 claim/release。

| 后端 | 状态 | 用途 |
| --- | --- | --- |
| `local` | 支持 | 单进程内直接 claim |
| `filesystem_lease` | 支持 | 多进程/多节点共享文件系统时用 `.package-lease` 防重 |
| `redis_queue` | 预留 | 后续接 Redis 队列 |
| `db_queue` | 预留 | 后续接数据库队列 |

`filesystem_lease` 行为：

- 创建 `.package-lease` 作为任务锁。
- lease 文件写入 owner 和 expires_at。
- 同 owner 可刷新 lease。
- 过期 lease 可被新 worker 抢占。
- release 时只释放自己 owner 的 lease。

## RTMP 点播

RTMP 点播播放由 `src/protocols/rtmp/vod.rs` 实现，common VOD 只负责找源文件和探测。

路径：

```text
RTMP play record/test
  -> find_vod_source_rtmp
  -> find_vod_source
  -> FFmpeg demux
  -> packet_to_message
  -> RTMP chunk writer
```

能力：

- 支持 H.264 + AAC 基础点播。
- 支持 seek、pause、resume。
- 支持倍速 pacing。
- 支持 RTMP 点播转码链路，当前仍保留在 `src/protocols/rtmp/transcode.rs`，以保护点播控制能力。

播放命令：

```bash
ffplay rtmp://192.168.9.160/record/test
```

## RTSP 点播

RTSP 点播播放由 `src/protocols/rtsp/vod.rs` 实现，common VOD 负责找源文件和探测。

路径：

```text
RTSP DESCRIBE record/test
  -> find_rtsp_vod_source
  -> find_vod_source
  -> probe_vod_descriptor
  -> build_sdp
  -> SETUP
  -> PLAY
  -> FFmpeg demux
  -> EncodedFrame
  -> RTP packetizer
```

当前能力：

- 支持基础 DESCRIBE/SETUP/PLAY。
- 支持 TCP interleaved 和 UDP RTP 输出。
- 支持 H.264/H.265 + AAC/Opus 可 packetize 输出。
- 支持 RTSP `Range: npt=` seek。
- 支持 RTSP `Scale` 倍速 pacing，限制范围 `0.25..4.0`。
- 支持 RTSP VOD `PAUSE` 后再次 `PLAY` 从暂停点继续。

播放命令：

```bash
ffplay -rtsp_transport tcp rtsp://192.168.9.160:8554/record/test
```

seek 示例：

```bash
ffplay -rtsp_transport tcp -ss 10 rtsp://192.168.9.160:8554/record/test
```

```bash
ffplay "rtsp://192.168.9.160:8554/record/test?transport=udp"
```

## HTTP-fMP4 点播

HTTP-fMP4 点播由 `src/protocols/fmp4/server.rs` 实现，common VOD 负责静态产物发现和打包。

路径：

```text
GET /fmp4/record/test.mp4
  -> find_vod_asset
  -> _packaged/test/fmp4/archive.mp4
  -> HTTP Range file reader
```

能力：

- 支持静态 fMP4 文件播放。
- 支持 `Range: bytes=`，适配播放器 seek 和断点读取。
- 订阅者登记为 `protocol=fmp4`、`transport=http`，并统计下行字节。

播放命令：

```bash
ffplay http://192.168.9.160:8082/fmp4/record/test.mp4
```

## 文件准备命令

生成一个 H.264 + AAC 测试点播文件：

```bash
ffmpeg -y -stream_loop -1 -t 60 -i ./www/test-media/h264_aac_720p.mp4 -c:v libx264 -preset veryfast -g 30 -bf 0 -c:a aac -movflags +faststart ./www/record/test.mp4
```

从直播录制为点播文件：

```bash
ffmpeg -i rtmp://192.168.9.160/live/test -c copy ./www/record/test.flv
```

```bash
ffmpeg -rtsp_transport tcp -i rtsp://192.168.9.160:8554/live/test -c copy ./www/record/test.mp4
```

查看文件信息：

```bash
ffprobe -hide_banner ./www/record/test.mp4
```

## 故障排查

### 点播 404

- 检查 `enable = true`。
- 检查请求 app 是否等于 `config.app`，默认是 `record`。
- 检查文件是否在 `record_dir` 下。
- 检查扩展名是否在 `supported_extensions` 中。
- 检查文件名是否包含不安全路径片段。

### 能找到文件但播放失败

- 用 `ffprobe` 确认 codec。
- RTMP 点播先用 H.264 + AAC 验证。
- RTSP 点播确认 codec 能被 RTP packetizer 输出：H.264/H.265/AAC/Opus。
- 检查 extradata 是否可用，特别是 H.264 SPS/PPS、H.265 VPS/SPS/PPS、AAC AudioSpecificConfig。

### 打包任务一直失败

- 查看 `_packaged/<stream>/.failed`。
- 查看 `_packaged/<stream>/.package-meta`。
- 检查 ffmpeg 是否可执行。
- 检查输出目录权限。
- 多节点时检查 `.lease` owner 和 expires_at。

### 索引没有更新

- 检查 `index_cache_ttl_ms`。
- 调用刷新索引接口或重启触发 warm index。
- 确认新文件不在 `_packaged` 目录里。

## 后续优化方向

建议优先级：

1. RTSP 点播补 Range seek、Scale、Pause/Resume 的完整语义。
2. 评估把 RTMP 点播转码迁移到公共转码框架，同时保留 seek、pause、倍速 pacing。
3. 为静态 HLS/FLV/TS/fMP4 产物补清理策略和磁盘水位控制。
4. 实现 Redis/DB 打包队列后端。
5. 增加索引增量刷新，减少大目录扫描开销。
6. 增加点播文件 codec 支持矩阵和自动 fallback/transcode 策略。
