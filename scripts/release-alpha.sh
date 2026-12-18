#!/bin/bash
# Builds, notarizes and packages the public alpha: TabRipple-Desktop-0.1.3-alpha-arm64.dmg (macOS, Apple silicon).
#
# Usage: release-alpha.sh [--notary-profile <name>] [--out-dir <dir>] [--skip-build] [--skip-notarize] [--dry-run]
#   --notary-profile <name>  notarytool keychain profile (or env TABRIPPLE_NOTARY_PROFILE). Create it once with
#                            `xcrun notarytool store-credentials <name>`. Or set TABRIPPLE_NOTARY_KEY,
#                            TABRIPPLE_NOTARY_KEY_ID and TABRIPPLE_NOTARY_ISSUER for App Store Connect API key auth.
#                            One auth mode is required unless --skip-notarize.
#   --out-dir <dir>          where the dmg and its .sha256 go (default: desktop/dist)
#   --skip-build             reuse the existing bundle (app/bundle, or $TABRIPPLE_BUNDLE_DIR) instead of running build.sh
#   --skip-notarize          local test package: the dmg is neither signed, notarized nor stapled
#   --dry-run                print the planned steps and exit 0 without running anything
# Signing uses TABRIPPLE_SIGN_IDENTITY, or the only "Developer ID Application" identity in the keychain (same rule as app/build.sh).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
DESKTOP="$(cd "$HERE/.." && pwd)"
VERSION="0.1.3-alpha"
SHORT_VERSION="0.1.3"
APP_NAME="TabRipple Desktop"
BUNDLE_DIR_RAW="${TABRIPPLE_BUNDLE_DIR:-$DESKTOP/app/bundle}"
case "$BUNDLE_DIR_RAW" in
  /*) BUNDLE_DIR="$BUNDLE_DIR_RAW" ;;
  *) BUNDLE_DIR="$(pwd)/$BUNDLE_DIR_RAW" ;;
esac
export TABRIPPLE_BUNDLE_DIR="$BUNDLE_DIR"
APP="$BUNDLE_DIR/$APP_NAME.app"
PROFILE="${TABRIPPLE_NOTARY_PROFILE:-}"
NOTARY_KEY="${TABRIPPLE_NOTARY_KEY:-}"
NOTARY_KEY_ID="${TABRIPPLE_NOTARY_KEY_ID:-}"
NOTARY_ISSUER="${TABRIPPLE_NOTARY_ISSUER:-}"
OUT_DIR="$DESKTOP/dist"
SKIP_BUILD=0 SKIP_NOTARIZE=0 DRY_RUN=0

die() { echo "release-alpha: $*" >&2; exit 2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --notary-profile) [ $# -ge 2 ] || die "--notary-profile needs a name"; PROFILE="$2"; shift ;;
    --out-dir) [ $# -ge 2 ] || die "--out-dir needs a directory"; OUT_DIR="$2"; shift ;;
    --skip-build) SKIP_BUILD=1 ;;
    --skip-notarize) SKIP_NOTARIZE=1 ;;
    --dry-run) DRY_RUN=1 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) die "unknown option: $1 (see --help)" ;;
  esac
  shift
done
case "$OUT_DIR" in
  /*) ;;
  *) OUT_DIR="$(pwd)/$OUT_DIR" ;;
esac
if [ "$SKIP_NOTARIZE" = 1 ]; then
  DMG="$OUT_DIR/TabRipple-Desktop-$VERSION-arm64-local-unnotarized.dmg"
else
  DMG="$OUT_DIR/TabRipple-Desktop-$VERSION-arm64.dmg"
fi

if [ "$DRY_RUN" = 1 ]; then
  echo "Planned steps for $DMG (dry run, nothing is executed):"
  echo "  1. check tools: hdiutil codesign xcrun ditto spctl shasum$([ "$SKIP_NOTARIZE" = 0 ] && echo " and notary profile '${PROFILE:-<missing: --notary-profile>}'")"
  [ "$SKIP_BUILD" = 1 ] && echo "  2. reuse $APP" || echo "  2. $DESKTOP/app/build.sh --release --public-alpha"
  [ "$SKIP_NOTARIZE" = 1 ] && echo "  3. (skipped) notarize and staple the app" || echo "  3. zip the app, notarytool submit --wait, stapler staple + validate"
  echo "  4. stage the app and an Applications symlink, hdiutil create (UDZO) -> $DMG"
  [ "$SKIP_NOTARIZE" = 1 ] && echo "  5. (skipped) sign the dmg" || echo "  5. codesign the dmg with Developer ID and --timestamp"
  [ "$SKIP_NOTARIZE" = 1 ] && echo "  6. (skipped) notarize and staple the dmg" || echo "  6. notarytool submit --wait, stapler staple + validate the dmg"
  echo "  7. spctl checks$([ "$SKIP_NOTARIZE" = 1 ] && echo " (skipped: not notarized)"), shasum -a 256 -> $DMG.sha256"
  exit 0
fi

# 1) tools and notary profile
for tool in hdiutil codesign xcrun ditto spctl shasum; do
  command -v "$tool" >/dev/null || die "required tool not found: $tool"
done
NOTARY_AUTH=()
if [ "$SKIP_NOTARIZE" = 0 ]; then
  if [ -n "$PROFILE" ]; then
    NOTARY_AUTH=(--keychain-profile "$PROFILE")
  elif [ -n "$NOTARY_KEY" ] && [ -n "$NOTARY_KEY_ID" ] && [ -n "$NOTARY_ISSUER" ]; then
    [ -f "$NOTARY_KEY" ] || die "notary API key file not found: $NOTARY_KEY"
    NOTARY_AUTH=(--key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER")
  else
    die "notary auth missing: pass --notary-profile <name>, or set TABRIPPLE_NOTARY_KEY + TABRIPPLE_NOTARY_KEY_ID + TABRIPPLE_NOTARY_ISSUER (or use --skip-notarize)"
  fi
  xcrun notarytool history "${NOTARY_AUTH[@]}" >/dev/null 2>&1 || die "notary credentials are not usable"
  if [ -n "${TABRIPPLE_SIGN_IDENTITY:-}" ]; then DMG_ID="$TABRIPPLE_SIGN_IDENTITY"; else
    DMG_ID="$(security find-identity -v -p codesigning | sed -n 's/^.*"\(Developer ID Application: .*\)".*$/\1/p' | sort -u)"
  fi
  [ -n "$DMG_ID" ] && [ "$(printf '%s\n' "$DMG_ID" | wc -l | tr -d ' ')" = 1 ] && [ "$DMG_ID" != - ] \
    || die 'need exactly one Developer ID Application identity: set TABRIPPLE_SIGN_IDENTITY to choose'
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/tabripple-release.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
notarize() { # $1=file to submit
  xcrun notarytool submit "$1" "${NOTARY_AUTH[@]}" --wait
}

# 2) build and validate alpha bundle metadata
[ "$SKIP_BUILD" = 1 ] || "$DESKTOP/app/build.sh" --release --public-alpha
[ -d "$APP" ] || die "bundle not found: $APP"
PLIST="$APP/Contents/Info.plist"
ALPHA_FLAG="$(/usr/libexec/PlistBuddy -c 'Print :TabRipplePublicAlpha' "$PLIST" 2>/dev/null || true)"
[ "$ALPHA_FLAG" = "true" ] || die "refusing to package $APP: Info.plist missing TabRipplePublicAlpha=true (rebuild with build.sh --release --public-alpha)"
ACTUAL_VER="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$PLIST" 2>/dev/null || true)"
[ "$ACTUAL_VER" = "$SHORT_VERSION" ] || die "version mismatch in $APP: expected $SHORT_VERSION, got '$ACTUAL_VER'"
for req in LICENSE NOTICE THIRD_PARTY_NOTICES.md CEF-LICENSE.txt CREDITS.html SKILL.md; do
  [ -f "$APP/Contents/Resources/$req" ] || die "missing required bundle resource: Contents/Resources/$req"
done
if [ "$SKIP_NOTARIZE" = 0 ]; then
  APP_SIGN_INFO="$(codesign -dvv "$APP" 2>&1)"
  [[ "$APP_SIGN_INFO" == *"Authority=$DMG_ID"* ]] || die "$APP is not signed with expected identity '$DMG_ID'"
fi

# 3) notarize and staple the app
if [ "$SKIP_NOTARIZE" = 0 ]; then
  ditto -c -k --keepParent "$APP" "$WORK/app.zip"
  notarize "$WORK/app.zip"
  xcrun stapler staple "$APP"
  xcrun stapler validate "$APP"
fi

# 4) dmg: stage and verify inside temp dir before promoting to $OUT_DIR
mkdir -p "$OUT_DIR" "$WORK/stage"
ditto "$APP" "$WORK/stage/$APP_NAME.app"
ln -s /Applications "$WORK/stage/Applications"
STAGED_DMG="$WORK/$(basename "$DMG")"
hdiutil create -volname "TabRipple Desktop $VERSION" -srcfolder "$WORK/stage" -fs HFS+ -format UDZO -ov "$STAGED_DMG"

# 5) 6) sign, notarize and staple the staged dmg
if [ "$SKIP_NOTARIZE" = 0 ]; then
  codesign --force --sign "$DMG_ID" --timestamp "$STAGED_DMG"
  notarize "$STAGED_DMG"
  xcrun stapler staple "$STAGED_DMG"
  xcrun stapler validate "$STAGED_DMG"
fi

# 7) Gatekeeper checks, then promote atomically with matching checksum
if [ "$SKIP_NOTARIZE" = 0 ]; then
  spctl -a -t exec -vv "$APP"
  spctl -a -t open --context context:primary-signature -vv "$STAGED_DMG"
else
  echo "Skipped notarization: $DMG is for local testing only and Gatekeeper will reject it."
fi
( cd "$WORK" && shasum -a 256 "$(basename "$DMG")" > "$(basename "$DMG").sha256" )
mv -f "$STAGED_DMG" "$DMG"
mv -f "$WORK/$(basename "$DMG").sha256" "$DMG.sha256"
echo "Done: $DMG"
cat "$DMG.sha256"
