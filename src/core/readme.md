# Core 模块设计方案

`src/core` 放项目内的核心状态模型和跨协议观测数据。协议模块负责网络收发，`media` 模块负责媒体帧分发，`core` 负责把这些运行时信息整理成可查询、可展示、可控制的统一视图。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/core/registry.rs` | 全局流注册表、发布者/订阅者、上下行流量、RTCP 采样、转码状态 |
| `src/core/codec_id.rs` | FFmpeg 风格 codec id 枚举和音视频类型判断 |
| `src/core/playback_kind.rs` | 播放类型枚举：live、vod、audio、video、custom |
| `src/core/tests.rs` | core 层单元测试 |
| `src/core/mod.rs` | core 层导出入口 |

## StreamRegistry

`StreamRegistry` 是控制台和 API 的运行时事实来源：

```text
protocol server
  -> register_live / register_vod
  -> update_media_info / update_source_info / update_source_transport
  -> subscribe / unsubscribe
  -> add_publisher_bytes / add_subscriber_bytes
  -> API / console
```

它不参与媒体转发，不持有媒体帧，只记录流和会话的状态。

## StreamInfo

`StreamInfo` 是流列表 API 的核心结构，包含：

- `app_id`、`stream_id`
- `stream_kind`：`live`、`vod`、`custom`
- `publisher`
- `source_protocol`：例如 `rtmp`、`rtsp`、`file`
- `source_transport`：例如 `tcp`、`udp`
- `source_video_codec`、`source_audio_codec`
- 当前输出侧 `video_codec`、`audio_codec`
- 宽高、fps、码率、GOP
- `publisher_bytes`：上行流量
- `subscriber_bytes`：下行流量汇总
- `subscribers`：在线拉流者
- `transcodes`：公共转码实例状态

注册流时会尽量保留同类型流的运行时字段，例如在线订阅者、已统计流量、媒体信息等，避免同一条流重复注册时控制台闪断。

## SubscriberInfo

`SubscriberInfo` 描述一个拉流者：

- `protocol`：`rtmp`、`rtsp`、`hls` 等。
- `transport`：`tcp`、`udp` 等。
- `client_addr`、`ip`、`port`
- `requested_video_codec`、`requested_audio_codec`
- 实际或继承得到的 `video_codec`、`audio_codec`
- `bytes_out`：该订阅者下行字节数
- RTCP reception report 指标

协议层在拉流开始时调用 `subscribe`，停止、断开或 TEARDOWN 时调用 `unsubscribe`。发送媒体包后调用 `add_subscriber_bytes`，控制台才能看到下行流量。

## RTCP 观测

RTSP UDP 拉流会读取客户端 RTCP Receiver Report，并写入订阅者：

- `rtcp_fraction_lost`
- `rtcp_cumulative_lost`
- `rtcp_jitter`
- `rtcp_lsr`
- `rtcp_dlsr`
- `rtcp_rtt_ms`
- `rtcp_updated_at`
- `rtcp_samples`

`rtcp_samples` 保留最近 30 个采样点，用于控制台趋势图。core 只保存指标，不解析 RTCP 包；解析逻辑在 `src/protocols/rtsp/rtcp.rs`。

## 转码状态

公共直播转码模块会向 registry 写入 `TranscodeRuntimeInfo`：

- `key`
- `output_stream_id`
- 目标 `video_codec`、`audio_codec`
- `status`：`starting`、`running`、`idle`、`stopping`、`failed`
- `ref_count`
- `descriptor_ready`
- `frames_out`
- `bytes_out`
- `started_at`、`updated_at`
- `last_error`

控制台根据这些字段展示转码实例健康状态。协议层只负责创建或释放转码引用，core 层负责聚合展示。

## 流量统计

流量统计分两类：

| 字段 | 含义 | 更新方 |
| --- | --- | --- |
| `publisher_bytes` | 推流输入字节数 | RTMP/RTSP ingest |
| `subscriber_bytes` | 所有拉流输出字节数汇总 | RTMP/RTSP/HLS playback |
| `SubscriberInfo.bytes_out` | 单个拉流者输出字节数 | RTMP/RTSP/HLS playback |

统计口径是应用层已处理的协议载荷字节，不等同于网卡总流量。它用于控制台趋势和链路是否活跃的判断。

## 注册约定

直播推流：

```text
register_live(stream_id, publisher, protocol)
update_media_info(stream_id, media_info)
update_source_info(stream_id, protocol, video_codec, audio_codec)
update_source_transport(stream_id, tcp/udp)
```

点播播放：

```text
register_vod(stream_id, source_path, duration_ms, protocol)
update_media_info(stream_id, media_info)
subscribe(stream_id, subscriber)
```

拉流者：

```text
subscribe(stream_id, SubscriberInfo::new(...).with_transport(...).with_requested_codecs(...))
add_subscriber_bytes(stream_id, subscriber_id, bytes)
unsubscribe(stream_id, subscriber_id)
```

## 与其他模块的边界

| 模块 | core 依赖方向 | 说明 |
| --- | --- | --- |
| `protocols/rtmp` | 写 registry | 注册 RTMP 推流、拉流、点播、上下行流量 |
| `protocols/rtsp` | 写 registry | 注册 RTSP 推流、拉流、RTCP 指标、上下行流量 |
| `protocols/hls` | 写 registry | 注册 HLS HTTP 拉流软在线、下行流量 |
| `media/transcode` | 写 runtime info | 暴露转码实例状态 |
| `api` | 读 registry | 返回流列表、订阅者、转码状态 |
| `www/console.html` | 通过 API 读 | 展示协议、通道、流量、RTCP、转码 |

core 不应该反向调用协议层或媒体层。它是运行时状态库，不是媒体处理器。

## 扩展建议

新增协议时：

1. 推流开始时注册 source protocol 和 transport。
2. descriptor 可用后更新 media info。
3. 拉流开始时创建 `SubscriberInfo`，带上 protocol、transport、requested codec。
4. 每次实际写出数据后更新 subscriber bytes。
5. 断开时注销订阅者，推流结束时 unpublish。

新增观测指标时：

1. 优先放在 `StreamInfo` 或 `SubscriberInfo`。
2. 如果是时间序列，保留有限窗口，避免 registry 无限增长。
3. API 和控制台字段命名保持 snake_case。
4. 协议解析仍留在协议模块，core 只接收结构化结果。
