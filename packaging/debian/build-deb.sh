#!/bin/sh
# Builds passportsim_<version>_<arch>.deb from an unpacked Linux package directory that
# `cargo xtask package` wrote, with dpkg-deb alone (no debian/ source tree, no cargo-deb).
#
#   packaging/debian/build-deb.sh <package dir> <version> <amd64|arm64> <out dir>
#
# DEB_MAINTAINER (`Name <email>`) is required. The layout is the one the Arch PKGBUILD installs:
#   /usr/lib/passportsim/                   the package tree, binary included
#   /usr/bin/passportsim                    a link to it
#   /usr/lib/udev/rules.d/70-passportsim.rules
#   /usr/share/doc/passportsim/copyright    the project's LICENSE
# Depends names what a default-feature build links: libgcc-s1, and libc6 at the newest GLIBC_2.x
# symbol version the binary references, read from the binary itself (2.34 for the Debian 12 build).

set -eu

[ "$#" -eq 4 ] || { echo "usage: $0 <package dir> <version> <amd64|arm64> <out dir>" >&2; exit 2; }
package=$1
version=$2
arch=$3
out=$4
: "${DEB_MAINTAINER:?set DEB_MAINTAINER to the package maintainer, as Name <email>}"

case $arch in
    amd64 | arm64) ;;
    *) echo "unsupported Debian architecture: $arch" >&2; exit 2 ;;
esac
[ -x "$package/passportsim" ] || { echo "$package has no passportsim binary" >&2; exit 1; }
glibc=$(LC_ALL=C grep -aoE 'GLIBC_2\.[0-9]+' "$package/passportsim" | sort -u -t. -k2,2n | tail -n 1)
[ -n "$glibc" ] || { echo "$package/passportsim references no GLIBC_2.x symbol version" >&2; exit 1; }

here=$(cd "$(dirname "$0")/.." && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/DEBIAN" "$stage/usr/lib" "$stage/usr/bin" \
    "$stage/usr/lib/udev/rules.d" "$stage/usr/share/doc/passportsim"
cp -R "$package" "$stage/usr/lib/passportsim"
ln -s ../lib/passportsim/passportsim "$stage/usr/bin/passportsim"
install -m 0644 "$here/linux/70-passportsim.rules" "$stage/usr/lib/udev/rules.d/"
install -m 0644 "$package/LICENSE" "$stage/usr/share/doc/passportsim/copyright"
chmod 0755 "$stage" "$stage/DEBIAN"
chmod -R u+rwX,go+rX,go-w "$stage/usr"

installed_size=$(du -sk "$stage/usr" | cut -f1)
cat >"$stage/DEBIAN/control" <<EOF
Package: passportsim
Version: $version
Architecture: $arch
Maintainer: $DEB_MAINTAINER
Installed-Size: $installed_size
Depends: libc6 (>= ${glibc#GLIBC_}), libgcc-s1
Section: devel
Priority: optional
Homepage: https://github.com/BlackHole1/passportsim
Description: emulator of the FoloToy AI Passport (ESP32-C3)
 PassportSim runs AI Passport firmware on an emulated ESP32-C3, from the command line, a local
 web page or an MCP agent. Its udev rule lets the logged-in user open a real Passport's USB
 Serial/JTAG port, for esptool or a source build with real-device flashing.
EOF

# udev reads new rules on its own; the trigger applies them to a Passport already plugged in.
for script in postinst postrm; do
    cat >"$stage/DEBIAN/$script" <<'EOF'
#!/bin/sh
set -e
if [ -d /run/udev ] && command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules || true
    udevadm trigger --subsystem-match=tty --action=change || true
fi
EOF
    chmod 0755 "$stage/DEBIAN/$script"
done

mkdir -p "$out"
dpkg-deb --root-owner-group -Zxz --build "$stage" "$out/passportsim_${version}_${arch}.deb"
