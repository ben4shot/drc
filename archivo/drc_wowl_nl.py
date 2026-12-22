#!/usr/bin/env python3
"""Enciende el GamePad apagado desde un AP sin modo monitor (ath11k del POCO F3): Wake-on-WLAN por nl80211.

En vez de inyectar tramas en monitor (como `drc_wowl.py` en la Pi):
  1. da de alta en el AP una estación para la MAC del mando (NEW_STATION + SET_STATION autorizada, con WME);
  2. le instala la clave WoWL como clave de par CCMP (el firmware empieza en PN=1);
  3. le manda tramas 802.3 con campo de largo (0x0019): mac80211 no les pone cabecera SNAP, así que el cuerpo 802.11
     sale tal cual (25 B = 00 + MAC de la consola + ceros) en una QoS data FromDS, TID 7 (prioridad 263 = 256 + 7);
  4. borra la estación (y con ella la clave).

Uso (root, con el AP del GamePad levantado en el canal donde el mando estuvo por última vez):
  drc_wowl_nl.py --clave-de ARCHIVO --mando aa:bb:cc:dd:ee:01 [--iface wlp1s0] [--copias 200] [--rondas 5]
ARCHIVO es la respuesta de (1,0x08) (los últimos 16 B son la clave) o el blob de (5,0x06).
"""
import argparse
import os
import socket
import struct
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import drc_wowl  # noqa: E402

NETLINK_GENERIC = 16
NLM_F_REQUEST, NLM_F_ACK = 1, 4
NLMSG_ERROR = 2
CTRL_CMD_GETFAMILY, CTRL_ATTR_FAMILY_ID, CTRL_ATTR_FAMILY_NAME = 3, 1, 2

CMD_NEW_KEY, CMD_SET_STATION, CMD_NEW_STATION, CMD_DEL_STATION = 11, 18, 19, 20
A_IFINDEX, A_MAC, A_KEY_DATA, A_KEY_IDX, A_KEY_CIPHER = 3, 6, 7, 8, 9
A_STA_AID, A_STA_LISTEN, A_STA_RATES, A_KEY_TYPE, A_STA_FLAGS2 = 16, 18, 19, 55, 67
F_AUTHORIZED, F_WME, F_AUTHENTICATED, F_ASSOCIATED = 1, 3, 5, 7
CIPHER_CCMP = 0x000FAC04
KEYTYPE_PAIRWISE = 1


def attr(tipo, datos):
    largo = 4 + len(datos)
    return struct.pack("<HH", largo, tipo) + datos + bytes(-largo % 4)


def a_u8(t, v):
    return attr(t, struct.pack("<B", v))


def a_u16(t, v):
    return attr(t, struct.pack("<H", v))


def a_u32(t, v):
    return attr(t, struct.pack("<I", v))


class Genl:
    def __init__(self):
        self.s = socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, NETLINK_GENERIC)
        self.s.bind((0, 0))
        self.seq = 1
        self.fam = self._familia(b"nl80211\0")

    def _pedir(self, fam, cmd, attrs, flags=NLM_F_REQUEST | NLM_F_ACK):
        self.seq += 1
        cuerpo = struct.pack("<BBH", cmd, 1, 0) + b"".join(attrs)
        self.s.send(struct.pack("<IHHII", 16 + len(cuerpo), fam, flags, self.seq, 0) + cuerpo)
        resp = []
        while True:
            d = self.s.recv(65536)
            p = 0
            while p + 16 <= len(d):
                largo, tipo, _f, seq, _pid = struct.unpack_from("<IHHII", d, p)
                if tipo == NLMSG_ERROR:
                    err = struct.unpack_from("<i", d, p + 16)[0]
                    if err:
                        raise OSError(-err, os.strerror(-err))
                    return resp
                resp.append(d[p + 16:p + largo])
                p += (largo + 3) & ~3
            if not flags & NLM_F_ACK:
                return resp

    def _familia(self, nombre):
        for m in self._pedir(0x10, CTRL_CMD_GETFAMILY, [attr(CTRL_ATTR_FAMILY_NAME, nombre)]):
            p = 4
            while p + 4 <= len(m):
                largo, tipo = struct.unpack_from("<HH", m, p)
                if tipo == CTRL_ATTR_FAMILY_ID:
                    return struct.unpack_from("<H", m, p + 4)[0]
                p += (largo + 3) & ~3
        raise OSError("sin familia nl80211")

    def cmd(self, cmd, attrs):
        return self._pedir(self.fam, cmd, attrs)


def flags2(mascara, valor):
    m = sum(1 << b for b in mascara)
    return attr(A_STA_FLAGS2, struct.pack("<II", m, sum(1 << b for b in valor)))


RATES_5G = bytes([0x8C, 0x12, 0x98, 0x24, 0xB0, 0x48, 0x60, 0x6C])


def alta(g, ifidx, mando, clave, aid=7):
    base = [a_u32(A_IFINDEX, ifidx), attr(A_MAC, mando)]
    est = base + [a_u16(A_STA_AID, aid), a_u16(A_STA_LISTEN, 10), attr(A_STA_RATES, RATES_5G)]
    try:
        g.cmd(CMD_NEW_STATION, est + [flags2((F_AUTHENTICATED, F_ASSOCIATED, F_WME),
                                             (F_AUTHENTICATED, F_ASSOCIATED, F_WME))])
    except OSError as e:
        print(f"[wowl] NEW_STATION con auth/assoc: {e}; sin ellas", flush=True)
        g.cmd(CMD_NEW_STATION, est + [flags2((F_WME,), (F_WME,))])
    g.cmd(CMD_NEW_KEY, base + [attr(A_KEY_DATA, clave), a_u8(A_KEY_IDX, 0), a_u32(A_KEY_CIPHER, CIPHER_CCMP),
                               a_u32(A_KEY_TYPE, KEYTYPE_PAIRWISE)])
    g.cmd(CMD_SET_STATION, base + [flags2((F_AUTHORIZED,), (F_AUTHORIZED,))])


def baja(g, ifidx, mando):
    try:
        g.cmd(CMD_DEL_STATION, [a_u32(A_IFINDEX, ifidx), attr(A_MAC, mando)])
    except OSError as e:
        print(f"[wowl] DEL_STATION: {e}", flush=True)


def trama_8023(mando, consola):
    cuerpo = drc_wowl.cuerpo_wake(consola)
    return mando + consola + struct.pack(">H", len(cuerpo)) + cuerpo


def mac(txt):
    return bytes(int(x, 16) for x in txt.split(":"))


def leer_clave(ruta):
    d = open(ruta, "rb").read()
    w = drc_wowl._wowl_de(d) or drc_wowl._wowl_de(d[16:])
    return w[0] if w else d[-16:]


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--clave-de", required=True)
    ap.add_argument("--mando", required=True)
    ap.add_argument("--iface", default="wlp1s0")
    ap.add_argument("--copias", type=int, default=200)
    ap.add_argument("--rondas", type=int, default=5)
    ap.add_argument("--pausa-rondas", type=float, default=1.0)
    ap.add_argument("--espera", type=float, default=0.2, help="segundos entre la última trama y el borrado")
    ap.add_argument("--estadisticas", action="store_true", help="muestra tx/rx de la estación antes de borrarla")
    a = ap.parse_args(argv)
    clave, mando = leer_clave(a.clave_de), mac(a.mando)
    consola = bytes.fromhex(open(f"/sys/class/net/{a.iface}/address").read().strip().replace(":", ""))
    ifidx = socket.if_nametoindex(a.iface)
    g = Genl()
    s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW)
    s.bind((a.iface, 0))
    s.setsockopt(socket.SOL_SOCKET, socket.SO_PRIORITY, 256 + 7)
    t = trama_8023(mando, consola)
    try:
        for r in range(a.rondas):
            alta(g, ifidx, mando, clave)       # clave nueva en cada ronda: el PN vuelve a 1
            n = 0
            for _ in range(a.copias):
                try:
                    s.send(t)
                    n += 1
                except OSError as e:
                    print(f"[wowl] send: {e}", flush=True)
                    break
                time.sleep(0.001)
            time.sleep(a.espera)
            if a.estadisticas:
                import subprocess
                r_ = subprocess.run(["iw", "dev", a.iface, "station", "get", a.mando], capture_output=True, text=True)
                print("".join(l for l in r_.stdout.splitlines(True) if "tx " in l or "rx " in l), end="", flush=True)
            baja(g, ifidx, mando)
            print(f"[wowl] ronda {r + 1}: {n} tramas", flush=True)
            time.sleep(a.pausa_rondas)
    finally:
        baja(g, ifidx, mando)
    return 0


if __name__ == "__main__":
    sys.exit(main())
