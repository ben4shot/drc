#!/usr/bin/env bash
# Compila en ESTE equipo todo lo que drc necesita y lo deja en build_local/prefix (sin root):
#   x264 parcheado, libdrc, hostapd/wpa_supplicant (drc-hostap) y drcd/drc-canal/drc-app (Rust).
# Uso:  bash drchost/build_local.sh [--x264] [--libdrc] [--hostap] [--rust]     (sin opciones: todo)
# Requisitos: ver «Requisitos» del README (compilador, nasm, ffmpeg-dev, libnl-dev, openssl-dev...).
# Para compilar en otro equipo por ssh (p. ej. una Raspberry Pi) usa drchost/build_userspace.sh.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="$ROOT/build_local/prefix"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig:${PKG_CONFIG_PATH:-}"
DO_X264=0; DO_LIBDRC=0; DO_HOSTAP=0; DO_RUST=0
for a in "$@"; do
    case "$a" in
        --x264) DO_X264=1 ;; --libdrc) DO_LIBDRC=1 ;; --hostap) DO_HOSTAP=1 ;; --rust) DO_RUST=1 ;;
        --all) DO_X264=1; DO_LIBDRC=1; DO_HOSTAP=1; DO_RUST=1 ;;
        *) echo "Opción desconocida: $a" >&2; exit 1 ;;
    esac
done
[ $((DO_X264 + DO_LIBDRC + DO_HOSTAP + DO_RUST)) -gt 0 ] || { DO_X264=1; DO_LIBDRC=1; DO_HOSTAP=1; DO_RUST=1; }
mkdir -p "$PREFIX/bin" "$PREFIX/lib" "$PREFIX/include"
JOBS="$(nproc)"
B="$(mktemp -d)"; trap 'rm -rf "$B"' EXIT

if [ "$DO_X264" = 1 ]; then
    echo "=== x264 parcheado ==="
    [ -d "$ROOT/third_party/x264/.git" ] || bash "$ROOT/drchost/fetch_x264.sh"
    bash "$ROOT/drchost/build_x264_local.sh"
fi

if [ "$DO_LIBDRC" = 1 ]; then
    echo "=== libdrc ==="
    pkg-config --exists x264 libswscale libavutil || { echo "Faltan x264 (parcheado, --x264) o las cabeceras de ffmpeg (libswscale, libavutil)." >&2; exit 1; }
    mkdir -p "$B/libdrc" && cp -r "$ROOT/libdrc/." "$B/libdrc/"
    ( cd "$B/libdrc" && ./configure --disable-demos --disable-debug --prefix="$PREFIX" && make -j"$JOBS" && make install )
fi

if [ "$DO_HOSTAP" = 1 ]; then
    echo "=== drc-hostap (hostapd, wpa_supplicant) ==="
    mkdir -p "$B/hostap" && cp -r "$ROOT/third_party/drc-hostap/." "$B/hostap/"
    python3 "$ROOT/drchost/patch_hostap_drc.py" --hostap-dir "$B/hostap" >/dev/null
    ( cd "$B/hostap/src" && make clean >/dev/null 2>&1 || true )
    ( cd "$B/hostap/hostapd" && make clean >/dev/null 2>&1; make -j"$JOBS" hostapd hostapd_cli )
    ( cd "$B/hostap/wpa_supplicant" && make clean >/dev/null 2>&1; make -j"$JOBS" wpa_supplicant wpa_cli )
    install -m 755 "$B/hostap/hostapd/hostapd" "$B/hostap/hostapd/hostapd_cli" "$B/hostap/wpa_supplicant/wpa_supplicant" \
        "$B/hostap/wpa_supplicant/wpa_cli" "$PREFIX/bin/"
    echo "OK: hostapd y wpa_supplicant en $PREFIX/bin"
fi
if [ "$DO_RUST" = 1 ]; then
    echo "=== drc-canal, drcd y drc-app (Rust) ==="
    command -v cargo >/dev/null 2>&1 || { echo "Falta cargo (rustup o el paquete rust): hace falta para drcd y drc-app." >&2; exit 1; }
    ( cd "$ROOT/rust/drc-canal" && cargo build --release )
    install -m 755 "$ROOT/rust/drc-canal/target/release/drc-canal" "$PREFIX/bin/"
    echo "OK: $PREFIX/bin/drc-canal"
    [ -e "$PREFIX/lib/libdrc.so" ] || [ -e "$PREFIX/lib/libdrc.a" ] || { echo "Falta libdrc en $PREFIX (usa --libdrc) para drcd." >&2; exit 1; }
    ( cd "$ROOT/rust/drcd" && DRC_PREFIX="$PREFIX" cargo build --release )
    install -m 755 "$ROOT/rust/drcd/target/release/drcd" "$PREFIX/bin/"
    echo "OK: $PREFIX/bin/drcd"
    ( cd "$ROOT/rust/drc-app" && cargo build --release )
    install -m 755 "$ROOT/rust/drc-app/target/release/drc-app" "$PREFIX/bin/"
    echo "OK: $PREFIX/bin/drc-app"
fi

echo "=== Listo: $PREFIX ==="
