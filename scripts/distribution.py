"""macOS distribution gate, not an installer, notarization client or updater.

Build: TABRIPPLE_BUILD_NUMBER=<1..9999> ./build.sh --distribution
After external notarization and stapling, verify the actual downloaded app:
  python3 -I distribution.py verify APP EXPECTED_CDHASH PREVIOUS_BUILD SMOKE_JSON

Obtain the arm64 CDHash and previous issued build number (0 only for the first
release) from a trusted release ledger, never from the download. SMOKE_JSON is
an independent, trusted clean-Mac QA result for that signed code, not a file
from the app or an assertion supplied by the build. See check_smoke for fields.
Apple verification tools may need network access. No submit/staple operations.
Both build and approval remain blocked pending approved Safe Browsing integration.
"""

import argparse
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys

APP = 'TabRipple Desktop'
IDENTIFIER = 'com.tabripple.desktop'
TEAM = os.environ.get('TABRIPPLE_TEAM_ID', '')
FLOOR = '13.0'


class Blocked(Exception):
    pass


def require(ok, message):
    if not ok:
        raise Blocked(message)


def require_provider():
    # Replace together with apikey::install only after provider approval and integration.
    # No CLI flag, developer credential or smoke report can override this blocker.
    raise Blocked('Safe Browsing: no approved distribution provider implemented')


def build_number(value):
    require(isinstance(value, str) and re.fullmatch(r'[1-9][0-9]{0,3}', value),
            'Expected an integer distribution build number (1..9999)')
    return int(value)


def run(*args):
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, timeout=120, env={**os.environ, 'LC_ALL': 'C'})
    require(result.returncode == 0, f'{args[0]} {args[1]} failed ({result.returncode})')
    return result.stdout


def version(s):
    require(re.fullmatch(r'[0-9]+(?:\.[0-9]+){0,2}', s), 'Invalid Mach-O minimum version')
    return tuple(int(n) for n in s.split('.')) + (0,) * (2 - s.count('.'))


def check_minos(binary):
    # Inspect the slice we actually ship, not the SDK version or host OS.
    text = run('/usr/bin/otool', '-arch', 'arm64', '-l', binary)
    minimum = []
    for command in re.split(r'(?m)^Load command \d+\s*$', text):
        if re.search(r'(?m)^\s*cmd LC_BUILD_VERSION$', command):
            require(re.search(r'(?im)^\s*platform\s+(1|macos)$', command), f'Not macOS: {binary}')
            minimum.extend(re.findall(r'(?m)^\s*minos\s+(\S+)$', command))
        elif re.search(r'(?m)^\s*cmd LC_VERSION_MIN_MACOSX$', command):
            minimum.extend(re.findall(r'(?m)^\s*version\s+(\S+)$', command))
    require(len(minimum) == 1 and version(minimum[0]) <= version(FLOOR),
            f'Missing or incompatible arm64 minimum OS {minimum}: {binary}')


def check_bundle(app, expected_build=None):
    require(TEAM, 'Set TABRIPPLE_TEAM_ID to your Apple Developer Team ID')
    contents = app / 'Contents'
    frameworks = contents / 'Frameworks'
    require(not (contents / 'Resources/test-switches.txt').exists(), 'Test bundle')
    run('/usr/bin/codesign', '--verify', '--deep', '--strict', '--all-architectures', app)
    info = run('/usr/bin/codesign', '-dvvv', '--arch', 'arm64', app)
    lines = info.splitlines()
    require(f'Identifier={IDENTIFIER}' in lines and f'TeamIdentifier={TEAM}' in lines
            and any(line.startswith('Authority=Developer ID Application: ') for line in lines)
            and any(line.startswith('Timestamp=') and line != 'Timestamp=none' for line in lines)
            and re.search(r'(?m)^CodeDirectory .*flags=\S*\bruntime\b', info),
            'Wrong application, signing identity, timestamp or runtime')
    digest = re.search(r'(?m)^CDHash=([0-9a-f]{40})$', info)
    require(digest, 'Missing arm64 CDHash')
    main = contents / 'MacOS' / APP
    require(run('/usr/bin/lipo', '-archs', main).strip() == 'arm64', 'Only arm64 is qualified')
    cef = frameworks / 'Chromium Embedded Framework.framework'
    binaries = {contents / 'MacOS/tabripple-light', cef / 'Chromium Embedded Framework'}
    binaries.update(frameworks.rglob('*.dylib'))
    for suffix in (None, '', ' (GPU)', ' (Renderer)', ' (Plugin)', ' (Alerts)'):
        name = APP if suffix is None else APP + ' Helper' + suffix
        folder = contents if suffix is None else frameworks / (name + '.app') / 'Contents'
        plist = plistlib.loads((folder / 'Info.plist').read_bytes())
        if suffix is None:
            require(plist.get('CFBundleIdentifier') == IDENTIFIER, 'Wrong bundle ID')
            if expected_build is None:
                expected_build = plist.get('CFBundleVersion')
            build_number(expected_build)
        require(plist.get('CFBundleExecutable') == name and plist.get('TabRippleDistribution') is True
                and plist.get('CFBundleVersion') == expected_build and plist.get('LSMinimumSystemVersion') == FLOOR,
                f'Not a matching distribution bundle: {name}')
        binaries.add(folder / 'MacOS' / name)
    for binary in sorted(binaries):
        require(binary.is_file() and app.resolve() in binary.resolve().parents, f'Missing/external binary: {binary}')
        check_minos(binary)
    return int(expected_build), digest.group(1)


def check_apple(app):
    run('/usr/bin/codesign', '--verify', '--check-notarization', app)
    run('/usr/bin/xcrun', 'stapler', 'validate', app)
    verdict = run('/usr/sbin/spctl', '--assess', '--type', 'execute', '--ignore-cache', '--no-cache', '-vv', app)
    require('source=Notarized Developer ID' in verdict.splitlines(), 'Gatekeeper did not confirm notarized Developer ID')


def check_smoke(report, digest, previous):
    require(isinstance(report, dict) and report.get('cdhash') == digest, 'Missing or stale smoke evidence')
    for field in ('clean_mac_without_developer_key', 'downloaded_first_launch', 'standard_protection',
                  'threat_list_initialized', 'official_phishing_test_warning'):
        require(report.get(field) is True, f'Missing or failed smoke check: {field}')
    if previous:
        require(type(report.get('updated_from')) is int and report['updated_from'] == previous
                and report.get('profile_restored_after_update') is True, 'Missing upgrade evidence')


def verify(app, expected, previous, smoke):
    require_provider()
    build, digest = check_bundle(app)
    require(digest == expected, 'Downloaded code does not match trusted CDHash')
    require(0 <= previous < build, 'Invalid baseline or non-increasing build number')
    check_apple(app)
    check_smoke(json.loads(smoke.read_text(encoding='utf-8')), digest, previous)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    modes = parser.add_subparsers(dest='mode', required=True)
    modes.add_parser('preflight').add_argument('build')
    candidate = modes.add_parser('candidate')
    candidate.add_argument('app', type=Path)
    candidate.add_argument('build')
    final = modes.add_parser('verify')
    final.add_argument('app', type=Path)
    final.add_argument('expected_cdhash')
    final.add_argument('previous_build', type=int)
    final.add_argument('smoke_json', type=Path)
    args = parser.parse_args()
    if args.mode == 'preflight':
        require_provider()
        build_number(args.build)
    elif args.mode == 'candidate':
        _, digest = check_bundle(args.app.resolve(), args.build)
        print(f'Candidate only; NOT cleared for distribution. arm64 CDHash={digest}')
    else:
        verify(args.app.resolve(), args.expected_cdhash, args.previous_build, args.smoke_json)
        print('Distribution checks passed for arm64 CDHash=' + args.expected_cdhash)


if __name__ == '__main__':
    try:
        main()
    except (Blocked, OSError, ValueError, plistlib.InvalidFileException, subprocess.TimeoutExpired) as exc:
        sys.exit(f'Distribution blocked: {exc}')
