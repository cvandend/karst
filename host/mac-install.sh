#!/bin/bash
# Installs Karst on this Mac for the person who runs it: the app in ~/Applications, signed so
# that macOS keeps its permissions from one build to the next, and started at every sign-in.
# Run it from the host folder after `cargo build --release`, or from an unpacked package, where
# the two programs lie next to this script. It needs no administrator.
# The first time, say where your Karst Relay is:  bash mac-install.sh wss://your-relay.example
set -euo pipefail
cd "$(dirname "$0")"

APP="$HOME/Applications/Karst.app"
DATA="$HOME/Library/Application Support/Karst"
ID="net.getkarst.app"
AGENT="$HOME/Library/LaunchAgents/$ID.plist"
KEYCHAIN="$DATA/signing.keychain-db"
PASS_FILE="$DATA/signing.pass"
NAME="Karst Local Signing"
BIN=target/release
[ -x "$BIN/karstd" ] || BIN=.
chmod +x "$BIN/karstd" "$BIN/karst"
VERSION="$("$BIN/karstd" version | awk '{print $2}')"

mkdir -p "$DATA/logs" "$HOME/Library/LaunchAgents"
chmod 700 "$DATA"

# A signature of our own, made once and kept on this Mac. macOS ties its permissions to it, so
# a new build of Karst is still the Karst that was allowed.
if [ ! -f "$KEYCHAIN" ] || ! security find-certificate -c "$NAME" "$KEYCHAIN" >/dev/null 2>&1; then
  umask 077
  PASS="$(openssl rand -hex 24)"
  printf '%s' "$PASS" > "$PASS_FILE"
  TMP="$(mktemp -d)"
  cat > "$TMP/req.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $NAME
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CNF
  openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$TMP/req.cnf" -keyout "$TMP/key.pem" -out "$TMP/cert.pem" 2>/dev/null
  openssl pkcs12 -export -inkey "$TMP/key.pem" -in "$TMP/cert.pem" -name "$NAME" -out "$TMP/id.p12" -passout "pass:$PASS" 2>/dev/null
  rm -f "$KEYCHAIN"
  security create-keychain -p "$PASS" "$KEYCHAIN"
  security set-keychain-settings "$KEYCHAIN"
  security unlock-keychain -p "$PASS" "$KEYCHAIN"
  security import "$TMP/id.p12" -k "$KEYCHAIN" -P "$PASS" -T /usr/bin/codesign >/dev/null
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$PASS" "$KEYCHAIN" >/dev/null
  rm -rf "$TMP"
  echo "made the signature \"$NAME\""
fi
security unlock-keychain -p "$(cat "$PASS_FILE")" "$KEYCHAIN"
# codesign only finds a keychain that is on the list of this person's keychains.
if ! security list-keychains -d user | grep -q "signing.keychain-db"; then
  security list-keychains -d user | sed 's/^ *"//; s/"$//' | { cat; echo "$KEYCHAIN"; } | tr '\n' '\0' | xargs -0 security list-keychains -d user -s
fi

launchctl bootout "gui/$(id -u)/$ID" 2>/dev/null || true
# An install under an earlier identifier: its agent starts the same program, so it goes. macOS
# asks for Screen Recording and Accessibility again, because it knew Karst by that identifier.
for old in "$HOME/Library/LaunchAgents/"*.plist; do
  [ -f "$old" ] && [ "$old" != "$AGENT" ] && grep -q "$APP/Contents/MacOS/karstd" "$old" || continue
  launchctl bootout "gui/$(id -u)/$(basename "$old" .plist)" 2>/dev/null || true
  rm -f "$old"
  echo "removed the earlier start entry $(basename "$old")"
done

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN/karstd" "$APP/Contents/MacOS/karstd"
cp "$BIN/karst" "$APP/Contents/MacOS/karst"
for icon in mac/Karst.icns Karst.icns; do
  if [ -f "$icon" ]; then cp "$icon" "$APP/Contents/Resources/Karst.icns"; break; fi
done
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
</dict></plist>
PLIST
codesign --force --sign "$NAME" --keychain "$KEYCHAIN" --identifier "$ID.cli" "$APP/Contents/MacOS/karst"
codesign --force --sign "$NAME" --keychain "$KEYCHAIN" --identifier "$ID" "$APP"
codesign --verify --strict "$APP" && echo "signed: $(codesign -d -r- "$APP" 2>&1 | grep designated | cut -c1-110)"

cat > "$AGENT" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$ID</string>
  <key>ProgramArguments</key><array><string>$APP/Contents/MacOS/karstd</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>AbandonProcessGroup</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>StandardOutPath</key><string>$DATA/logs/karstd.log</string>
  <key>StandardErrorPath</key><string>$DATA/logs/karstd.log</string>
</dict></plist>
PLIST
# What is installed by hand counts as newer than every release so far.
printf '{"n":%s,"v":"%s","by":"hand"}' "$(date +%s)" "$VERSION" > "$DATA/release.json"
rm -f "$DATA/update-pending.json"
# The relay is set before Karst starts, so it goes straight there.
if [ -n "${1:-}" ]; then "$APP/Contents/MacOS/karst" relay "$1"; fi
launchctl bootstrap "gui/$(id -u)" "$AGENT"
echo "Karst $VERSION is installed and started. Its log: $DATA/logs/karstd.log"
