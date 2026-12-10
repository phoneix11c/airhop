# Binary package built from prebuilt release binaries (see packaging/build-packages.sh).
# Build the binaries first on the oldest distribution you want to support.
%global debug_package %{nil}

Name:           airhop
Version:        %{airhop_version}
Release:        1%{?dist}
Summary:        Share one network connection as a Wi-Fi hotspot
License:        GPL-3.0-only

Requires:       hostapd
Requires:       dnsmasq
Requires:       nftables
Requires:       iw
Requires:       iproute
Requires:       polkit
Requires:       systemd
# lets Airhop name devices by maker (optional)
Recommends:     hwdata

%description
Airhop shares one chosen network adapter (Ethernet, Wi-Fi, a VPN such as OpenVPN or
WireGuard, ...) as a Wi-Fi hotspot with your own name and password. Only the chosen
adapter's traffic is shared, and sharing pauses automatically if that adapter's link
goes down. Includes a desktop app, a command-line tool and a background service.

%prep
# %license/%doc are looked up in the build directory
cp "%{_sourcedir}/LICENSE" "%{_sourcedir}/README.md" .

%build
# nothing to build: binaries are prebuilt

%install
install -Dm755 "%{_sourcedir}/airhop-daemon" "%{buildroot}%{_bindir}/airhop-daemon"
install -Dm755 "%{_sourcedir}/airhop" "%{buildroot}%{_bindir}/airhop"
install -Dm755 "%{_sourcedir}/airhop-gui" "%{buildroot}%{_bindir}/airhop-gui"
install -Dm644 "%{_sourcedir}/airhop.service" "%{buildroot}%{_unitdir}/airhop.service"
install -Dm644 "%{_sourcedir}/airhop.socket" "%{buildroot}%{_unitdir}/airhop.socket"
install -Dm644 "%{_sourcedir}/org.airhop.policy" "%{buildroot}%{_datadir}/polkit-1/actions/org.airhop.policy"
install -Dm644 "%{_sourcedir}/airhop.desktop" "%{buildroot}%{_datadir}/applications/airhop.desktop"
install -Dm644 "%{_sourcedir}/airhop.svg" "%{buildroot}%{_datadir}/icons/hicolor/scalable/apps/airhop.svg"
install -Dm644 "%{_sourcedir}/airhop.png" "%{buildroot}%{_datadir}/icons/hicolor/256x256/apps/airhop.png"

%files
%license LICENSE
%doc README.md
%{_bindir}/airhop-daemon
%{_bindir}/airhop
%{_bindir}/airhop-gui
%{_unitdir}/airhop.service
%{_unitdir}/airhop.socket
%{_datadir}/polkit-1/actions/org.airhop.policy
%{_datadir}/applications/airhop.desktop
%{_datadir}/icons/hicolor/scalable/apps/airhop.svg
%{_datadir}/icons/hicolor/256x256/apps/airhop.png

%post
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
    # The service itself starts on demand, on the first connection to the socket.
    systemctl enable --now airhop.socket >/dev/null 2>&1 || :
fi
command -v restorecon >/dev/null 2>&1 && restorecon -F %{_bindir}/airhop-daemon %{_bindir}/airhop %{_bindir}/airhop-gui >/dev/null 2>&1 || :
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t %{_datadir}/icons/hicolor >/dev/null 2>&1 || :

%preun
if [ $1 -eq 0 ] && [ -d /run/systemd/system ]; then
    # Removing the package: stop the hotspot and take the units out of service.
    systemctl disable --now airhop.socket airhop.service >/dev/null 2>&1 || :
fi

%postun
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
    if [ $1 -ge 1 ]; then
        # Upgrade: run the new binary (this ends a running hotspot).
        systemctl try-restart airhop.service >/dev/null 2>&1 || :
    fi
fi

%changelog
* Fri Dec 11 2026 Airhop contributors <noreply@airhop.invalid> - %{airhop_version}-1
- Packaged release
