#!/bin/bash
# CEF 배포본을 준비하고, cargo build 후 macOS .app 번들(헬퍼 앱 포함)을 만든다.
# 사용법: ./build.sh [--release|--debug] [--test-switches] | --distribution | [--release] --public-alpha
# --release selects optimization, not distribution. Only --distribution requests a candidate;
# final approval is a separate post-stapling check (../scripts/distribution.py verify).
#   기본은 릴리스. --debug는 앱·헬퍼·에이전트 명령을 디버그로 빌드한다.
#   --test-switches는 시험 구동기(tests/gui)용 번들: 시험 환경 변수(TABRIPPLE_TEST_PORT 등, src/testenv.rs)와 받은 명령줄 스위치를 쓴다.
#   이 번들에는 표지 파일(Contents/Resources/test-switches.txt)이 들어가고, install.sh는 이런 번들을 설치하지 않는다.
#   표지가 없는 번들(배포용)은 실행 파일에 시험 환경 변수 이름이 하나도 없는지 빌드 끝에 확인하고, 있으면 실패한다.
#   시험 번들은 앱 이름도 "TabRipple Test"다(결과물 bundle/TabRipple Test.app).
#   CEF는 코덱을 넣어 직접 빌드한 배포본이 설치돼 있으면 그것을 쓴다(TABRIPPLE_CEF_DIST, 아래 설명).
#   --public-alpha는 공개 알파 번들이다(단독 또는 --release와만): 기기 동기화(device-sync 기능)를 끄고 세이프 브라우징용 구글 API 키도 키체인에서 찾지 않는다(TR_PUBLIC_ALPHA).
#   Developer ID 서명이 필요하다(distribution.py는 부르지 않는다). 공증·DMG는 ../scripts/release-alpha.sh가 한다.
# 결과물: bundle/TabRipple Desktop.app, 에이전트 명령 ../target/<release|debug>/tabripple (desktop 아래 모든 크레이트가 빌드 폴더 ../target을 함께 쓴다: ../.cargo/config.toml)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
cd "$HERE"

PROFILE=release
TEST_SWITCHES=0
DISTRIBUTION=0
PUBLIC_ALPHA=0
for arg in "$@"; do
  case "$arg" in
    --release) PROFILE=release ;;
    --debug) PROFILE=debug ;;
    --test-switches) TEST_SWITCHES=1 ;;
    --distribution) DISTRIBUTION=1 ;;
    --public-alpha) PUBLIC_ALPHA=1 ;;
    *) echo "Usage: $0 [--release|--debug] [--test-switches] | --distribution | [--release] --public-alpha" >&2; exit 2 ;;
  esac
done
if [ "$PUBLIC_ALPHA" = 1 ] && { [ "$PROFILE" = debug ] || [ "$TEST_SWITCHES" = 1 ] || [ "$DISTRIBUTION" = 1 ]; }; then
  echo '--public-alpha cannot be combined with --debug, --test-switches or --distribution.' >&2; exit 2
fi

# The bundled arm64 CEF requires Ventura (13.0). Keep MACOSX_DEPLOYMENT_TARGET unset so host proc-macro
# dylibs use the host deployment target (avoids a macOS 27 ld misaligned-LINKEDIT error in release builds),
# and apply -mmacosx-version-min=13.0 only to the target aarch64-apple-darwin artifacts and CMake.
MIN_MACOS=13.0
TARGET_TRIPLE=aarch64-apple-darwin
unset MACOSX_DEPLOYMENT_TARGET
export CMAKE_OSX_DEPLOYMENT_TARGET="$MIN_MACOS"
unset TR_DISTRIBUTION
unset TR_PUBLIC_ALPHA
BUILD_NUMBER=0.1.3
DIST_PLIST=""
if [ "$DISTRIBUTION" = 1 ]; then
  if [ "$#" != 1 ] || [ "${TABRIPPLE_SIGN_IDENTITY:-}" = - ]; then
    echo 'Distribution requires --distribution alone and Developer ID signing.' >&2; exit 2
  fi
  # Fail before downloading, building, replacing an existing bundle or accessing signing identities.
  BUILD_NUMBER="${TABRIPPLE_BUILD_NUMBER:-}"
  python3 -I "$HERE/../scripts/distribution.py" preflight -- "$BUILD_NUMBER"
  export TR_DISTRIBUTION=1
  DIST_PLIST='<key>TabRippleDistribution</key><true/>'
fi
if [ "$PUBLIC_ALPHA" = 1 ]; then
  if [ "${TABRIPPLE_SIGN_IDENTITY:-}" = - ]; then
    echo 'Public alpha requires Developer ID signing (TABRIPPLE_SIGN_IDENTITY must not be -).' >&2; exit 2
  fi
  export TR_PUBLIC_ALPHA=1
  DIST_PLIST='<key>TabRipplePublicAlpha</key><true/>'
fi
TARGET_RUSTFLAGS="-C link-arg=-mmacosx-version-min=$MIN_MACOS"
TARGET_CFLAGS="-mmacosx-version-min=$MIN_MACOS"
if [ "$PUBLIC_ALPHA" = 1 ] || [ "$DISTRIBUTION" = 1 ]; then
  SRC_ROOT="$(cd .. && pwd)"
  TARGET_RUSTFLAGS="$TARGET_RUSTFLAGS --remap-path-prefix=$SRC_ROOT=/src --remap-path-prefix=$HOME/.cargo/registry/src=/cargo --remap-path-prefix=$HOME=/build"
  TARGET_CFLAGS="$TARGET_CFLAGS -ffile-prefix-map=$SRC_ROOT=/src -ffile-prefix-map=$HOME=/build"
fi
export CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS="${CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS:+$CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS }$TARGET_RUSTFLAGS"
export CFLAGS_aarch64_apple_darwin="${CFLAGS_aarch64_apple_darwin:+$CFLAGS_aarch64_apple_darwin }$TARGET_CFLAGS"
export CXXFLAGS_aarch64_apple_darwin="${CXXFLAGS_aarch64_apple_darwin:+$CXXFLAGS_aarch64_apple_darwin }$TARGET_CFLAGS"
CARGO_PROFILE_FLAG=""
[ "$PROFILE" = "release" ] && CARGO_PROFILE_FLAG="--release"
APP_FEATURES=""
[ "$TEST_SWITCHES" = "1" ] && APP_FEATURES="--features test-switches"
# 공개 알파: 기본 기능(device-sync)을 끈다
[ "$PUBLIC_ALPHA" = "1" ] && APP_FEATURES="--no-default-features"

APP_NAME="TabRipple Desktop"
# 시험 번들은 앱 이름도 다르다("TabRipple Test"): 번들 폴더·CFBundleName·CFBundleDisplayName·CFBundleExecutable·헬퍼 앱 이름이 모두 이 이름에서 나온다.
# 사용자가 하루 종일 켜 두는 "TabRipple Desktop"과 이름이 같으면 Agent Screen 같은 창 관리 도구가 시험 창을 사용자의 브라우저 창과 구별하지 못해
# 창을 넘겨 달라고 사용자에게 계속 묻는다. 이 값은 tests/gui(app.rs의 TEST_APP_NAME, vdisplay.rs)와 짝이다.
[ "$TEST_SWITCHES" = "1" ] && APP_NAME="TabRipple Test"
BUNDLE_ID="com.tabripple.desktop"
# 시험 번들은 번들 ID가 다르다: 같으면 LaunchServices가 사용자의 링크·기본 브라우저 요청을 낡은 시험 번들로 보낼 수 있다.
# 이 값은 app/src/clone_sweep.rs(복제본 폴더 이름), agent/src/pairing.rs(TEST_APP_IDENT), tests/gui의 clone 단계와 짝이다.
[ "$TEST_SWITCHES" = "1" ] && BUNDLE_ID="com.tabripple.desktop.test"
BIN="tabripple-desktop"
CEF_VERSION="156.0.26"
CEF_FULL="cef_binary_156.0.26+g8ea0c73+chromium-156.0.8078.88_macosarm64_minimal"
CEF_SHA1="ca4fafe7a9c52d9f28200bb8713971a9662b891c"
export CEF_PATH="$HOME/Library/Caches/tabripple-cef"
CEF_DIR="$CEF_PATH/$CEF_VERSION/cef_macos_aarch64"
# 쓸 CEF 배포본(TABRIPPLE_CEF_DIST):
#   auto(기본)  독점 코덱(H.264·AAC)을 넣어 직접 빌드한 같은 버전의 CEF(../scripts/build-cef.sh가 만든다)가 설치돼 있으면 그것을, 없으면 기성 배포본을 쓴다.
#               기성 배포본에는 코덱이 없어 보통 웹 동영상(MP4)이 재생되지 않으므로, 코덱 CEF가 있는 Mac에서 평소 명령(./build.sh && ./install.sh)으로
#               다시 빌드해도 코덱이 빠지지 않게 한다. 빌드 종류(릴리스·디버그·시험 번들)와 상관없이 같은 배포본을 쓴다: 종류마다 다르면 빌드를 번갈아 할 때마다
#               CEF_PATH가 바뀌어 cef-dll-sys부터 다시 빌드한다.
#   codecs      코덱 CEF를 쓴다. 없으면 실패한다.
#   prebuilt    기성 배포본을 쓴다(install.sh는 코덱 없는 번들을 --allow-no-codecs 없이는 설치하지 않는다).
#   코덱 CEF는 CEF_PATH를 배포본 폴더 자체로 준다: cef-dll-sys는 그 아래에 버전 폴더가 없으면 그 폴더의 archive.json으로 버전을 확인하고 그대로 쓴다.
#   CEF_PATH가 바뀌면 cef-dll-sys와 그에 기대는 크레이트를 다시 빌드한다.
#   TABRIPPLE_CEF_CODECS_DIR: 코덱 CEF 배포본 폴더를 바꾼다(기본 $CEF_PATH/$CEF_VERSION-codecs/cef_macos_aarch64). 시험용 패치로 따로 설치한 배포본
#   (build-cef.sh의 CEF_DEST_SUFFIX, 예: 156.0.26-codecs-trial/cef_macos_aarch64)으로 번들을 만드는 용도다. 다른 빌드와 섞이지 않게 CARGO_TARGET_DIR·TABRIPPLE_BUNDLE_DIR도 따로 준다.
CODECS_DIR="${TABRIPPLE_CEF_CODECS_DIR:-$CEF_PATH/$CEF_VERSION-codecs/cef_macos_aarch64}"
codecs_installed() { [ -d "$CODECS_DIR/Release/Chromium Embedded Framework.framework" ] && [ -f "$CODECS_DIR/archive.json" ]; }
# 코덱 CEF는 크로미움 패치 0004(CDP 도메인 TabRippleSync: 동기화의 비밀번호 읽기·쓰기)가 지금 저장소 판으로 들어간 것이어야 한다. 패치가 없는 CEF(기성 배포본, 0004 이전에 만든
# 코덱 배포본, 패치를 고친 뒤 다시 빌드하지 않은 배포본)로 만든 앱은 비밀번호 동기화 항목이 떠 있어도 getLogins가 실패한다. build-cef.sh가 배포본의 TABRIPPLE-BUILD.txt에
# "patch: <이름> <내용 지문 12자>" 줄을 남기므로, 그 줄이 저장소의 0004 패치 지문과 같은지 본다.
SYNC_PATCH="$HERE/../scripts/patches/chromium/0004-tabripple-sync-domain.patch"
sync_patch_in_codecs() {
  local want
  want="$(shasum -a 256 "$SYNC_PATCH" | cut -c1-12)"
  grep -qx "patch: 0004-tabripple-sync-domain.patch $want" "$CODECS_DIR/TABRIPPLE-BUILD.txt" 2>/dev/null
}
CEF_DIST="${TABRIPPLE_CEF_DIST:-auto}"
if [ "$CEF_DIST" = "auto" ]; then
  if codecs_installed; then
    CEF_DIST=codecs
  else
    CEF_DIST=prebuilt
    echo "코덱 CEF가 설치돼 있지 않아 기성 배포본을 씁니다: 이 번들에서는 H.264·AAC 동영상이 재생되지 않고, install.sh는 --allow-no-codecs 없이는 설치하지 않습니다(코덱 CEF는 ../scripts/build-cef.sh로 만듭니다)" >&2
  fi
fi
case "$CEF_DIST" in
  prebuilt) echo "기성 CEF 배포본(코덱 없음)을 씁니다: $CEF_DIR" ;;
  codecs)
    CEF_DIR="$CODECS_DIR"
    if ! codecs_installed; then
      echo "코덱 CEF가 없습니다: $CEF_DIR (먼저 ../scripts/build-cef.sh를 실행해 주세요)" >&2; exit 1
    fi
    if ! sync_patch_in_codecs; then
      echo "코덱 CEF에 크로미움 패치 0004-tabripple-sync-domain(TabRippleSync 도메인)이 지금 저장소 판으로 들어 있지 않습니다: $CEF_DIR" >&2
      echo "이 배포본으로 만든 앱은 비밀번호 동기화가 동작하지 않습니다. ../scripts/build-cef.sh로 다시 빌드한 뒤(패치를 걸고 증분 빌드합니다, 몇 분) 이 명령을 다시 실행해 주세요." >&2
      echo "(배포본이 어떤 패치로 만들어졌는지: $CODECS_DIR/TABRIPPLE-BUILD.txt의 patch: 줄)" >&2
      exit 1
    fi
    # 패치 0005(화면 밖까지 찍을 때 임시 화면 폭을 그대로 둔다)가 없는 배포본으로 만든 앱은 사본을 만들 때마다 페이지가 1×1 화면과 폭 변화를 본다
    if ! grep -qx "patch: 0005-capture-keeps-view-width.patch $(shasum -a 256 "$HERE/../scripts/patches/chromium/0005-capture-keeps-view-width.patch" | cut -c1-12)" "$CODECS_DIR/TABRIPPLE-BUILD.txt" 2>/dev/null; then
      echo "코덱 CEF에 크로미움 패치 0005-capture-keeps-view-width가 지금 저장소 판으로 들어 있지 않습니다: $CEF_DIR (../scripts/build-cef.sh로 다시 빌드해 주세요)" >&2
      exit 1
    fi
    # 패치 0006(개발자 도구를 창에 붙이는 것을 다시 허용한다)이 없는 배포본으로 만든 앱은 개발자 도구가 늘 따로 뜬 창으로만 열리고 "Dock side" 메뉴가 없다
    if ! grep -qx "patch: 0006-allow-devtools-docking.patch $(shasum -a 256 "$HERE/../scripts/patches/chromium/0006-allow-devtools-docking.patch" | cut -c1-12)" "$CODECS_DIR/TABRIPPLE-BUILD.txt" 2>/dev/null; then
      echo "코덱 CEF에 크로미움 패치 0006-allow-devtools-docking이 지금 저장소 판으로 들어 있지 않습니다: $CEF_DIR (../scripts/build-cef.sh로 다시 빌드해 주세요)" >&2
      exit 1
    fi
    export CEF_PATH="$CEF_DIR"
    echo "코덱을 넣어 직접 빌드한 CEF를 씁니다: $CEF_DIR" ;;
  *) echo "TABRIPPLE_CEF_DIST는 auto, codecs, prebuilt 중 하나여야 합니다: $CEF_DIST" >&2; exit 2 ;;
esac
# 빌드 폴더: desktop 아래 모든 크레이트가 함께 쓴다(../.cargo/config.toml의 target-dir)
TARGET_DIR="${CARGO_TARGET_DIR:-$(cd .. && pwd)/target}"

# 1) CEF 배포본 (저장소 밖 캐시에 둔다. cef-spike와 같은 캐시를 쓴다).
#    cef-dll-sys 빌드 스크립트의 자동 다운로드는 index.json(>10MB)이 요청 한도를 넘어 실패하므로 직접 받는다.
if [ "$CEF_DIST" = "prebuilt" ] && [ ! -d "$CEF_DIR/Release/Chromium Embedded Framework.framework" ]; then
  mkdir -p "$CEF_PATH/$CEF_VERSION"
  ( cd "$CEF_PATH/$CEF_VERSION"
    curl -fSL -o "$CEF_FULL.tar.bz2" "https://cef-builds.spotifycdn.com/$CEF_FULL.tar.bz2"
    [ "$(shasum "$CEF_FULL.tar.bz2" | cut -d' ' -f1)" = "$CEF_SHA1" ] || { echo "sha1 불일치"; exit 1; }
    tar xjf "$CEF_FULL.tar.bz2"
    rm -rf cef_macos_aarch64
    mv "$CEF_FULL" cef_macos_aarch64
    printf '{"type":"minimal","name":"%s.tar.bz2","sha1":"%s"}\n' "$CEF_FULL" "$CEF_SHA1" > cef_macos_aarch64/archive.json
  )
fi

# 2) cef-dll-sys 패치 복사본: 이 Mac에는 ninja가 없어서 build.rs의 `.generator("Ninja")`만 뺀다.
if [ ! -f vendor/cef-dll-sys/build.rs ]; then
  mkdir -p vendor
  CEF_SYS_VER="156.4.0+156.0.26"
  CEF_SYS_SHA256="1a29dddf938de892feea7601d6a8aee3ae2ff8c8d6a3fe30022c1356097fa8e6"
  SRC="$(ls -d "$HOME"/.cargo/registry/src/*/cef-dll-sys-"$CEF_SYS_VER" 2>/dev/null | head -1 || true)"
  if [ -n "$SRC" ]; then
    cp -R "$SRC" vendor/cef-dll-sys
  else
    CRATE="$(ls "$HOME"/.cargo/registry/cache/*/cef-dll-sys-"$CEF_SYS_VER".crate 2>/dev/null | head -1 || true)"
    if [ -z "$CRATE" ]; then
      CRATE="vendor/cef-dll-sys-$CEF_SYS_VER.crate"
      curl -fSL -o "$CRATE" "https://static.crates.io/crates/cef-dll-sys/cef-dll-sys-$CEF_SYS_VER.crate"
    fi
    [ "$(shasum -a 256 "$CRATE" | cut -d' ' -f1)" = "$CEF_SYS_SHA256" ] || { echo "cef-dll-sys sha256 불일치"; exit 1; }
    rm -rf vendor/cef-dll-sys "vendor/cef-dll-sys-$CEF_SYS_VER"
    tar xzf "$CRATE" -C vendor
    mv "vendor/cef-dll-sys-$CEF_SYS_VER" vendor/cef-dll-sys
    rm -f "vendor/cef-dll-sys-$CEF_SYS_VER.crate"
  fi
  grep -v '\.generator("Ninja")' vendor/cef-dll-sys/build.rs > vendor/cef-dll-sys/build.rs.new
  mv vendor/cef-dll-sys/build.rs.new vendor/cef-dll-sys/build.rs
fi

# 3) 빌드: 앱과 헬퍼 앱, 가벼운 읽기 헬퍼 tabripple-light(에이전트의 web_read가 별도 프로세스로 띄운다), 에이전트 명령 tabripple.
#    tabripple-light는 V8이 들어 있어 디버그로는 쓸 수 없을 만큼 느리므로 --debug에서도 릴리스로 빌드한다.
# shellcheck disable=SC2086
cargo build --target "$TARGET_TRIPLE" $CARGO_PROFILE_FLAG $APP_FEATURES
cargo build --target "$TARGET_TRIPLE" --release -p tabripple-light --manifest-path ../light/Cargo.toml
# 번들에 넣는 명령(tabripple)은 시험 번들이 아니면 test-switches(TABRIPPLE_LIGHT_BIN)를 뺀다
CLI_FEATURES=""
[ "$TEST_SWITCHES" = "0" ] && CLI_FEATURES="--no-default-features --features script"
# shellcheck disable=SC2086
cargo build --target "$TARGET_TRIPLE" $CARGO_PROFILE_FLAG --bin tabripple --manifest-path ../agent/Cargo.toml $CLI_FEATURES
BIN_DIR="$TARGET_DIR/$TARGET_TRIPLE/$PROFILE"
LIGHT_BIN_DIR="$TARGET_DIR/$TARGET_TRIPLE/release"

# 4) 번들 조립
# TABRIPPLE_BUNDLE_DIR: 번들을 만들 폴더(기본 bundle/). 같은 폴더를 쓰는 다른 빌드·시험과 겹치지 않으려는 용도다
BUNDLE_DIR="${TABRIPPLE_BUNDLE_DIR:-$HERE/bundle}"
OUT="$BUNDLE_DIR/$APP_NAME.app"
# 이번에 만드는 번들만 지운다: 같은 폴더의 다른 번들(배포용 옆의 시험 번들)은 남긴다
rm -rf "$OUT"
mkdir -p "$OUT/Contents/MacOS" "$OUT/Contents/Resources" "$OUT/Contents/Frameworks"

# 기본 브라우저·문서 열기(메인 앱만): http/https 주소와, 크롬이 선언하는 문서 형식을 이 앱이 열 수 있다고 알린다(크롬 156의 Info.plist와 같은 집합에서
# 크롬 확장(.crx)과 크롬 바로가기(.crwebloc)만 뺐다: 우리 앱에는 그 형식을 다룰 코드가 없다). 받은 주소는 `src/openurl.rs`가 탭으로 연다.
# 기본 브라우저로 정하는 일은 사용자가 시스템 설정에서 직접 한다.
APP_PLIST_EXTRA=""
doc_type() { APP_PLIST_EXTRA+="<dict><key>CFBundleTypeRole</key><string>Viewer</string><key>LSItemContentTypes</key><array><string>$1</string></array></dict>"; }
# 주소 형식도 크롬처럼 http·https와 로컬 파일(file)을 선언한다(크롬의 "Direct launch URL" google-chrome: 형식은 우리 앱에 없다). file 주소는 `openurl.rs`가
# 호스트가 없거나 localhost인 것만 연다(`guard::external_open`).
# ASWebAuthenticationSessionWebBrowserSupportCapabilities는 선언하지 않는다: 선언하면 macOS가 다른 앱의 로그인 창을 이 앱에 넘기는데, 그 요청을 받아 처리하는
# 코드(크롬은 AppController가 한다)가 없어 로그인이 끝나지 않는다. 선언하지 않으면 macOS가 자기 시트로 처리한다.
APP_PLIST_EXTRA+="<key>CFBundleURLTypes</key><array>"
APP_PLIST_EXTRA+="<dict><key>CFBundleURLName</key><string>Web site URL</string><key>CFBundleURLSchemes</key><array><string>http</string><string>https</string></array></dict>"
APP_PLIST_EXTRA+="<dict><key>CFBundleURLName</key><string>Local file URL</string><key>CFBundleURLSchemes</key><array><string>file</string></array></dict>"
APP_PLIST_EXTRA+="</array>"
APP_PLIST_EXTRA+="<key>CFBundleDocumentTypes</key><array>"
for uti in com.compuserve.gif public.html public.xhtml com.netscape.javascript-source public.jpeg org.ietf.mhtml org.xiph.ogg-audio org.xiph.ogv \
           public.png public.svg-image public.text org.webmproject.webm org.webmproject.webp com.adobe.pdf public.avif; do
  doc_type "$uti"
done
APP_PLIST_EXTRA+="</array>"
# Handoff: 아이폰 등 다른 기기에서 보던 웹 페이지를 이 앱에서 이어 볼 수 있다고 알린다(크롬의 Info.plist와 같다). 받은 주소는 `src/mac.rs`의
# `application:continueUserActivity:restorationHandler:`가 `src/openurl.rs`로 넘긴다.
APP_PLIST_EXTRA+="<key>NSUserActivityTypes</key><array><string>NSUserActivityTypeBrowsingWeb</string></array>"

write_plist() { # $1=경로 $2=실행파일명 $3=번들ID $4=헬퍼 여부
  # 헬퍼 앱은 LSUIElement=1로 Dock·앱 전환기에 나타나지 않게 하고(CEF 기본 방식), 아이콘과 주소·문서 연결은 메인 앱만 갖는다.
  local ui=""
  if [ "$4" = "1" ]; then ui="<key>LSUIElement</key><string>1</string>"; else ui="<key>CFBundleIconFile</key><string>AppIcon</string>$APP_PLIST_EXTRA"; fi
  cat > "$1" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>$2</string>
<key>CFBundleDisplayName</key><string>$2</string>
<key>CFBundleExecutable</key><string>$2</string>
<key>CFBundleIdentifier</key><string>$3</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>$BUILD_NUMBER</string>
<key>CFBundleShortVersionString</key><string>0.1.3</string>
<key>CFBundleDevelopmentRegion</key><string>English</string>
<key>LSMinimumSystemVersion</key><string>$MIN_MACOS</string>
$DIST_PLIST
<key>LSEnvironment</key><dict><key>MallocNanoZone</key><string>0</string></dict>
<key>NSSupportsAutomaticGraphicsSwitching</key><true/>
<key>NSHighResolutionCapable</key><true/>
<key>NSCameraUsageDescription</key><string>Required when a website needs the camera for video calls or taking photos.</string>
<key>NSMicrophoneUsageDescription</key><string>Required when a website needs the microphone for voice calls or recording.</string>
<key>NSLocationUsageDescription</key><string>Required to share your location when a website asks for it.</string>
<key>NSLocationWhenInUseUsageDescription</key><string>Required to share your location when a website asks for it.</string>
<key>NSBluetoothAlwaysUsageDescription</key><string>Required when a website connects to a Bluetooth device or you sign in with a passkey on your phone.</string>
<key>NSPhotoLibraryUsageDescription</key><string>Required to choose photos from your photo library and upload them to a website.</string>
$ui
</dict></plist>
EOF
}

write_plist "$OUT/Contents/Info.plist" "$APP_NAME" "$BUNDLE_ID" 0
# 문서 형식 선언(크롬과 같다): macOS가 모르는 형식(WebM·Ogg·MHTML 등)도 "다음으로 열기"에 이 앱이 나오게 한다(resources/mac/imported-types.plist)
/usr/libexec/PlistBuddy -c "Merge resources/mac/imported-types.plist" "$OUT/Contents/Info.plist" >/dev/null
plutil -lint -s "$OUT/Contents/Info.plist"
cp "$BIN_DIR/$BIN" "$OUT/Contents/MacOS/$APP_NAME"
cp "$LIGHT_BIN_DIR/tabripple-light" "$OUT/Contents/MacOS/tabripple-light"
cp -R "$CEF_DIR/Release/Chromium Embedded Framework.framework" "$OUT/Contents/Frameworks/"

# 메인 메뉴는 nib 없이 코드(src/menu.rs)가 만든다: 이름은 크로미움의 번역 글을 따라 macOS 언어로 나온다
mkdir -p "$OUT/Contents/Resources/English.lproj"
cp resources/mac/English.lproj/InfoPlist.strings "$OUT/Contents/Resources/English.lproj/"

# 크로미움 UI 언어: macOS 언어 설정을 따르게 한다. 크로미움은 메인 번들의 선호 현지화(NSBundle preferredLocalizations)로 UI 언어를 정하는데,
# 번들이 English만 선언하면 항상 en-US로 떨어진다. 그래서 CEF 프레임워크가 싣고 있는 언어마다 <언어>.lproj 폴더를 앱 Resources에 둔다(크롬도 같은 방식).
# 폴더 이름은 프레임워크 폴더 이름에서 따오고(하드코딩하지 않는다), 지역이 붙은 것은 번들 규칙대로 pt_BR → pt-BR로 바꾼다. 성별 변형(_FEMININE 등)은 뺀다.
# 앱 문구(메인 메뉴 등)는 English.lproj에만 있어서 개발 지역(English)으로 대신한다.
for d in "$CEF_DIR/Release/Chromium Embedded Framework.framework/Resources/"*.lproj; do
  loc="$(basename "$d" .lproj)"
  case "$loc" in *_FEMININE|*_MASCULINE|*_NEUTER) continue ;; esac
  loc="${loc//_/-}"
  [ "$loc" = "en" ] && continue # English.lproj가 이미 있다
  mkdir -p "$OUT/Contents/Resources/$loc.lproj"
  if [ "$loc" = "ko" ]; then
    cp resources/mac/ko.lproj/InfoPlist.strings "$OUT/Contents/Resources/$loc.lproj/"
  else
    cp resources/mac/English.lproj/InfoPlist.strings "$OUT/Contents/Resources/$loc.lproj/"
  fi
done

# 앱 아이콘: iOS 앱 아이콘에서 만든 icns를 저장소에 넣어 두었다(다시 만들려면 resources/mac/make-icon.sh)
cp resources/mac/AppIcon.icns "$OUT/Contents/Resources/AppIcon.icns"

# 핀 고정·탭 그룹을 되살리는 작은 확장(core/bridge-ext). 앱이 명령줄(--load-extension)로 올린다(src/restore.rs).
mkdir -p "$OUT/Contents/Resources/bridge-ext"
cp ../core/bridge-ext/manifest.json ../core/bridge-ext/bridge.js "$OUT/Contents/Resources/bridge-ext/"

# 헬퍼 앱 5종
for suffix in "" " (GPU)" " (Renderer)" " (Plugin)" " (Alerts)"; do
  name="$APP_NAME Helper$suffix"
  [ -n "$suffix" ] && id="$BUNDLE_ID.helper.$(echo "$suffix" | tr -d ' ()' | tr 'A-Z' 'a-z')" || id="$BUNDLE_ID.helper"
  h="$OUT/Contents/Frameworks/$name.app"
  mkdir -p "$h/Contents/MacOS"
  write_plist "$h/Contents/Info.plist" "$name" "$id" 1
  cp "$BIN_DIR/$BIN-helper" "$h/Contents/MacOS/$name"
done

# 시험 번들 표지(install.sh가 보고 설치를 거부한다)
[ "$TEST_SWITCHES" = "1" ] && echo "built with --test-switches: test-only environment switches are enabled" > "$OUT/Contents/Resources/test-switches.txt"

# 5) 배포용 번들에 시험 스위치가 남지 않았는지 확인한다: 실행 파일 안에 TABRIPPLE_로 시작하는 환경 변수 이름이 있으면 실패.
#    (src/testenv.rs의 변수, 에이전트의 TABRIPPLE_LIGHT_BIN, 예산 설정의 TABRIPPLE_SETTINGS_JSON 등. 새 변수도 test-switches 기능 뒤에 둬야 통과한다)
#    동기화 스파이크 실행기(src/sync_spike.rs, 방문 기록을 지우는 시나리오가 있다)의 코드가 들어갔는지도 그 안의 chrome.history.deleteAll·deleteRange 글자로 본다.
if [ "$TEST_SWITCHES" = "0" ]; then
  leaked=""
  while IFS= read -r -d '' bin; do
    if file -b "$bin" | grep -q "Mach-O"; then
      found="$(strings -a "$bin" | grep -oE 'TABRIPPLE_[A-Z0-9_]+|chrome\.history\.delete(All|Range)' | sort -u | tr '\n' ' ' || true)"
      [ -n "$found" ] && leaked="$leaked\n  ${bin#"$OUT/"}: $found"
    fi
  done < <(find "$OUT/Contents/MacOS" "$OUT/Contents/Frameworks" -path '*Chromium Embedded Framework.framework*' -prune -o -type f -perm -u+x -print0)
  if [ -n "$leaked" ]; then
    printf '배포용 번들에 시험 환경 변수 이름이 남아 있습니다(test-switches 기능 뒤로 옮기세요):%b\n' "$leaked" >&2
    exit 1
  fi
fi

# 에이전트 명령(tabripple)을 번들에 넣는다. 위의 일반 확인(TABRIPPLE_ 이름 전체)은 앱·읽기 엔진·헬퍼만 보도록 이 복사보다 먼저 돌았다.
# 시험 번들이 아니면 명령에는 시험 스위치 이름(TABRIPPLE_LIGHT_BIN, TABRIPPLE_TEST_*)만 따로 확인한다(CLI_FEATURES가 test-switches를 뺐다).
cp "$BIN_DIR/tabripple" "$OUT/Contents/MacOS/tabripple"
if [ "$TEST_SWITCHES" = "0" ]; then
  found="$(strings -a "$OUT/Contents/MacOS/tabripple" | grep -oE 'TABRIPPLE_LIGHT_BIN|TABRIPPLE_TEST_[A-Z0-9_]*' | sort -u | tr '\n' ' ' || true)"
  if [ -n "$found" ]; then
    echo "배포용 번들의 tabripple 명령에 시험 환경 변수 이름이 남아 있습니다: $found" >&2
    exit 1
  fi
fi

# 사용 안내·고지 문서: 에이전트용 SKILL(공개용 SKILL.public.md가 있으면 그것), 제3자 고지, 라이선스, CEF 고지/크레딧
if [ -f ../agent/SKILL.public.md ]; then cp ../agent/SKILL.public.md "$OUT/Contents/Resources/SKILL.md"; else cp ../agent/SKILL.md "$OUT/Contents/Resources/SKILL.md"; fi
if [ -f ../THIRD_PARTY_NOTICES.md ]; then cp ../THIRD_PARTY_NOTICES.md "$OUT/Contents/Resources/THIRD_PARTY_NOTICES.md"; elif [ -f ../agent/THIRD_PARTY_NOTICES.md ]; then cp ../agent/THIRD_PARTY_NOTICES.md "$OUT/Contents/Resources/THIRD_PARTY_NOTICES.md"; fi
if [ -f ../LICENSE ]; then cp ../LICENSE "$OUT/Contents/Resources/LICENSE"; elif [ -f ../light/LICENSE-APACHE ]; then cp ../light/LICENSE-APACHE "$OUT/Contents/Resources/LICENSE"; fi
[ -f ../NOTICE ] && cp ../NOTICE "$OUT/Contents/Resources/NOTICE"
[ -f "$CEF_DIR/LICENSE.txt" ] && cp "$CEF_DIR/LICENSE.txt" "$OUT/Contents/Resources/CEF-LICENSE.txt"
[ -f "$CEF_DIR/CREDITS.html" ] && cp "$CEF_DIR/CREDITS.html" "$OUT/Contents/Resources/CREDITS.html"

if [ "$PUBLIC_ALPHA" = 1 ] || [ "$DISTRIBUTION" = 1 ]; then
  for req in LICENSE NOTICE THIRD_PARTY_NOTICES.md CEF-LICENSE.txt CREDITS.html SKILL.md; do
    [ -f "$OUT/Contents/Resources/$req" ] || { echo "공개 번들에 필수 고지 파일이 빠졌습니다: Contents/Resources/$req" >&2; exit 1; }
  done
  path_leaks=""
  while IFS= read -r -d '' bin; do
    if file -b "$bin" | grep -q "Mach-O"; then
      hits="$(strings -a "$bin" | grep -Fc "$HOME" || true)"
      [ "$hits" -gt 0 ] && path_leaks="$path_leaks\n  ${bin#"$OUT/"}: $hits occurrences of \$HOME"
    fi
  done < <(find "$OUT/Contents/MacOS" "$OUT/Contents/Frameworks" -path '*Chromium Embedded Framework.framework*' -prune -o -type f -perm -u+x -print0)
  if [ -n "$path_leaks" ]; then
    printf '공개 번들 바이너리에 빌드 계정의 홈 경로가 남아 있습니다:%b\n' "$path_leaks" >&2
    exit 1
  fi
fi

# 6) 서명: 강화 런타임(--options runtime). 강화 런타임은 DYLD_INSERT_LIBRARIES 같은 dyld 환경 변수 주입을 막는다.
#    - 배포용 번들: 로그인 키체인의 "Developer ID Application" 인증서 + 보안 타임스탬프. 서명이 빌드마다 같아서(팀 ID + 번들 식별자로 정해지는 지정 요구 사항)
#      키체인의 "항상 허용"이 다시 빌드한 앱에도 이어지고, 빌드할 때마다 키체인 허락 창이 다시 뜨지 않는다. 공증(notarize)은 하지 않는다(자격 증명이 필요하다. README "서명").
#    - 시험 번들(--test-switches): ad-hoc(`-`). 시험은 키체인을 쓰지 않고 인증서·네트워크(타임스탬프)에 기대지 않는다.
#    - 환경 변수 TABRIPPLE_SIGN_IDENTITY로 바꿀 수 있다(`-`이면 ad-hoc). 인증서를 키체인에서 찾지 못하면 조용히 ad-hoc으로 내려가지 않고 실패한다.
#    안쪽부터 서명하고(--deep은 프로세스마다 다른 권한을 줄 수 없다), 프로세스 종류마다 필요한 권한만 준다(resources/mac/entitlements/).
#    CEF docs/code_signing.md와 크로미움 156 chrome/installer/mac/signing/parts.py의 배정을 따른다.
#    서명 신원: 시험 번들은 기본 ad-hoc. 그 밖에는 TABRIPPLE_SIGN_IDENTITY, 없으면 키체인에 "Developer ID Application" 인증서가 정확히 하나일 때 그것을 쓴다.
if [ "$TEST_SWITCHES" = "1" ]; then
  SIGN_ID="${TABRIPPLE_SIGN_IDENTITY:--}"
elif [ -n "${TABRIPPLE_SIGN_IDENTITY:-}" ]; then
  SIGN_ID="$TABRIPPLE_SIGN_IDENTITY"
else
  DEV_IDS="$(security find-identity -v -p codesigning | sed -n 's/^.*"\(Developer ID Application: .*\)".*$/\1/p' | sort -u)"
  if [ -z "$DEV_IDS" ] || [ "$(printf '%s\n' "$DEV_IDS" | wc -l | tr -d ' ')" != 1 ]; then
    if [ -z "$DEV_IDS" ]; then
      echo '키체인에서 "Developer ID Application" 서명 인증서를 찾지 못했습니다.' >&2
    else
      printf '"Developer ID Application" 인증서가 여러 개입니다:\n%s\n' "$DEV_IDS" >&2
    fi
    echo 'TABRIPPLE_SIGN_IDENTITY="Developer ID Application: <이름> (<팀 ID>)"로 쓸 인증서를 정해 주세요. 로컬용 ad-hoc 빌드는 TABRIPPLE_SIGN_IDENTITY=- ./build.sh' >&2
    exit 1
  fi
  SIGN_ID="$DEV_IDS"
fi
if [ "$SIGN_ID" != "-" ] && ! security find-identity -v -p codesigning | grep -qF "\"$SIGN_ID\""; then
  echo "서명 인증서를 키체인에서 찾지 못했습니다: $SIGN_ID" >&2
  echo "(ad-hoc으로 만들려면 TABRIPPLE_SIGN_IDENTITY=- ./build.sh)" >&2
  exit 1
fi
SIGN_FLAGS=(--force --sign "$SIGN_ID")
[ "$SIGN_ID" != "-" ] && SIGN_FLAGS+=(--timestamp)
ENT="$HERE/resources/mac/entitlements"
sign() { # $1=경로 [$2=권한 파일]
  if [ -n "${2:-}" ]; then
    codesign "${SIGN_FLAGS[@]}" --options runtime --entitlements "$2" "$1"
  else
    # 프레임워크·dylib: ad-hoc일 때는 예전처럼 강화 런타임 표시 없이, Developer ID일 때는 강화 런타임으로(공증 요건)
    if [ "$SIGN_ID" = "-" ]; then codesign "${SIGN_FLAGS[@]}" "$1"; else codesign "${SIGN_FLAGS[@]}" --options runtime "$1"; fi
  fi
}
FW="$OUT/Contents/Frameworks/Chromium Embedded Framework.framework"
for lib in "$FW"/Libraries/*.dylib; do sign "$lib"; done
sign "$FW"
for suffix in "" " (GPU)" " (Renderer)" " (Plugin)" " (Alerts)"; do
  case "$suffix" in
    " (Renderer)") ent="$ENT/renderer.plist" ;;
    " (GPU)") ent="$ENT/gpu.plist" ;;
    *) ent="$ENT/helper.plist" ;;
  esac
  sign "$OUT/Contents/Frameworks/$APP_NAME Helper$suffix.app" "$ent"
done
sign "$OUT/Contents/MacOS/tabripple-light" "$ENT/light.plist"
# 에이전트 명령: 권한 없이 강화 런타임만(ad-hoc 서명에서도 아래 flags=runtime 확인을 통과해야 하므로 sign()의 권한 없는 갈래를 쓰지 않는다)
codesign "${SIGN_FLAGS[@]}" --options runtime "$OUT/Contents/MacOS/tabripple"
sign "$OUT" "$ENT/app.plist"
codesign --verify --strict --deep "$OUT"
# 앱·헬퍼·읽기 엔진 모두 강화 런타임 표시(flags에 runtime)가 있는지 확인한다
for exe in "$OUT" "$OUT/Contents/MacOS/tabripple-light" "$OUT/Contents/MacOS/tabripple" "$OUT/Contents/Frameworks/$APP_NAME Helper"*.app; do
  # 출력을 먼저 받아 둔다(grep -q가 일찍 끝나면 codesign이 SIGPIPE로 실패해 pipefail에 걸린다)
  info="$(codesign -dv "$exe" 2>&1)"
  [[ "$info" == *"flags="*"runtime"* ]] || { echo "강화 런타임 서명이 빠졌습니다: $exe" >&2; exit 1; }
done
if [ "$SIGN_ID" != "-" ]; then
  # 서명한 신원과 타임스탬프, 팀 ID를 확인한다(실패하면 ad-hoc 같은 엉뚱한 서명이 나간 것이다)
  info="$(codesign -dvv "$OUT" 2>&1)"
  [[ "$info" == *"Authority=$SIGN_ID"* && "$info" == *"Timestamp="* && "$info" == *"TeamIdentifier="* ]] || { echo "Developer ID 서명 확인에 실패했습니다: $OUT" >&2; exit 1; }
  if [ "$DISTRIBUTION" = 1 ]; then
    python3 -I "$HERE/../scripts/distribution.py" candidate "$OUT" "$BUILD_NUMBER"
  else
    echo "spctl (local build only): $(spctl -a -vv "$OUT" 2>&1 | tr '\n' ' ')"
  fi
fi
kind="$PROFILE, local only"
[ "$TEST_SWITCHES" = 1 ] && kind="$PROFILE, test-switches"
if [ "$DISTRIBUTION" = 1 ]; then
  kind="$PROFILE, unapproved candidate"
  echo 'Do not distribute: notarization, stapling and distribution.py verify are still required.' >&2
fi
[ "$PUBLIC_ALPHA" = 1 ] && kind="$PROFILE, public alpha (Safe Browsing off, device sync off)"
[ "$SIGN_ID" = "-" ] && kind="$kind, ad-hoc" || kind="$kind, Developer ID"
echo "완료($kind): $OUT"
echo "에이전트 명령: $BIN_DIR/tabripple"
# 새 판에 밀려난 낡은 빌드 산출물을 치운다. 정리가 실패해도 빌드는 실패시키지 않는다.
"$HERE/../scripts/sweep-target.sh" --after-build || true
