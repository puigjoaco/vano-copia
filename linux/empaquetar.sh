#!/bin/bash
# Ubuntu 26.04 amd64. Acepta también el ejecutable ya verificado de la entrega.
set -euo pipefail
umask 022
[[ $(dpkg --print-architecture) == amd64 && $# -le 1 ]]
if (( $# == 1 )); then bin=$(realpath "$1"); fi
cd "$(dirname -- "$0")/.."
if (( $# == 0 )); then
    cargo build --release --locked --bin vano
    bin=${CARGO_TARGET_DIR:-target}/release/vano
fi
version=$("$bin" --version)
if [[ ! $version =~ ^([0-9]{20})\ ([0-9a-f]{40})$ ]]; then
    echo 'Se requiere un ejecutable numerado de una revisión limpia.' >&2
    exit 1
fi
number=$((10#${BASH_REMATCH[1]}))
revision=${BASH_REMATCH[2]}
if (( number <= 0 )) || [[ $("$bin" --help) != *'vano instalar torre|visor'* ]]; then
    echo 'La entrega debe incluir el instalador de Vano.' >&2
    exit 1
fi
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
out=$PWD/target
mkdir -p "$out"
tmp=$(mktemp -d "$out/deb.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
root=$tmp/pkg
install -Dm755 "$bin" "$root/usr/lib/vano/vano"
for unit in vano.service vano-actualizar.service vano-actualizar.timer; do
    install -m644 "linux/$unit" "$root/usr/lib/vano/$unit"
done
install -Dm644 linux/vano.svg "$root/usr/share/icons/hicolor/scalable/apps/vano.svg"
install -Dm644 linux/deb/app.vano.Vano.metainfo.xml "$root/usr/share/metainfo/app.vano.Vano.metainfo.xml"
install -Dm644 linux/deb/app.vano.inicio.policy "$root/usr/share/polkit-1/actions/app.vano.inicio.policy"
install -Dm644 linux/deb/vano-adoptar.desktop "$root/etc/xdg/autostart/vano-adoptar.desktop"
mkdir -p "$root/usr/share/applications"
sed -e 's|@VANO@ app|/usr/lib/vano/vano instalar paquete|' -e '/^X-KDE-Wayland-Interfaces=/d' \
    linux/vano.desktop.in >"$root/usr/share/applications/vano.desktop"
desktop-file-validate "$root/usr/share/applications/vano.desktop" "$root/etc/xdg/autostart/vano-adoptar.desktop"
appstreamcli validate --no-net "$root/usr/share/metainfo/app.vano.Vano.metainfo.xml"
for hook in postinst prerm; do
    install -Dm755 linux/deb/sesiones "$root/DEBIAN/$hook"
done
cd "$tmp"
mkdir debian
printf 'Source: vano\n\nPackage: vano\nArchitecture: amd64\n' >debian/control
libs=$(dpkg-shlibdeps -O -epkg/usr/lib/vano/vano)
[[ $libs == shlibs:Depends=* ]]
cat >pkg/DEBIAN/control <<EOF
Package: vano
Version: $number
X-Vano-Commit: $revision
Architecture: amd64
Section: net
Priority: optional
Maintainer: puigjoaco <puigjoaco@users.noreply.github.com>
Depends: ${libs#shlibs:Depends=}, libwayland-client0, libei1, libkf6service-bin, libkscreen-bin, dbus-bin, procps, iproute2, systemd, util-linux, pipewire, wireplumber, powerdevil, pkexec
Recommends: miniupnpc
Description: Vano, escritorio remoto para Plasma Wayland
 Controla otro equipo o comparte este escritorio con tus equipos vinculados.
EOF
dpkg-deb --root-owner-group --build pkg Vano.deb
mv -fT Vano.deb "$out/Vano.deb"
