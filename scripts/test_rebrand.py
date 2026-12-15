#!/usr/bin/env python3
"""rebrand.py 시험: python3 desktop/scripts/test_rebrand.py (grit이 있으면 pak 왕복까지, 없으면 글 규칙만 본다)."""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rebrand  # noqa: E402

GRIT = os.environ.get("TABRIPPLE_GRIT_DIR", os.path.expanduser("~/cef-build/chromium/src/tools/grit"))


class Text(unittest.TestCase):
    def test_english_and_other_languages(self):
        self.assertEqual(rebrand.rewrite_text("Restart Chromium to update", "en"), "Restart TabRipple to update")
        self.assertEqual(rebrand.rewrite_text("$1 - Chromium", "en"), "$1 - TabRipple")
        self.assertEqual(rebrand.rewrite_text("Chromium-Update für Chromium's V8", "de"), "TabRipple-Update für TabRipple's V8")

    def test_chromium_os_and_lowercase_are_kept(self):
        for s in ("Chromium OS", "ChromiumOS", "see www.chromium.org", "chromium"):
            self.assertEqual(rebrand.rewrite_text(s, "en"), s)
        self.assertEqual(rebrand.rewrite_text("Chromium과 ChromiumOS", "ko"), "탭리플과 ChromiumOS")

    def test_korean_particles_after_a_name_ending_in_rieul(self):
        # 탭리플의 마지막 글자 플은 ㄹ 받침이다: 을·이·은·과는 그대로, 으로만 로가 된다
        cases = {
            "Chromium을 다시 시작": "탭리플을 다시 시작",
            "Chromium이 최신 버전임": "탭리플이 최신 버전임",
            "Chromium은 사용자가": "탭리플은 사용자가",
            "Chromium과 공유": "탭리플과 공유",
            "Chromium으로 가져오기": "탭리플로 가져오기",
            "Chromium으로서 동작": "탭리플로서 동작",
            "Chromium으로써 열기": "탭리플로써 열기",
            "Chromium에서 열기": "탭리플에서 열기",
            "Chromium에 로그인": "탭리플에 로그인",
            "Chromium의 설정": "탭리플의 설정",
            "Chromium이나 웹 트래픽": "탭리플이나 웹 트래픽",
            "Chromium($1)에서도": "탭리플($1)에서도",
            "Chromium 정보": "탭리플 정보",
            "Chromium": "탭리플",
            "$1 - Chromium": "$1 - 탭리플",
        }
        for src, want in cases.items():
            self.assertEqual(rebrand.rewrite_text(src, "ko"), want, src)

    def test_untranslated_english_in_korean_pak_gets_the_latin_name(self):
        self.assertEqual(rebrand.rewrite_text("Sign in to Chromium?", "ko"), "Sign in to TabRipple?")
        self.assertEqual(rebrand.rewrite_text("Not used in Chromium. Placeholder", "ko"), "Not used in TabRipple. Placeholder")

    def test_particles_after_a_name_without_a_final_consonant(self):
        # 받침 없는 이름(예: 탭리)이면 을→를, 이→가(주격만), 은→는, 과→와, 으로→로
        for follow, want in {
            "을": "를", "은": "는", "과": "와", "으로": "로", "으로서": "로서", "으로써": "로써",
            "이": "가", "에서": "에서", "의": "의", "도": "도", "이다": "이다", "이며": "이며", "이나": "이나", "": "",
        }.items():
            self.assertEqual(rebrand.adapt_particle(follow, "탭리"), want, follow)
        # ㄹ 받침: 으로만 바뀐다
        for follow, want in {"을": "을", "이": "이", "은": "은", "과": "과", "으로": "로", "으로서": "로서"}.items():
            self.assertEqual(rebrand.adapt_particle(follow, "탭리플"), want, follow)
        # 그 밖의 받침(ㅁ)은 그대로
        self.assertEqual(rebrand.adapt_particle("으로", "크로미엄"), "으로")

    def test_license_sentence_keeps_the_project_link(self):
        s = 'Chromium is made possible by the <a href="$1">Chromium</a> open source project and <a href="$2">open source software</a>.'
        self.assertEqual(
            rebrand.rewrite_text(s, "en", product_only=True),
            'TabRipple is made possible by the <a href="$1">Chromium</a> open source project and <a href="$2">open source software</a>.',
        )
        ko = 'Chromium은 <a href="$1">Chromium</a> 오픈소스 프로젝트를 비롯한 <a href="$2">오픈소스</a>에 기초해 만들어진 브라우저입니다.'
        self.assertEqual(
            rebrand.rewrite_text(ko, "ko", product_only=True),
            '탭리플은 <a href="$1">Chromium</a> 오픈소스 프로젝트를 비롯한 <a href="$2">오픈소스</a>에 기초해 만들어진 브라우저입니다.',
        )

    def test_consent_and_upstream_messages_are_kept_whole(self):
        # 보고가 Google로 올라가는 "Help make Chromium better" 동의 글과 크로미움 개발자를 가리키는 글은 이름을 바꾸지 않는다
        for name in ("IDS_SETTINGS_RESET_PROFILE_FEEDBACK", "IDS_SESSION_CRASHED_VIEW_UMA_OPTIN", "IDS_HATS_BUBBLE_TITLE", "IDS_INTERNAL_DEBUG_PAGES_DISABLED_BODY"):
            self.assertIn(name, rebrand.KEEP_WHOLE)

    def test_rewriting_twice_changes_nothing(self):
        for lang, s in (("en", "Chromium needs access"), ("ko", "Chromium으로 가져오기, Chromium이 최신")):
            once = rebrand.rewrite_text(s, lang)
            self.assertEqual(rebrand.rewrite_text(once, lang), once)

    def test_korean_table_counts(self):
        from collections import Counter
        rec = Counter()
        rebrand.rewrite_text("Chromium으로 Chromium으로 Chromium을 Chromium", "ko", record=rec)
        self.assertEqual(rec[("Chromium으로", "탭리플로")], 2)
        self.assertEqual(rec[("Chromium을", "탭리플을")], 1)
        self.assertEqual(rec[("Chromium", "탭리플")], 1)


@unittest.skipUnless(os.path.isdir(GRIT), "chromium/src/tools/grit이 없다")
class Pak(unittest.TestCase):
    def test_round_trip_keeps_numbers_aliases_and_the_kept_message(self):
        dp = rebrand._load_grit(GRIT)
        same = "Chromium 정보".encode()
        res = {
            10: same,
            11: same,  # 별칭(같은 내용): 쓸 때 다시 합쳐진다
            12: "Chromium으로 가져오기".encode(),
            13: "The Chromium Authors".encode(),
            14: b"\x1f\x8b not text Chromium",  # 압축 항목은 건드리지 않는다
            15: "No product here".encode(),
        }
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "ko.lproj", "locale.pak")
            os.makedirs(os.path.dirname(path))
            with open(path, "wb") as f:
                f.write(dp.WriteDataPackToString(res, 1))
            changed, left = rebrand.rebrand_pak(path, "ko", {13}, set(), dp)
            self.assertEqual((changed, left), (3, [13]))
            got = dp.ReadDataPack(path).resources
            self.assertEqual(got[10], "탭리플 정보".encode())
            self.assertEqual(got[11], got[10])
            self.assertEqual(got[12], "탭리플로 가져오기".encode())
            self.assertEqual(got[13], res[13])
            self.assertEqual(got[14], res[14])
            self.assertEqual(got[15], res[15])
            self.assertEqual(set(got), set(res))
            # 두 번째는 바꿀 것이 없고 파일이 그대로다
            with open(path, "rb") as f:
                before = f.read()
            self.assertEqual(rebrand.rebrand_pak(path, "ko", {13}, set(), dp), (0, [13]))
            with open(path, "rb") as f:
                self.assertEqual(f.read(), before)


if __name__ == "__main__":
    unittest.main()
