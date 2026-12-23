#!/bin/bash
# Compatibilidad con las entregas anteriores. La instalación vive en el binario.
set -eu
entrega=$(dirname -- "$0")/../target/release/vano
case ${1:-} in
    torre|visor)
        (( $# <= 2 )) || exit 2
        bin=${2:-$entrega}
        [[ $bin == */* ]] || bin=./$bin
        exec "$bin" instalar "$1" ;;
    desinstalar)
        (( $# <= 2 )) || exit 2
        [[ -e $HOME/.local/state/vano-instalacion ]] || exit 0
        bin=${2:-$HOME/.local/bin/vano}
        [[ $bin == */* ]] || bin=./$bin
        if (( $# == 1 )) && [[ $("$bin" --help) != *'vano desinstalar'* ]]; then bin=$entrega; fi
        exec "$bin" desinstalar ;;
    *) echo "Uso: $0 torre|visor|desinstalar [binario]" >&2; exit 2 ;;
esac
