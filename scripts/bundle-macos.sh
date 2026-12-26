#!/bin/sh
# Build the macOS .app bundle (LARPlayer), so Finder and the Dock launch it like an app
# instead of opening Terminal for a bare Unix executable.
#
# Usage:
#   scripts/bundle-macos.sh                 normal bundle
#   scripts/bundle-macos.sh --dev-secrets   testing bundle that uses dev-secrets.json
set -eu
cd "$(dirname "$0")/.."

version=$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)
test -n "$version"
cargo build --release --locked --bin LARPlayer
# Every library's licence travels with the program. Without the right cargo-about on PATH, it is
# built once, in target/tools.
about=cargo-about
if [ -z "$(command -v "$about" 2>/dev/null || true)" ] || [ "$("$about" --version 2>/dev/null)" != "cargo-about 0.9.3" ]; then
    if [ -x "target/tools/bin/cargo-about" ] && [ "$(target/tools/bin/cargo-about --version 2>/dev/null)" = "cargo-about 0.9.3" ]; then
        about=target/tools/bin/cargo-about
    else
        cargo install cargo-about --version 0.9.3 --features cli --locked --root target/tools
        about=target/tools/bin/cargo-about
    fi
fi

app="target/release/LARPlayer.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
mkdir -p "$app/Contents/Resources"
cp target/release/LARPlayer "$app/Contents/MacOS/LARPlayer"
cp assets/larplayer.icns "$app/Contents/Resources/larplayer.icns"
cp COPYING NOTICE "$app/Contents/Resources/"
cp assets/fonts/OFL.txt "$app/Contents/Resources/LibreFranklin-OFL.txt"
"$about" generate --locked --fail \
    -o "$app/Contents/Resources/THIRD-PARTY-LICENSES.txt" about.hbs

env_block=""
if [ "${1:-}" = "--dev-secrets" ]; then
    env_block='    <key>LSEnvironment</key>
    <dict>
        <key>LARPLAYER_DEV_SECRETS</key>
        <string>1</string>
    </dict>'
fi

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>LARPlayer</string>
    <key>CFBundleDisplayName</key><string>LARPlayer</string>
    <key>CFBundleIdentifier</key><string>dev.larplayer.player</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleExecutable</key><string>LARPlayer</string>
    <key>CFBundleIconFile</key><string>larplayer</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
$env_block
</dict>
</plist>
EOF

codesign --force --sign - "$app" >/dev/null 2>&1 || true
echo "Built $app"
