#!/bin/bash
# 공유 cargo 빌드 폴더(desktop/target, 또는 CARGO_TARGET_DIR가 가리키는 폴더)에서 새 판에 밀려난 낡은 빌드 산출물을 치운다.
# 주기 예약 없이 app/build.sh가 끝에서 --after-build로 부른다. 손으로 돌려도 된다.
#
# 사용법: sweep-target.sh [--after-build] [--dry-run]
#   --after-build  방금 끝난 build.sh 안에서 부를 때. build.sh 실행 중 검사만 건너뛴다(다른 cargo/rustc가 돌면 여전히 건너뜀).
#   --dry-run      지울 대상의 개수와 크기만 출력하고 아무것도 지우지 않는다.
#
# 규칙: <profile>/{deps,.fingerprint,build,incremental} 안의 `<크레이트>-<해시>` 항목을
# (크레이트, 해시) 묶음으로 보고, 아래 두 조건을 모두 채우는 묶음만 지운다.
#   (1) 묶음 안 가장 새 mtime 기준으로 크레이트마다 새 묶음 KEEP개 밖이다.
#   (2) 가장 새 mtime이 MIN_AGE_DAYS(7일)보다 오래됐다.
# 크레이트 하나가 여러 설정으로 동시에 쓰인다: check·build·test, 디버그·릴리스, 기능 조합(testkit·test-switches),
# 호스트·타깃, 작업공간마다 다른 의존성 버전. 실측(check --tests 5곳, testkit, 앱 디버그·시험 스위치, 에이전트, light, 릴리스)으로
# 디버그 deps에서 크레이트 하나가 최대 8묶음(tokio, getrandom, tabripple_core)을 동시에 쓴다.
# 예전의 2개(deps·incremental)·4개(build)·6개(.fingerprint)는 쓰는 묶음을 지워 다음 빌드가 수십~수백 개 크레이트를 다시 컴파일하게 했다.
# KEEP은 실측 최대 8보다 넉넉하게 잡았다. .fingerprint는 한 판이 라이브러리·시험·빌드 스크립트 항목을 따로 쓰고
# (tabripple-read-session은 한 크레이트에 27묶음) build도 컴파일·실행 항목을 따로 쓰므로 더 크게 둔다.
# 7일 조건은 KEEP을 넘는 설정이 새로 생겨도 최근에 쓴 묶음을 지우지 않는 안전장치다.
# <profile>/ 바로 아래 최종 바이너리, 번들 폴더, desktop/target 밖은 건드리지 않는다.
# macOS bash 3.2 호환(연관 배열 없이 find/stat/awk).
set -u

AFTER_BUILD=0
DRY_RUN=0
MIN_AGE_DAYS="${SWEEP_MIN_AGE_DAYS:-7}"  # 시험용으로 환경 변수로 바꿀 수 있다
NOW="$(date +%s)"
for arg in "$@"; do
  case "$arg" in
    --after-build) AFTER_BUILD=1 ;;
    --dry-run) DRY_RUN=1 ;;
    *) echo "알 수 없는 옵션: $arg" >&2; exit 2 ;;
  esac
done

DESKTOP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# CARGO_TARGET_DIR가 있으면 그 폴더를 치운다(워크트리에서 공유 빌드 폴더를 가리켜 빌드한 경우: build.sh가 같은 값을 쓴다). 없으면 이 스크립트가 든 desktop/target.
TARGET_DIR="${CARGO_TARGET_DIR:-${DESKTOP_DIR}/target}"
LOG="${HOME}/Library/Logs/tabripple-sweep.log"

mkdir -p "$(dirname "$LOG")"
log() { printf '%s %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$*" >> "$LOG"; echo "$*"; }

if [ ! -d "${TARGET_DIR:?}" ]; then
  log "skipped: ${TARGET_DIR} does not exist"
  exit 0
fi

# 빌드가 도는 중이면 아무것도 지우지 않는다. --after-build는 호출한 build.sh 자신을 제외한다.
if pgrep -x cargo >/dev/null || pgrep -x rustc >/dev/null; then
  log "skipped: cargo/rustc is running"
  exit 0
fi
if [ "$AFTER_BUILD" = "0" ] && pgrep -f 'build\.sh' >/dev/null; then
  log "skipped: build.sh is running"
  exit 0
fi

# KB 숫자를 읽기 쉬운 크기로 바꾼다(du -h의 앞 공백·반올림 차이를 피한다).
human() { awk -v k="${1:-0}" 'BEGIN { if (k >= 1048576) printf "%.1fGB", k/1048576; else if (k >= 1024) printf "%.1fMB", k/1024; else printf "%dKB", k }'; }
size_kb() { du -sk "${TARGET_DIR:?}" 2>/dev/null | awk '{print $1}'; }

hex16="$(printf '[0-9a-f]%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16)"
b36_13="$(printf '[0-9a-z]%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13)"

# 지울 항목 이름(폴더 기준 상대 경로)을 한 줄에 하나씩 출력한다.
# $1=폴더 $2=해시 정규식(앞의 '-' 제외) $3=해시 길이 $4=남길 묶음 수 $5=lib 접두어 정리 여부
# 남길 묶음 수 밖이어도 MIN_AGE_DAYS보다 새 묶음은 지우지 않는다.
list_superseded() {
  local dir="$1" re="-$2" hl="$3" keep="$4" strip="$5"
  (cd "${dir:?}" && find . -mindepth 1 -maxdepth 1 -exec stat -f '%m %N' {} +) | awk -v re="$re" -v hl="$hl" -v keep="$keep" -v strip="$strip" -v cutoff="$((NOW - MIN_AGE_DAYS * 86400))" '
    {
      m = $1 + 0; name = $2; sub(/^\.\//, "", name)
      if (match(name, re "([.]|$)") == 0) next
      crate = substr(name, 1, RSTART - 1)
      hash = substr(name, RSTART + 1, hl)
      rest = substr(name, RSTART + 1 + hl)
      # libfoo-<해시>.rlib 은 크레이트 foo 의 것이다(libc 크레이트의 libc-<해시>.d 와 섞이지 않게 확장자로 가른다).
      if (strip == 1 && crate ~ /^lib/ && rest ~ /^[.](rlib|rmeta|dylib|a|so)$/) crate = substr(crate, 4)
      n++; nm[n] = name; cr[n] = crate; hs[n] = hash
      k = crate SUBSEP hash
      if (!(k in g)) { g[k] = m; list[crate] = list[crate] " " hash }
      else if (m > g[k]) g[k] = m
    }
    END {
      for (c in list) {
        cnt = split(list[c], hh, " ")
        for (i = 1; i <= cnt; i++) {
          r = 0
          for (j = 1; j <= cnt; j++) {
            if (j == i) continue
            a = g[c SUBSEP hh[j]]; b = g[c SUBSEP hh[i]]
            if (a > b || (a == b && hh[j] > hh[i])) r++
          }
          if (r >= keep && g[c SUBSEP hh[i]] < cutoff) drop[c SUBSEP hh[i]] = 1
        }
      }
      for (i = 1; i <= n; i++) if ((cr[i] SUBSEP hs[i]) in drop) print nm[i]
    }'
}

before_kb="$(size_kb)"
total_count=0
total_kb=0
detail=""

for profile in debug release; do
  for spec in "deps|$hex16|16|12|1" "build|$hex16|16|16|0" ".fingerprint|$hex16|16|40|0" "incremental|$b36_13|13|12|0"; do
    sub="${spec%%|*}"; rest="${spec#*|}"
    re="${rest%%|*}"; rest="${rest#*|}"
    hl="${rest%%|*}"; rest="${rest#*|}"
    keep="${rest%%|*}"; strip="${rest#*|}"
    dir="${TARGET_DIR:?}/${profile:?}/${sub:?}"
    [ -d "$dir" ] || continue
    list="$(list_superseded "$dir" "$re" "$hl" "$keep" "$strip")"
    [ -n "$list" ] || continue
    count="$(printf '%s\n' "$list" | wc -l | tr -d ' ')"
    kb="$(cd "${dir:?}" && printf '%s\n' "$list" | xargs -n 500 du -sk 2>/dev/null | awk '{s+=$1} END {print s+0}')"
    total_count=$((total_count + count))
    total_kb=$((total_kb + kb))
    detail="${detail} ${profile}/${sub}=${count}($(human "$kb"))"
    if [ "$DRY_RUN" = "0" ]; then
      (cd "${dir:?}" && printf '%s\n' "$list" | xargs -n 500 rm -rf --)
    fi
  done
done

if [ "$DRY_RUN" = "1" ]; then
  log "dry-run: would delete ${total_count} items, $(human "$total_kb") of $(human "$before_kb");${detail}"
else
  after_kb="$(size_kb)"
  mode="superseded"; [ "$AFTER_BUILD" = "1" ] && mode="superseded, after-build"
  log "swept: mode=${mode} deleted=${total_count} items before=$(human "$before_kb") after=$(human "$after_kb");${detail}"
fi
