#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/common.sh"

require_cmd ffmpeg

exec ffmpeg -stream_loop -1 -re -i "$MEDIA_FILE" -c:v libx264 -preset veryfast -tune zerolatency -g 30 -bf 0 -c:a aac -f rtsp -rtsp_transport tcp "$(rtsp_url)"
