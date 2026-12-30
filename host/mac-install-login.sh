#!/bin/bash
# Lets Karst serve this Mac's sign-in screen: after a restart, before anyone has signed in.
# It needs an administrator once:   sudo bash mac-install-login.sh
#
# A copy of Karst.app is put where only the system can change it, and launchd starts it at the
# sign-in screen. It is the same computer for your phone: it uses the key and the list of
# phones of the person who installed Karst. When that person signs in, their own Karst takes over.
# To take it away again:   sudo bash mac-install-login.sh remove
set -euo pipefail

AGENT="/Library/LaunchAgents/net.getkarst.app.login.plist"
HOME_DIR="/Library/Application Support/Karst"
APP="$HOME_DIR/Karst.app"

if [ "$(id -u)" != "0" ]; then
  echo "Please run this with sudo: sudo bash $0"; exit 1
fi
# An entry under an earlier identifier starts the same copy, so it goes either way.
for old in /Library/LaunchAgents/*.plist; do
  [ -f "$old" ] && [ "$old" != "$AGENT" ] && grep -q "$APP/Contents/MacOS/karstd" "$old" && rm -f "$old"
done
if [ "${1:-}" = "remove" ]; then
  rm -f "$AGENT"; rm -rf "$HOME_DIR"
  echo "Karst no longer serves the sign-in screen."; exit 0
fi

PERSON="${SUDO_USER:-}"
[ -n "$PERSON" ] && [ "$PERSON" != "root" ] || { echo "Please run this with sudo from your own account."; exit 1; }
PERSON_HOME="$(dscl . -read "/Users/$PERSON" NFSHomeDirectory | awk '{print $2}')"
FROM="$PERSON_HOME/Applications/Karst.app"
DATA="$PERSON_HOME/Library/Application Support/Karst"
[ -d "$FROM" ] && [ -f "$DATA/state.json" ] || { echo "Karst is not installed for $PERSON yet. Run mac-install.sh first."; exit 1; }
codesign --verify --strict "$FROM" || { echo "The Karst of $PERSON has no valid signature."; exit 1; }

mkdir -p "$HOME_DIR"
rm -rf "$APP"
ditto "$FROM" "$APP"
chown -R root:wheel "$HOME_DIR"
chmod -R go-w "$HOME_DIR"
codesign --verify --strict "$APP"

cat > "$AGENT" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>net.getkarst.app.login</string>
  <key>ProgramArguments</key><array><string>$APP/Contents/MacOS/karstd</string></array>
  <key>EnvironmentVariables</key><dict>
    <key>KARST_LOGIN</key><string>1</string>
    <key>KARST_DATA</key><string>$DATA</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>LoginWindow</string>
  <key>StandardOutPath</key><string>/Library/Logs/Karst-login.log</string>
  <key>StandardErrorPath</key><string>/Library/Logs/Karst-login.log</string>
</dict></plist>
PLIST
chown root:wheel "$AGENT"
chmod 644 "$AGENT"
plutil -lint "$AGENT" >/dev/null

echo "Done. Karst $("$APP/Contents/MacOS/karstd" version | awk '{print $2}') will serve the sign-in screen from the next restart or sign-out."
echo "Its log: /Library/Logs/Karst-login.log"
