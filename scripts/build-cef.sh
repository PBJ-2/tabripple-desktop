#!/bin/bash
# 앱이 쓰는 것과 같은 CEF(156.0.26, 크로미움 156.0.8078.88)를 독점 코덱(H.264·AAC·HEVC)을 넣어 직접 빌드한다(macOS arm64 Release).
# 스포티파이 CDN의 기성 CEF는 코덱이 빠져 있어 보통 웹 동영상(MP4/H.264)을 재생하지 못한다
# (MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"') == false). 코덱은 GN 인자만 바꿔 켠다.
# 크로미움 소스는 desktop/scripts/patches/chromium/*.patch만 고친다(번호 순서로, 이미 적용됐으면 건너뛴다. 6단계 앞 apply_chromium_patches).
#   저장소에서 지우거나 고친 패치는 적용해 둔 옛 판을 먼저 되돌린다(받아 둔 소스에 옛 판이 남지 않게).
#   0001-frozen-tab-display-url.patch: 동결 탭(tabripple://frozen[-zN]/<id>?u=<원래 주소>)의 주소창·복사·북마크·끌기·사이트 정보에
#   원래 주소를 보이고, tabripple:// 주소를 방문 기록에 남기지 않는다(보이는 글자만 바꾼다. 보안 표시·출처는 실제 주소 그대로).
#   0002-omit-agent-windows-from-session-restore.patch: 앱이 extra_info["tabripple_omit_from_session_restore"]로 표시한 작업공간 창(과 그 창의 팝업)을
#   크롬의 세션 복원에서 뺀다(`omit_from_session_restore`). CEF 소스(chromium/src/cef)와 크롬의 내비게이터·탭 끌기를 고친다(docs/workspace-profiles.md 3절).
#   0003-profile-menu-device-sync.patch: 툴바 프로필 단추의 메뉴(ProfileMenuView)에서 구글 로그인·동기화에 기대는 항목(Google 서비스 설정, 계정 관리, 로그아웃,
#   휴대전화 로그인, 일괄 업로드)을 빼고, chrome://settings/?tabripple=sync를 여는 "기기 간 동기화" 항목을 둔다(한국어 번역을 generated_resources_ko.xtb에 더한다).
#   0004-tabripple-sync-domain.patch: CDP 도메인 TabRippleSync(동기화 스파이크 S1·S2, docs/sync-v2-design.md 6.6). 앱 자신의 `--remote-debugging-pipe` 브라우저 연결
#   (DevToolsPipeHandler가 브라우저 대상에 붙인 그 클라이언트)에만 도메인이 연결된다: 웹소켓·DevTools 창·chrome.debugger 확장·flatten 세션은 `method not found`다.
#   기본 프로필의 프로필 암호 저장소를 읽고(getLogins) 더하고(addLogin) 고치고(updateLogin, 아이디 바꿈 포함) 지운다(removeLogin). loginsChanged 이벤트는 키만 싣는다.
#   개정 2: updateLogin·removeLogin이 사용자가 읽은 암호·메모의 SHA-256(expectedPasswordSha256·expectedNoteSha256)을 받아, 그 사이 크롬에서 고쳐진 행이면 "Login changed"로 거절한다.
#   개정 3: addLogin·updateLogin·removeLogin이 쓰기 뒤 저장소를 다시 읽어 행이 계획한 그대로일 때만 성공으로 답한다(저장소가 쓰기를 버렸으면 "Write not applied", 그 사이 다른 쓰기가 끼면 "Login changed").
#   enable이 revision(지금 8)을 돌려준다(앱은 이보다 낮은 다리를 쓰지 않는다). 메모 한도는 글자당 3바이트인 한국어 8,192자를 담도록 32KiB다.
#   개정 6: 방문 기록(getVisits·deleteVisits, historyDeleted의 at·echo·rangeless, 이미 있는 방문을 건너뛰는 addSyncedVisits)과, HistoryTabHelper의 두 가지:
#   에이전트 작업공간 창(omit_from_session_restore인 창)의 방문을 SOURCE_ACTOR로 기록하고, 동결 탭을 되살리는 탐색(tabripple://frozen… → 원래 주소)은 방문으로 세지 않는다.
#   개정 7: 방문 기록 레드팀 수정. addSyncedPages(페이지 키로 묶어 넣음), deleteVisits가 방문 목록을 만들어 그 방문만 지우고(리디렉션 부모를 따라가지 않는다, HistoryBackend::RemoveVisitsExactly)
#   지운 개수를 돌려주며 syncedOnly를 받는다, 앱이 시킨 삭제는 DeletionInfo::Reason::kTabRippleSync, 사용자가 요청한 범위를 알리는 HistoryServiceObserver::OnHistoryDeleteRequested(historyDeleted.requested),
#   markAgentTab(에이전트가 모는 탭을 SOURCE_ACTOR로 기록, 그 탭이 연 탭 포함).
#   개정 8: 방문 기록 두 번째 레드팀 수정. getVisits의 everyVisit(리디렉션 부모·숨은 행까지 저장된 방문 전부), deleteVisits는 DB 커밋을 마친 뒤에 답한다(RemoveVisitsExactly가 Commit),
#   getVisits·deleteVisits는 한 덩어리의 끝과 시각이 같은 방문을 건너뛰지 않는다(덩어리를 시각 한가운데서 끊지 않고, 지우기는 (시각, id) 커서).
#   값(아이디·암호·메모)은 로그에 남기지 않는다. 같은 이름을 바꾼 옛 패치(0004-sync-pipe-login-count)가 적용돼 있으면 다음 실행이 먼저 되돌린다(위의 "바뀐 패치" 처리).
#   0005-capture-keeps-view-width.patch: CDP Page.captureScreenshot(captureBeyondViewport)이 촬영 직전에 잠시 정하는 임시 화면 크기를 1×1에서
#   "실제 너비 그대로, 높이만 1픽셀 다름"으로 바꾼다. 1×1이면 페이지가 촬영마다 너비 1px로 줄었다 돌아와, 너비 미디어 쿼리가 바뀌고 resize 이벤트가 나고
#   반응형 스크립트가 돈다(동결 촬영 중 슬라이드가 넘어가고, 첫 화면 동영상이 사라진 채 돌아오지 않았다). 크기를 두 번 정하는 우회(crbug.com/40727379)는
#   두 번째 값이 첫 번째와 달라야 동작하므로 임시 크기는 여전히 최종 크기와 다르게 둔다.
#   0006-allow-devtools-docking.patch: CEF의 chrome_browser_browser.patch가 DevToolsWindow::Create에서 강제로 끈 can_dock을
#   GetDevToolsURL 직전에 크로미움 원래 검사(CanDockDevtools) 결과로 되살린다(CEF 패치 본문은 건드리지 않아 gclient_hook.py 검사를 통과한다).
#   크롬 방식 CEF 브라우저는 모두 cef_delegate()가 있어 개발자 도구가 늘 따로 뜬 창으로만 열리고 "Dock side" 메뉴가 숨겨졌다. 앱은 ShowDevTools를 부르지 않고
#   크롬 명령(IDC_DEV_TOOLS*)과 컨텍스트 메뉴 "검사"로만 열므로 CEF 쪽 창 처리가 필요 없다. 붙일 수 없는 창은 크롬 원래 검사(CanDockDevtools)가 그대로 막는다.
#   크로미움을 올린 뒤 패치가 맞지 않으면 빌드 전에 분명한 오류로 멈춘다: 새 소스에 맞춰 패치를 다시 만든다.
# 브랜딩: 배포본(7단계)을 만든 직후 rebrand.py가 배포본 사본의 locale.pak(모든 언어)에서 제품 이름 "Chromium"을 "TabRipple"(한국어 "탭리플", 조사 포함)로 바꾼다.
#   소스(.grd/.xtb)는 고치지 않는다: 메시지 번호가 영어 원문의 지문이라 원문을 고치면 모든 번역 연결이 끊긴다. 이유와 규칙(그대로 두는 글)은 rebrand.py 머리말, 시험은 test_rebrand.py.
#
# 사용법: desktop/scripts/build-cef.sh [--detach]
#   --detach  낮은 우선순위로 뒤에서 돌리고 PID만 찍고 끝난다(로그는 $CEF_BUILD_ROOT/build.log).
#   다시 돌려도 된다: 받은 소스와 빌드 폴더를 그대로 이어 쓰고(automate-git.py와 siso가 바뀐 것만 다시 한다), 끝나면 배포본을 다시 설치한다.
#
# 결과: ~/Library/Caches/tabripple-cef/156.0.26-codecs/cef_macos_aarch64 (기성 배포본 폴더 156.0.26/는 건드리지 않는다)
# 앱에서 쓰기: desktop/app/build.sh가 이 배포본이 있으면 알아서 쓴다(TABRIPPLE_CEF_DIST 기본값 auto)
#
# 같은 Mac에서 다른 무거운 작업(Unity 등)이 돌아도 시스템이 버벅이지 않게, 기본값으로 우선순위를 낮추고 병렬 수를 줄인다(느려도 된다):
#   CEF_BUILD_NICE=15         nice 값
#   CEF_BUILD_QOS=utility     macOS QoS 상한(taskpolicy -c): utility | background | maintenance (background는 효율 코어만 써서 훨씬 느리다)
#   CEF_BUILD_JOBS=8          컴파일 병렬 수(autoninja -j, siso의 -local_jobs가 된다)
#   CEF_CONCURRENT_LINKS=     동시에 도는 링크 수(GN concurrent_links). 기본은 비워 둔다: 공식 빌드는 ThinLTO라 크로미움이 이 값을 직접 정하는 것을 막는다
#                             (`concurrent_links.gni`: "can't explicitly set concurrent_links with thinlto", 2026-11-21 첫 빌드가 여기서 멈췄다)
#   CEF_SYNC_JOBS=4           gclient sync 병렬 수(GCLIENT_JOBS)
# 그 밖: CEF_BUILD_ROOT(기본 ~/cef-build, 내장 SSD에 둔다), CEF_EXTRA_GN_DEFINES(GN 인자 덧붙이기)
#   CEF_DEST_SUFFIX: 설치할 폴더 이름 뒤에 붙인다(기본은 비움). 예: CEF_DEST_SUFFIX=-trial이면 156.0.26-codecs-trial/에 설치하고,
#                    앱이 쓰는 156.0.26-codecs/는 건드리지 않는다(시험용 패치를 지금 배포본 옆에 따로 두는 용도. 앱에서 쓰기는 app/build.sh의 TABRIPPLE_CEF_CODECS_DIR)
set -euo pipefail

# 앱의 Cargo.toml(cef 156.4.0, cef-dll-sys 156.4.0+156.0.26)·build.sh의 CEF_FULL과 짝이다
CEF_VERSION="156.0.26"
CEF_FULL_VERSION="156.0.26+g8ea0c73+chromium-156.0.8078.88"
CEF_BRANCH="8078"
CEF_COMMIT="8ea0c73b5dbed1389c8dafb911a98c41246bb8cb"

WORK="${CEF_BUILD_ROOT:-$HOME/cef-build}"
LOG="$WORK/build.log"
DEST_ROOT="$HOME/Library/Caches/tabripple-cef/$CEF_VERSION-codecs${CEF_DEST_SUFFIX:-}"
DEST="$DEST_ROOT/cef_macos_aarch64"
case "${CEF_DEST_SUFFIX:-}" in
  *[!A-Za-z0-9._-]*) echo "CEF_DEST_SUFFIX에는 영문자·숫자·마침표·밑줄·하이픈만 쓸 수 있다: $CEF_DEST_SUFFIX" >&2; exit 2 ;;
esac

NICE="${CEF_BUILD_NICE:-15}"
QOS="${CEF_BUILD_QOS:-utility}"
JOBS="${CEF_BUILD_JOBS:-8}"
LINKS="${CEF_CONCURRENT_LINKS:-}"
SYNC_JOBS="${CEF_SYNC_JOBS:-4}"

SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
PATCH_DIR="$(dirname "$SELF")/patches/chromium"

# 본문을 함수 하나로 감싸 끝에서 부른다: bash는 스크립트를 읽어 가며 실행하므로, 몇 시간 도는 동안 이 파일을 고치면
# 돌고 있는 빌드가 엉뚱한 줄을 읽는다. 함수는 부르기 전에 통째로 읽어 둔다.
main() {
mkdir -p "$WORK"

# 1) 낮은 우선순위로 다시 띄운다: nice + QoS 상한(자식 프로세스까지 물려받는다), caffeinate -i로 몇 시간짜리 빌드 중 유휴 잠자기를 막는다.
if [ "${CEF_BUILD_LOWPRI:-0}" != "1" ]; then
  export CEF_BUILD_LOWPRI=1
  if [ "${1:-}" = "--detach" ]; then
    nohup taskpolicy -c "$QOS" nice -n "$NICE" caffeinate -i "$SELF" >>"$LOG" 2>&1 </dev/null &
    echo "CEF 빌드를 뒤에서 시작했다: PID $! (taskpolicy → nice → caffeinate → build-cef.sh), 로그 $LOG"
    exit 0
  fi
  exec taskpolicy -c "$QOS" nice -n "$NICE" caffeinate -i "$SELF" "$@"
fi
# 앞에서 돌릴 때는 화면과 로그에 함께 남긴다(--detach면 이미 로그로 간다)
if [ -t 1 ]; then exec > >(tee -a "$LOG") 2>&1; fi

ts() { date '+%Y-%m-%d %H:%M:%S'; }
say() { echo "[$(ts)] build-cef: $*"; }

# 2) 같은 빌드가 둘 돌지 않게 잠근다(죽은 프로세스가 남긴 잠금은 치운다)
LOCK="$WORK/.build-cef.lock"
if ! mkdir "$LOCK" 2>/dev/null; then
  old="$(cat "$LOCK/pid" 2>/dev/null || true)"
  if [ -n "$old" ] && kill -0 "$old" 2>/dev/null; then say "이미 돌고 있다(PID $old). 끝낸다."; exit 1; fi
  rm -rf "$LOCK"; mkdir "$LOCK"
fi
echo $$ > "$LOCK/pid"
trap 'rm -rf "$LOCK"' EXIT

say "시작: CEF $CEF_FULL_VERSION (브랜치 $CEF_BRANCH, 커밋 $CEF_COMMIT), 작업 폴더 $WORK"
say "우선순위: nice $(ps -o nice= -p $$ | tr -d ' '), QoS 상한 $QOS, 컴파일 -j$JOBS, 링크 $LINKS, gclient $SYNC_JOBS"
say "Xcode: $(xcodebuild -version | tr '\n' ' '), SDK $(xcrun --show-sdk-version), python3 $(python3 --version 2>&1)"

# 3) 디스크: 처음 받을 때는 크로미움 소스(이력 없이)와 빌드 폴더로 100GB 넘게 든다
free_gb=$(df -g "$WORK" | awk 'NR==2{print $4}')
if [ ! -d "$WORK/chromium/src/out" ] && [ "$free_gb" -lt 150 ]; then
  say "내장 디스크 여유가 ${free_gb}GB다. 처음 빌드에는 150GB 이상 필요하다."; exit 1
fi

# 4) automate-git.py: 우리 커밋의 것을 쓴다(GitHub가 CEF 공식 저장소다)
AUTOMATE="$WORK/automate/automate-git.py"
if [ ! -f "$AUTOMATE.$CEF_COMMIT" ]; then
  mkdir -p "$WORK/automate"
  curl -fsSL -o "$AUTOMATE.tmp" "https://raw.githubusercontent.com/chromiumembedded/cef/$CEF_COMMIT/tools/automate/automate-git.py"
  mv "$AUTOMATE.tmp" "$AUTOMATE"
  touch "$AUTOMATE.$CEF_COMMIT"
fi

# 5) GN 인자. 코덱: proprietary_codecs + ffmpeg_branding=Chrome. 릴리스 배포용: is_official_build(+PGO 프로필).
#    enable_widevine=true는 CEF가 강제하는 값이지만 명시해 둔다(지금처럼 컴포넌트 업데이터로 Widevine을 받는다).
#    symbol_level=0·enable_dsyms=false: 기호를 만들지 않아 링크가 빠르고 메모리·디스크를 덜 쓴다(배포본에 기호를 넣지 않는다).
#    treat_warnings_as_errors=false: 크로미움 156이 겨냥한 것보다 새 SDK(Xcode 27)의 경고가 빌드를 멈추지 않게 한다.
GN_DEFINES="is_official_build=true proprietary_codecs=true ffmpeg_branding=Chrome enable_widevine=true"
GN_DEFINES+=" symbol_level=0 enable_dsyms=false treat_warnings_as_errors=false"
[ -n "$LINKS" ] && GN_DEFINES+=" concurrent_links=$LINKS"
[ -n "${CEF_EXTRA_GN_DEFINES:-}" ] && GN_DEFINES+=" $CEF_EXTRA_GN_DEFINES"
export GN_DEFINES
export GCLIENT_JOBS="$SYNC_JOBS"
export CEF_ARCHIVE_FORMAT=tar.bz2
export PYTHONUNBUFFERED=1  # 로그 파일로 갈 때도 automate-git.py의 진행 줄이 제때 남게
say "GN_DEFINES=$GN_DEFINES"

AUTOMATE_ARGS=(
  --download-dir="$WORK"
  --depot-tools-dir="$WORK/depot_tools"
  --branch="$CEF_BRANCH"
  --checkout="$CEF_COMMIT"
  --arm64-build
  --no-debug-build
  --no-chromium-history
  --with-pgo-profiles
)

# 크로미움 소스에 우리 패치를 건다. 패치마다: 거꾸로 걸어 볼 수 있으면 이미 적용된 것이라 건너뛰고, 그대로 걸 수 있으면 걸고, 둘 다 안 되면 멈춘다
# (크로미움이나 CEF를 올려 패치 주변이 바뀌었거나, 일부만 적용된 상태다). 이미 적용된 파일은 건드리지 않아 다시 돌려도 다시 컴파일되지 않는다.
#
# 적용한 패치는 소스의 .git 폴더 안(git status에 보이지 않는다) tabripple-applied-patches/에 그 내용 그대로 사본을 남긴다.
# 저장소에서 패치를 지우거나 고치면, 다음 실행 때 그 사본으로 옛 패치를 먼저 거꾸로 걸어 되돌린 뒤 지금 패치를 건다.
# 패치는 번호 순서로 쌓이므로, 바뀐 패치 가운데 가장 앞선 것부터 뒤의 패치까지 모두 뒤에서부터 되돌리고 다시 건다.
# 사본은 소스를 바꾼 뒤에 남기거나 지운다: 중간에 끊겨도 다음 실행이 소스 상태를 보고 기록을 맞춘다.
SRC="$WORK/chromium/src"
sha12() { shasum -a 256 "$1" | cut -c1-12; }
revert_stale_chromium_patches() {
  local rec="$1" r name i first_stale=-1
  local recorded=()
  shopt -s nullglob
  recorded=("$rec"/*.patch)
  shopt -u nullglob
  [ ${#recorded[@]} -gt 0 ] || return 0
  # 저장소에 없거나 내용이 바뀐 기록 가운데 가장 앞선 것
  for i in "${!recorded[@]}"; do
    name="$(basename "${recorded[$i]}")"
    if ! cmp -s "${recorded[$i]}" "$PATCH_DIR/$name"; then first_stale=$i; break; fi
  done
  [ "$first_stale" -ge 0 ] || return 0
  for ((i = ${#recorded[@]} - 1; i >= first_stale; i--)); do
    r="${recorded[$i]}"
    name="$(basename "$r")"
    if git -C "$SRC" apply --reverse --check "$r" 2>/dev/null; then
      git -C "$SRC" apply --reverse "$r"
      say "크로미움 패치 $name(적용해 둔 판 $(sha12 "$r")): 되돌림$( [ -f "$PATCH_DIR/$name" ] && echo ", 저장소 판($(sha12 "$PATCH_DIR/$name"))을 다시 건다" || echo "(저장소에서 지운 패치)")"
      rm -f "$r"
    elif git -C "$SRC" apply --check "$r" 2>/dev/null; then
      # 기록만 남고 소스에는 없다(되돌린 뒤 기록을 지우기 전에 끊겼거나 소스를 새로 받았다)
      rm -f "$r"
      say "크로미움 패치 $name: 기록에는 있지만 소스에 없어 기록만 지움"
    else
      say "크로미움 패치 $name의 적용해 둔 옛 판($r)을 $SRC에서 되돌릴 수 없다(그 파일들을 손으로 고쳤거나 다른 패치와 겹친다). 아래 오류를 보고 해당 파일을 직접 되돌린 뒤 이 사본을 지우고 다시 돌린다:"
      git -C "$SRC" apply --reverse --check "$r" || true
      exit 1
    fi
  done
}
apply_chromium_patches() {
  local p name rec
  rec="$(git -C "$SRC" rev-parse --absolute-git-dir)/tabripple-applied-patches"
  mkdir -p "$rec"
  revert_stale_chromium_patches "$rec"
  shopt -s nullglob
  for p in "$PATCH_DIR"/*.patch; do
    name="$(basename "$p")"
    if git -C "$SRC" apply --reverse --check "$p" 2>/dev/null; then
      say "크로미움 패치 $name($(sha12 "$p")): 이미 적용됨"
    elif git -C "$SRC" apply --check "$p" 2>/dev/null; then
      # 기록을 먼저 남기고 건다: 거는 도중에 멈춰도 기록 없이 걸린 패치가 남지 않게(기록만 남고 걸리지 않았으면 다음 실행이 기록을 버린다)
      if ! { cp "$p" "$rec/$name.tmp" && mv "$rec/$name.tmp" "$rec/$name"; }; then
        say "크로미움 패치 $name의 적용 기록을 남기지 못해 멈춘다: $rec"
        exit 1
      fi
      git -C "$SRC" apply "$p"
      say "크로미움 패치 $name($(sha12 "$p")): 적용함"
    else
      say "크로미움 패치 $name가 $SRC에 맞지 않는다(크로미움·CEF를 올렸거나, 일부만 적용됐거나, 기록 없이 옛 판이 적용된 상태). 아래 오류를 보고 패치를 새 소스에 맞춰 다시 만든다:"
      git -C "$SRC" apply --check "$p" || true
      exit 1
    fi
    cp "$p" "$rec/$name.tmp" && mv "$rec/$name.tmp" "$rec/$name"
  done
  shopt -u nullglob
}

# 처음 받을 때는 소스부터 받고(빌드는 하지 않는다) 패치를 건 뒤 빌드한다. 이미 받은 소스면 바로 패치를 건다
# (--no-chromium-history라 automate-git.py는 이미 있는 크로미움 소스를 되돌리거나 다시 받지 않는다. 크로미움을 올릴 때는 소스를 새로 받는다).
if [ ! -d "$SRC/.git" ]; then
  say "automate-git.py(소스 받기만) 시작"
  python3 "$AUTOMATE" "${AUTOMATE_ARGS[@]}" --no-build --no-distrib
fi
apply_chromium_patches

# 6) 받기 → 패치 → 빌드. --force-build: 앞선 빌드가 중간에 끊겼어도 이어서 빌드한다(siso가 바뀐 것만 다시 하므로 다 됐으면 금방 끝난다).
#    --build-target 앞에 -j를 붙인다: automate-git.py는 `autoninja -C <out> <build-target>`로 부르고 -j를 넘길 옵션이 없다.
#    autoninja는 -j를 siso의 -local_jobs로 바꾼다. 대상은 cefclient다: make_distrib.py가 프레임워크를 cefclient.app 안에서 꺼낸다.
say "automate-git.py 시작"
python3 "$AUTOMATE" "${AUTOMATE_ARGS[@]}" \
  --force-build \
  --build-target="-j$JOBS cefclient" \
  --no-distrib
say "automate-git.py 끝"
# automate-git.py가 소스를 건드렸을 수도 있으니 빌드한 소스에 패치가 그대로 있는지 다시 본다(빠졌으면 이 빌드는 패치 없이 된 것이라 설치하지 않는다)
for p in "$PATCH_DIR"/*.patch; do
  [ -f "$p" ] || continue
  git -C "$SRC" apply --reverse --check "$p" 2>/dev/null \
    || { say "빌드 뒤 크로미움 패치 $(basename "$p")가 빠져 있다. 설치하지 않는다: 다시 돌리면 패치를 걸고 빌드한다"; exit 1; }
done

OUT="$WORK/chromium/src/out/Release_GN_arm64"
DIST_ROOT="$WORK/chromium/src/cef/binary_distrib"
DIST="$DIST_ROOT/tabripple_codecs_minimal"

# 7) 최소 배포본: automate-git.py의 배포본 단계는 최소 배포본에도 dSYM을 복사하려 해서(enable_dsyms=false면 실패한다) make_distrib.py를 직접 부른다
say "make_distrib.py(최소 배포본) 시작"
rm -rf "$DIST"
# depot_tools에는 python3 실행 파일이 없다(DEPOT_TOOLS_UPDATE=0이라 부트스트랩하지 않는다): automate-git.py를 돌린 그 python3를 쓴다.
# make_distrib.py는 헤더를 PATH의 clang-format으로 정리한다: 크로미움이 받아 둔 arm64용 clang-format을 앞에 둔다
( cd "$WORK/chromium/src/cef/tools" && PATH="$WORK/chromium/src/buildtools/mac_arm64-format:$PATH" python3 make_distrib.py --output-dir="$DIST_ROOT" \
    --distrib-subdir=tabripple_codecs --allow-partial --ninja-build --arm64-build --minimal \
    --no-symbols --no-docs --no-archive )

# 7-1) 브랜딩: 배포본 사본(방금 새로 만든 것이라 늘 원본 그대로다)의 locale.pak에서 "Chromium"을 바꾼다. 빌드 폴더의 pak은 건드리지 않는다.
say "rebrand.py(locale.pak의 Chromium → TabRipple) 시작"
python3 "$(dirname "$SELF")/rebrand.py" --resources "$DIST/Release/Chromium Embedded Framework.framework/Resources" \
  --gen-dir "$OUT/gen" --grit-dir "$SRC/tools/grit" --table --leftover-names
say "rebrand.py 끝"

# 8) 확인: 정말 코덱을 켠 빌드이고, 앱이 기대하는 그 CEF 버전인지
grep -q '^#define BUILDFLAG_INTERNAL_USE_PROPRIETARY_CODECS() (1)' "$OUT/gen/media/media_buildflags.h" \
  || { say "USE_PROPRIETARY_CODECS가 꺼져 있다: $OUT/gen/media/media_buildflags.h"; exit 1; }
grep -q "^#define CEF_VERSION \"$CEF_FULL_VERSION\"" "$DIST/include/cef_version.h" \
  || { say "배포본 버전이 $CEF_FULL_VERSION이 아니다: $(grep '^#define CEF_VERSION ' "$DIST/include/cef_version.h")"; exit 1; }
[ -d "$DIST/Release/Chromium Embedded Framework.framework" ] || { say "배포본에 프레임워크가 없다: $DIST"; exit 1; }

# 9) 설치: 임시 폴더에 채운 뒤 바꿔 끼운다. archive.json은 cef-dll-sys(download-cef)가 버전을 확인하는 데 쓴다.
mkdir -p "$DEST_ROOT"
rm -rf "$DEST.new"
cp -R "$DIST" "$DEST.new"
printf '{"type":"minimal","name":"cef_binary_%s_macosarm64_minimal.tar.bz2","sha1":"local-build-proprietary-codecs"}\n' \
  "$CEF_FULL_VERSION" > "$DEST.new/archive.json"
# "patch:" 줄은 이 배포본을 만든 크로미움 패치와 그 내용 지문이다: desktop/app/build.sh가 0004(TabRippleSync 도메인)가 지금 저장소 판으로 들어간 배포본인지 이 줄로 확인한다.
# 위에서 소스에 패치가 그대로 있는지 확인했으므로, 이 줄은 방금 빌드한 것과 같은 패치 목록이다.
{ echo "built: $(ts)"; echo "cef: $CEF_FULL_VERSION ($CEF_COMMIT)"
  for p in "$PATCH_DIR"/*.patch; do [ -f "$p" ] && echo "patch: $(basename "$p") $(sha12 "$p")"; done
  echo "args.gn:"; cat "$OUT/args.gn"; } > "$DEST.new/TABRIPPLE-BUILD.txt"
# 바로 앞 배포본은 되돌릴 수 있게 하나만 남긴다($DEST.prev). 되돌리기: rm -rf "$DEST" && mv "$DEST.prev" "$DEST" 뒤 앱을 다시 빌드한다
# .prev는 그 자리를 채울 지금 배포본($DEST)이 있을 때만 지운다. 앞선 설치가 $DEST를 .prev로 옮긴 뒤 끊겼으면 $DEST가 없고
# .prev가 하나뿐인 되돌릴 판이므로 그대로 둔다. 어느 줄에서 끊겨도 다시 돌리면 $DEST와 .prev 가운데 하나는 늘 온전하다.
if [ -d "$DEST" ]; then
  rm -rf "$DEST.prev"
  mv "$DEST" "$DEST.prev"
elif [ -d "$DEST.prev" ]; then
  say "지금 배포본 $DEST가 없다(앞선 설치가 중간에 끊겼다). 되돌릴 판 $DEST.prev는 그대로 둔다"
fi
mv "$DEST.new" "$DEST"
say "설치: $DEST ($(du -sh "$DEST" | cut -f1)), 앞 배포본은 $( [ -d "$DEST.prev" ] && echo "$DEST.prev" || echo "없음")"

# 10) 정리: 다음 증분 빌드에 쓰이지 않는 것만 지운다. 빌드 폴더(obj 등)와 소스는 남긴다(지우면 다음 빌드가 처음부터다).
#    설치한 배포본 사본과 siso의 기록·통계 파일만 치운다.
rm -rf "$DIST"
find "$OUT" -maxdepth 1 \( -name 'siso_*.json' -o -name '.siso_*log*' -o -name 'siso_output*' -o -name 'siso_trace*' \) -exec rm -rf {} + 2>/dev/null || true
say "크기: 소스+빌드 $(du -sh "$WORK/chromium" | cut -f1), 빌드 폴더 $(du -sh "$OUT" | cut -f1), depot_tools $(du -sh "$WORK/depot_tools" | cut -f1)"
if [ -n "${CEF_DEST_SUFFIX:-}" ]; then
  say "완료. 앱이 쓰는 배포본은 그대로다. 이 배포본으로 앱을 만들려면: TABRIPPLE_CEF_CODECS_DIR=$DEST desktop/app/build.sh"
else
  say "완료. desktop/app/build.sh가 이제 이 배포본을 씁니다(TABRIPPLE_CEF_DIST 기본값 auto)"
fi
}

main "$@"
