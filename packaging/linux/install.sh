#!/bin/sh
# Development installer for Airhop on Linux (the .deb/.rpm packages will replace this).
#   cargo build --release
#   sudo packaging/linux/install.sh          # install and start
#   sudo packaging/linux/install.sh remove   # stop and uninstall
set -eu
cd "$(dirname "$0")/../.."

if [ "$(id -u)" -ne 0 ]; then
    echo "run as root (sudo)" >&2
    exit 1
fi

case "${1:-install}" in
install)
    [ -x target/release/airhop-daemon ] && [ -x target/release/airhop-gui ] || { echo "build first: cargo build --release" >&2; exit 1; }
    install -Dm755 target/release/airhop-daemon /usr/bin/airhop-daemon
    install -Dm755 target/release/airhop /usr/bin/airhop
    install -Dm755 target/release/airhop-gui /usr/bin/airhop-gui
    install -Dm644 packaging/linux/airhop.desktop /usr/share/applications/airhop.desktop
    install -Dm644 packaging/linux/airhop.svg /usr/share/icons/hicolor/scalable/apps/airhop.svg
    install -Dm644 packaging/linux/airhop.png /usr/share/icons/hicolor/256x256/apps/airhop.png
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t /usr/share/icons/hicolor || true
    install -Dm644 packaging/linux/airhop.service /etc/systemd/system/airhop.service
    install -Dm644 packaging/linux/airhop.socket /etc/systemd/system/airhop.socket
    install -Dm644 packaging/linux/org.airhop.policy /usr/share/polkit-1/actions/org.airhop.policy
    # Fedora/RHEL: fix SELinux labels on the new files (no-op if SELinux is absent)
    command -v restorecon >/dev/null 2>&1 && restorecon -F /usr/bin/airhop-daemon /usr/bin/airhop /usr/bin/airhop-gui /etc/systemd/system/airhop.service /etc/systemd/system/airhop.socket || true
    systemctl daemon-reload
    # An old always-on service from an earlier install is replaced by socket activation.
    systemctl disable --now airhop.service 2>/dev/null || true
    systemctl enable --now airhop.socket
    echo "installed. The service starts on demand; try: airhop list"
    ;;
remove)
    systemctl disable --now airhop.socket airhop.service 2>/dev/null || true
    rm -f /usr/bin/airhop-daemon /usr/bin/airhop /usr/bin/airhop-gui /usr/share/applications/airhop.desktop \
          /usr/share/icons/hicolor/scalable/apps/airhop.svg /usr/share/icons/hicolor/256x256/apps/airhop.png \
          /etc/systemd/system/airhop.service /etc/systemd/system/airhop.socket \
          /usr/share/polkit-1/actions/org.airhop.policy
    systemctl daemon-reload
    echo "removed"
    ;;
*)
    echo "usage: $0 [install|remove]" >&2
    exit 1
    ;;
esac
