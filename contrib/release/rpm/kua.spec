# Packs the programs that build.sh made, so it compiles nothing. For Fedora.
Name: kua
Version: %{version}
Release: 1
Summary: Kernel Upgrade App
License: GPL-3.0-or-later
URL: https://github.com/BeastVoid/kua
# rpmbuild finds the linked libraries by itself. These are the programs, and the libraries
# that are only loaded when the window opens.
Requires: polkit
Requires: libX11, libX11-xcb, libXcursor, libXi
Requires: libwayland-client, libxkbcommon, libxkbcommon-x11
Recommends: libglvnd-egl, libglvnd-glx, libwayland-egl

# The programs are finished, and the folders of the distro that builds this do not matter.
%global __os_install_post %{nil}
%global debug_package %{nil}
%global _build_id_links none
%global _binary_payload w19.zstdio

%description
A simple app to install and remove Linux kernels. Made for almost every common
distro that uses the x86 or x86_64 architecture.

Una aplicación simple para instalar y quitar kernels de Linux. Hecha para casi
todas las distros comunes que usan la arquitectura x86 o x86_64.

%install
cp -a %{tree}/. %{buildroot}

%files
%defattr(-,root,root)
/usr/bin/kua
%dir /usr/libexec/kua
/usr/libexec/kua/kua-helper
/usr/share/polkit-1/actions/org.kua.helper.policy
/usr/share/applications/kua.desktop
/usr/share/icons/hicolor/scalable/apps/kua.svg
%dir /usr/share/licenses/kua
%license /usr/share/licenses/kua/LICENSE
