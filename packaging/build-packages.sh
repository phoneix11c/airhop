#!/bin/sh
# Builds Linux packages from the release binaries:
#
#   cargo build --release
#   packaging/build-packages.sh [rpm|deb|all]      # output goes to target/packaging/
#
# Build on the oldest distribution you want to support: the binaries link against the glibc of
# the machine they were built on, so a package built on a new distribution may not run on an
# older one. Needs `rpmbuild` for the .rpm; the .deb is assembled with ar/tar (no dpkg needed).
set -eu
cd "$(dirname "$0")/.."

what="${1:-all}"
case "$what" in rpm|deb|all) ;; *) echo "usage: $0 [rpm|deb|all]" >&2; exit 1 ;; esac

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[ -n "$version" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }
for b in airhop-daemon airhop airhop-gui; do
    [ -x "target/release/$b" ] || { echo "build first: cargo build --release" >&2; exit 1; }
done

out="$PWD/target/packaging"
rm -rf "$out"
mkdir -p "$out"
L=packaging/linux

build_rpm() {
    command -v rpmbuild >/dev/null 2>&1 || { echo "rpmbuild not found (install rpm-build)" >&2; return 1; }
    # rpm's own tooling breaks on paths with spaces, so build in a plain temporary directory
    top=$(mktemp -d /tmp/airhop-rpm.XXXXXX)
    trap 'rm -rf "$top"' EXIT
    mkdir -p "$top/SOURCES" "$top/BUILD" "$top/RPMS" "$top/SRPMS" "$top/SPECS"
    for f in target/release/airhop-daemon target/release/airhop target/release/airhop-gui \
             $L/airhop.service $L/airhop.socket $L/org.airhop.policy $L/airhop.desktop \
             $L/airhop.svg $L/airhop.png LICENSE README.md; do
        cp "$f" "$top/SOURCES/"
    done
    # %license/%doc are looked up in the build directory
    rpmbuild -bb packaging/rpm/airhop.spec \
        --define "_topdir $top" \
        --define "_sourcedir $top/SOURCES" \
        --define "airhop_version $version" \
        --define "_builddir $top/BUILD" >"$out/rpmbuild.log" 2>&1 || { tail -n 30 "$out/rpmbuild.log" >&2; return 1; }
    find "$top/RPMS" -name '*.rpm' -exec cp {} "$out/" \;
    rm -rf "$top"
    trap - EXIT
}

build_deb() {
    command -v ar >/dev/null 2>&1 || { echo "ar not found (install binutils)" >&2; return 1; }
    case "$(uname -m)" in
        x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; *) echo "unsupported architecture $(uname -m)" >&2; return 1 ;;
    esac
    d="$out/deb"
    root="$d/root"
    mkdir -p "$root/usr/bin" "$root/usr/lib/systemd/system" "$root/usr/share/polkit-1/actions" \
             "$root/usr/share/applications" "$root/usr/share/icons/hicolor/scalable/apps" \
             "$root/usr/share/icons/hicolor/256x256/apps" "$root/usr/share/doc/airhop"
    install -m755 target/release/airhop-daemon target/release/airhop target/release/airhop-gui "$root/usr/bin/"
    install -m644 $L/airhop.service $L/airhop.socket "$root/usr/lib/systemd/system/"
    install -m644 $L/org.airhop.policy "$root/usr/share/polkit-1/actions/"
    install -m644 $L/airhop.desktop "$root/usr/share/applications/"
    install -m644 $L/airhop.svg "$root/usr/share/icons/hicolor/scalable/apps/"
    install -m644 $L/airhop.png "$root/usr/share/icons/hicolor/256x256/apps/"
    install -m644 README.md "$root/usr/share/doc/airhop/"
    # Debian expects the licence text under the name "copyright"
    install -m644 LICENSE "$root/usr/share/doc/airhop/copyright"

    size=$(du -sk "$root" | cut -f1)
    mkdir -p "$d/control"
    sed -e "s/@VERSION@/$version/" -e "s/@ARCH@/$arch/" -e "s/@SIZE@/$size/" packaging/deb/control.in >"$d/control/control"
    install -m755 packaging/deb/postinst packaging/deb/prerm packaging/deb/postrm "$d/control/"
    (cd "$root" && find . -type f -exec md5sum {} + | sed 's# \./# #') >"$d/control/md5sums"

    printf '2.0\n' >"$d/debian-binary"
    tar --owner=0 --group=0 --numeric-owner -C "$d/control" -czf "$d/control.tar.gz" .
    tar --owner=0 --group=0 --numeric-owner -C "$root" -czf "$d/data.tar.gz" .
    # member order matters: debian-binary, control, data
    (cd "$d" && ar rcD "$out/airhop_${version}_${arch}.deb" debian-binary control.tar.gz data.tar.gz)
}

[ "$what" = deb ] || build_rpm
[ "$what" = rpm ] || build_deb
echo "built:"
ls -1 "$out"/*.rpm "$out"/*.deb 2>/dev/null
