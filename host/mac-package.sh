#!/bin/bash
# Makes Karst.dmg and the files of a Mac release from the programs built here.
#
#   ./mac-package.sh OUT [--relay wss://relay.example] [--sign "Developer ID Application: …"]
#                        [--notary PROFILE] [--no-notary]
#
# OUT/Karst.app      the app, signed (hardened runtime, timestamp)
# OUT/Karst.dmg      the app beside a link to Applications; signed, notarized and stapled
# OUT/release/       karstd, karst, Info.plist, CodeResources, Karst.icns as they are in the
#                    app: what `karst release make OUT macos-arm64 OUT/release` signs
#
# The app keeps this signature for good: an update brings these five files from one signed
# app and puts them in place unchanged (see src/bin/karstd/mac/update.rs). Opened for the
# first time, the app sets itself up (src/bin/karstd/mac/setup.rs); --relay names the relay
# it then uses.
#
# --sign    the signing identity; default: the one "Developer ID Application" in the keychain.
# --notary  a notarytool keychain profile (xcrun notarytool store-credentials). Without it an
#           App Store Connect API key is used: ~/.appstoreconnect/karst.env with KEY_ID=… and
#           ISSUER_ID=…, and the key in ~/.appstoreconnect/private_keys/AuthKey_<KEY_ID>.p8.
#           --no-notary leaves the image as it is, for trying things out: macOS will not
#           open it on another Mac.
set -euo pipefail
cd "$(dirname "$0")"

OUT="${1:?mac-package.sh OUT [--relay URL] [--sign IDENTITY] [--notary PROFILE] [--no-notary]}"
shift
RELAY=""
SIGN=""
NOTARY=""
NOTARIZE=1
while [ $# -gt 0 ]; do
  case "$1" in
    --relay) RELAY="$2"; shift 2 ;;
    --sign) SIGN="$2"; shift 2 ;;
    --notary) NOTARY="$2"; shift 2 ;;
    --no-notary) NOTARIZE=""; shift ;;
    *) echo "unknown: $1" >&2; exit 2 ;;
  esac
done

ID="net.getkarst.app"
BIN=target/release
[ -x "$BIN/karstd" ] || BIN=.
VERSION="$("$BIN/karstd" version | awk '{print $2}')"
if [ -z "$SIGN" ]; then
  SIGN="$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' | head -1)"
  [ -n "$SIGN" ] || { echo "no \"Developer ID Application\" certificate in the keychain; name one with --sign" >&2; exit 1; }
fi

APP="$OUT/Karst.app"
rm -rf "$APP" "$OUT/release" "$OUT/dmg" "$OUT/Karst.dmg"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$OUT/release"
cp "$BIN/karstd" "$BIN/karst" "$APP/Contents/MacOS/"
chmod 755 "$APP/Contents/MacOS/karstd" "$APP/Contents/MacOS/karst"
for icon in mac/Karst.icns Karst.icns; do
  if [ -f "$icon" ]; then cp "$icon" "$APP/Contents/Resources/Karst.icns"; break; fi
done
# KarstSigned: this app keeps the signature it is shipped with. KarstRelay: the relay its
# first start sets, when the Mac has none yet.
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>$ID</string>
  <key>CFBundleName</key><string>Karst</string>
  <key>CFBundleDisplayName</key><string>Karst</string>
  <key>CFBundleExecutable</key><string>karstd</string>
  <key>CFBundleIconFile</key><string>Karst</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>KarstSigned</key><string>1</string>
  <key>KarstRelay</key><string>$RELAY</string>
</dict></plist>
PLIST

codesign --force --options runtime --timestamp --sign "$SIGN" --identifier "$ID.cli" "$APP/Contents/MacOS/karst"
codesign --force --options runtime --timestamp --sign "$SIGN" --identifier "$ID" "$APP"
codesign --verify --strict --deep "$APP"
echo "signed: $(codesign -d -r- "$APP" 2>&1 | grep designated | cut -c1-120)"

cp "$APP/Contents/MacOS/karstd" "$APP/Contents/MacOS/karst" "$APP/Contents/Info.plist" \
   "$APP/Contents/_CodeSignature/CodeResources" "$APP/Contents/Resources/Karst.icns" "$OUT/release/"

mkdir -p "$OUT/dmg"
cp -R "$APP" "$OUT/dmg/"
ln -s /Applications "$OUT/dmg/Applications"
hdiutil create -quiet -volname "Karst" -srcfolder "$OUT/dmg" -fs HFS+ -format UDZO -ov "$OUT/Karst.dmg"
rm -rf "$OUT/dmg"
codesign --force --timestamp --sign "$SIGN" "$OUT/Karst.dmg"

if [ -n "$NOTARIZE" ]; then
  if [ -n "$NOTARY" ]; then
    xcrun notarytool submit "$OUT/Karst.dmg" --keychain-profile "$NOTARY" --wait
  else
    ENV="$HOME/.appstoreconnect/karst.env"
    [ -f "$ENV" ] || { echo "no notary profile given and no $ENV" >&2; exit 1; }
    . "$ENV"
    xcrun notarytool submit "$OUT/Karst.dmg" --key "$HOME/.appstoreconnect/private_keys/AuthKey_$KEY_ID.p8" --key-id "$KEY_ID" --issuer "$ISSUER_ID" --wait
  fi
  xcrun stapler staple "$OUT/Karst.dmg"
  spctl --assess --type open --context context:primary-signature -v "$OUT/Karst.dmg"
else
  echo "not notarized: this image opens on this Mac only"
fi
echo "Karst $VERSION: $OUT/Karst.dmg, and the release files in $OUT/release"
