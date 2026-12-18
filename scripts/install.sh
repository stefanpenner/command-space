#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
LABEL="com.stefanpenner.command-space"
APP_DST="/Applications/CommandSpace.app"
PLIST_DIR="$HOME/Library/LaunchAgents"
PLIST_PATH="$PLIST_DIR/$LABEL.plist"
LOG_PATH="$HOME/Library/Logs/command-space.log"
HOTKEY="${1:-cmd+space}"
UID_NUM="$(id -u)"

SPARKLE_VERSION="${SPARKLE_VERSION:-2.7.0}"
BUNDLE_ARGS=(--fetch-sparkle --sparkle-version "$SPARKLE_VERSION")
GEN_KEYS="$ROOT_DIR/.cache/sparkle/Sparkle-$SPARKLE_VERSION/bin/generate_keys"
if [[ -z "${SPARKLE_PUBLIC_ED_KEY:-}" && -x "$GEN_KEYS" ]]; then
    if PUB_KEY_RAW="$("$GEN_KEYS" -p 2>/dev/null)"; then
        PUB_KEY="$(printf '%s' "$PUB_KEY_RAW" | tr -d '[:space:]')"
        if [[ -n "$PUB_KEY" && "$PUB_KEY" != ERROR* ]]; then
            BUNDLE_ARGS+=(--ed-key "$PUB_KEY")
        fi
    fi
fi
"$ROOT_DIR/scripts/bundle.sh" "${BUNDLE_ARGS[@]}"

# Stop existing LaunchAgent if loaded
launchctl bootout "gui/$UID_NUM/$LABEL" 2>/dev/null || true

# Install app bundle into /Applications
rm -rf "$APP_DST"
cp -R "$ROOT_DIR/dist/CommandSpace.app" "$APP_DST"

mkdir -p "$PLIST_DIR" "$HOME/Library/Logs"

cat > "$PLIST_PATH" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$LABEL</string>
    <key>ProgramArguments</key>
    <array>
        <string>$APP_DST/Contents/MacOS/command-space</string>
        <string>--hotkey</string>
        <string>$HOTKEY</string>
    </array>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>$LOG_PATH</string>
    <key>StandardErrorPath</key>
    <string>$LOG_PATH</string>
</dict>
</plist>
EOF

: > "$LOG_PATH"
launchctl bootstrap "gui/$UID_NUM" "$PLIST_PATH"
sleep 0.4

echo "Installed: $APP_DST"
echo "LaunchAgent: $PLIST_PATH (hotkey: $HOTKEY)"
echo "Log:"
cat "$LOG_PATH" || true
