#!/bin/bash
# Alternativa para una sesión local de Plasma con el paquete instalado.
set -eu
case "${1:-}:$#" in
    instalar:1|sincronizar:1|reparar:1)
        if [[ ${XDG_STATE_HOME:-$HOME/.local/state} != "/home/$(id -un)/.local/state" ]]; then
            echo "Usa la carpeta de estado predeterminada de Vano." >&2
            exit 1
        fi
        ;;
    desinstalar:1) ;;
    *) echo "Uso: $0 instalar|sincronizar|reparar|desinstalar" >&2; exit 1 ;;
esac
exec /usr/bin/pkexec /usr/lib/vano/vano inicio-sesion "$@"
