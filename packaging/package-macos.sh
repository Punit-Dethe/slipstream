#!/bin/sh
set -eu

if [ "$(uname -s)" != Darwin ]; then
    echo "Build the Slipstream app bundle on macOS." >&2
    exit 1
fi

cd "$(dirname "$0")/.."
target_dir=${CARGO_TARGET_DIR:-target}
app=${1:-"$target_dir/Slipstream.app"}
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-12.0}
cargo build --release -p cloudwind-agent --features shelf --bin cloudwind-app
cargo build --release -p cloudwind-desktop
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)

mkdir -p "$app/Contents/MacOS"
cp "$target_dir/release/cloudwind-app" "$target_dir/release/cloudwind-desktop" "$app/Contents/MacOS/"
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
    <key>CFBundleIdentifier</key><string>app.slipstream.agent</string>
    <key>CFBundleName</key><string>Slipstream</string>
    <key>CFBundleDisplayName</key><string>Slipstream</string>
    <key>CFBundleExecutable</key><string>cloudwind-app</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>LSUIElement</key><true/>
    <key>LSEnvironment</key><dict>
        <key>SLINT_DESTROY_WINDOW_ON_HIDE</key><string>1</string>
    </dict>
</dict></plist>
EOF
plutil -lint "$app/Contents/Info.plist"
printf '%s\n' "$app"
