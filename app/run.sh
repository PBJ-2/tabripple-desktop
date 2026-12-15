#!/bin/bash
# 사용법: ./run.sh [URL]
# 번들 안 실행 파일을 직접 실행한다(`open`을 쓰지 않는다). 번들이 없으면 먼저 build.sh를 돌린다.
HERE="$(cd "$(dirname "$0")" && pwd)"
APP="$HERE/bundle/TabRipple Desktop.app"
[ -d "$APP" ] || "$HERE/build.sh" || exit 1
exec "$APP/Contents/MacOS/TabRipple Desktop" "$@"
