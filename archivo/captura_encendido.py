#!/usr/bin/env python3
"""Captura en el aire cómo la consola Wii U enciende al GamePad (y todo lo que pasa al apagar y encender).

1. Busca la consola: con consola y mando ENCENDIDOS y conectados, prueba los canales de 5 GHz UNO POR UNO
   reiniciando la interfaz en cada uno (con rtw89 saltar de canal en caliente deja la radio sorda) y elige el canal
   con el flujo de datos más grande entre dos MAC: el AP es la consola y la estación el mando.
   Con --canal/--consola/--mando se salta lo que se le dé.
2. Se queda en ese canal y guarda TODO en un pcap (radiotap). En pantalla muestra solo lo de la consola y el mando:
   flujo de datos (arranca/para), beacons (aparecen/cesan), probes, autenticación, asociación, EAPOL, desautenticación
   y acciones, y agrupa en «ráfagas» las tramas de datos sueltas (como el aviso WoWL de 71 B) con su largo, sentido,
   TID, PN y si van cifradas.
3. Pulsa Enter para poner una marca en el registro (p. ej. justo al pulsar un botón). Ctrl+C para terminar.

Uso (con la sesión de drc parada):
  sudo python3 archivo/captura_encendido.py [--canal 36] [--consola MAC] [--mando MAC] [--iface wlp6s0f3u3]
Sin root, para releer una captura:
  python3 archivo/captura_encendido.py --analizar ~/drc_capturas/encendido-AAAAMMDD-HHMMSS.pcap --consola MAC --mando MAC
"""
import argparse
import os
import select
import signal
import socket
import struct
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from captura_vinculo import (GESTION, Monitor, Pcap, describir_eapol, eapol_de, iface_por_defecto, leer_pcap,  # noqa
                             mac, radiotap, run, usuario)

CANALES = [36, 40, 44, 48, 149, 153, 157, 161, 165, 52, 56, 60, 64]
POR_CANAL = 2.5             # s de escucha por canal en la búsqueda
FLUJO = 50                  # tramas de datos/s entre consola y mando (en ambos sentidos) = hay transmisión
FIN_RAFAGA = 0.5            # s sin repetirse para cerrar una ráfaga
MOTIVOS = {1: "sin especificar", 2: "auth ya no válida", 3: "la estación se va", 4: "inactividad",
           6: "trama clase 2 sin auth", 7: "trama clase 3 sin asociar", 8: "la estación deja el BSS"}
PASOS = """
Procedimiento sugerido (pulsa Enter en cada paso para dejar la marca en el registro):
  1. Ahora, con todo encendido: Enter.
  2. Apaga la CONSOLA con su botón POWER (el mando se apaga con ella). Enter al pulsar. Espera ~15 s.
  3. Enciende la CONSOLA con POWER. Enter al pulsar. Espera a que el mando se encienda solo y muestre imagen.
  4. (Opcional) Apaga solo el MANDO con su POWER, espera ~10 s y enciéndelo con su POWER; Enter en cada pulsación.
  5. Ctrl+C para terminar.
"""


def freq(ch):
    return 5000 + 5 * ch


def fijar(mon, ch):
    """Fija el canal pasando antes por otro: tras reiniciar la interfaz rtw89 vuelve el hardware al canal 1 pero el
    kernel cree que sigue en el último canal pedido, y pedir ese mismo canal no hace nada."""
    mon.canal(36 if ch != 36 else 40)
    return mon.canal(ch)


def parse_mac(s):
    return bytes.fromhex(s.replace(":", "").replace("-", "")) if s else None


def cabecera_datos(d):
    """-> (ds, a1, a2, a3, protegida, tid o None, largo de cabecera)."""
    fc0, fc1 = d[0], d[1]
    ds = fc1 & 0x03
    h = 24 + (6 if ds == 3 else 0)
    tid = None
    if fc0 & 0x80:
        tid = d[h] & 0x0f if len(d) > h else None
        h += 2 + (4 if fc1 & 0x80 else 0)
    return ds, d[4:10], d[10:16], d[16:22], bool(fc1 & 0x40), tid, h


def pn_ccmp(d, h):
    if len(d) < h + 8:
        return None
    c = d[h:h + 8]
    return c[0] | c[1] << 8 | c[4] << 16 | c[5] << 24 | c[6] << 32 | c[7] << 40


# ---------- búsqueda de la consola ----------

def escuchar(mon, ch, segundos):
    """Reinicia la interfaz en monitor, fija el canal y cuenta tramas de datos por par (bssid, estación)."""
    mon.subir()
    if not fijar(mon, ch):
        return None, 0, 0
    s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
    s.bind((mon.mon, 0))
    s.settimeout(0.1)
    pares, total, ajenas = {}, 0, 0
    fin = time.time() + segundos
    try:
        while time.time() < fin:
            try:
                p = s.recv(65535)
            except socket.timeout:
                continue
            d, _, mhz = radiotap(p)
            if d is None or len(d) < 24:
                continue
            if mhz and mhz != freq(ch):
                if (d[0] >> 2) & 3 != 1:
                    ajenas += 1
                continue
            total += 1
            if (d[0] >> 2) & 3 != 2:
                continue
            ds, a1, a2, _, _, _, _ = cabecera_datos(d)
            if ds == 2:            # FromDS: a2 = bssid, a1 = estación
                k = (a2, a1)
            elif ds == 1:          # ToDS: a1 = bssid, a2 = estación
                k = (a1, a2)
            else:
                continue
            if k[1][0] & 1:        # multicast/broadcast
                continue
            pares[k] = pares.get(k, 0) + 1
    finally:
        s.close()
    return pares, total, ajenas


def buscar(mon, canales, salida):
    salida(f"[*] Buscando la consola canal por canal ({POR_CANAL} s cada uno). Consola y mando deben estar "
           "encendidos y conectados.")
    mejor = None
    for ch in canales:
        pares, total, ajenas = escuchar(mon, ch, POR_CANAL)
        if pares is None:
            salida(f"    canal {ch}: el driver no lo acepta")
            continue
        top = max(pares.items(), key=lambda kv: kv[1]) if pares else None
        txt = f"    canal {ch}: {total} tramas"
        if ajenas:
            txt += f" (+{ajenas} con otra frecuencia en radiotap: ¿radio atascada?)"
        if top:
            (ap, sta), n = top
            txt += f"; mayor flujo {mac(ap)} <-> {mac(sta)}: {n / POR_CANAL:.0f} tramas/s"
            if not mejor or n > mejor[3]:
                mejor = (ch, ap, sta, n)
        salida(txt)
        if total == 0 and ajenas == 0:
            salida("      (0 tramas: si pasa en todos los canales, desconecta y reconecta el adaptador)")
        if mejor and mejor[3] / POR_CANAL >= FLUJO * 4:
            break                  # flujo de vídeo inequívoco: no hace falta seguir
    if not mejor or mejor[3] / POR_CANAL < FLUJO:
        return None
    return mejor[:3]


# ---------- seguimiento ----------

class Seguidor:
    def __init__(self, consola, mando, salida):
        self.c, self.m, self.salida = consola, mando, salida
        self.nombres = {consola: "CONSOLA", mando: "MANDO"} if mando else {consola: "CONSOLA"}
        self.seg = None                     # segundo en curso
        self.cnt = {}                       # contadores del segundo en curso
        self.flujo = None                   # True/False/None
        self.ult_beacon = None
        self.beacons_activos = False
        self.rafagas = {}                   # clave -> [t0, t_ult, n, pn_min, pn_max, descripción]
        self.probes = {}                    # (mac, ssid) -> [t0, t_ult, n]
        self.total = 0
        self.resumen_cuentas = {}

    def n(self, a):
        return self.nombres.get(a) or mac(a)

    def hecho(self, t, txt):
        self.salida(f"{time.strftime('%H:%M:%S', time.localtime(t))}.{int(t % 1 * 1000):03d}  {txt}")

    def nuestra(self, a1, a2, a3):
        ms = (self.c, self.m)
        return a1 in ms or a2 in ms or a3 in ms

    def tick(self, t):
        """Cierra el segundo anterior: cambios de flujo, beacons que cesan, ráfagas terminadas."""
        s = int(t)
        if self.seg is None:
            self.seg = s
        while self.seg < s:
            datos = self.cnt.get("datos", 0)
            hay = self.cnt.get("c->m", 0) + self.cnt.get("m->c", 0) >= FLUJO and \
                self.cnt.get("c->m", 0) >= 5 and self.cnt.get("m->c", 0) >= 5    # en los dos sentidos
            if hay != self.flujo:
                if hay:
                    self.hecho(self.seg, f"FLUJO consola<->mando ACTIVO: {datos} tramas de datos/s "
                                         f"(c->m {self.cnt.get('c->m', 0)}, m->c {self.cnt.get('m->c', 0)})")
                elif self.flujo is not None:
                    self.hecho(self.seg, f"FLUJO consola<->mando PARADO ({datos} tramas de datos en el último segundo)")
                self.flujo = hay
            self.cnt = {}
            self.seg += 1
        if self.beacons_activos and self.ult_beacon and t - self.ult_beacon > 2:
            self.beacons_activos = False
            self.hecho(self.ult_beacon, "la consola DEJA de emitir beacons")
        for k, r in list(self.rafagas.items()):
            if t - r[1] > FIN_RAFAGA:
                self.cerrar_rafaga(k)
        for k, r in list(self.probes.items()):
            if t - r[1] > 3:
                del self.probes[k]
                if r[2] > 1:
                    self.hecho(r[1], f"   … {r[2]} probes de {self.n(k[0])} «{k[1]}» en {r[1] - r[0]:.1f} s")

    def cerrar_rafaga(self, k):
        t0, tu, n, pmin, pmax, desc = self.rafagas.pop(k)
        if n > 1:
            pn = f", PN {pmin}..{pmax}" if pmin is not None else ""
            self.hecho(tu, f"   … fin de ráfaga {desc}: {n} tramas en {(tu - t0) * 1000:.0f} ms{pn}")

    def ver(self, t, d, senal=None, mhz=None):
        if d is None or len(d) < 10:
            return
        self.tick(t)
        self.total += 1
        fc0, fc1 = d[0], d[1]
        tipo, sub = (fc0 >> 2) & 3, fc0 >> 4
        if tipo == 1 or len(d) < 24:
            return
        a1, a2, a3 = d[4:10], d[10:16], d[16:22]
        if not self.nuestra(a1, a2, a3):
            return
        dbm = f" {senal} dBm" if senal is not None else ""
        ch = f" {mhz} MHz" if mhz else ""
        clave = ("gestión", GESTION.get(sub, sub)) if tipo == 0 else ("datos",)
        self.resumen_cuentas[clave] = self.resumen_cuentas.get(clave, 0) + 1

        if tipo == 0:
            if sub == 8:
                if a2 == self.c:
                    if not self.beacons_activos:
                        self.hecho(t, f"la consola EMPIEZA a emitir beacons ({len(d)} B){ch}{dbm}")
                    self.beacons_activos = True
                    self.ult_beacon = t
                return
            if sub == 4:
                ie = d[24:]
                ssid = ie[2:2 + ie[1]].decode("latin-1") if len(ie) >= 2 and ie[0] == 0 else "?"
                k = (a2, ssid or "(cualquiera)")
                if k in self.probes:
                    self.probes[k][1] = t
                    self.probes[k][2] += 1
                else:
                    self.probes[k] = [t, t, 1]
                    self.hecho(t, f"probe req de {self.n(a2)} -> {self.n(a1)} «{k[1]}»{ch}{dbm}")
                return
            txt = f"{GESTION.get(sub, sub)} {self.n(a2)} -> {self.n(a1)}{ch}{dbm} {len(d)} B"
            if sub in (10, 12) and len(d) >= 26:
                r = struct.unpack_from("<H", d, 24)[0]
                txt += f" motivo {r} ({MOTIVOS.get(r, '?')})"
            elif sub == 11 and len(d) >= 30:
                alg, sq, st = struct.unpack_from("<HHH", d, 24)
                txt += f" alg {alg} seq {sq} estado {st}"
            elif sub in (1, 3) and len(d) >= 30:
                cap, st, aid = struct.unpack_from("<HHH", d, 24)
                txt += f" estado {st} aid {aid & 0x3fff}"
            elif sub in (13, 14) and len(d) >= 26:
                txt += f" categoría {d[24]} acción {d[25]} cuerpo {d[26:58].hex()}"
            elif sub == 5:
                txt = f"probe resp {self.n(a2)} -> {self.n(a1)}{ch}{dbm}"
            self.hecho(t, txt)
            return

        # datos
        ds, a1, a2, a3, prot, tid, h = cabecera_datos(d)
        nulo = bool(sub & 0x04)
        if not nulo:
            self.cnt["datos"] = self.cnt.get("datos", 0) + 1
            if a2 == self.c and a1 == self.m:
                self.cnt["c->m"] = self.cnt.get("c->m", 0) + 1
            elif a2 == self.m and a1 == self.c:
                self.cnt["m->c"] = self.cnt.get("m->c", 0) + 1
        if self.flujo and not nulo:
            return                          # durante la transmisión normal no se detalla cada trama
        e = eapol_de(d)
        if e is not None:
            self.hecho(t, f"{self.n(a2)} -> {self.n(a1)} {describir_eapol(e)}{dbm}")
            return
        dsn = {0: "IBSS", 1: "ToDS", 2: "FromDS", 3: "WDS"}[ds]
        desc = (f"{'nula' if nulo else 'datos'} {self.n(a2)} -> {self.n(a1)} (a3 {self.n(a3)}) {dsn} "
                f"{'cifrada' if prot else 'en claro'} {len(d)} B")
        if tid is not None:
            desc += f" TID {tid}"
        if nulo:
            desc += " PS=1" if fc1 & 0x10 else " PS=0"
        pn = pn_ccmp(d, h) if prot else None
        k = (a1, a2, fc0, fc1 & ~0x08, len(d))     # sin el bit de reintento
        r = self.rafagas.get(k)
        if r:
            r[1] = t
            r[2] += 1
            if pn is not None:
                r[3] = pn if r[3] is None else min(r[3], pn)
                r[4] = pn if r[4] is None else max(r[4], pn)
            return
        self.rafagas[k] = [t, t, 1, pn, pn, desc]
        extra = f" PN {pn}" if pn is not None else ""
        cuerpo = d[h:h + 48].hex()
        self.hecho(t, f"{desc}{extra}{ch}{dbm}  [{cuerpo}{'…' if len(d) > h + 48 else ''}]")

    def marca(self, t, n):
        self.hecho(t, f"======== MARCA {n} ========")

    def fin(self, t):
        self.tick(t + 10)
        lin = [f"  tramas vistas {self.total}; de consola/mando: " +
               ", ".join(f"{'/'.join(map(str, k))}={v}" for k, v in
                         sorted(self.resumen_cuentas.items(), key=lambda kv: -kv[1]))]
        return "\n".join(lin)


def analizar(a):
    c, m = parse_mac(a.consola), parse_mac(a.mando)
    if not c:
        sys.exit("--analizar necesita --consola (y mejor también --mando)")
    sg = Seguidor(c, m, print)
    t = 0
    for t, p, link in leer_pcap(a.analizar):
        d, s, mhz = radiotap(p) if link == 127 else (p, None, None)
        sg.ver(t, d, s, mhz)
    print("Resumen:\n" + sg.fin(t))


def capturar(a):
    home, uid, gid = usuario()
    os.makedirs(a.salida, exist_ok=True)
    base = os.path.join(a.salida, time.strftime("encendido-%Y%m%d-%H%M%S"))
    log = open(base + ".log", "w")

    def salida(txt):
        print(txt, flush=True)
        log.write(txt + "\n")
        log.flush()

    if run(["pgrep", "-x", "hostapd"]).stdout.strip():
        sys.exit("hostapd está corriendo (¿sesión de drc abierta?): párala antes.")
    mon = Monitor(a.iface)
    corriendo = [True]
    signal.signal(signal.SIGTERM, lambda *_: corriendo.__setitem__(0, False))
    pcap = Pcap(base + ".pcap")
    sg = None
    try:
        consola, mando, canal = parse_mac(a.consola), parse_mac(a.mando), a.canal
        if not (consola and mando and canal):
            r = buscar(mon, [canal] if canal else CANALES, salida)
            if not r:
                raise RuntimeError("no encontré ningún flujo consola<->mando. ¿Están encendidos y el mando mostrando "
                                   "imagen? Prueba con --canal N.")
            canal = canal or r[0]
            consola, mando = consola or r[1], mando or r[2]
        salida(f"[*] Canal {canal} ({freq(canal)} MHz): consola {mac(consola)}, mando {mac(mando)}")
        mon.subir()
        if not fijar(mon, canal):
            raise RuntimeError(f"{mon.mon} no acepta el canal {canal}")
        s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
        s.bind((mon.mon, 0))
        s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 16 << 20)
        s.settimeout(0.05)
        salida(f"[*] Capturando todo en {base}.pcap")
        salida(PASOS)
        sg = Seguidor(consola, mando, salida)
        marcas, ajenas, ult_aviso = 0, 0, time.time()
        bien_v = mal_v = 0                  # gestión/datos con la frecuencia buena/mala en la ventana actual
        ventana = time.time()
        while corriendo[0]:
            if select.select([sys.stdin], [], [], 0)[0]:
                sys.stdin.readline()
                marcas += 1
                pcap.f.flush()
                sg.marca(time.time(), marcas)
            try:
                p = s.recv(65535)
            except socket.timeout:
                sg.tick(time.time())
                continue
            t = time.time()
            pcap.escribir(t, p)
            d, senal, mhz = radiotap(p)
            # las tramas de control llevan la frecuencia pedida aunque la radio esté en otra: no sirven para comprobar
            if d is not None and len(d) >= 24 and (d[0] >> 2) & 3 != 1 and mhz:
                if mhz != freq(canal):
                    ajenas += 1
                    mal_v += 1
                else:
                    bien_v += 1
            if t - ventana >= 2:
                if mal_v > 5 and mal_v > bien_v:
                    salida(f"[!] {mal_v} tramas en otra frecuencia en 2 s (radio fuera del canal {canal}): "
                           "vuelvo a fijarlo")
                    fijar(mon, canal)
                    if t - ult_aviso > 30:
                        salida(f"    (llevo {ajenas} tramas ajenas en total)")
                        ult_aviso = t
                bien_v = mal_v = 0
                ventana = t
            sg.ver(t, d, senal, mhz)
    except KeyboardInterrupt:
        pass
    finally:
        signal.signal(signal.SIGINT, signal.SIG_IGN)     # que un segundo Ctrl+C no deje la interfaz a medias
        pcap.cerrar()
        mon.bajar()
        salida("[*] Interfaz devuelta a managed / NetworkManager.")
        if sg:
            salida("Resumen final:\n" + sg.fin(time.time()))
        log.close()
        if uid >= 0:
            for ext in (".pcap", ".log"):
                os.chown(base + ext, uid, gid)
            os.chown(a.salida, uid, gid)
        print(f"Guardado: {base}.pcap y {base}.log")


def main(argv=None):
    home = usuario()[0]
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--iface", default=iface_por_defecto())
    ap.add_argument("--canal", type=int, help="canal de la consola (si se sabe)")
    ap.add_argument("--consola", help="MAC de la consola (si se sabe)")
    ap.add_argument("--mando", help="MAC del mando (si se sabe)")
    ap.add_argument("--salida", default=os.path.join(home, "drc_capturas"))
    ap.add_argument("--analizar", metavar="PCAP", help="releer una captura (sin root)")
    a = ap.parse_args(argv)
    if a.analizar:
        return analizar(a)
    if os.geteuid() != 0:
        sys.exit("Hace falta root: sudo python3 archivo/captura_encendido.py")
    return capturar(a)


if __name__ == "__main__":
    main()
