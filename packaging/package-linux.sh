#!/bin/sh
set -eu

if [ "$(uname -s)" != Linux ]; then
    echo "Build the Slipstream Linux packages on Linux." >&2
    exit 1
fi

cd "$(dirname "$0")/.."
. ./packaging/check-release-env.sh
target_dir=${CARGO_TARGET_DIR:-target}
export CARGO_TARGET_DIR="$target_dir"
dist=${1:-dist}
cargo build --locked --release -p cloudwind-agent --features shelf
cargo build --locked --release -p cloudwind-desktop
version=$(sed -n 's/^version = "\([^"]*\)"[[:space:]]*$/\1/p' Cargo.toml | head -n 1)
arch=$(uname -m)
name="slipstream-$version-linux-$arch"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stage="$work/$name"

if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate packaging/app.slipstream.agent.desktop
fi

install -Dm755 "$target_dir/release/cloudwind" "$stage/bin/cloudwind"
install -Dm755 "$target_dir/release/cloudwind-app" "$stage/bin/cloudwind-app"
install -Dm755 "$target_dir/release/cloudwind-desktop" "$stage/bin/cloudwind-desktop"
install -Dm644 THIRD_PARTY_LICENSES.md "$stage/share/doc/slipstream/THIRD_PARTY_LICENSES.md"
install -Dm644 packaging/app.slipstream.agent.desktop "$stage/share/applications/app.slipstream.agent.desktop"
install -Dm644 assets/brand/slipstream-icon-1024.png "$stage/share/icons/hicolor/1024x1024/apps/app.slipstream.agent.png"
install -Dm644 assets/brand/slipstream-icon-64.png "$stage/share/icons/hicolor/64x64/apps/app.slipstream.agent.png"
if command -v convert >/dev/null; then
    for size in 128 256 512; do
        mkdir -p "$stage/share/icons/hicolor/${size}x${size}/apps"
        convert assets/brand/slipstream-icon-1024.png -resize "${size}x${size}" \
            "$stage/share/icons/hicolor/${size}x${size}/apps/app.slipstream.agent.png"
    done
fi
mkdir -p "$dist"
tar -czf "$dist/$name.tar.gz" -C "$work" "$name"
printf '%s\n' "$dist/$name.tar.gz"

if command -v dpkg-deb >/dev/null && command -v dpkg >/dev/null; then
    debroot="$work/deb"
    mkdir -p "$debroot/usr" "$debroot/DEBIAN"
    cp -R "$stage/." "$debroot/usr/"
    installed_size=$(du -sk "$debroot/usr" | cut -f1)
    cat > "$debroot/DEBIAN/control" <<EOF
Package: slipstream
Version: $version
Architecture: $(dpkg --print-architecture)
Maintainer: Slipstream Contributors <slipstream@localhost>
Installed-Size: $installed_size
Depends: libc6, libgcc-s1, libfontconfig1, libfreetype6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-cursor0, libx11-6, libx11-xcb1, libxcursor1, libxrandr2, libxi6, libxcb1, libxcb-shape0, libxcb-xfixes0, xdg-utils, ca-certificates
Recommends: xdg-desktop-portal, libsecret-tools
Section: utils
Priority: optional
Description: Slipstream clipboard shelf and LAN transfer
 Clipboard history shelf with local LAN file and text transfer between your PC and phone.
EOF
    dpkg-deb --root-owner-group --build "$debroot" "$dist/$name.deb"
    printf '%s\n' "$dist/$name.deb"
fi
