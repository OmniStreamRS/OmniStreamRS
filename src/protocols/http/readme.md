# HTTP 媒体服务设计方案

`src/protocols/http` 是 HLS、HTTP-FLV、WebSocket-FLV、HTTP-TS、WebSocket-TS 和 HTTP-fMP4 的统一入口，负责 axum 监听、端口分组、请求上下文提取、WebSocket upgrade route 和协议分发。它不封装媒体数据，具体 playlist、segment、FLV tag、TS mux、fMP4 mux、VOD 文件读取仍由 HLS/FLV/WS-FLV/TS/WS-TS/fMP4 各自模块完成。

## 代码路径

| 路径 | 作用 |
| --- | --- |
| `src/protocols/http/server.rs` | 统一 HTTP 监听、按端口分组、按 path prefix 分发 |
| `src/protocols/http/mod.rs` | HTTP 模块导出入口 |
| `src/protocols/hls/server.rs` | HLS 协议处理函数：playlist、segment、HLS VOD |
| `src/protocols/flv/server.rs` | HTTP-FLV 协议处理函数：live FLV、FLV VOD |
| `src/protocols/ws_flv/server.rs` | WebSocket-FLV 协议处理函数：upgrade、live binary frame |
| `src/protocols/ts/server.rs` | HTTP-TS 协议处理函数：live TS、TS VOD |
| `src/protocols/ws_ts/server.rs` | WebSocket-TS 协议处理函数：upgrade、live/VOD binary TS frame |
| `src/protocols/fmp4/server.rs` | HTTP-fMP4 协议处理函数：live fragmented MP4、VOD fMP4 静态文件 |

## 分发框架

```text
protocols::start
  -> HttpMediaServer::start_with_config
  -> group endpoints by port
  -> axum listener(s)
  -> /ws-flv/... -> ws_flv::server::serve_ws_flv_path
  -> /flv/... -> flv::server::serve_flv_path
  -> /hls/... -> hls::server::serve_hls_path
  -> /ts/... -> ts::server::serve_ts_path
  -> /ws-ts/... -> ws_ts::server::serve_ws_ts_path
  -> /fmp4/... -> fmp4::server::serve_fmp4_path
```

如果 HLS、FLV、WS-FLV、TS、WS-TS 和 fMP4 配置为同一端口，会启动一个 listener，同时承载 `/hls`、`/flv`、`/ws-flv`、`/ts`、`/ws-ts` 和 `/fmp4`。如果端口不同，会按端口分组启动多个 listener，互不影响。

## 当前职责

- 读取 `OriginalUri`，保留 path 和 query。
- 读取 `HeaderMap`，给 FLV/TS VOD Range 使用。
- 为 WebSocket-FLV 和 WebSocket-TS 前缀挂独立 upgrade route。
- 读取 `ConnectInfo<SocketAddr>`，用于控制台订阅者 IP/端口统计。
- 根据 `path_prefix` 分发到 HLS、FLV、WS-FLV、TS、WS-TS 或 fMP4。
- 统一启动 HLS subscriber cleanup。

## 当前限制

- HLS/FLV/WS-FLV/TS/WS-TS/fMP4 的具体错误响应仍由各自协议模块生成。
- HTTP 层暂未提供统一 access log、CORS、鉴权、限速和 TLS。
- HLS VOD 仍是小文件读取模式，后续可以复用 FLV VOD 的分块读取思路。
