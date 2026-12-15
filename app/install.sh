#!/bin/bash
# 만들어 둔 번들(bundle/TabRipple Desktop.app)을 /Applications에 복사한다.
# 사용법: ./install.sh [--dest 폴더] [--quit]
#   --dest 폴더   설치할 폴더(기본 /Applications. 환경 변수 TABRIPPLE_INSTALL_DIR로도 정한다. 시험할 때 임시 폴더를 준다)
#   --quit        설치할 곳의 앱이 실행 중이면 정상 종료(Cmd+Q와 같은 경로라 열린 탭의 세션이 저장된다)를 요청하고 끝나길 기다린다.
#                 요청이 거절·실패하면 그렇게 알리고 Cmd+Q를 안내한다. 60초 뒤에도 남으면 종료가 멈춘 것(창이 모두 닫힘)인지 창이 남은 것인지 알린다. 앱을 강제로 끝내지 않는다.
#   --allow-no-codecs  독점 코덱(H.264·AAC)이 없는 CEF로 만든 번들도 설치한다. 없으면 이런 번들은 설치하지 않는다:
#                 기성 CEF 배포본에는 코덱이 없어, 그 번들을 설치하면 보통 웹 동영상(MP4)이 재생되지 않는다(build.sh의 TABRIPPLE_CEF_DIST).
# 설치할 곳에 옛 사본이 있으면, 그 앱의 프로세스가 하나도 남지 않은 것을 확인한 뒤에만 바꾼다. 실행 중이면 아무것도 바꾸지 않고 멈춘다.
# 사용자 데이터(~/Library/Application Support/TabRipple Desktop/)와 시스템 설정은 건드리지 않는다.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
APP_NAME="TabRipple Desktop"
BUNDLE_ID="com.tabripple.desktop"
SRC="$HERE/bundle/$APP_NAME.app"
DEST_DIR="${TABRIPPLE_INSTALL_DIR:-/Applications}"
QUIT=0
ALLOW_NO_CODECS=0

while [ $# -gt 0 ]; do
  case "$1" in
    --dest) [ $# -ge 2 ] || { echo "--dest에는 폴더가 필요합니다" >&2; exit 2; }; DEST_DIR="$2"; shift 2 ;;
    --quit) QUIT=1; shift ;;
    --allow-no-codecs) ALLOW_NO_CODECS=1; shift ;;
    *) echo "사용법: $0 [--dest 폴더] [--quit] [--allow-no-codecs]" >&2; exit 2 ;;
  esac
done

[ -d "$SRC" ] || { echo "번들이 없습니다. 먼저 $HERE/build.sh를 실행하세요: $SRC" >&2; exit 1; }
[ -d "$DEST_DIR" ] || { echo "설치할 폴더가 없습니다: $DEST_DIR" >&2; exit 1; }
[ -w "$DEST_DIR" ] || { echo "설치할 폴더에 쓸 권한이 없습니다: $DEST_DIR (관리자 계정으로 실행하거나 --dest로 다른 폴더를 주세요)" >&2; exit 1; }
codesign --verify --deep --strict "$SRC" 2>/dev/null || { echo "번들 서명이 올바르지 않습니다. build.sh로 다시 만드세요: $SRC" >&2; exit 1; }
# 시험 구동기용 번들(build.sh --test-switches: 시험 포트·샌드박스 끄기 같은 환경 변수가 살아 있다)은 설치하지 않는다
[ ! -e "$SRC/Contents/Resources/test-switches.txt" ] || { echo "시험용 번들(--test-switches)은 설치하지 않습니다. 옵션 없이 build.sh로 다시 만드세요: $SRC" >&2; exit 1; }
# 독점 코덱이 든 CEF인가: 그 빌드에만 컴파일되는 MP4 H.264 변환기의 소스 경로가 프레임워크에 실려 있다(기성 배포본에는 없다. build-cef.sh의 proprietary_codecs)
FW_BIN="$SRC/Contents/Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework"
CODEC_MARK="media/formats/mp4/h264_annex_b_to_avc_bitstream_converter.cc"
if ! LC_ALL=C grep -q -a -F "$CODEC_MARK" "$FW_BIN"; then
  if [ "$ALLOW_NO_CODECS" = 1 ]; then
    echo "경고: 이 번들의 CEF에는 독점 코덱(H.264·AAC)이 없어 보통 웹 동영상(MP4)이 재생되지 않습니다. --allow-no-codecs를 주어 그대로 설치합니다." >&2
  else
    echo "이 번들의 CEF에는 독점 코덱(H.264·AAC)이 없어 설치하지 않았습니다. 설치하면 보통 웹 동영상(MP4)이 재생되지 않습니다." >&2
    echo "코덱 CEF를 만든 뒤(../scripts/build-cef.sh) build.sh로 다시 빌드해 주세요. build.sh는 코덱 CEF가 있으면 알아서 씁니다. 그래도 설치하려면 --allow-no-codecs를 주세요: $SRC" >&2
    exit 1
  fi
fi

DEST_DIR="$(cd "$DEST_DIR" && pwd -P)"
DEST="$DEST_DIR/$APP_NAME.app"
STAGE="$DEST_DIR/.$APP_NAME.app.installing"
OLD="$DEST_DIR/.$APP_NAME.app.old"

# 그 위치의 앱(메인·헬퍼·읽기 엔진)이 아직 돌고 있는가. 경로가 같은 프로세스만 센다(다른 위치의 개발용 번들은 상관없다).
running() { pgrep -f "^$DEST/Contents/" >/dev/null 2>&1; }

# 그 앱의 메인 프로세스가 화면에 가진 창 수(레이어 0). 못 세면 -1. 읽기만 한다.
app_window_count() {
  local pids
  pids="$(pgrep -f "^$DEST/Contents/MacOS/" | tr '\n' ' ')"
  [ -n "$pids" ] || { echo 0; return; }
  swift - $pids 2>/dev/null <<'EOF' || echo -1
import Foundation
import CoreGraphics
let pids = Set(CommandLine.arguments.dropFirst().compactMap { Int32($0) })
let list = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]) ?? []
print(list.filter { pids.contains(($0[kCGWindowOwnerPID as String] as? Int32) ?? -1) && ($0[kCGWindowLayer as String] as? Int) == 0 }.count)
EOF
}

if [ -d "$DEST" ] && running; then
  if [ "$QUIT" = 1 ]; then
    echo "실행 중인 앱에 종료를 요청합니다..."
    # 설치할 곳의 앱에만 보낸다: 번들 경로로 가리킨다(같은 번들 ID의 다른 사본을 건드리지 않는다)
    # 결과를 숨기지 않는다: 자동화 권한이 없어 거절됐거나 실패했다면 종료 요청이 앱에 닿지 않은 것이다.
    if ! quit_out="$(osascript -e "tell application \"$DEST\" to quit" 2>&1)"; then
      echo "종료 요청이 앱에 전달되지 않았습니다(자동화 권한이 거절됐거나 요청이 실패했습니다): ${quit_out:-응답 없음}" >&2
      echo "앱에서 직접 Cmd+Q로 종료한 뒤 다시 실행해 주세요. 바꾸지 않았습니다: $DEST" >&2
      exit 1
    fi
    for _ in $(seq 1 60); do running || break; sleep 1; done
  fi
  if running; then
    if [ "$QUIT" = 1 ]; then
      # 종료를 요청했는데 60초가 지나도 남았다. 창이 모두 닫혔다면 앱이 종료 중에 멈춘 것이다(실행 중이라고만 알리지 않는다).
      # 창이 남았다면 저장하지 않은 내용 확인 창이 답을 기다리는 중일 수 있다. 어느 쪽이든 앱을 강제로 끝내지 않는다.
      if [ "$(app_window_count)" = 0 ]; then
        echo "앱이 종료하다 멈췄습니다: 창은 모두 닫혔는데 프로세스가 60초가 지나도 남아 있습니다. 바꾸지 않았고, 앱을 강제로 끝내지도 않았습니다. 활동 상태 보기에서 \"$APP_NAME\"을 직접 종료한 뒤 다시 실행해 주세요: $DEST" >&2
      else
        echo "앱이 종료되지 않았습니다: 창이 남아 있습니다(\"사이트에서 나가시겠습니까?\" 같은 확인 창이 답을 기다리는 중일 수 있습니다). 앱에서 확인한 뒤 Cmd+Q로 종료하고 다시 실행해 주세요. 바꾸지 않았습니다: $DEST" >&2
      fi
      exit 1
    fi
    echo "앱이 실행 중이라 바꾸지 않았습니다. Cmd+Q로 종료한 뒤 다시 실행하거나 --quit를 주세요: $DEST" >&2
    exit 1
  fi
fi

rm -rf "$STAGE" "$OLD"
ditto "$SRC" "$STAGE"
codesign --verify --deep --strict "$STAGE" || { rm -rf "$STAGE"; echo "복사본 서명 확인에 실패했습니다" >&2; exit 1; }

if [ -d "$DEST" ]; then
  running && { rm -rf "$STAGE"; echo "복사하는 사이에 앱이 다시 실행되어 바꾸지 않았습니다: $DEST" >&2; exit 1; }
  mv "$DEST" "$OLD"
fi
mv "$STAGE" "$DEST"
rm -rf "$OLD"
echo "설치했습니다: $DEST"
echo "(번들 ID $BUNDLE_ID, 데이터 폴더 ~/Library/Application Support/$APP_NAME/ 는 그대로입니다)"
