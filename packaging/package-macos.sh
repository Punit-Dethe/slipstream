#!/bin/sh
set -eu

if [ "$(uname -s)" != Darwin ]; then
    echo "Build the Slipstream app bundle on macOS." >&2
    exit 1
fi

cd "$(dirname "$0")/.."
. ./packaging/check-release-env.sh
target_dir=${CARGO_TARGET_DIR:-target}
export CARGO_TARGET_DIR="$target_dir"
app=${1:-"$target_dir/Slipstream.app"}
universal=${MACOS_UNIVERSAL:-0}
dmg_out=${MACOS_DMG_OUT:-}
sign_identity=${SIGN_IDENTITY:--}
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-12.0}
version=$(sed -n 's/^version = "\([^"]*\)"[[:space:]]*$/\1/p' Cargo.toml | head -n 1)

work_tmp=$(mktemp -d "${TMPDIR:-/tmp}/slipstream-macos-pkg.XXXXXXXX")
cleanup() {
    rm -rf "$work_tmp"
}
trap cleanup EXIT

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

if [ "$universal" = "1" ]; then
    for arch in aarch64-apple-darwin x86_64-apple-darwin; do
        cargo build --release --locked --target "$arch" -p cloudwind-agent --features shelf --bin cloudwind-app
        cargo build --release --locked --target "$arch" -p cloudwind-desktop
    done
    for bin in cloudwind-app cloudwind-desktop; do
        lipo -create \
            "$target_dir/aarch64-apple-darwin/release/$bin" \
            "$target_dir/x86_64-apple-darwin/release/$bin" \
            -output "$app/Contents/MacOS/$bin"
        chmod 755 "$app/Contents/MacOS/$bin"
    done
else
    cargo build --release --locked -p cloudwind-agent --features shelf --bin cloudwind-app
    cargo build --release --locked -p cloudwind-desktop
    cp "$target_dir/release/cloudwind-app" "$target_dir/release/cloudwind-desktop" "$app/Contents/MacOS/"
    chmod 755 "$app/Contents/MacOS/cloudwind-app" "$app/Contents/MacOS/cloudwind-desktop"
fi

cp THIRD_PARTY_LICENSES.md "$app/Contents/Resources/"

# Generate Slipstream.icns from the master 1024x1024 PNG using macOS built-in sips + iconutil.
icon_src="assets/brand/slipstream-icon-macos-1024.png"
if [ ! -f "$icon_src" ]; then
    echo "Missing app icon source: $icon_src" >&2
    exit 1
fi
iconset="$work_tmp/Slipstream.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z "$size" "$size" "$icon_src" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -z "$double" "$double" "$icon_src" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Slipstream.icns"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
    <key>CFBundleIdentifier</key><string>app.slipstream.agent</string>
    <key>CFBundleName</key><string>Slipstream</string>
    <key>CFBundleDisplayName</key><string>Slipstream</string>
    <key>CFBundleExecutable</key><string>cloudwind-app</string>
    <key>CFBundleIconFile</key><string>Slipstream</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSLocalNetworkUsageDescription</key><string>Slipstream finds your paired devices on your local network to sync the clipboard and transfer files.</string>
    <key>LSEnvironment</key><dict>
        <key>SLINT_DESTROY_WINDOW_ON_HIDE</key><string>1</string>
    </dict>
</dict></plist>
EOF
plutil -lint "$app/Contents/Info.plist" >/dev/null

# Sign the nested desktop executable before signing the outer bundle (default: ad-hoc "-").
if [ "$sign_identity" != "none" ]; then
    codesign --force --sign "$sign_identity" "$app/Contents/MacOS/cloudwind-desktop"
    codesign --force --sign "$sign_identity" "$app"
    codesign --verify --deep --strict "$app"
fi

if [ -n "$dmg_out" ]; then
    mkdir -p "$(dirname "$dmg_out")"
    dmg_stage="$work_tmp/dmg"
    mkdir -p "$dmg_stage"
    cp -R "$app" "$dmg_stage/Slipstream.app"
    ln -s /Applications "$dmg_stage/Applications"
    rm -f "$dmg_out"
    # hdiutil can fail with "Resource busy" while the system still indexes the new files.
    attempt=1
    until hdiutil create -volname "Slipstream" -srcfolder "$dmg_stage" -ov -format UDZO "$dmg_out" >/dev/null; do
        [ "$attempt" -lt 5 ] || exit 1
        attempt=$((attempt + 1))
        sleep 5
    done
    printf '%s\n' "$dmg_out"
fi

printf '%s\n' "$app"
