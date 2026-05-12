# OmniStreamRS 源码深度阅读报告

日期：2026-04-28

## 1. 项目定位

OmniStreamRS 当前是一个 Rust 实现的流媒体服务器原型，已经形成较完整的“接入、分发、点播、控制、可视化、事件通知”闭环。

核心能力：

- RTMP 推流、拉流、会话控制、踢流。
- 直播流内存分发、metadata/sequence header/GOP 缓存。
- 本地录制文件 VOD 索引、RTMP 点播、自动封装 HLS/FLV。
- 直播录制、直播截图、媒体任务查询和取消。
- HTTP API、Swagger、控制台和静态文件服务。
- Webhook 事件签名、异步队列、固定 worker 投递和退避重试。

入口是 `src/main.rs`。启动流程是加载配置、初始化日志、按需启动 webhook event bus，然后启动 RTMP 协议服务和 HTTP API 服务。

## 2. 系统框架

### 2.1 总体架构

```mermaid
flowchart TB
    Config["config/default.toml<br/>AppConfig"]
    Main["src/main.rs<br/>启动与任务监督"]

    Config --> Main
    Main --> Protocols["protocols::start<br/>协议服务"]
    Main --> Api["api::server<br/>HTTP API / Swagger / 静态文件"]
    Main --> WebhookBus["webhook::EventBus<br/>有界队列 + worker pool"]

    Protocols --> RtmpServer["RTMP Server<br/>handshake / command / chunk"]
    RtmpServer --> SessionState["SessionState<br/>连接内 NetStream 状态"]
    RtmpServer --> SessionControl["SessionControlRegistry<br/>踢流 / EOF 通知"]
    RtmpServer --> StreamRegistry["StreamRegistry<br/>全局流状态查询"]
    RtmpServer --> MediaHub["MediaStreamHub<br/>descriptor + GOP + broadcast"]

    MediaHub --> LivePlayer["直播订阅者<br/>snapshot + frame fanout"]
    MediaHub --> LiveTranscode["Live Transcode<br/>ffmpeg pipe"]

    RtmpServer --> VodPlay["RTMP VOD Playback<br/>ffmpeg-next demux / ffmpeg transcode"]
    VodPlay --> VodIndex["VOD Index<br/>scan + probe + cache"]
    VodIndex --> VodPackage["VOD Packaging Worker<br/>HLS / FLV 输出"]

    Api --> StreamApi["/api/stream/*<br/>列表 / 踢流"]
    Api --> MediaApi["/api/record/* / screenshot/* / media/jobs<br/>录制 / 截图 / 任务"]
    Api --> WebhookApi["/api/webhook/*<br/>配置 / 测试"]
    Api --> StaticFs["www 静态文件<br/>console / player / record"]

    StreamRegistry --> StreamApi
    SessionControl --> StreamApi
    MediaApi --> MediaJobs["MediaJob Registry<br/>record / screenshot"]
    MediaApi --> FfmpegRecord["ffmpeg 子进程<br/>录制 / 截图"]
    WebhookBus --> WebhookClient["reqwest client<br/>签名事件投递"]
```

### 2.2 直播推拉流链路

```mermaid
sequenceDiagram
    participant Pub as RTMP Publisher
    participant Server as RTMP Session
    participant Hub as MediaStreamHub
    participant Registry as StreamRegistry
    participant Sub as RTMP Subscriber
    participant Webhook as EventBus

    Pub->>Server: connect/createStream/publish
    Server->>Server: resolve_stream_id()
    Server->>Hub: activate_publisher()
    Server->>Registry: publish/register_live
    Server->>Webhook: stream.publish
    Pub->>Server: metadata/audio/video chunks
    Server->>Hub: update_descriptor()/ingest(frame)
    Sub->>Server: play
    Server->>Hub: subscribe() + snapshot()
    Server->>Registry: subscribe()
    Server->>Sub: StreamBegin + snapshot + frames
    Server->>Webhook: stream.subscribe
    Pub->>Server: deleteStream/unpublish/close
    Server->>Hub: deactivate_publisher()
    Server->>Registry: unpublish
    Server->>Sub: UnpublishNotify + stream_eof
    Server->>Webhook: stream.unpublish
```

### 2.3 VOD 与媒体任务链路

```mermaid
flowchart LR
    RecordDir["record_dir<br/>本地媒体文件"] --> Scan["scan_vod_assets<br/>扫描文件"]
    Scan --> Probe["ffmpeg-next probe<br/>duration / codec / bitrate"]
    Probe --> Index["VOD index cache<br/>TTL 缓存"]
    Index --> VodFind["find_vod_source_rtmp"]
    VodFind --> VodPlay["RTMP VOD play"]
    VodPlay --> Demux["ffmpeg-next demux<br/>H264/AAC passthrough"]
    VodPlay --> Transcode["ffmpeg transcode<br/>非 passthrough codec"]

    Index --> PackageWorker["VOD package worker"]
    PackageWorker --> Lease["local / filesystem lease"]
    Lease --> HlsFlv["ffmpeg package<br/>HLS + FLV"]

    ApiMedia["API media routes"] --> Jobs["MediaJob Registry"]
    ApiMedia --> RecordJob["record job<br/>ffmpeg pull RTMP"]
    ApiMedia --> ScreenshotJob["screenshot job<br/>ffmpeg frame capture"]
    Jobs --> Console["www/console.html<br/>任务可视化 / 取消"]
```

## 3. 当前核心原理

### 3.1 启动与监督

`main.rs` 按配置启动 protocol 和 API 两个主要任务。协议任务现在直接 await `RtmpServer::start_with_config()`，不再 spawn 后立即返回。主任务用 `tokio::select!` 监听 Ctrl-C、协议任务退出和 API 任务退出；服务异常退出会向上返回错误，避免 RTMP 服务停掉但进程仍显示存活。

### 3.2 RTMP 会话模型

RTMP 入口在 `src/protocols/rtmp/server.rs` 和 `handle_rtmp_client.rs`。每个连接完成 handshake 后进入命令循环，解析 AMF0 命令并更新连接内的 `SessionState`。

核心状态分三层：

- `SessionState`：连接内状态，记录 app、每个 NetStream 的发布、订阅、VOD、控制开关和 subscriber task。
- `SessionControlRegistry`：跨连接控制表，记录 publisher、subscriber 和 session sender，用于 API 踢流和 stream close 主动通知。
- `StreamRegistry`：全局查询表，记录 stream kind、publisher、subscriber、codec、字节数、源文件等，供 API 和控制台读取。

发布流程：

1. 客户端执行 `connect/createStream/publish`。
2. `resolve_stream_id()` 规范化 app/stream name。
3. `MediaStreamHub::activate_publisher()` 激活 publisher。
4. metadata、audio、video chunk 进入 `media::rtmp` 解析。
5. descriptor 和 frame 写入 `MediaStreamHub`，并通过 broadcast 广播给订阅者。
6. `StreamRegistry` 和 webhook 同步更新。

播放流程：

1. `play` 优先查直播 hub。
2. 直播存在时订阅 `broadcast::Receiver<MediaEvent>`。
3. 先发送 `SetChunkSize`、`StreamBegin`、sample access、snapshot。
4. 后续持续转发 frame。
5. 如果客户端请求的 codec 和源流不一致，则走 live ffmpeg 转码。
6. 如果直播不存在，再按 VOD 配置查录制文件。

### 3.3 MediaHub 分发模型

`src/media/hub.rs` 是直播分发内核：

- 每个 stream 对应一个 `MediaStreamHub`。
- 内部使用 `broadcast::Sender<MediaEvent>` 分发 `Descriptor`、`Frame`、`Closed`。
- descriptor 单独缓存，GOP frame 用 `VecDeque` 缓存。
- 新订阅者通过 `snapshot()` 获得当前 descriptor 和 GOP，减少黑屏时间。
- publisher 关闭时发送 `MediaEvent::Closed`，并清空 descriptor/GOP。

当前 GOP cache 固定 512 帧，broadcast channel capacity 固定 1024。慢订阅者 lag 时当前策略较粗，主要是 continue，后续需要跳到下一个关键帧并补 bootstrap。

### 3.4 VOD 与转码模型

VOD 分成两条线：

- 文件索引和封装：`src/protocols/vod/vod.rs`
- RTMP 点播播放：`src/protocols/rtmp/vod.rs`

VOD 索引流程：

1. 扫描 `record_dir` 下支持的扩展名。
2. 跳过 `_packaged` 输出目录。
3. 用 `ffmpeg-next` probe duration、codec、分辨率、fps、bitrate。
4. 生成 `VodAssetRecord` 并放入带 TTL 的索引缓存。

VOD 播放流程：

1. `find_vod_source_rtmp()` 根据 app、stream name 和 fallback 策略找文件。
2. `start_vod_play()` 注册一个临时 VOD stream。
3. 默认用 `ffmpeg-next` demux 文件并封装为 RTMP message。
4. 如果请求 codec 不是 passthrough 能力范围，则启动 ffmpeg 子进程转码为 FLV pipe。
5. pause、seek、playback rate 通过 `SubscriberControl` 和重启 VOD task 实现。

自动封装流程：

1. `start_vod_packaging_worker()` 周期扫描资产。
2. 根据状态选择 SourceOnly、PartialReady、可重试 Failed。
3. 通过 local 或 filesystem lease backend 抢任务。
4. 调用 ffmpeg 生成 HLS 和 FLV 静态输出。
5. 用 `.packaging`、`.failed`、`.package-meta`、`.lease` 文件保存进度和失败重试信息。

### 3.5 API、控制台与 MediaJob

API 在 `src/api/routes`：

- `/api/system/*`：系统信息。
- `/api/stream/*`：流列表、直播/VOD 过滤、踢流。
- `/api/record/*`：录制文件列表、启动直播录制。
- `/api/screenshot/*`：截图文件列表、默认截图、触发直播截图。
- `/api/media/jobs`：媒体任务列表。
- `/api/media/jobs/cancel`：取消媒体任务。
- `/api/webhook/*`：webhook 配置和测试。

`www/console.html` 是无构建依赖的控制台页面，聚合系统信息、直播/VOD、录制、截图、media jobs 等数据。`/api/media/jobs` 已独立容错，任务接口失败不会拖空其他面板。

当前 `MediaJob` 只覆盖 API 触发的 ffmpeg 任务：

- `record`：`POST /api/record/start`
- `screenshot`：`POST /api/screenshot/capture`

任务信息包括 id、kind、status、stream_id、input_url、path、url、started_at、finished_at、duration_secs、pid、exit_status、error。任务取消通过 `MEDIA_JOB_CANCELS` 给后台 wait task 发 cancel 信号，然后 `start_kill()` 子进程。

目前 live transcode、VOD transcode、VOD package 还没有纳入 MediaJob。

### 3.6 Webhook 模型

Webhook 由全局 `EventBus` 驱动：

- emit 时使用 HMAC-SHA256 生成签名。
- 内部使用 128 容量有界队列。
- `webhook.workers` 控制固定 worker 数，默认 2。
- 队列满或关闭时会 warn，不再静默丢弃。
- HTTP 投递按 endpoint 遍历，失败后指数退避重试，耗尽后记录 warn。

## 4. 当前测试基线

已运行：

```bash
cargo test
```

结果：

- 通过：44 个测试。
- 失败：0 个测试。
- 警告：15 个。

主要警告类型：

- `src/protocols/rtmp/amf0.rs` 存在 unused import。
- `src/media/codecs.rs`、`src/media/rtmp.rs` 中有暂未使用的 codec helper。
- `src/protocols/rtmp/vod.rs` 的部分 `VodAsset` 字段当前只用于序列化或未来扩展，编译器仍报 dead code。

## 5. 已完成的关键优化

### 5.1 协议任务异常传播

`protocols::start()` 已改为直接 await RTMP server。`main.rs` 对 protocol/API 任务统一监督，任务异常、panic 或意外退出会返回错误。

### 5.2 RTMP deleteStream/Unpublish EOF 通知

已增加 session control 层 close 通知：

- `SessionControlRegistry` 记录 `closed_streams`。
- unpublish/deleteStream 时主动 `notify_stream_closed()`。
- 已订阅或稍晚同步的 subscriber 都能收到 `NotifyStreamClosed`。
- player 会收到 `stream_dry`、`NetStream.Play.UnpublishNotify`、`stream_eof`。

相关测试 `rtmp_delete_stream_notifies_player_eof` 已通过。

### 5.3 stream id 校验

`resolve_stream_id()` 已收紧语义：

- 拒绝空流名、纯空白、反斜杠、控制字符。
- 拒绝空 path segment、`.`、`..`、尾随 slash、重复 slash。
- 保留普通流名、嵌套 path、内部空格。
- publish/play 复用同一套解析规则。

### 5.4 MediaJob 可视化

录制和截图已经进入媒体任务表：

- `GET /api/media/jobs` 查询任务。
- `POST /api/media/jobs/cancel` 取消任务。
- 控制台展示 running/succeeded/failed/cancelled 状态。
- 截图改为异步 job，不再同步等待 ffmpeg 完成。

### 5.5 Webhook 并发和丢弃可观测性

Webhook 已从“每事件 spawn 一个投递任务”改为固定 worker pool；队列满/关闭会 warn；失败重试加入退避。

## 6. 潜在 Bug 和风险

### 6.1 API 绑定地址硬编码

`start_api_server()` 仍然使用 `get_ipv4_by_interface_name("ens18")` 和固定端口 `8081`。`config/default.toml` 里有注释掉的 `[server] host/port`，但实际没有被配置结构读取。

风险：

- 非 `ens18` 网卡环境启动失败。
- 容器、macOS、Windows、本地开发环境不稳定。
- 端口无法通过配置调整。

建议：

- 给 `ApiConfig` 增加 host/port。
- 默认绑定 `0.0.0.0:8081` 或 `127.0.0.1:8081`。
- 保留按网卡名自动探测作为可选项，而不是硬编码。

### 6.2 API 鉴权缺失

配置中有 `api.secret`，但 API 路由未看到鉴权中间件。高风险接口包括踢流、录制、截图、取消 media job、webhook 测试投递。

建议：

- 增加 Bearer token 或 HMAC middleware。
- 对控制类接口默认启用鉴权。
- 生产环境默认禁用或保护 Swagger。

### 6.3 静态文件整文件读入内存

`serve_static()` 对普通文件使用 `fs::read()` 一次性读完整文件。大 mp4/flv 会造成高内存占用，也不支持 Range。

建议：

- 使用 `tokio_util::io::ReaderStream` 或 tower-http `ServeDir`。
- 支持 HTTP Range，便于浏览器播放大文件。
- 给目录索引加开关，生产默认关闭。

### 6.4 VOD 索引扫描可能阻塞

VOD 扫描和 probe 中仍有同步 `std::fs` 和 `ffmpeg-next` probe。文件多、磁盘慢或网络盘场景可能拖慢 API 请求或后台 worker。

建议：

- 扫描/probe 放入 `spawn_blocking` 或独立后台索引 worker。
- API 默认返回缓存，显式 refresh 只触发异步刷新。
- probe 增加并发限制和超时。

### 6.5 MediaJob 作用域过窄

当前 MediaJob registry 定义在 `api/routes/media.rs`，只覆盖录制和截图。实际系统还有这些 ffmpeg 子进程：

- live transcode。
- VOD transcode。
- VOD HLS/FLV package。

风险：

- 转码/封装 CPU 和进程资源不可视。
- 无法从 API 取消转码任务。
- 服务关闭时缺少统一子进程收敛策略。

建议：

- 把 job registry 抽到 `src/media/jobs.rs` 或 `src/core/jobs.rs`。
- 扩展 kind：`record`、`screenshot`、`live_transcode`、`vod_transcode`、`vod_package`。
- RTMP 转码任务登记 subscriber_id、codec、playback_rate、pid。
- 取消转码时只停止对应订阅者，不影响原始直播流。

### 6.6 Webhook 缺少指标和持久化

Webhook 现在能记录队列满和最终失败，但还没有 metrics，也没有持久化队列。

建议：

- 暴露队列容量、丢弃数、成功数、失败数、投递耗时。
- 如果 webhook 是强业务通知，增加磁盘或 Redis 队列，避免进程重启丢事件。

### 6.7 broadcast lag 策略粗糙

直播订阅者 lag 时当前大多是 continue，可能导致慢客户端持续追旧数据或错过关键 descriptor/GOP 的恢复机会。

建议：

- lag 后跳到下一个 keyframe。
- 必要时重发 bootstrap。
- 在 registry 中记录 subscriber lag/drop 计数。

### 6.8 VOD passthrough 能力有限

RTMP VOD 原生路径主要服务 H.264/AAC。HEVC、AV1、VP9、OPUS 等依赖转码或增强 RTMP 路径，实际客户端兼容性要明确。

建议：

- 文档列出 RTMP VOD passthrough 支持矩阵。
- 对不兼容源自动选择转码，而不是只依赖请求 codec。
- API 中返回“需要转码/已封装/可直接播放”的能力字段。

## 7. 未来开发计划

### 阶段 1：控制面安全和部署可靠性

- API host/port 配置化，移除 `ens18` 硬编码。
- 增加 API 鉴权 middleware，保护踢流、录制、截图、取消任务、webhook 测试。
- 增加 `/healthz`、`/readyz`。
- 生产配置默认关闭目录索引或加鉴权。

### 阶段 2：统一任务体系

- 抽出 `media::jobs`，避免协议层依赖 API route。
- 把 live transcode、VOD transcode、VOD package 纳入 MediaJob。
- 增加任务并发上限、超时、stderr 摘要、失败详情。
- 服务退出时统一取消或等待子进程。

### 阶段 3：静态文件和 VOD 性能

- 静态服务支持 Range 和流式传输。
- VOD 索引后台化，API 只读缓存。
- probe 和 package 增加超时与并发限制。
- HLS/FLV 封装状态在 API 和控制台中可视化。

### 阶段 4：RTMP 稳定性

- 增加会话状态机测试：重复 publish、重复 play、乱序 close、断线重连。
- 对 broadcast lag 进行 keyframe 恢复。
- 增加连接级限流：最大连接数、最大流数、最大 payload、空闲超时。
- 清理 unused/dead code，降低 CI 噪声。

### 阶段 5：观测和多节点

- 增加 metrics：连接数、流数、订阅数、码率、丢帧、lag、转码任务数、webhook 成功率。
- 实现 Redis/DB VOD package backend。
- 设计跨节点 stream registry。
- 增加 HTTP-FLV、HLS、WebRTC 输出层。

## 8. 优先级建议

最高优先级：

- API host/port 配置化。
- API 鉴权。
- 静态大文件 Range/流式传输。
- MediaJob 抽象到共享模块，并纳入转码任务。

中优先级：

- VOD 索引后台化。
- VOD package 任务可视化和取消。
- Webhook metrics。
- broadcast lag 恢复策略。

低优先级：

- 清理 unused helper。
- 目录索引 UI 优化。
- Swagger schema 继续补全更多内部状态。

## 9. 结论

当前代码已经从原型向可运维服务靠近：RTMP 直播、VOD、录制/截图、控制台、webhook 和任务可视化都有可运行链路，核心测试也已全部通过。

下一阶段最值得做的是“控制面安全 + 统一任务体系 + 大文件服务能力”。尤其是转码任务应加入 MediaJob，但要先把 job registry 从 API route 中抽出来，作为 media/core 层能力给 API、RTMP、VOD package 共用。这样后面继续扩展 HLS、HTTP-FLV、WebRTC 或多节点时，系统边界会稳很多。
