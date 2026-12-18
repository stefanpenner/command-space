#!/usr/bin/env bash
set -euo pipefail

# Build and package CommandSpace.app (optionally with embedded Sparkle 2, .zip, and .dmg).
#
# Usage:
#   scripts/bundle.sh [OPTIONS]
#
# Options:
#   --fetch-sparkle             Download & embed Sparkle 2 framework (cached in .cache/sparkle/)
#   --sparkle <path>            Embed an existing local Sparkle.framework
#   --sparkle-version <ver>     Sparkle release version (default: 2.7.0)
#   --version <semver>          CFBundleShortVersionString (default: Cargo.toml version)
#   --build-number <int>        CFBundleVersion (default: git commit count, or 1)
#   --feed-url <https://...>    Sparkle SUFeedURL (default: GitHub latest release appcast.xml)
#   --ed-key <base64>           Sparkle SUPublicEDKey (or env SPARKLE_PUBLIC_ED_KEY)
#   --sign <identity>           codesign identity (default: auto-detected Developer ID, else "-" ad-hoc; or env CODESIGN_IDENTITY)
#   --zip                       Also create dist/CommandSpace-<version>.zip (for Sparkle updates)
#   --dmg                       Also create dist/CommandSpace-<version>.dmg (drag-to-Applications)
#   -h, --help                  Show this help

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="CommandSpace.app"
DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/$APP_NAME"
BIN_PATH="$APP_DIR/Contents/MacOS/command-space"

DEFAULT_VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT_DIR/Cargo.toml" | head -n1)"
APP_VERSION="${APP_VERSION:-${DEFAULT_VERSION:-0.1.0}}"
DEFAULT_BUILD_NUMBER="$(git -C "$ROOT_DIR" rev-list --count HEAD 2>/dev/null || echo 1)"
BUILD_NUMBER="${BUILD_NUMBER:-${DEFAULT_BUILD_NUMBER:-1}}"
SPARKLE_VERSION="${SPARKLE_VERSION:-2.7.0}"
FETCH_SPARKLE=0
SPARKLE_FRAMEWORK="${SPARKLE_FRAMEWORK:-}"
FEED_URL="${SPARKLE_FEED_URL:-https://github.com/stefanpenner/command-space/releases/latest/download/appcast.xml}"
ED_KEY="${SPARKLE_PUBLIC_ED_KEY:-}"
SIGN_IDENTITY="${CODESIGN_IDENTITY:-}"
MAKE_ZIP=0
MAKE_DMG=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --fetch-sparkle) FETCH_SPARKLE=1; shift ;;
        --sparkle) SPARKLE_FRAMEWORK="$2"; shift 2 ;;
        --sparkle-version) SPARKLE_VERSION="$2"; shift 2 ;;
        --version) APP_VERSION="$2"; shift 2 ;;
        --build-number) BUILD_NUMBER="$2"; shift 2 ;;
        --feed-url) FEED_URL="$2"; shift 2 ;;
        --ed-key) ED_KEY="$2"; shift 2 ;;
        --sign) SIGN_IDENTITY="$2"; shift 2 ;;
        --zip) MAKE_ZIP=1; shift ;;
        --dmg) MAKE_DMG=1; shift ;;
        -h|--help)
            sed -n '4,21p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "error: unknown option '$1'" >&2
            exit 2
            ;;
    esac
done

if [[ -z "$SIGN_IDENTITY" ]]; then
    SIGN_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null \
        | sed -n 's/.*"\(Developer ID Application: [^"]*\)".*/\1/p' \
        | head -n1 || true)"
    if [[ -z "$SIGN_IDENTITY" ]]; then
        SIGN_IDENTITY="-"
    fi
fi

if [[ "$FETCH_SPARKLE" -eq 1 && -z "$SPARKLE_FRAMEWORK" ]]; then
    SPARKLE_CACHE="$ROOT_DIR/.cache/sparkle/Sparkle-$SPARKLE_VERSION"
    if [[ ! -d "$SPARKLE_CACHE/Sparkle.framework" ]]; then
        echo "Fetching Sparkle $SPARKLE_VERSION into $SPARKLE_CACHE..."
        mkdir -p "$SPARKLE_CACHE"
        SPARKLE_TAR="$SPARKLE_CACHE/Sparkle-$SPARKLE_VERSION.tar.xz"
        curl -fL "https://github.com/sparkle-project/Sparkle/releases/download/${SPARKLE_VERSION}/Sparkle-${SPARKLE_VERSION}.tar.xz" \
            -o "$SPARKLE_TAR"
        tar -xJf "$SPARKLE_TAR" -C "$SPARKLE_CACHE"
        rm -f "$SPARKLE_TAR"
    fi
    SPARKLE_FRAMEWORK="$SPARKLE_CACHE/Sparkle.framework"
fi

if [[ -n "$SPARKLE_FRAMEWORK" && ! -d "$SPARKLE_FRAMEWORK" ]]; then
    echo "error: Sparkle.framework not found at $SPARKLE_FRAMEWORK" >&2
    exit 1
fi

echo "Building release binary..."
MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-27.0}" \
    cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"

TARGET_DIR="$(cargo metadata --manifest-path "$ROOT_DIR/Cargo.toml" --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
BUILT_BIN="$TARGET_DIR/release/command-space"

rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BUILT_BIN" "$BIN_PATH"
chmod +x "$BIN_PATH"

if [[ -n "$SPARKLE_FRAMEWORK" ]]; then
    echo "Embedding Sparkle.framework..."
    mkdir -p "$APP_DIR/Contents/Frameworks"
    cp -R "$SPARKLE_FRAMEWORK" "$APP_DIR/Contents/Frameworks/Sparkle.framework"
    if ! otool -l "$BIN_PATH" | grep -q "@executable_path/../Frameworks"; then
        install_name_tool -add_rpath "@executable_path/../Frameworks" "$BIN_PATH"
    fi
fi

if [[ -f "$ROOT_DIR/assets/AppIcon.icns" ]]; then
    cp "$ROOT_DIR/assets/AppIcon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
fi

printf 'APPL????' > "$APP_DIR/Contents/PkgInfo"

if [[ -n "$ED_KEY" ]]; then
    SPARKLE_PLIST_BLOCK=$(cat <<PLIST
    <key>SUFeedURL</key>
    <string>${FEED_URL}</string>
    <key>SUPublicEDKey</key>
    <string>${ED_KEY}</string>
    <key>SUEnableAutomaticChecks</key>
    <true/>
    <key>SUScheduledCheckInterval</key>
    <integer>86400</integer>
PLIST
)
else
    SPARKLE_PLIST_BLOCK=$(cat <<PLIST
    <key>SUFeedURL</key>
    <string>${FEED_URL}</string>
    <key>SUPublicEDKey</key>
    <string>COMMAND_SPACE_SPARKLE_PUBLIC_ED_KEY_PLACEHOLDER</string>
    <key>SUEnableAutomaticChecks</key>
    <false/>
    <key>SUScheduledCheckInterval</key>
    <integer>86400</integer>
PLIST
)
fi

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>CommandSpace</string>
    <key>CFBundleExecutable</key>
    <string>command-space</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>com.stefanpenner.command-space</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>CommandSpace</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${APP_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${BUILD_NUMBER}</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.productivity</string>
    <key>LSMinimumSystemVersion</key>
    <string>27.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
${SPARKLE_PLIST_BLOCK}
</dict>
</plist>
EOF

plutil -lint "$APP_DIR/Contents/Info.plist" >/dev/null

# Inside-out code signing (required by Sparkle 2 XPC services and macOS Gatekeeper).
SIGN_ARGS=(--force --sign "$SIGN_IDENTITY")
if [[ "$SIGN_IDENTITY" != "-" ]]; then
    SIGN_ARGS+=(--options runtime --timestamp)
fi

sign_if_exists() {
    if [[ -e "$1" ]]; then
        codesign "${SIGN_ARGS[@]}" "$1"
    fi
}

if [[ -d "$APP_DIR/Contents/Frameworks/Sparkle.framework" ]]; then
    SP_VER="$APP_DIR/Contents/Frameworks/Sparkle.framework/Versions/B"
    sign_if_exists "$SP_VER/XPCServices/Installer.xpc"
    sign_if_exists "$SP_VER/XPCServices/Downloader.xpc"
    sign_if_exists "$SP_VER/Updater.app"
    sign_if_exists "$SP_VER/Autoupdate"
    sign_if_exists "$APP_DIR/Contents/Frameworks/Sparkle.framework"
fi
sign_if_exists "$BIN_PATH"
codesign "${SIGN_ARGS[@]}" "$APP_DIR"
codesign --verify --strict --deep "$APP_DIR"

echo "Built $APP_DIR (v${APP_VERSION}, build ${BUILD_NUMBER})"
echo "Binary size: $(du -h "$BIN_PATH" | awk '{print $1}')"
if [[ "$SIGN_IDENTITY" == "-" ]]; then
    echo "Code signing: ad-hoc (-)"
else
    echo "Code signing: $SIGN_IDENTITY"
fi
if [[ -n "$SPARKLE_FRAMEWORK" && -n "$ED_KEY" ]]; then
    echo "Sparkle 2: LIVE (feed=$FEED_URL)"
elif [[ -n "$SPARKLE_FRAMEWORK" ]]; then
    echo "Sparkle 2: embedded (pass --ed-key <PUBKEY> to enable live updates)"
else
    echo "Sparkle 2: dormant (pass --fetch-sparkle to embed Sparkle.framework)"
fi

if [[ "$MAKE_ZIP" -eq 1 ]]; then
    ZIP_PATH="$DIST_DIR/CommandSpace-${APP_VERSION}.zip"
    rm -f "$ZIP_PATH"
    ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" "$ZIP_PATH"
    echo "Created $ZIP_PATH"
fi

if [[ "$MAKE_DMG" -eq 1 ]]; then
    DMG_PATH="$DIST_DIR/CommandSpace-${APP_VERSION}.dmg"
    STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/commandspace-dmg.XXXXXX")"
    trap 'rm -rf "$STAGE_DIR"' EXIT
    cp -R "$APP_DIR" "$STAGE_DIR/$APP_NAME"
    ln -s /Applications "$STAGE_DIR/Applications"
    rm -f "$DMG_PATH"
    diskutil image create from --format UDZO --volumeName "CommandSpace" "$STAGE_DIR" "$DMG_PATH" >/dev/null
    echo "Created $DMG_PATH"
fi
