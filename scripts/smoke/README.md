# Smoke Scripts

这些脚本用于人工回归 RTMP、RTSP、转码和 VOD 主链路。先启动服务，再在不同终端运行推流和播放脚本。

默认环境变量：

| 变量 | 默认值 |
| --- | --- |
| `SERVER_HOST` | `127.0.0.1` |
| `RTMP_PORT` | `1935` |
| `RTSP_PORT` | `8554` |
| `APP` | `live` |
| `STREAM` | `smoke` |
| `MEDIA_FILE` | `./www/test-media/h264_aac_720p.mp4` |
| `RECORD_APP` | `record` |
| `RECORD_NAME` | `test` |

## 直播

RTMP 推流：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke ./scripts/smoke/publish-rtmp.sh
```

RTSP TCP 推流：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke ./scripts/smoke/publish-rtsp-tcp.sh
```

RTMP 播放：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke ./scripts/smoke/play-rtmp.sh
```

RTSP TCP 播放：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke ./scripts/smoke/play-rtsp-tcp.sh
```

RTSP UDP 播放：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke ./scripts/smoke/play-rtsp-udp.sh
```

## 转码

RTMP 转码播放：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke VCODEC=h264 ACODEC=aac ./scripts/smoke/play-rtmp-transcode.sh
```

RTSP 转码播放：

```bash
SERVER_HOST=192.168.9.160 STREAM=smoke VCODEC=h264 ACODEC=aac ./scripts/smoke/play-rtsp-transcode-tcp.sh
```

## VOD

RTMP VOD：

```bash
SERVER_HOST=192.168.9.160 RECORD_NAME=test ./scripts/smoke/play-vod-rtmp.sh
```

RTSP VOD TCP：

```bash
SERVER_HOST=192.168.9.160 RECORD_NAME=test ./scripts/smoke/play-vod-rtsp-tcp.sh
```
