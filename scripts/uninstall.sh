#!/usr/bin/env bash
set -euo pipefail

LABEL="com.stefanpenner.command-space"
APP_DST="/Applications/CommandSpace.app"
PLIST_PATH="$HOME/Library/LaunchAgents/$LABEL.plist"
UID_NUM="$(id -u)"

launchctl bootout "gui/$UID_NUM/$LABEL" 2>/dev/null || true
rm -f "$PLIST_PATH"
rm -rf "$APP_DST"

echo "Uninstalled $LABEL and removed $APP_DST"
