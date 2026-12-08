#!/bin/sh
# Renders packaging/arch/PKGBUILD.in for one release from that release's SHA256SUMS.txt, so the
# PKGBUILD pins the same digests the release publishes.
#
#   packaging/arch/render-pkgbuild.sh <version> <SHA256SUMS.txt> > PKGBUILD
#
# DEB_MAINTAINER (`Name <email>`) is required; it is the PKGBUILD's `# Maintainer:` line too.

set -eu

[ "$#" -eq 2 ] || { echo "usage: $0 <version> <SHA256SUMS.txt>" >&2; exit 2; }
version=$1
sums=$2
: "${DEB_MAINTAINER:?set DEB_MAINTAINER to the package maintainer, as Name <email>}"

case $version in
    '' | *[!0-9A-Za-z.+]*) echo "\`$version\` is not a pkgver (no hyphens), such as 0.1.0" >&2; exit 2 ;;
esac

# One 64-hex digest for exactly the named file, or a refusal.
sum_of() {
    found=$(tr -d '\r' <"$sums" | awk -v name="$1" '
        { file = $2; sub(/^\*/, "", file) }
        NF == 2 && file == name && $1 ~ /^[0-9A-Fa-f]+$/ && length($1) == 64 { print tolower($1) }')
    [ "$(printf '%s' "$found" | awk 'END { print NR }')" = "1" ] ||
        { echo "$sums lists $1 not exactly once" >&2; exit 1; }
    printf '%s' "$found"
}

rules=$(sum_of 70-passportsim.rules)
x86_64=$(sum_of "passportsim-$version-linux-x86_64.tar.gz")
aarch64=$(sum_of "passportsim-$version-linux-aarch64.tar.gz")

# `|` cannot occur in a digest or a version; a maintainer containing it is refused.
case $DEB_MAINTAINER in *'|'* | *'\'* | *'&'*) echo "DEB_MAINTAINER contains | \\ or &" >&2; exit 2 ;; esac

sed -e "s|@MAINTAINER@|$DEB_MAINTAINER|" \
    -e "s|@VERSION@|$version|" \
    -e "s|@SHA256_RULES@|$rules|" \
    -e "s|@SHA256_X86_64@|$x86_64|" \
    -e "s|@SHA256_AARCH64@|$aarch64|" \
    "$(dirname "$0")/PKGBUILD.in"
