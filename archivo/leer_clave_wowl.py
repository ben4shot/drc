#!/usr/bin/env python3
"""Lee la configuración del GamePad por el canal de comandos de una sesión de `drc` en marcha (`raw 5 06`), guarda el
blob y saca la clave WoWL (16 B) y la MAC de la consola. Con eso `drc_wowl.py` puede GENERAR la trama de encendido (no
solo reenviar una captura). También prueba la clave contra una captura de encendido, por si coincide.

Necesita una sesión de `drc` abierta (drc_stream con el mando conectado, FIFO /tmp/drc_ctl). No necesita root.

  python3 archivo/leer_clave_wowl.py [--salida ~/drc_capturas/wowl_blob.bin] [--pcap ~/drc_capturas/encendido-*.pcap]
"""
import argparse
import glob
import os
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "drchost"))
sys.path.insert(0, os.path.join(ROOT, "tools"))
from drc_wowl import WOWL_CONF, _wowl_de, crc16, descifrar, descifrar_ctr, escribir_wowl_conf  # noqa

CTL = "/tmp/drc_ctl"
OUT = "/tmp/drc_ctl.out"


def pedir_raw(servicio, metodo, args_hex="", espera=2.5):
    """Manda `raw <servicio> <metodo> ...` por el FIFO y devuelve los bytes de la respuesta `raw ok ...`."""
    if not os.path.exists(CTL):
        sys.exit(f"No hay sesión de drc: falta {CTL}. Abre una sesión (start_drc.sh) con el mando conectado.")
    previas = len(open(OUT).read().splitlines()) if os.path.exists(OUT) else 0
    orden = f"raw {servicio} {metodo}" + (f" {args_hex}" if args_hex else "")
    with open(CTL, "w") as f:
        f.write(orden + "\n")
    fin = time.time() + espera
    while time.time() < fin:
        lineas = open(OUT).read().splitlines() if os.path.exists(OUT) else []
        for ln in lineas[previas:]:
            if ln.startswith("raw ok"):
                return bytes(int(x, 16) for x in ln.split()[2:])
            if ln.startswith("raw fallo"):
                sys.exit(f"el mando respondió «{ln}» a «{orden}» (¿conectado?).")
        time.sleep(0.1)
    sys.exit(f"sin respuesta a «{orden}» en {espera}s (¿sesión viva y mando conectado?).")


def main(argv=None):
    home = os.path.expanduser("~")
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--salida", default=os.path.join(home, "drc_capturas", "wowl_blob.bin"))
    ap.add_argument("--pcap", default=os.path.join(home, "drc_capturas", "encendido-*.pcap"),
                    help="captura de encendido contra la que probar la clave (comodines OK)")
    ap.add_argument("--guardar-conf", nargs="?", const=WOWL_CONF, default=None, metavar="RUTA",
                    help=f"guardar clave y MAC en un archivo de configuración (por defecto {WOWL_CONF}) y salir")
    ap.add_argument("--esperar", type=float, default=0,
                    help="segundos reintentando mientras el mando no responda (al arrancar la sesión)")
    a = ap.parse_args(argv)

    print("[*] Pidiendo la configuración del mando con «raw 5 06»…")
    fin = time.time() + a.esperar
    while True:
        try:
            blob = pedir_raw(5, 6)
            break
        except SystemExit:
            if time.time() >= fin:
                raise
            time.sleep(3)
    if a.guardar_conf:
        r = _wowl_de(blob) or _wowl_de(blob[16:])
        if not r:
            sys.exit("[!] el bloque del mando no trae una clave WoWL con CRC válido: no guardo nada.")
        try:
            mando = open("/var/lib/drc/generated_netboot_info.conf").read().strip() or None
        except OSError:
            mando = None
        escribir_wowl_conf(a.guardar_conf, r[0], r[1], mando)
        print(f"[*] Clave WoWL de la vinculación guardada en {a.guardar_conf} (MAC {r[1].hex(':')}).")
        return 0
    print(f"[*] Recibidos {len(blob)} B.")
    os.makedirs(os.path.dirname(a.salida), exist_ok=True)
    open(a.salida, "wb").write(blob)
    print(f"[*] Blob guardado en {a.salida}")

    r = _wowl_de(blob) or _wowl_de(blob[16:])
    if not r:
        print("[!] No encontré una clave WoWL con CRC válido en el blob. Volcado de la zona 0x60-0x90:")
        base = blob if _wowl_de(blob) is not None else blob[16:]
        for off in range(0x60, 0x90, 16):
            print(f"    {off:#04x}: {base[off:off+16].hex(' ')}")
        return 1
    clave, mac = r
    print(f"[*] CLAVE WoWL: {clave.hex()}")
    print(f"[*] MAC consola (la del PC): {mac.hex(':')}")
    print("[*] También pido la clave por «raw 1 08» para contrastar…")
    try:
        k2 = pedir_raw(1, 8)
        # la respuesta trae cabecera delante y la clave son los 16 B FINALES (antes se cortaba por delante y
        # quedaban 12 B: salía «DISTINTA» aunque fuera la misma clave)
        k2 = k2[-16:]
        print(f"    (1,0x08) -> {k2.hex()}  {'coincide' if k2 == clave else 'DISTINTA'}")
    except SystemExit as e:
        print(f"    (no se pudo: {e})")

    # probar contra una captura de encendido, por si fuera la misma pareja
    pcaps = sorted(glob.glob(os.path.expanduser(a.pcap)))
    if pcaps:
        sys.path.insert(0, os.path.join(ROOT, "tools"))
        from captura_vinculo import leer_pcap, radiotap
        probadas = 0
        for t, p, l in leer_pcap(pcaps[-1]):
            d, s, m = radiotap(p) if l == 127 else (p, None, None)
            if d and len(d) in (67, 71) and d[0] == 0x88 and (d[1] & 0x40):
                probadas += 1
                res = descifrar(d, clave)
                if res:
                    print(f"[*] ¡La clave DESCIFRA una trama de {pcaps[-1]}! {res[0]}: cuerpo {res[1].hex()}")
                    break
                if probadas >= 20:
                    break
        else:
            if probadas:
                print(f"[*] La clave no descifra las tramas de {pcaps[-1]} (es de otra pareja: esperado tras "
                      "revincular al PC). El cuerpo en claro (sin comprobar MIC) de la primera:")
                for t, p, l in leer_pcap(pcaps[-1]):
                    d, s, m = radiotap(p) if l == 127 else (p, None, None)
                    if d and len(d) in (67, 71) and d[0] == 0x88 and (d[1] & 0x40):
                        cuerpo = descifrar_ctr(d, clave)
                        print(f"    {cuerpo.hex() if cuerpo else '(no)'}")
                        break
    print("\n[*] Listo. Para que drc ENCIENDA el mando generando la trama:")
    print(f"    sudo python3 archivo/drc_wowl.py --blob {a.salida} --mando <MAC_DEL_MANDO> --iface <iface_monitor>")
    return 0


if __name__ == "__main__":
    sys.exit(main())
