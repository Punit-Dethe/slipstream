#!/bin/sh
set -eu

if [ "$(uname -s)" != Linux ]; then
    echo "Build the Slipstream Linux packages on Linux." >&2
    exit 1
fi

cd "$(dirname "$0")/.."
target_dir=${CARGO_TARGET_DIR:-target}
dist=${1:-dist}
cargo build --locked --release -p cloudwind-agent --features shelf
cargo build --locked --release -p cloudwind-desktop
version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
arch=$(uname -m)
name="slipstream-$version-linux-$arch"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stage="$work/$name"

install -Dm755 "$target_dir/release/cloudwind" "$stage/bin/cloudwind"
install -Dm755 "$target_dir/release/cloudwind-app" "$stage/bin/cloudwind-app"
install -Dm755 "$target_dir/release/cloudwind-desktop" "$stage/bin/cloudwind-desktop"
install -Dm644 packaging/app.slipstream.agent.desktop "$stage/share/applications/app.slipstream.agent.desktop"
install -Dm644 assets/brand/slipstream-icon-1024.png "$stage/share/icons/hicolor/1024x1024/apps/app.slipstream.agent.png"
install -Dm644 assets/brand/slipstream-icon-64.png "$stage/share/icons/hicolor/64x64/apps/app.slipstream.agent.png"
mkdir -p "$dist"
tar -czf "$dist/$name.tar.gz" -C "$work" "$name"
printf '%s\n' "$dist/$name.tar.gz"

if command -v dpkg-deb >/dev/null && command -v dpkg >/dev/null; then
    debroot="$work/deb"
    mkdir -p "$debroot/usr" "$debroot/DEBIAN"
    cp -R "$stage/." "$debroot/usr/"
    cat > "$debroot/DEBIAN/control" <<EOF
Package: slipstream
Version: $version
Architecture: $(dpkg --print-architecture)
Maintainer: Slipstream contributors
Depends: libc6, libfontconfig1, libfreetype6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-cursor0, libx11-6, libx11-xcb1, libxcursor1, libxrandr2, libxi6, libxcb-shape0, libxcb-xfixes0, xdg-utils
Section: utils
Priority: optional
Description: Slipstream clipboard shelf and LAN transfer
EOF
    dpkg-deb --root-owner-group --build "$debroot" "$dist/$name.deb"
fi
