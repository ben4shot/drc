#!/usr/bin/env python3
"""Captura en el aire TODO lo que pasa entre la consola Wii U y el GamePad (vinculación WPS, asociación, 4-way,
datos, apagado y encendido remoto) con un adaptador en modo monitor. No filtra por MAC (el mando aún no está
vinculado): guarda todas las tramas del canal en un pcap (radiotap) que se escribe sobre la marcha.

1. Busca el canal: salta por los canales de 5 GHz hasta ver un beacon/probe response con SSID «WiiU…» o con el IE
   de Nintendo (a4:c0:e1, aunque el SSID vaya oculto); la consola solo lo emite en modo vinculación (botón SYNC) o con un mando ya vinculado) y se queda en ese canal.
   Con --canal N se fija desde el principio; con --saltar no se fija nunca (útil para ver probes del mando).
2. Muestra en vivo los hechos: redes WiiU (y si anuncian WPS), probes, autenticación, asociación, EAP-WSC (M1..M8),
   EAPOL-Key (1/4..4/4), desautenticación, acciones y un resumen cada 10 s.
3. Ctrl+C para terminar: devuelve la interfaz a managed y a NetworkManager.

Uso (con la sesión de drc parada):
  sudo python3 archivo/captura_vinculo.py [--iface wlp6s0f3u3] [--canal 36] [--saltar] [--salida ~/drc_capturas]
Sin root, para leer una captura ya hecha:
  python3 archivo/captura_vinculo.py --analizar ~/drc_capturas/vinculo-AAAAMMDD-HHMMSS.pcap
"""
import argparse
import os
import pwd
import signal
import socket
import struct
import subprocess
import sys
import time

CANALES = [36, 40, 44, 48, 149, 153, 157, 161, 165, 52, 56, 60, 64]
PERMANENCIA = 0.35          # s por canal al buscar (beacons cada ~102 ms)
WSC_MSG = {0x04: "M1", 0x05: "M2", 0x06: "M2D", 0x07: "M3", 0x08: "M4", 0x09: "M5", 0x0a: "M6", 0x0b: "M7",
           0x0c: "M8", 0x0d: "WSC_ACK", 0x0e: "WSC_NACK", 0x0f: "WSC_Done"}
EAP_COD = {1: "Request", 2: "Response", 3: "Success", 4: "Failure"}
GESTION = {0: "assoc req", 1: "assoc resp", 2: "reassoc req", 3: "reassoc resp", 4: "probe req", 5: "probe resp",
           8: "beacon", 10: "disassoc", 11: "auth", 12: "deauth", 13: "action", 14: "action no-ack"}


def mac(b):
    return b.hex(":")


# ---------- radiotap / 802.11 ----------

def radiotap(p):
    """-> (trama 802.11 sin FCS, señal dBm o None, MHz o None)."""
    if len(p) < 8:
        return None, None, None
    largo = struct.unpack_from("<H", p, 2)[0]
    if largo > len(p):
        return None, None, None
    presentes, off = [], 4
    while off + 4 <= largo:
        w = struct.unpack_from("<I", p, off)[0]
        presentes.append(w)
        off += 4
        if not w & 0x80000000:
            break
    w0 = presentes[0] if presentes else 0
    flags = senal = mhz = None
    # campos 0..5: (bit, tamaño, alineación)
    for bit, tam, ali in ((0, 8, 8), (1, 1, 1), (2, 1, 1), (3, 4, 2), (4, 2, 1), (5, 1, 1)):
        if not w0 & (1 << bit):
            continue
        off = (off + ali - 1) & ~(ali - 1)
        if off + tam > largo:
            break
        if bit == 1:
            flags = p[off]
        elif bit == 3:
            mhz = struct.unpack_from("<H", p, off)[0]
        elif bit == 5:
            senal = struct.unpack_from("<b", p, off)[0]
        off += tam
    d = p[largo:]
    if flags is not None and flags & 0x10 and len(d) >= 4:     # FCS al final
        d = d[:-4]
    return d, senal, mhz


def ies(cuerpo):
    out, i = [], 0
    while i + 2 <= len(cuerpo):
        n = cuerpo[i + 1]
        out.append((cuerpo[i], cuerpo[i + 2:i + 2 + n]))
        i += 2 + n
    return out


def info_bss(d, subtipo):
    """beacon/probe resp/probe req -> (ssid, wps, ouis de IEs de fabricante, canal DS, IE de Nintendo).
    La consola anuncia el WPS con el OUI de Nintendo (a4:c0:e1/f4) y su red normal lleva el SSID oculto."""
    ini = 24 + (12 if subtipo in (5, 8) else 0)
    ssid, wps, ouis, canal, nintendo = None, False, [], None, False
    for eid, v in ies(d[ini:]):
        if eid == 0:
            ssid = v.decode("latin-1") if v.strip(b"\x00") else ("(oculto)" if subtipo != 4 else "")
        elif eid == 3 and v:
            canal = v[0]
        elif eid == 221 and len(v) >= 4:
            if v[:4] in (b"\x00\x50\xf2\x04", b"\xa4\xc0\xe1\xf4"):
                wps = True
            if v[:3] == b"\xa4\xc0\xe1":
                nintendo = True
            ouis.append(v[:3].hex(":") + (f"/{v[3]:02x}" if len(v) > 3 else ""))
    return ssid, wps, ouis, canal, nintendo


def eapol_de(d):
    """Cuerpo EAPOL de una trama de datos sin cifrar, o None."""
    fc0, fc1 = d[0], d[1]
    if (fc0 & 0x0c) != 0x08 or fc1 & 0x40:
        return None
    h = 24 + (6 if (fc1 & 0x03) == 0x03 else 0)
    if fc0 & 0x80:
        h += 2 + (4 if fc1 & 0x80 else 0)
    if d[h:h + 8] != b"\xaa\xaa\x03\x00\x00\x00\x88\x8e":
        return None
    return d[h + 8:]


def describir_eapol(e):
    if len(e) < 4:
        return "EAPOL corto"
    tipo = e[1]
    if tipo == 1:
        return "EAPOL-Start"
    if tipo == 3 and len(e) >= 7:
        ki = struct.unpack_from(">H", e, 5)[0]
        ack, mic, ins, seg = ki & 0x80, ki & 0x100, ki & 0x40, ki & 0x200
        n = "1/4" if ack and not mic else "3/4" if ack and mic else "4/4" if seg else "2/4"
        return f"EAPOL-Key {n} (info {ki:04x})"
    if tipo != 0 or len(e) < 8:
        return f"EAPOL tipo {tipo}"
    cod, ident = e[4], e[5]
    txt = f"EAP {EAP_COD.get(cod, cod)} id={ident}"
    if cod in (1, 2) and len(e) > 8:
        t = e[8]
        if t == 1:
            txt += f" Identity «{e[9:].decode('latin-1')}»"
        elif t == 254 and e[9:16] == b"\x00\x37\x2a\x00\x00\x00\x01":
            op, fl = e[16], e[17]
            i = 18 + (2 if fl & 0x02 else 0)
            nombre = {1: "WSC_Start", 2: "WSC_ACK", 3: "WSC_NACK", 4: "WSC_MSG", 5: "WSC_Done", 6: "WSC_FRAG_ACK"}
            txt += f" WSC {nombre.get(op, op)}"
            while i + 4 <= len(e):
                at, n = struct.unpack_from(">HH", e, i)
                if at == 0x1022 and n == 1:
                    txt += f" {WSC_MSG.get(e[i + 4], hex(e[i + 4]))}"
                elif at == 0x1011:
                    txt += f" equipo «{e[i + 4:i + 4 + n].decode('latin-1')}»"
                elif at == 0x1009:
                    txt += f" error {struct.unpack_from('>H', e, i + 4)[0]}" if n == 2 else ""
                i += 4 + n
        else:
            txt += f" tipo {t}"
    return txt


class Analizador:
    """Convierte tramas en hechos legibles (sin repetir los que se repiten mucho) y lleva cuentas."""

    def __init__(self, salida=print):
        self.salida = salida
        self.bss = {}            # bssid -> ssid
        self.wiiu_canal = None
        self.probes = set()
        self.cuentas = {}
        self.datos = {}          # (tx, rx, protegida) -> n
        self.total = 0
        self.inicio = None

    def hecho(self, t, txt):
        self.salida(f"{time.strftime('%H:%M:%S', time.localtime(t))}.{int(t % 1 * 1000):03d}  {txt}")

    def ver(self, t, d, senal=None, mhz=None):
        if d is None or len(d) < 10:
            return
        self.total += 1
        self.inicio = self.inicio or t
        fc0, fc1 = d[0], d[1]
        tipo, sub = (fc0 >> 2) & 3, fc0 >> 4
        dbm = f" {senal} dBm" if senal is not None else ""
        ch = f" ({mhz} MHz)" if mhz else ""
        clave = ("gestión", GESTION.get(sub, sub)) if tipo == 0 else ("control", sub) if tipo == 1 else ("datos",)
        self.cuentas[clave] = self.cuentas.get(clave, 0) + 1
        if tipo == 1 or len(d) < 24:
            return
        a1, a2, a3 = d[4:10], d[10:16], d[16:22]
        if tipo == 0:
            if sub in (5, 8):
                ssid, wps, ouis, canal, nintendo = info_bss(d, sub)
                if self.bss.get(a3) != (ssid, wps):
                    self.bss[a3] = (ssid, wps)
                    if (ssid and ssid.startswith("WiiU")) or nintendo:
                        self.wiiu_canal = canal or self.wiiu_canal
                        self.hecho(t, f"RED WiiU «{ssid}» bssid {mac(a3)} canal {canal}{ch}{dbm} "
                                      f"WPS={'sí' if wps else 'no'} IEs fabricante {ouis}")
            elif sub == 4:
                ssid, wps, ouis, _, _ = info_bss(d, sub)
                k = (a2, ssid)
                if k not in self.probes:
                    self.probes.add(k)
                    self.hecho(t, f"probe req de {mac(a2)} buscando «{ssid or '(cualquiera)'}»{ch}{dbm} "
                                  f"WPS={'sí' if wps else 'no'} IEs {ouis}")
            elif sub == 11 and len(d) >= 30:
                alg, sec, est = struct.unpack_from("<HHH", d, 24)
                self.hecho(t, f"auth {mac(a2)} -> {mac(a1)} alg={alg} seq={sec} estado={est}{dbm}")
            elif sub in (0, 2):
                ssid = next((v.decode("latin-1") for e, v in ies(d[24 + (4 if sub == 0 else 10):]) if e == 0), None)
                self.hecho(t, f"{GESTION[sub]} {mac(a2)} -> {mac(a1)} «{ssid}»{dbm}")
            elif sub in (1, 3) and len(d) >= 30:
                est, aid = struct.unpack_from("<HH", d, 26)
                self.hecho(t, f"{GESTION[sub]} {mac(a2)} -> {mac(a1)} estado={est} aid={aid & 0x3fff}{dbm}")
            elif sub in (10, 12) and len(d) >= 26:
                self.hecho(t, f"{GESTION[sub]} {mac(a2)} -> {mac(a1)} motivo={struct.unpack_from('<H', d, 24)[0]}{dbm}")
            elif sub in (13, 14) and len(d) >= 26:
                self.hecho(t, f"action {mac(a2)} -> {mac(a1)} categoría={d[24]} acción={d[25] if len(d) > 25 else '-'} "
                              f"{d[24:40].hex()}{dbm}")
            return
        e = eapol_de(d)
        if e is not None:
            self.hecho(t, f"{describir_eapol(e)}  {mac(a2)} -> {mac(a1)}{dbm}")
            return
        k = (a2, a1, bool(fc1 & 0x40))
        n = self.datos.get(k, 0) + 1
        self.datos[k] = n
        if n == 1:
            ds = {0: "IBSS", 1: "ToDS", 2: "FromDS", 3: "WDS"}[fc1 & 3]
            self.hecho(t, f"primeros datos {mac(a2)} -> {mac(a1)} (bssid {mac(a3)}) {ds} "
                          f"{'cifrados' if fc1 & 0x40 else 'en claro'} {len(d)} B{dbm}")

    def resumen(self):
        top = sorted(self.datos.items(), key=lambda kv: -kv[1])[:6]
        lin = [f"  tramas {self.total}; " + ", ".join(f"{'/'.join(map(str, k))}={v}" for k, v in
                                                       sorted(self.cuentas.items(), key=lambda kv: -kv[1])[:8])]
        lin += [f"  datos {mac(k[0])} -> {mac(k[1])} {'cif' if k[2] else 'claro'}: {v}" for k, v in top]
        return "\n".join(lin)


# ---------- pcap ----------

class Pcap:
    def __init__(self, ruta):
        self.f = open(ruta, "wb")
        self.f.write(struct.pack("<IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 262144, 127))
        self.ult = time.time()

    def escribir(self, t, p):
        s = int(t)
        self.f.write(struct.pack("<IIII", s, int((t - s) * 1e6), len(p), len(p)) + p)
        if t - self.ult > 1:
            self.f.flush()
            self.ult = t

    def cerrar(self):
        self.f.close()


def leer_pcap(ruta):
    with open(ruta, "rb") as f:
        cab = f.read(24)
        mag = struct.unpack_from("<I", cab)[0]
        fmt = "<" if mag in (0xA1B2C3D4, 0xA1B23C4D) else ">"
        nano = mag in (0xA1B23C4D, 0x4D3CB2A1)
        link = struct.unpack_from(fmt + "I", cab, 20)[0]
        while True:
            h = f.read(16)
            if len(h) < 16:
                return
            s, us, n, _ = struct.unpack(fmt + "IIII", h)
            p = f.read(n)
            yield s + us / (1e9 if nano else 1e6), p, link


# ---------- interfaz ----------

def run(cmd, check=False):
    r = subprocess.run(cmd, capture_output=True, text=True)
    if check and r.returncode:
        raise RuntimeError(f"{' '.join(cmd)}: {r.stderr.strip() or r.stdout.strip()}")
    return r


class Monitor:
    """Pone la interfaz en monitor; si el driver no deja cambiar el tipo, crea una VIF monitor en su phy."""

    def __init__(self, iface):
        self.iface, self.mon, self.vif = iface, iface, False

    def subir(self):
        run(["nmcli", "device", "set", self.iface, "managed", "no"])
        time.sleep(0.5)
        run(["ip", "link", "set", self.iface, "down"])
        r = run(["iw", "dev", self.iface, "set", "type", "monitor"])
        if r.returncode:
            phy = os.path.basename(os.path.realpath(f"/sys/class/net/{self.iface}/phy80211"))
            self.mon, self.vif = "drcmon0", True
            run(["iw", "dev", self.mon, "del"])
            run(["iw", "phy", phy, "interface", "add", self.mon, "type", "monitor"], check=True)
        run(["iw", "dev", self.mon, "set", "monitor", "control", "otherbss"])   # no todos los drivers lo admiten
        run(["ip", "link", "set", self.mon, "up"], check=True)
        tipo = run(["iw", "dev", self.mon, "info"]).stdout
        if "type monitor" not in tipo:
            raise RuntimeError(f"{self.mon} no quedó en monitor:\n{tipo}")

    def canal(self, ch):
        return run(["iw", "dev", self.mon, "set", "channel", str(ch)]).returncode == 0

    def bajar(self):
        if self.vif:
            run(["ip", "link", "set", self.mon, "down"])
            run(["iw", "dev", self.mon, "del"])
        else:
            run(["ip", "link", "set", self.iface, "down"])
            run(["iw", "dev", self.iface, "set", "type", "managed"])
        run(["ip", "link", "set", self.iface, "up"])
        run(["nmcli", "device", "set", self.iface, "managed", "yes"])


def iface_por_defecto():
    raiz = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    for ruta in (os.path.join(raiz, "config", "drc.conf"), "/etc/drc/drc.conf"):
        try:
            for ln in open(ruta):
                if ln.startswith("WIFI_IFACE="):
                    return ln.split("=", 1)[1].split("#")[0].strip().strip("\"'")
        except OSError:
            pass
    return "wlan0"


def usuario():
    u = os.environ.get("SUDO_USER")
    if u:
        pw = pwd.getpwnam(u)
        return pw.pw_dir, pw.pw_uid, pw.pw_gid
    return os.path.expanduser("~"), -1, -1


def analizar(ruta):
    a = Analizador()
    for t, p, link in leer_pcap(ruta):
        if link == 127:
            d, s, m = radiotap(p)
        else:
            d, s, m = p, None, None
        a.ver(t, d, s, m)
    print("Resumen:\n" + a.resumen())


def capturar(a):
    home, uid, gid = usuario()
    os.makedirs(a.salida, exist_ok=True)
    base = os.path.join(a.salida, time.strftime("vinculo-%Y%m%d-%H%M%S"))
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
    an = Analizador(salida)
    try:
        mon.subir()
        canales = [a.canal] if a.canal else (a.canales or CANALES)
        validos = [c for c in canales if mon.canal(c)]
        if not validos:
            raise RuntimeError(f"{mon.mon} no acepta ninguno de los canales {canales}")
        salida(f"[*] {mon.mon} en monitor; canales {validos}; pcap {base}.pcap")
        if not a.canal:
            salida("[*] Buscando la consola: pon la Wii U en modo vinculación (SYNC) para que emita su red WiiU…")
        s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
        s.bind((mon.mon, 0))
        s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8 << 20)
        s.settimeout(0.05)
        idx, fijo = 0, bool(a.canal)
        mon.canal(validos[0])
        cambio = ult_res = time.time()
        fin = time.time() + a.segundos if a.segundos else None
        while corriendo[0] and (fin is None or time.time() < fin):
            ahora = time.time()
            if not fijo and len(validos) > 1 and ahora - cambio >= PERMANENCIA:
                idx = (idx + 1) % len(validos)
                mon.canal(validos[idx])
                cambio = ahora
            if ahora - ult_res >= 10:
                salida(f"[resumen {time.strftime('%H:%M:%S')}]" + ("" if fijo else f" buscando, canal {validos[idx]}")
                       + "\n" + an.resumen())
                if an.total == 0:
                    salida("[!] 0 tramas: el driver no entrega nada en monitor (prueba otro canal o desconecta y "
                           "reconecta el adaptador).")
                ult_res = ahora
            try:
                p = s.recv(65535)
            except socket.timeout:
                continue
            t = time.time()
            pcap.escribir(t, p)
            d, senal, mhz = radiotap(p)
            an.ver(t, d, senal, mhz)
            if not fijo and not a.saltar and an.wiiu_canal:
                fijo = True
                mon.canal(an.wiiu_canal)
                salida(f"[*] Consola encontrada: me quedo en el canal {an.wiiu_canal}. Ahora vincula el mando.")
    except KeyboardInterrupt:
        pass
    finally:
        pcap.cerrar()
        mon.bajar()
        salida("[*] Interfaz devuelta a managed / NetworkManager.\nResumen final:\n" + an.resumen())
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
    ap.add_argument("--canal", type=int, help="fijar este canal (sin buscar)")
    ap.add_argument("--canales", type=lambda s: [int(x) for x in s.replace(",", " ").split()],
                    help="canales donde buscar, p. ej. '36 40 44 48'")
    ap.add_argument("--saltar", action="store_true", help="no fijarse nunca en un canal")
    ap.add_argument("--segundos", type=float, default=0, help="duración (0 = hasta Ctrl+C)")
    ap.add_argument("--salida", default=os.path.join(home, "drc_capturas"))
    ap.add_argument("--analizar", metavar="PCAP", help="leer una captura (sin root) y mostrar los hechos")
    a = ap.parse_args(argv)
    if a.analizar:
        return analizar(a.analizar)
    if os.geteuid() != 0:
        sys.exit("Hace falta root: sudo python3 archivo/captura_vinculo.py")
    return capturar(a)


if __name__ == "__main__":
    sys.exit(main())
