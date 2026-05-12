#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/common.sh"

require_cmd ffplay

exec ffplay -fflags nobuffer -flags low_delay -framedrop "$(rtmp_url)"
