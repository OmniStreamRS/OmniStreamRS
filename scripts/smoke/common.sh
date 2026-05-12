#!/usr/bin/env bash
set -euo pipefail

SERVER_HOST="${SERVER_HOST:-127.0.0.1}"
RTMP_PORT="${RTMP_PORT:-1935}"
RTSP_PORT="${RTSP_PORT:-8554}"
APP="${APP:-live}"
STREAM="${STREAM:-smoke}"
MEDIA_FILE="${MEDIA_FILE:-./www/test-media/h264_aac_720p.mp4}"
RECORD_APP="${RECORD_APP:-record}"
RECORD_NAME="${RECORD_NAME:-test}"

require_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "missing required command: $1" >&2
    exit 127
  fi
}

rtmp_url() {
  printf 'rtmp://%s:%s/%s/%s' "$SERVER_HOST" "$RTMP_PORT" "$APP" "$STREAM"
}

rtsp_url() {
  printf 'rtsp://%s:%s/%s/%s' "$SERVER_HOST" "$RTSP_PORT" "$APP" "$STREAM"
}

rtmp_vod_url() {
  printf 'rtmp://%s:%s/%s/%s' "$SERVER_HOST" "$RTMP_PORT" "$RECORD_APP" "$RECORD_NAME"
}

rtsp_vod_url() {
  printf 'rtsp://%s:%s/%s/%s' "$SERVER_HOST" "$RTSP_PORT" "$RECORD_APP" "$RECORD_NAME"
}
