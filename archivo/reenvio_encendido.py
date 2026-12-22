#!/usr/bin/env python3
"""Reenvía EN EL AIRE la trama con la que la consola enciende al GamePad, para ver si este PC (TP-Link, rtw89) puede
hacerlo sin la consola.

Qué sabemos (ver docs/gamepad/wowl.md, captura del 2026-12-13): la consola enciende al mando con una ráfaga de QoS
data FromDS protegida de 67 B, PN=1, repitiendo la misma trama con la secuencia subiendo, hasta que el mando confirma
con un ACK (~1,7 s después el mando se asocia). El mando acepta el PN repetido, así que REENVIAR la trama capturada
TAL CUAL (cuerpo y MIC intactos) debería encenderlo mientras siga vinculado con esta consola. La secuencia (bytes
22-23) no entra en el MIC de CCMP, así que se puede ir subiendo como hace la consola sin invalidar la trama.

Antes de molestar al mando, el paso 1 comprueba que el adaptador SÍ inyecta en monitor (no todos los drivers dejan):
emite una trama de prueba con una MAC de origen aleatoria y escucha con el mismo adaptador a ver si se oye a sí mismo.
Si no se oye, para: desde aquí no serviría con este adaptador.

Uso (con la sesión de drc parada y la CONSOLA APAGADA para la prueba real):
  sudo python3 archivo/reenvio_encendido.py --pcap ~/drc_capturas/encendido-YYYYMMDD-HHMMSS.pcap
  sudo python3 archivo/reenvio_encendido.py --trama 8842...  --canal 48           # trama en hex, sin la captura
Opcciones: --canal (si no se saca del pcap no se sabe; por defecto 48), --segundos, --solo-test (solo el paso 1).
"""
import argparse
import glob
import os
import select
import signal
import socket
import struct
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from captura_vinculo import Monitor, iface_por_defecto, leer_pcap, mac, radiotap, run, usuario  # noqa
from captura_encendido import fijar, freq, parse_mac  # noqa
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "drchost"))
from drc_wowl import WOWL_CONF, leer_wowl, trama_wake  # noqa


def canal_de_sesion():
    """Canal en el que el mando se quedó escuchando: el de la última sesión de drc (WIFI_CHANNEL de drc.conf)."""
    try:
        from drc_ap import load_drc_conf
        c = (load_drc_conf().get("WIFI_CHANNEL") or "").strip()
        return int(c) if c.isdigit() else None
    except Exception:
        return None


def trama_con_clave(ruta, mando_txt, pn=1):
    """Trama de encendido GENERADA con la clave WoWL de la vinculación actual (wowl.conf o blob de `raw 5 06`)."""
    r = leer_wowl(ruta)
    if r is None:
        sys.exit(f"no hay clave WoWL válida en {ruta} (abre una sesión tras vincular o usa archivo/leer_clave_wowl.py).")
    clave, consola = r
    if not mando_txt:
        try:
            mando_txt = open("/var/lib/drc/generated_netboot_info.conf").read().strip()
        except OSError:
            sys.exit("falta --mando (la MAC del GamePad).")
    mando = bytes.fromhex(mando_txt.replace(":", ""))
    return trama_wake(clave, consola, mando, pn=pn, seq=0), consola, mando


def con_radiotap(trama):
    """Radiotap mínimo de 8 B (sin campos): el driver pone tasa y potencia por defecto."""
    return bytes([0, 0, 8, 0, 0, 0, 0, 0]) + trama


def extraer_trama(pcap):
    """Saca del pcap la trama de encendido (QoS data FromDS de 67 B, A2=A3) y devuelve (trama, consola, mando, canal)."""
    ultima = None
    canal = None
    for t, p, l in leer_pcap(pcap):
        d, s, m = radiotap(p) if l == 127 else (p, None, None)
        if d and len(d) == 67 and d[0] == 0x88 and d[1] == 0x42 and d[16:22] == d[10:16]:
            ultima = d
            if m:
                canal = (m - 5000) // 5
    if ultima is None:
        return None
    return ultima, ultima[10:16], ultima[4:10], canal


def con_seq(trama, seq):
    return trama[:22] + struct.pack("<H", (seq & 0xFFF) << 4) + trama[24:]


def abrir(mon):
    s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
    s.bind((mon.mon, 0))
    s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8 << 20)
    return s


def test_inyeccion(mon, s, salida):
    """Emite 200 tramas de prueba con una MAC de origen única y mira si el propio adaptador las recibe."""
    marca = os.urandom(6)
    marca = bytes([marca[0] | 0x02 & ~0x01]) + marca[1:]      # local, unicast
    # trama de gestión «action» inofensiva: FC 0xd0, a1=a2=a3=marca, cuerpo corto
    prueba = bytes([0xd0, 0x00, 0x00, 0x00]) + marca + marca + marca + b"\x00\x00" + b"\x7f\x00"
    s.settimeout(0.05)
    while True:                                               # vaciar lo pendiente
        try:
            s.recv(65535)
        except socket.timeout:
            break
    oidas = 0
    fin = time.time() + 1.5
    for _ in range(200):
        try:
            s.send(con_radiotap(prueba))
        except OSError as e:
            salida(f"[!] el adaptador rechazó el envío ({e}): este driver no inyecta en monitor.")
            return False
        time.sleep(0.002)
    while time.time() < fin:
        try:
            p = s.recv(65535)
        except socket.timeout:
            continue
        d, _, _ = radiotap(p)
        if d and len(d) >= 16 and d[10:16] == marca:
            oidas += 1
    if oidas:
        salida(f"[*] Inyección OK: me oí a mí mismo {oidas} veces. El adaptador SÍ emite en monitor.")
        return True
    salida("[!] Inyección sin eco: emití 200 tramas de prueba y no oí ninguna. Puede que el driver acepte el envío "
           "pero no lo transmita de verdad (habitual en rtw89). Desde aquí probablemente no se pueda encender el "
           "mando con este adaptador.")
    return False


def escuchar_respuesta(s, consola, mando, t0, hechos):
    """Apunta señales de que el mando reacciona: ACK hacia la consola, probe/auth/assoc del mando, beacon de la consola."""
    try:
        p = s.recv(65535)
    except socket.timeout:
        return
    d, sg, m = radiotap(p)
    if not d or len(d) < 10:
        return
    fc0 = d[0]
    tipo, sub = (fc0 >> 2) & 3, fc0 >> 4
    dbm = f" {sg} dBm" if sg is not None else ""
    def di(txt):
        hechos(f"{time.strftime('%H:%M:%S')}  <- {txt}{dbm}")
    if tipo == 1 and sub == 13 and d[4:10] == consola:                       # ACK a la consola
        di("ACK hacia la consola (¿el mando despertó y confirmó?)")
    elif len(d) >= 22:
        a1, a2 = d[4:10], d[16:22]
        if tipo == 0 and sub == 4 and a1 == mando:
            di("probe request del MANDO")
        elif tipo == 0 and sub == 11 and d[10:16] == mando:
            di("auth del MANDO")
        elif tipo == 0 and sub in (0, 2) and d[10:16] == mando:
            di("assoc request del MANDO")
        elif tipo == 0 and sub == 8 and d[10:16] == mando:
            di("beacon del MANDO")


def reenviar(a):
    home, uid, gid = usuario()
    if a.clave:
        trama, consola, mando = trama_con_clave(a.clave, a.mando, int(a.pn, 0))
        print(f"[*] PN de la trama: {int(a.pn, 0):#x}")
        canal = a.canal or canal_de_sesion() or 36
        print(f"[*] Trama GENERADA con la clave de {a.clave} (no es una captura).")
    elif a.solo_test and not a.pcap and not a.trama:
        trama, consola, mando, canal = None, None, None, a.canal or 48
    elif a.pcap:
        pcaps = glob.glob(os.path.expanduser(a.pcap))
        if not pcaps:
            sys.exit(f"no encuentro {a.pcap}")
        r = extraer_trama(sorted(pcaps)[-1])
        if not r:
            sys.exit("no hallé la trama de encendido en el pcap (QoS data FromDS de 67 B).")
        trama, consola, mando, canal = r
        canal = a.canal or canal or 48
    else:
        trama = bytes.fromhex(a.trama.replace(":", "").replace(" ", ""))
        if len(trama) < 34 or trama[0] != 0x88:
            sys.exit("--trama no parece una QoS data protegida.")
        consola, mando, canal = trama[16:22], trama[4:10], a.canal or 48

    if run(["pgrep", "-x", "hostapd"]).stdout.strip():
        sys.exit("hostapd está corriendo (¿sesión de drc abierta?): párala antes.")
    if trama is not None:
        print(f"[*] Trama de {len(trama)} B: consola {mac(consola)} -> mando {mac(mando)}, "
              f"canal {canal} ({freq(canal)} MHz)")
        print(f"    {trama.hex()}")
    else:
        print(f"[*] Solo prueba de inyección en el canal {canal} ({freq(canal)} MHz).")

    mon = Monitor(a.iface)
    corriendo = [True]
    signal.signal(signal.SIGTERM, lambda *_: corriendo.__setitem__(0, False))
    os.makedirs(a.salida, exist_ok=True)
    log = open(os.path.join(a.salida, "reenvio_encendido.log"), "a")

    def salida(txt):
        print(txt, flush=True)
        log.write(txt + "\n")
        log.flush()

    try:
        mon.subir()
        if not fijar(mon, canal):
            raise RuntimeError(f"{mon.mon} no acepta el canal {canal}")
        s = abrir(mon)
        salida(f"[*] {mon.mon} en monitor, canal {canal}.")
        if not test_inyeccion(mon, s, salida):
            return
        if a.solo_test:
            return
        salida("")
        if a.clave:
            salida("[*] El mando tiene que estar apagado POR EL PC (en reposo WoWL), no con su botón: con la sesión")
            salida("    abierta, «echo 'raw 4 1 05' > /tmp/drc_ctl» (05 = reposo con WoWL; 06 apaga del todo) y después cerrar la sesión.")
            salida("    Pulsa Enter para empezar a emitir. Ctrl+C para cortar.")
        else:
            salida("[*] APAGA LA CONSOLA (el mando se apaga con ella). El mando debe quedar en reposo WoWL.")
            salida("    Pulsa Enter cuando la consola esté apagada para empezar a reenviar. Ctrl+C para cortar.")
        while corriendo[0]:
            if select.select([sys.stdin], [], [], 0.2)[0]:
                sys.stdin.readline()
                break
        if not corriendo[0]:
            return
        canales = a.canales if len(a.canales) > 1 else [canal]
        i_canal, t_canal = 0, time.time()
        if len(canales) > 1:
            salida(f"[*] Alternando canales {canales} cada {a.por_canal:g} s.")
        salida(f"[*] Reenviando la trama en el canal {canal}, repitiéndola como la consola. Escuchando al mando…")
        def hechos(txt):
            salida(f"{txt}  [canal {canales[i_canal]}]")
        s.settimeout(0.0)
        seq = 0
        enviadas = 0
        fin = time.time() + a.segundos if a.segundos else None
        ult_res = time.time()
        while corriendo[0] and (fin is None or time.time() < fin):
            # una «secuencia»: la misma trama repetida (como los 16 reintentos de la consola)
            for _ in range(a.copias):
                try:
                    s.send(con_radiotap(con_seq(trama, seq)))
                    enviadas += 1
                except OSError:
                    pass
            seq += 1
            # escuchar un momento por si el mando responde
            s.settimeout(0.03)
            t_esc = time.time() + 0.08
            while time.time() < t_esc:
                escuchar_respuesta(s, consola, mando, 0, hechos)
            s.settimeout(0.0)
            if len(canales) > 1 and time.time() - t_canal >= a.por_canal:
                i_canal = (i_canal + 1) % len(canales)
                fijar(mon, canales[i_canal])
                t_canal = time.time()
            if time.time() - ult_res >= 2:
                salida(f"    … {enviadas} tramas enviadas (secuencia {seq}, canal {canales[i_canal]}).")
                ult_res = time.time()
    except KeyboardInterrupt:
        pass
    finally:
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        mon.bajar()
        salida("[*] Interfaz devuelta a managed / NetworkManager.")
        log.close()
        if uid >= 0:
            try:
                os.chown(os.path.join(a.salida, "reenvio_encendido.log"), uid, gid)
            except OSError:
                pass


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    g = ap.add_mutually_exclusive_group()
    g.add_argument("--pcap", help="captura de la que sacar la trama de encendido (comodines OK; usa la más reciente)")
    g.add_argument("--trama", help="la trama de encendido en hex (sin radiotap)")
    g.add_argument("--clave", nargs="?", const=WOWL_CONF, metavar="WOWL_CONF",
                   help=f"GENERAR la trama con la clave WoWL de la vinculación actual (por defecto {WOWL_CONF}); "
                        "canal por defecto: WIFI_CHANNEL de drc.conf")
    ap.add_argument("--pn", default="1", help="PN de CCMP para --clave (p. ej. 0x10000000000 si el mando descarta "
                    "PN=1 como repetición, porque la sesión ya subió el contador)")
    ap.add_argument("--mando", help="MAC del GamePad para --clave (por defecto la de la vinculación guardada)")
    ap.add_argument("--iface", default=iface_por_defecto())
    ap.add_argument("--canal", help="canal de la consola (por defecto 48 o el del pcap); con comas, se van "
                    "alternando (p. ej. 36,40,44,48) para dar con el canal en el que escucha el mando dormido")
    ap.add_argument("--por-canal", type=float, default=2.0, help="segundos en cada canal al alternar")
    ap.add_argument("--copias", type=int, default=16, help="veces que se repite cada trama (como los reintentos)")
    ap.add_argument("--segundos", type=float, default=0, help="duración del reenvío (0 = hasta Ctrl+C)")
    ap.add_argument("--solo-test", action="store_true", help="solo comprobar si el adaptador inyecta")
    ap.add_argument("--salida", default=os.path.join(usuario()[0], "drc_capturas"))
    a = ap.parse_args(argv)
    try:
        a.canales = [int(c) for c in a.canal.split(",")] if a.canal else []
    except ValueError:
        ap.error("--canal: números separados por comas")
    a.canal = a.canales[0] if a.canales else None
    if not a.pcap and not a.trama and not a.clave and not a.solo_test:
        a.pcap = os.path.join(usuario()[0], "drc_capturas", "encendido-*.pcap")
    if os.geteuid() != 0:
        sys.exit("Hace falta root: sudo python3 archivo/reenvio_encendido.py")
    return reenviar(a)


if __name__ == "__main__":
    main()
