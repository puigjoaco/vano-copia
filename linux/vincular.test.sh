#!/bin/bash
# Ejecutar con bash linux/vincular.test.sh target/debug/vano. Todas las
# escuchas, incluidos los dos buses sin activación, nacen en redes privadas.
set -euo pipefail
bin=$(realpath "${1:?falta el binario}")
root=$(mktemp -d /tmp/vano-alta.XXXXXX)
trap 'rm -rf -- "$root"' EXIT
timeout 45 env -i PATH=/usr/bin:/usr/sbin BIN="$bin" ROOT="$root" RUNTIME="${VANO_TEST_RUNTIME:-$root/run}" unshare -Urnm bash -eu <<'LAB'
ip link set lo up
# El UID 0 de esta red privada debe poder ejecutar una orden normal de Vano.
test "$(id -u)" = 0
HOME="$ROOT" "$BIN" --version
unshare -n sleep 45 &
other=$!
trap 'kill "$other" 2>/dev/null || true; wait "$other" || true' EXIT
while [[ $(readlink "/proc/$other/ns/net") == "$(readlink /proc/self/ns/net)" ]]; do sleep .01; done
ip link add otra type veth peer name vacio
ip link set otra up
ip link set vacio up
ip link add casa1 type veth peer name casa2 netns "$other"
ip addr add 192.168.53.1/24 brd + dev casa1
ip link set casa1 up
ip link add tailscale0 type dummy
ip address add 100.64.0.5/24 brd + dev tailscale0
ip address add 192.168.90.5/24 brd + dev tailscale0
ip link set tailscale0 up
nsenter -t "$other" -n sh -ec 'ip link set lo up; ip addr add 192.168.53.2/24 brd + dev casa2; ip link set casa2 up'
until ip -o link show casa1 | grep -q 'state UP' &&
      nsenter -t "$other" -n ip -o link show casa2 | grep -q 'state UP'; do sleep .02; done
export OTHER=$other
python3 -u <<'TEST'
import os, pathlib, re, subprocess, time

root = pathlib.Path(os.environ["ROOT"])
names = {1: "Galaxy Book", 2: "Torre"}
wrap = """
set -eu
active=$(busctl --address="$DBUS_SESSION_BUS_ADDRESS" call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ListActivatableNames)
[[ $active == 'as 0' || $active == 'as 1 "org.freedesktop.DBus"' ]]
export DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
# Solo dentro de este montaje, el veth representa un dispositivo físico.
exec bwrap --die-with-parent --unshare-pid --proc /proc --dev /dev --ro-bind /usr /usr \
  --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
  --dir /run/avahi-daemon --symlink /run /var/run --dir /etc/avahi/services \
  --ro-bind "$HOME/passwd" /etc/passwd --ro-bind "$HOME/group" /etc/group \
  --dir /sys/class/net/casa$SIDE/device --dir /sys/class/net/otra/device --ro-bind "$HOME/name" /etc/machine-info \
  --ro-bind "$BIN" /vano --bind "$HOME" "$HOME" --bind "$XDG_RUNTIME_DIR" "$XDG_RUNTIME_DIR" --chdir "$HOME" bash -euc '
  if [[ $SIDE == 1 ]]; then
    # Comenzar sin Avahi. El lector se cierra justo antes del guardado.
    (set -o pipefail; /vano vincular | sed -u "/Esperando la confirmación/q") <&0 &
    pipeline=$!
    while [[ ! -e "$HOME/avahi" ]]; do kill -0 "$pipeline"; sleep .05; done
  fi
  avahi-daemon --no-drop-root --no-chroot --no-rlimits --no-proc-title -f "$HOME/avahi.conf" &
  daemon=$!
  echo "Avahi $daemon"
  trap "kill $daemon; wait $daemon" EXIT
  for i in {1..150}; do
    result=$(busctl --system call org.freedesktop.Avahi / org.freedesktop.Avahi.Server GetState 2>/dev/null || :)
    [[ $result == "i 2" ]] && break
    kill -0 "$daemon"
    sleep .03
  done
  [[ $result == "i 2" ]]
  if [[ $SIDE == 1 ]]; then
    /vano servicio &
    pid=$!
    trap "kill $pid $daemon; wait $pid; wait $daemon" EXIT
    echo "Servicio $pid"
    for i in {1..100}; do
      busctl --address="$DBUS_SESSION_BUS_ADDRESS" get-property app.vano.Servicio /app/vano/Servicio app.vano.Servicio Version 2>/dev/null && break
      sleep .03
    done
    test -e "$XDG_STATE_HOME/vano/servicio.lock"
    stdbuf -oL busctl --address="$DBUS_SESSION_BUS_ADDRESS" monitor app.vano.Servicio >"$HOME/calls" &
    monitor=$!
  else
    python3 "$HOME/mock.py" &
    mock=$!
    for signal in HUP TERM KILL; do
      /vano vincular <&0 &
      cli=$!
      echo "CLI $cli $signal"
      while [[ ! -e "$HOME/$signal" ]]; do kill -0 "$cli"; sleep .05; done
      kill -"$signal" "$cli"
      status=0
      wait "$cli" || status=$?
      if [[ $signal == KILL ]]; then test "$status" = 137; else test "$status" = 0; fi
      echo "Cerrado $signal"
      read -r proceed
    done
    wait "$mock"
  fi
  if [[ $SIDE == 1 ]]; then wait "$pipeline"; else /vano vincular; fi
  /vano equipos
  if [[ $SIDE == 1 ]]; then
    kill -0 "$pid"
    grep -q Recargar "$HOME/calls"
    kill "$monitor"
    wait "$monitor" || true
  fi
  kill "$daemon"
  wait "$daemon"
  if [[ $SIDE == 1 ]]; then trap "kill $pid; wait $pid" EXIT; else trap - EXIT; fi
  ports=$(ss -Hlun)
  ! grep -Eq ":(48373|5353) " <<<"$ports" || exit 1
  '
"""

def launch(side):
    home = root / str(side)
    home.mkdir(mode=0o700, exist_ok=True)
    (home / "name").write_text(f'PRETTY_HOSTNAME="{names[side]}"\n')
    (home / "passwd").write_text("avahi:x:0:0:avahi:/run/avahi-daemon:/bin/false\n")
    (home / "group").write_text("avahi:x:0:\n")
    (home / "avahi.conf").write_text(f"""[server]
host-name=vano{side}
use-ipv4=yes
use-ipv6=no
allow-interfaces=casa{side},otra
enable-dbus=yes
[publish]
publish-addresses=yes
""")
    (home / "mock.py").write_text("""
import dbus, socket, time, pathlib
def wait(name):
    while not pathlib.Path(name).exists(): time.sleep(0.05)
wait("publicar")
bus = dbus.SystemBus()
avahi = "org.freedesktop.Avahi"
server = dbus.Interface(bus.get_object(avahi, "/"), avahi + ".Server2")
group = dbus.Interface(bus.get_object(avahi, server.EntryGroupNew()), avahi + ".EntryGroup")
args = (socket.if_nametoindex("casa2"), 0, 0, "vano-123456abcdef", "_vano-pair._udp", "local")
txt = [b"name=Zeta", b"id=123456abcdef"]
group.AddService(*args, "", 48373, txt + [b"v=3"])
group.Commit()
wait("invalidar")
group.UpdateServiceTxt(*args, txt + [b"v=4"])
wait("retirar")
group.Free()
""")
    config = home / "bus.conf"
    config.write_text(f"""<busconfig><type>session</type><listen>unix:path={home}/bus</listen>
        <policy context="default"><allow user="*"/><allow own="*"/>
        <allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/>
        </policy></busconfig>""")
    runtime = pathlib.Path(os.environ["RUNTIME"]) / str(side)
    runtime.mkdir(mode=0o700, exist_ok=True, parents=True)
    env = dict(PATH=os.environ["PATH"], HOME=str(home), XDG_RUNTIME_DIR=str(runtime),
               XDG_STATE_HOME=str(home), SIDE=str(side), BIN=os.environ["BIN"], USER="vano")
    cmd = [] if side == 1 else ["nsenter", "-t", os.environ["OTHER"], "-n"]
    return subprocess.Popen(cmd + ["dbus-run-session", "--config-file=" + str(config),
                            "--", "bash", "-c", wrap], env=env, text=True,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE)

def until(p, pattern, unexpected=None):
    for line in p.stdout:
        assert not unexpected or unexpected not in line, line
        print(p.pid, re.sub(r"Código .*", "Código [omitido]", line.rstrip()))
        match = re.search(pattern, line)
        if match:
            return match[1]
    raise AssertionError((p.pid, p.wait(), pattern))

def send(p, text):
    print(text, file=p.stdin, flush=True)

a, b = launch(1), launch(2)
until(a, r"(Sin descubrimiento automático)")
(root / "1/avahi").touch()
until(b, r"(Galaxy Book · En tu red · 192\.168\.53\.1)")
first = until(a, r"^(\d+)\. Torre · En tu red · 192\.168\.53\.2")
bound = subprocess.check_output(["ss", "-Hlun", "sport", "=", ":48373"], text=True)
assert len(bound.splitlines()) == 1 and "192.168.53.1%casa1:48373" in bound, bound
# Simular la espera de DHCP después de perder el único enlace local.
subprocess.run(["ip","addr","del","192.168.53.1/24","dev","casa1"], check=True)
time.sleep(2.2)
assert not subprocess.check_output(["ss", "-Hlun", "sport", "=", ":48373"])
subprocess.run(["ip","addr","add","192.168.53.1/24","brd","+","dev","casa1"], check=True)
until(a, r"^(\d+)\. Torre · En tu red · 192\.168\.53\.2")
# La nueva interfaz tiene el mismo prefijo y un índice menor. Solo casa1
# llega al otro equipo. La búsqueda se reconstruye sin cerrar la pantalla.
subprocess.run(["ip","addr","add","192.168.53.9/24","brd","+","dev","otra"], check=True)
first = until(a, r"^(\d+)\. Torre · En tu red · 192\.168\.53\.2")
bound = subprocess.check_output(["ss", "-Hlun", "sport", "=", ":48373"], text=True)
assert len(bound.splitlines()) == 2 and "192.168.53.9%otra:48373" in bound, bound
# Al cambiar la versión de una ficha, su número deja de poder elegirse.
send(a, "192.168.53.1")
warning = until(a, r"(Escribe la dirección del otro equipo)")
(root / "2/publicar").touch()
invalid = until(a, r"^(\d+)\. Zeta · En tu red", unexpected=warning)
(root / "2/invalidar").touch()
until(a, r"(Elige el número)")
send(a, invalid)
until(a, r"(Escribe un número de la lista)")
(root / "2/retirar").touch()
# Ambos Avahi siguen activos y retiran el anuncio aun tras SIGKILL.
for sig in ("HUP", "TERM", "KILL"):
    (root / "2" / sig).touch()
    until(b, f"(Cerrado {sig})")
    until(a, r"(Elige el número)")
    assert not (root / "2/vano/host").exists()
    assert not (root / "2/vano/viewer").exists()
    send(b, "seguir")
    row = until(a, r"^(\d+)\. Torre · En tu red")
    assert int(row) > int(first)
    first = row
send(a, row)
pattern = r"^Código (\d{4} \d{4})$"
assert until(a, pattern) == until(b, pattern)
send(a, row)
until(a, r"(Escribe coincide si los códigos coinciden)")
send(a, "COINCIDE")
until(a, r"(Esperando la confirmación)")
assert not (root / "1/vano/host").exists()
send(b, "Coincide")
for side, p in [(1,a), (2,b)]:
    output = p.stdout.read()
    print(p.pid, output)
    assert p.wait(timeout=5) == 0
    assert ("Vínculo guardado en ambos sentidos" in output) == (side == 2)
    assert "actualizaciones" not in output
    name = names[3-side]
    assert f"permitir  {name}  " in output and f"conectar  {name}  " in output
    data = root / str(side) / "vano"
    route, = data.glob("routes*")
    assert route.read_bytes()[64:70] == bytes([192,168,53,3-side]) + (48372).to_bytes(2,"big")
print("OK · descubrimiento, retirada, ambos sentidos, recarga y cierre")
TEST
LAB
