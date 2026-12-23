#!/bin/bash
set -euo pipefail

# El proceso de prueba hace de kded6. /proc/$$/environ debe contener solo la sesión ficticia.
if [[ ${1:-} != sesion-ficticia ]]; then
    aqui=$(cd -- "$(dirname -- "$0")" && pwd -P)
    raiz=$(mktemp -d "${TMPDIR:-/tmp}/vano.XXXXXXXX")
    raiz=$(cd "$raiz" && pwd -P)
    trap 'rm -rf -- "$raiz"' EXIT
    cargo build --manifest-path "$aqui/Cargo.toml" --locked --bin vano
    mkdir "$raiz"/{bin,home,run}
    strip --strip-debug -o "$raiz/home/vano" "${CARGO_TARGET_DIR:-$aqui/../target}/debug/vano"
    for cmd in bash sh env dirname cp mv rm mkdir rmdir install cmp sha256sum touch sed stat mktemp cat grep ln chmod desktop-file-validate flock; do
        ln -s "$(command -v "$cmd")" "$raiz/bin/$cmd"
    done
    env -i HOME="$raiz/home" PATH="$raiz/bin" USER=prueba WAYLAND_DISPLAY=falso XDG_RUNTIME_DIR="$raiz/run" \
        DBUS_SESSION_BUS_ADDRESS=unix:path="$raiz/run/bus" XDG_MENU_PREFIX=prueba- \
        bash "$aqui/instalar.test.sh" sesion-ficticia "$aqui"
    exit 0
fi

[[ $HOME == /*/vano.????????/home && $PATH == "${HOME%/*}/bin" && $USER == prueba ]]
cd "$HOME"
cat >"$PATH/pgrep" <<'MOCK'
#!/bin/bash
[[ $* == '-o -u prueba -x plasmashell' || $* == '-o -u prueba -x kded6' ]] || exit 1
echo "${PID_SESION:-$PPID}"
MOCK
cat >"$PATH/registro" <<'MOCK'
#!/bin/bash
[[ $XDG_MENU_PREFIX == prueba- && ! -v XDG_DATA_HOME && $WAYLAND_DISPLAY == falso ]] || exit 7
echo "${0##*/} $*" >>"$HOME/registro"
[[ ! ( $* == *'restart vano.service' && -f $HOME/fallar ) ]]
MOCK
chmod +x "$PATH"/{pgrep,registro}
for cmd in kbuildsycoca6 systemctl dbus-send; do ln -s registro "$PATH/$cmd"; done
ejecutar() {
    env -i HOME="$HOME" USER=prueba PATH="$PATH" PID_SESION=$$ XDG_DATA_HOME=ajeno \
        bash "$instalador" "$@"
}
instalador=$2/instalar.sh
bin=$HOME/.local/bin/vano
menu=$HOME/.local/share/applications/vano.desktop
permiso=$HOME/.local/share/applications/vano-servicio.desktop
icono=$HOME/.local/share/icons/hicolor/scalable/apps/vano.svg
unidad=$HOME/.config/systemd/user/vano.service
estado=$HOME/.local/state/vano-instalacion
mkdir -p .local/state/vano .local/share/applications .local/bin
chmod 700 .local/state/vano
echo clave >.local/state/vano/vinculo
echo original >"$menu"
echo previo >"$bin"
./vano identidad >/dev/null
printf '%064d Galaxy Book\n%064d MSI\n' 1 2 >.local/state/vano/viewer
printf '%064d Solo entrada\n' 3 >.local/state/vano/host
chmod 600 .local/state/vano/{viewer,host}
HOME="$HOME/" ejecutar torre vano
cmp vano "$bin"
cmp "$2/vano.service" "$unidad"
grep -Fxq "Exec=$bin app" "$menu"
grep -Fxq "Exec=$bin" "$permiso"
desktop-file-validate "$permiso"
desktop-file-validate "$menu"
accesos=(.local/share/applications/vano-equipo-*.desktop)
[[ ${#accesos[@]} == 2 ]]
desktop-file-validate "${accesos[@]}"
cmp "$2/vano.svg" "$icono"
for archivo in "$permiso" "$menu" "${accesos[@]}"; do
    grep -Fxq 'Icon=vano' "$archivo"
done
grep -Fxq 'Name=Vano · Galaxy Book' "${accesos[@]}"
grep -Fxq 'Name=Vano · MSI' "${accesos[@]}"
grep -Fxq "Exec=$bin abrir \"Galaxy Book\"" "${accesos[@]}"
[[ $(grep -c '^\[Desktop Action ' "$menu") == 2 ]]
grep -Fxq "Exec=$bin abrir \"MSI\"" "$menu"
grep -Fxq 'kbuildsycoca6 ' registro
grep -Fxq 'dbus-send --session --type=signal /KIconLoader org.kde.KIconLoader.iconChanged int32:0' registro
grep -Fxq 'X-KDE-Wayland-Interfaces=org_kde_kwin_fake_input,zkde_screencast_unstable_v1' "$permiso"
grep -Fxq 'systemctl --user enable vano.service' registro
grep -Fxq 'systemctl --user is-active --quiet vano.service' registro
# Si el actualizador ganó la carrera, el menú avisa sin invalidar la instalación.
exec 8<"$estado"
flock -n 8
if ejecutar visor vano 2>error; then exit 1; fi
grep -Fq 'actualización en curso' error
"$bin" menu 2>error
grep -Fq 'instalador en uso' error
if VANO_CONFIRMAR_MENU=1 "$bin" menu 2>error; then exit 1; fi
grep -Fq 'Menú pendiente' error
exec 8<&-

# La ruta de /proc/self/exe resuelve también los enlaces de directorios.
if [[ ! -e /usr/lib/vano/vano ]]; then
    touch "$estado/paquete"
    mv .local/bin bin-real
    ln -s ../bin-real .local/bin
    if "$bin" equipos 2>error; then exit 1; fi
    grep -q 'Se quitó Vano' error
    rm .local/bin "$estado/paquete"
    mv bin-real .local/bin
fi

# Una recuperación pendiente bloquea también la retirada y el cambio de modo.
touch "$estado/pendiente"
for accion in 'visor vano' 'desinstalar'; do
    read -ra args <<<"$accion"
    if ejecutar "${args[@]}" 2>error; then exit 1; fi
    grep -Fq 'pendiente de recuperación' error
done
cmp vano "$bin"
rm "$estado/pendiente"

# Corte entre escribir el acceso y registrar su huella.
firma=$estado/${accesos[0]##*/}.sha256
rm "$firma"
"$bin" menu
sha256sum --check --status "$firma"

# Una edición de KDE no impide reponer el otro acceso borrado.
cp "${accesos[0]}" guardado
echo manual >>"${accesos[0]}"
rm "${accesos[1]}"
ejecutar torre vano 2>error
grep -Fq "$HOME/${accesos[0]}" error
grep -Fxq manual "${accesos[0]}"
desktop-file-validate "${accesos[1]}"
cp guardado "${accesos[0]}"
[[ $(grep -c 'restart vano.service' registro) == 1 ]]
[[ $(grep -c '^dbus-send ' registro) == 1 ]]
rm "$icono"
"$bin" menu
cmp "$2/vano.svg" "$icono"
sha256sum --check --status "$estado/vano.svg.sha256"
echo '# actualización' >>vano
touch fallar
if ejecutar torre vano; then exit 1; fi
rm fallar
ejecutar torre vano
cmp vano "$bin"
[[ $(grep -c 'restart vano.service' registro) == 3 ]]

ejecutar visor vano
grep -Fxq 'systemctl --user disable --now vano.service' registro
grep -Fxq 'systemctl --user enable --now vano-actualizar.timer' registro
cmp "$2/vano-actualizar.service" "$HOME/.config/systemd/user/vano-actualizar.service"
cmp "$2/vano-actualizar.timer" "$HOME/.config/systemd/user/vano-actualizar.timer"
: >registro
ejecutar visor vano
cmp "$2/vano.service" "$unidad"
grep -Fxq "Exec=$bin" "$permiso"
grep -Fxq NoDisplay=true "$permiso"
echo '# actualización de visor' >>vano
touch fallar
if ejecutar visor vano; then exit 1; fi
rm fallar
ejecutar visor vano
[[ $(grep -c 'try-restart vano.service' registro) == 2 ]]
if grep -Eq ' --user (disable|enable|start|restart) ' registro; then exit 1; fi
grep -Fxq Name=Vano "$menu"
if grep -q NoDisplay "$menu"; then exit 1; fi
grep -Fxq 'X-KDE-Wayland-Interfaces=org_kde_kwin_fake_input,zkde_screencast_unstable_v1' "$menu"
grep -Fxq "Exec=$bin app" "$menu"
desktop-file-validate "$menu"
msi=$(grep -Flx 'Name=Vano · MSI' "${accesos[@]}")
rm "$msi"
env PID_SESION=$$ XDG_DATA_HOME=ajeno "$bin" revocar conectar MSI
[[ ! -e $estado/${msi##*/}.sha256 ]]
accesos=(.local/share/applications/vano-equipo-*.desktop)
[[ ${#accesos[@]} == 1 && $(grep -c '^\[Desktop Action ' "$menu") == 1 ]]
grep -Fxq 'Name=Vano · Galaxy Book' "${accesos[0]}"
if grep -q MSI "$menu"; then exit 1; fi
ejecutar visor vano
grep -Fxq "Exec=$bin abrir \"Galaxy Book\"" "$menu"
[[ $(grep -c '^\[Desktop Action ' "$menu") == 1 ]]

# Primera comprobación tras actualizar desde un binario sin accesos.
"$bin" revocar conectar
[[ ! -e ${accesos[0]} ]]
if grep -q '^Actions=' "$menu"; then exit 1; fi
rm "$icono" "$estado/vano.svg.sha256"
sed -i -e 's/^Icon=vano$/Icon=preferences-desktop-remote-desktop/' -e '/^Exec=/s/ app$/ abrir/' "$menu"
grep -Fxq "Exec=$bin abrir" "$menu"
sed -i '/^Icon=/d' "$permiso"
sha256sum "$menu" >"$estado/vano.desktop.sha256"
sha256sum "$permiso" >"$estado/vano-servicio.desktop.sha256"
printf '%064d Torre\n' 4 >.local/state/vano/viewer
chmod 600 .local/state/vano/viewer
if ! "$bin" actualizar 2>error; then
    [[ $("$bin" --version) == 'sin versión' ]]
    grep -q 'versión inválida' error
fi
grep -Fxq "Exec=$bin abrir \"Torre\"" "$menu"
accesos=(.local/share/applications/vano-equipo-*.desktop)
grep -Fxq 'Name=Vano · Torre' "${accesos[0]}"
grep -Fxq "Exec=$bin app" "$menu"
grep -Fxq "Exec=$bin" "$permiso"
grep -Fxq "Exec=$bin abrir \"Torre\"" "${accesos[0]}"
cmp "$2/vano.svg" "$icono"
for archivo in "$permiso" "$menu" "${accesos[@]}"; do
    grep -Fxq 'Icon=vano' "$archivo"
    grep -Fxq 'X-KDE-Wayland-Interfaces=org_kde_kwin_fake_input,zkde_screencast_unstable_v1' "$archivo"
done

cp "$menu" guardado
echo manual >>"$menu"
if ejecutar desinstalar 2>error; then exit 1; fi
grep -Fq "Cambió $menu" error
cmp vano "$bin"
cp guardado "$menu"
ejecutar desinstalar
ejecutar desinstalar
[[ $(cat "$menu") == original && $(cat "$bin") == previo && ! -e $permiso ]]
[[ ! -e $icono ]]
[[ ! -e ${accesos[0]} ]]
[[ $(cat .local/state/vano/vinculo) == clave ]]
rm -- "$menu" "$bin"
ln -s "$HOME/.local/state/vano/vinculo" "$bin"
if ejecutar visor vano 2>error; then exit 1; fi
[[ -L $bin && $(cat "$bin") == clave ]]
rm -- "$bin"
echo ajeno >"$permiso"
if ejecutar visor vano 2>error; then exit 1; fi
[[ $(cat "$permiso") == ajeno && ! -e $bin ]]
rm -- "$permiso"
echo ajena >"$unidad"
if ejecutar visor vano 2>error; then exit 1; fi
[[ $(cat "$unidad") == ajena && ! -e $bin ]]
rm -- "$unidad"
echo ajeno >"$icono"
if ejecutar visor vano 2>error; then exit 1; fi
[[ $(cat "$icono") == ajeno && ! -e $bin ]]
rm -- "$icono"
: >registro
ejecutar visor vano
grep -Fxq 'systemctl --user disable --now vano.service' registro
if grep -Eq ' --user (enable|start|restart|try-restart) .*vano.service' registro; then exit 1; fi
touch "$HOME/.local/state/vano-instalacion/"{previo,registro,descarga,rechazada,reponer}
: >registro
echo manual >>"${accesos[0]}"
ejecutar desinstalar 2>error
grep -Fq "$HOME/${accesos[0]}" error
grep -Fxq manual "${accesos[0]}"
[[ ! -e $estado ]]
grep -Fxq 'systemctl --user disable --now vano.service' registro
grep -Fxq 'systemctl --user disable --now vano-actualizar.timer' registro
[[ ! -e $HOME/.config/systemd/user/vano-actualizar.service && ! -e $HOME/.config/systemd/user/vano-actualizar.timer ]]
[[ ! -e $bin && ! -e $menu && ! -e $unidad && ! -e $permiso ]]
[[ ! -e $icono ]]
ejecutar visor vano 2>error
grep -Fq "$HOME/${accesos[0]}" error
grep -Fxq manual "${accesos[0]}"
grep -Fxq "Exec=$bin abrir \"Torre\"" "$menu"
ejecutar desinstalar

# Por SSH, el shell ve otro estado. Los accesos se toman del de Plasma.
env XDG_STATE_HOME="$HOME/estado-plasma" bash -eu <<'PLASMA'
    ./vano identidad >/dev/null
    printf "%064d Oficina\n" 5 >"$XDG_STATE_HOME/vano/viewer"
    chmod 600 "$XDG_STATE_HOME/vano/viewer"
    env PID_SESION=$$ XDG_STATE_HOME="$HOME/estado-ssh" ./vano instalar visor
    grep -Fxq "Name=Vano · Oficina" .local/share/applications/vano-equipo-*.desktop
    test ! -e "$HOME/estado-ssh/vano"
    env PID_SESION=$$ XDG_STATE_HOME="$HOME/estado-ssh" ./vano desinstalar
PLASMA

# Hooks sin privilegios. Dar al sustituto de setpriv una sola sesión ficticia.
mkdir -p "$HOME/run/1000"
touch "$HOME/run/1000/bus"
sed -e "s|/run/user/|$HOME/run/|" -e 's/\[ -S /[ -e /' \
    -e "s|/usr/local/lib/vano/|$HOME/|" \
    -e 's|/usr/lib/vano/vano inicio-paquete|actualizar-inicio inicio-paquete|' "$2/deb/sesiones" >hook
printf '#!/bin/sh\necho "$*" >>"$HOME/inicio.log"\ntest ! -e fallar-inicio\n' >"$PATH/actualizar-inicio"
chmod +x "$PATH/actualizar-inicio"
printf '#!/bin/sh\necho 1000\n' >"$PATH/id"
cat >"$PATH/setpriv" <<'MOCK'
#!/bin/bash
echo "$*" >>"$HOME/hook.log"
case "$*" in
    *'vano reinstalar') [[ ! -e fallar ]] ;;
    *'mkdir -p '*) mkdir -p "${!#}" ;;
    *'test -d '*) test -d "${!#}" ;;
    *'rmdir '*) rmdir "${!#}" ;;
    *'show -p ActiveState --value vano.service') [[ ! -e timeout ]] || exit 124; echo inactive ;;
    *'show -p ActiveState --value '*) echo inactive ;;
    *'show -p ActiveState '*)
        echo ActiveState=inactive
        echo ConditionTimestampMonotonic=145
        if [[ $* == *vano.service ]]; then echo ConditionResult=no; else echo ConditionResult=yes; fi ;;
    *'stop '*) exit 124 ;;
esac
MOCK
chmod +x "$PATH"/{id,setpriv}
touch timeout .v16
if sh hook remove; then exit 1; fi
test ! -e inicio.log
rm timeout
: >hook.log
sh hook abort-remove
for nombre in vano.service vano-actualizar.timer; do
    grep -Fq "start $nombre" hook.log
    [[ ! -e $HOME/run/1000/vano-reanudar-$nombre ]]
done
if grep -q 'vano reinstalar' hook.log; then exit 1; fi
echo 'abort-remove reanudó las dos unidades sin adoptar.'
touch fallar
: >hook.log
sh hook configure 2>error
grep -Fq 'no se pudo adoptar la instalación del usuario 1000' error
if grep -q 'start vano' hook.log; then exit 1; fi
test ! -e inicio.log
echo 'configure avisó del fallo de adopción y terminó con éxito.'
rm fallar
: >hook.log
touch fallar-inicio
if sh hook remove; then exit 1; fi
grep -Fq 'show -p ActiveState --value vano.service' hook.log
test "$(cat inicio.log)" = "inicio-paquete retirar"
rm fallar-inicio inicio.log
sh hook remove
test "$(cat inicio.log)" = "inicio-paquete retirar"
rm inicio.log
# Tras reiniciar, sin las marcas en /run, solo se reanuda la unidad omitida.
rmdir "$HOME/run/1000"/vano-reanudar-{vano.service,vano-actualizar.timer}
: >hook.log
sh hook configure
test "$(cat inicio.log)" = "inicio-paquete 1000"
rm .v16 inicio.log
sh hook configure
test ! -e inicio.log
grep -q 'start vano.service$' hook.log
if grep -q 'start vano-actualizar.timer$' hook.log; then exit 1; fi
echo 'Instalación de torre y visor, actualización, desinstalación y hooks correctos.'
