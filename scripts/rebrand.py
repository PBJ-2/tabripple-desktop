#!/usr/bin/env python3
"""TabRipple 브랜딩: 크로미움 UI 문자열 리소스의 제품 이름 "Chromium"을 "TabRipple"(한국어 "탭리플")로 바꾼다.

build-cef.sh가 make_distrib.py로 새 배포본을 만든 직후, 배포본 사본에 대해 돌린다(설치 전). 대상은 프레임워크의
`Resources/<언어>.lproj/locale.pak`이다(크롬 UI·설정·대화 상자 문구가 모두 여기에 있다. 성별 변형 `*_FEMININE` 등은 비어 있다).

왜 .grd/.xtb 소스가 아니라 pak인가: grit의 메시지 번호는 영어 원문의 지문이다. .grd의 "Chromium"을 고치면 그 메시지의 번호가 바뀌어
55개 언어의 .xtb 번역이 모두 맞지 않게 되고(영어로 떨어진다), 이를 막으려면 번호를 전부 다시 계산해 .xtb 수십 개를 고쳐야 한다.
또 소스를 고치면 siso가 grit 입력이 바뀐 것으로 보고 리소스를 다시 만든다. pak은 번호가 이미 정해진 최종 글이라 번호와 번역 연결이 그대로이고,
공유 .grd(`<if expr="_google_chrome">` 바깥 가지에 "Chromium"이 박힌 것)까지 목록 없이 한 번에 덮는다.
멱등: 입력은 make_distrib.py가 매번 새로 만드는 배포본이고 빌드 폴더(out/)의 pak은 건드리지 않으므로, 따로 되돌릴 것이 없다.
이미 바꾼 배포본에 다시 돌려도 바꿀 "Chromium"이 없어 같은 결과다(시험이 확인한다).

규칙:
- 영어와 다른 언어: "Chromium" → "TabRipple".
- 한국어: 한글이 든 글과 "Chromium"만 있는 글(제품 이름, "$1 - Chromium")은 "탭리플"로, 번역이 안 돼 영어로 남은 문장은 "TabRipple"로 바꾼다.
  뒤에 붙은 조사는 "탭리플"의 마지막 글자 "플"의 받침(ㄹ)에 맞춘다. 받침이 있으므로 을·이·은·과는 그대로이고 "으로"류만 "로"류가 된다(ㄹ 받침 규칙).
  받침 없는 이름으로 바꾸는 경우를 위해 을→를, 이→가(주격만), 은→는, 과→와도 구현해 두었다(시험이 확인한다).
- "ChromiumOS"/"Chromium OS"는 그대로 둔다.
- 메시지째로 그대로 두는 것(`KEEP_WHOLE`): 저작권·소유자 표시, 크로미움 오픈소스 프로젝트를 가리키는 글("Chromium developers" 등), 파일 시스템 폴더 이름,
  "Help make Chromium better"류 동의 글(보고가 Google로 올라가는데 TabRipple을 돕는다고 쓰면 거짓이다).
- `PRODUCT_ONLY`: 문장 안의 프로젝트 이름(`<a>…</a>` 링크 글자)은 두고 제품 이름만 바꾼다("TabRipple은 Chromium 오픈소스 프로젝트 …").
- 사용자 에이전트, 클라이언트 힌트, 번들 ID, 경로, about:version의 버전 숫자는 pak 문자열이 아니라 건드리지 않는다.

사용법:
  rebrand.py --resources <…/Chromium Embedded Framework.framework/Resources> --gen-dir <out/…/gen> --grit-dir <chromium/src/tools/grit> [--table]
  종료 코드: 0 정상, 1 규칙 목록이 소스와 어긋남(번호를 못 찾은 이름 등), 2 인자 오류.
"""
import argparse
import collections
import glob
import os
import re
import sys

BRAND = "TabRipple"
BRAND_KO = "탭리플"
PRODUCT = "Chromium"

# 메시지째로 두는 것: 이름 -> 이유
KEEP_WHOLE = {
    "IDS_ABOUT_VERSION_COMPANY_NAME": "copyright holder 'The Chromium Authors'",
    "IDS_ABOUT_VERSION_COPYRIGHT": "copyright line 'The Chromium Authors'",
    "IDS_SETTINGS_GLIC_INLINE_CUE_MENU_PREVIEW_TEXT": "names the Chromium open source project (Chrome is made possible by ...)",
    "IDS_APP_SHORTCUTS_SUBDIR_NAME": "file system folder name of the app shims (a path)",
    "IDS_APP_SHORTCUTS_SUBDIR_NAME_CANARY": "file system folder name of the app shims (a path)",
    "IDS_INTERNAL_DEBUG_PAGES_DISABLED_BODY": "'Chromium developers' are the upstream project's developers",
    # "Help make Chromium better" 동의 글: 그 보고는 TabRipple이 아니라 Google(크로미움 프로젝트)로 올라간다. TabRipple을 돕는다고 쓰면 거짓이다
    "IDS_SETTINGS_RESET_PROFILE_FEEDBACK": "consent 'Help make Chromium better by reporting the current settings' (reset profile dialog; uploads to Google)",
    "IDS_SESSION_CRASHED_VIEW_UMA_OPTIN": "consent 'Help make Chromium better by sending crash reports and usage statistics to Google'",
    "IDS_HATS_BUBBLE_TITLE": "consent 'Help us improve Chromium' (survey answers go to Google)",
}
# 제품 이름만 바꾸고 <a> 링크 안의 프로젝트 이름은 두는 것
PRODUCT_ONLY = {
    "IDS_VERSION_UI_LICENSE": "chrome://version: '<product> is made possible by the <a>Chromium</a> open source project'",
}

# "Chromium" 다음이 OS면(ChromiumOS, Chromium OS) 운영체제 이름이다. 뒤에 붙은 한글(조사)은 같이 잡는다.
_WORD = re.compile(r"Chromium(?!\s?OS)([가-힣]*)")
_LINK = re.compile(r"(<a\b[^>]*>.*?</a>)", re.S)
_HANGUL = re.compile(r"[가-힣]")
_PUNCT = "(<.,:?!)\"'"


# ---- 한국어 조사 ----

def final_consonant(word):
    """마지막 글자의 받침 번호(0이면 받침 없음, 8이면 ㄹ). 한글이 아니면 None."""
    code = ord(word[-1]) - 0xAC00
    return code % 28 if 0 <= code < 11172 else None


# (받침 뒤 꼴, 받침 없는 뒤 꼴). 긴 것이 먼저다.
_PARTICLES = [("으로서", "로서"), ("으로써", "로써"), ("으로", "로"), ("을", "를"), ("은", "는"), ("과", "와"), ("이", "가")]


def adapt_particle(follow, brand):
    """브랜드 뒤에 붙은 한글(`follow`)이 조사로 시작하면 브랜드의 받침에 맞는 꼴로 고친다."""
    jong = final_consonant(brand)
    if jong is None:
        return follow
    for with_final, without_final in _PARTICLES:
        if not follow.startswith(with_final):
            continue
        rest = follow[len(with_final):]
        # 이: 주격 조사만이다. 이다·이며·이라·이고·이나·이에요 같은 서술격·접속 꼴은 받침 없는 이름 뒤에서도 "이"다
        if with_final == "이" and rest:
            return follow
        vowel_like = jong == 0 or (with_final.startswith("으로") and jong == 8)  # 으로: ㄹ 받침 뒤에서도 "로"
        return (without_final if vowel_like else with_final) + rest
    return follow


def ko_brand_for(text):
    """한국어 pak의 글 하나에서 쓸 이름: 한글이 있거나 제품 이름·형식 글만 있으면 탭리플, 영어 문장이 남은 것이면 TabRipple."""
    if _HANGUL.search(text):
        return BRAND_KO
    leftover = re.sub(r"Chromium|\$\d|\{[^}]*\}", "", text)
    return BRAND_KO if not re.search(r"[A-Za-z]", leftover) else BRAND


def _sub(text, brand, record):
    def repl(m):
        run = m.group(1)
        fixed = adapt_particle(run, brand) if brand == BRAND_KO and run else run
        if record is not None:
            nxt = text[m.end():m.end() + 1]
            tail = run[:4] if run else (nxt if nxt in _PUNCT else "")
            record[(PRODUCT + tail, brand + (fixed[:4] if run else tail))] += 1
        return brand + fixed
    return _WORD.sub(repl, text)


def rewrite_text(text, lang, product_only=False, record=None):
    """글 하나의 "Chromium"을 바꿔 돌려준다. `record`(Counter)가 있으면 한국어의 (원래 꼴, 바뀐 꼴) 횟수를 센다."""
    if _WORD.search(text) is None:
        return text
    brand = ko_brand_for(text) if lang == "ko" else BRAND
    rec = record if lang == "ko" else None
    if product_only:
        # split은 (글, 링크, 글, 링크, …)로 나눈다: 짝수 칸이 링크 밖이다
        parts = _LINK.split(text)
        for i in range(0, len(parts), 2):
            parts[i] = _sub(parts[i], brand, rec)
        return "".join(parts)
    return _sub(text, brand, rec)


# ---- pak ----

def _load_grit(grit_dir):
    sys.path.insert(0, grit_dir)
    from grit.format import data_pack  # noqa: E402
    return data_pack


def resource_names(gen_dir, names=None):
    """`gen/**/grit/*.h`의 `#define IDS_X 123`에서 번호 -> 이름(`names`를 주면 그 이름만, 이름 -> 번호)."""
    want = set(names) if names is not None else None
    out = {}
    pat = re.compile(r"^#define (IDS_\w+) (\d+)\s*$", re.M)
    for header in glob.glob(os.path.join(gen_dir, "**", "grit", "*.h"), recursive=True):
        with open(header, encoding="utf-8", errors="ignore") as f:
            for m in pat.finditer(f.read()):
                if want is None:
                    out.setdefault(int(m.group(2)), m.group(1))
                elif m.group(1) in want:
                    out[m.group(1)] = int(m.group(2))
    return out


def _decode(blob, encoding):
    if blob[:2] in (b"\x1f\x8b", b"\x1e\x9b"):  # 압축된 항목(HTML 등): 문구가 아니다
        return None
    try:
        return blob.decode("utf-8" if encoding == 1 else "utf-16-le")
    except UnicodeDecodeError:
        return None


def rebrand_pak(path, lang, ids_keep, ids_product_only, data_pack, record=None, write=True):
    """pak 하나를 고친다. (바꾼 글 수, 남은 "Chromium" 글의 번호들)을 돌려준다."""
    pack = data_pack.ReadDataPack(path)
    changed = 0
    left = []
    resources = dict(pack.resources)
    codec = "utf-8" if pack.encoding == 1 else "utf-16-le"
    for rid, blob in pack.resources.items():
        text = _decode(blob, pack.encoding)
        if text is None or _WORD.search(text) is None:
            continue
        if rid in ids_keep:
            left.append(rid)
            continue
        new = rewrite_text(text, lang, product_only=rid in ids_product_only, record=record)
        if new != text:
            changed += 1
            resources[rid] = new.encode(codec)
        if _WORD.search(new):
            left.append(rid)
    if changed and write:
        out = data_pack.WriteDataPackToString(resources, pack.encoding)
        tmp = path + ".rebrand.tmp"
        with open(tmp, "wb") as f:
            f.write(out)
        os.replace(tmp, path)
    return changed, left


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--resources", required=True, help="…/Chromium Embedded Framework.framework/Resources")
    ap.add_argument("--gen-dir", required=True, help="빌드 폴더의 gen/ (grit 헤더에서 메시지 이름의 번호를 찾는다)")
    ap.add_argument("--grit-dir", required=True, help="chromium/src/tools/grit")
    ap.add_argument("--table", action="store_true", help="한국어 조사 표를 찍는다")
    ap.add_argument("--dry-run", action="store_true", help="파일을 쓰지 않고 셈만 한다")
    ap.add_argument("--leftover-names", action="store_true", help="영어와 한국어에 남은 글의 메시지 이름을 찍는다")
    args = ap.parse_args(argv)

    data_pack = _load_grit(args.grit_dir)
    ids = resource_names(args.gen_dir, list(KEEP_WHOLE) + list(PRODUCT_ONLY))
    missing = [n for n in list(KEEP_WHOLE) + list(PRODUCT_ONLY) if n not in ids]
    if missing:
        print("rebrand: 규칙 목록의 메시지를 gen/의 grit 헤더에서 찾지 못했다(이름이 바뀌었거나 gen이 비었다): " + ", ".join(missing), file=sys.stderr)
        return 1
    keep = {ids[n] for n in KEEP_WHOLE}
    product_only = {ids[n] for n in PRODUCT_ONLY}

    paks = sorted(glob.glob(os.path.join(args.resources, "*.lproj", "locale.pak")))
    if not paks:
        print("rebrand: locale.pak이 없다: " + args.resources, file=sys.stderr)
        return 2
    record = collections.Counter() if args.table else None
    total_changed = 0
    left_by_lang = {}
    for path in paks:
        lang = os.path.basename(os.path.dirname(path))[: -len(".lproj")]
        if os.path.getsize(path) <= 32:  # 성별 변형(빈 pak)
            continue
        changed, left = rebrand_pak(path, lang, keep, product_only, data_pack, record=record, write=not args.dry_run)
        total_changed += changed
        left_by_lang[lang] = left
    left_total = sum(len(v) for v in left_by_lang.values())
    print(f"rebrand: locale.pak {len(left_by_lang)}개, 바꾼 글 {total_changed}개, 남은 'Chromium' 글 {left_total}개(규칙으로 그대로 둔 글)")
    if args.leftover_names:
        names = resource_names(args.gen_dir)
        for lang in ("en", "ko"):
            print(f"  남은 글 {lang}: " + ", ".join(names.get(i, str(i)) for i in left_by_lang.get(lang, [])))
    if record is not None:
        print("한국어 조사 표(Chromium+뒤 글자 -> 바뀐 글, 횟수):")
        for (src, dst), n in sorted(record.items(), key=lambda kv: (-kv[1], kv[0])):
            print(f"  {src} -> {dst}\t{n}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
