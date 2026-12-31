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
install -Dm644 packaging/app.slipstream.agent.policy "$stage/share/polkit-1/actions/app.slipstream.agent.policy"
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
    # For those who use the firewall ufw: `sudo ufw allow Slipstream`.
    install -Dm644 packaging/slipstream.ufw "$debroot/etc/ufw/applications.d/slipstream"
    printf '/etc/ufw/applications.d/slipstream\n' > "$debroot/DEBIAN/conffiles"
    # The oldest C library our programs start with.
    glibc=$(objdump -T "$stage"/bin/* | sed -n 's/.*GLIBC_\([0-9.]*\).*/\1/p' | sort -Vu | tail -n 1)
    installed_size=$(du -sk "$debroot/usr" | cut -f1)
    cat > "$debroot/DEBIAN/control" <<EOF
Package: slipstream
Version: $version
Architecture: $(dpkg --print-architecture)
Maintainer: Slipstream Contributors <slipstream@localhost>
Installed-Size: $installed_size
Depends: libc6 (>= $glibc), libgcc-s1, libfontconfig1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libx11-xcb1, libxcursor1, libxi6, xdg-utils, ca-certificates
Recommends: xdg-desktop-portal, polkitd | policykit-1
Section: utils
Priority: optional
Description: Slipstream clipboard shelf and LAN transfer
 Clipboard history shelf with local LAN file and text transfer between your PC and phone.
EOF
    # A removed Slipstream does not go on running. An updated one does, until it is started again.
    cat > "$debroot/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
# Only copies that run from this package.
end() {
    for pid in $(pgrep -x "$1" || true); do
        case "$(readlink "/proc/$pid/exe" || true)" in
            /usr/bin/cloudwind-*) kill "$pid" 2>/dev/null || true ;;
        esac
    done
}
if [ "$1" = remove ] && command -v pgrep >/dev/null; then
    end cloudwind-app
    end cloudwind-deskt
    # Give the keyboard shortcuts back to GNOME, for everyone who is logged in.
    for bus in /run/user/*/bus; do
        [ -S "$bus" ] || continue
        uid=$(basename "$(dirname "$bus")")
        user=$(id -nu "$uid" 2>/dev/null) || continue
        home=$(getent passwd "$uid" | cut -d: -f6)
        runuser -u "$user" -- env HOME="$home" XDG_RUNTIME_DIR="/run/user/$uid" \
            DBUS_SESSION_BUS_ADDRESS="unix:path=$bus" \
            timeout 5 /usr/bin/cloudwind shortcut none >/dev/null 2>&1 || true
    done
fi
EOF
    # The window of the version before would stay in front of the new one. (Its X does nothing on
    # Wayland in 0.2.0.) It has nothing to lose. The names of programs are cut to 15 letters.
    cat > "$debroot/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = configure ] && [ -n "$2" ] && command -v pgrep >/dev/null; then
    for pid in $(pgrep -x cloudwind-deskt || true); do
        case "$(readlink "/proc/$pid/exe" || true)" in
            /usr/bin/cloudwind-*) kill "$pid" 2>/dev/null || true ;;
        esac
    done
fi
EOF
    chmod 755 "$debroot/DEBIAN/prerm" "$debroot/DEBIAN/postinst"
    dpkg-deb --root-owner-group --build "$debroot" "$dist/$name.deb"
    printf '%s\n' "$dist/$name.deb"
fi
