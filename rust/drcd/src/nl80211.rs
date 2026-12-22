//! Lo justo de nl80211 para emitir la trama de encendido desde un AP ya levantado, sin modo monitor (Wi-Fi compartido:
//! en tarjetas como la QCA6390 el adaptador da a la vez Wi-Fi al equipo). Se da de alta en el AP una estación con la MAC
//! del mando y su clave WoWL como clave de par CCMP: el firmware de la radio cifra y empieza en PN = 1.

use std::ffi::c_int;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;

use crate::wowl::Mac;

const NLMSG_ERROR: u16 = 2;
const NUEVA_CLAVE: u8 = 11;
const CAMBIAR_ESTACION: u8 = 18;
const NUEVA_ESTACION: u8 = 19;
const BORRAR_ESTACION: u8 = 20;

fn attr(tipo: u16, datos: &[u8]) -> Vec<u8> {
    let mut a = ((4 + datos.len()) as u16).to_le_bytes().to_vec();
    a.extend(tipo.to_le_bytes());
    a.extend(datos);
    a.resize(a.len().next_multiple_of(4), 0);
    a
}

/// NL80211_ATTR_STA_FLAGS2: máscara y valor. AUTHORIZED = 1, WME = 3, AUTHENTICATED = 5, ASSOCIATED = 7.
fn banderas(bits: &[u32]) -> Vec<u8> {
    let m: u32 = bits.iter().map(|b| 1 << b).sum();
    attr(67, &[m.to_le_bytes(), m.to_le_bytes()].concat())
}

fn mensaje(familia: u16, seq: u32, cmd: u8, attrs: &[u8]) -> Vec<u8> {
    let mut m = ((20 + attrs.len()) as u32).to_le_bytes().to_vec();
    m.extend(familia.to_le_bytes());
    m.extend(5u16.to_le_bytes()); // REQUEST | ACK
    m.extend(seq.to_le_bytes());
    m.extend([0; 4]);
    m.extend([cmd, 1, 0, 0]);
    m.extend(attrs);
    m
}

/// Valor de 16 bits del atributo `tipo` en una respuesta genl (tras su cabecera de 4 B).
fn leer_u16(datos: &[u8], tipo: u16) -> Option<u16> {
    let mut p = 4;
    while let Some(c) = datos.get(p..p + 4) {
        let largo = u16::from_le_bytes([c[0], c[1]]) as usize;
        if largo < 4 {
            return None;
        }
        if u16::from_le_bytes([c[2], c[3]]) == tipo {
            return datos.get(p + 4..p + 6).map(|v| u16::from_le_bytes([v[0], v[1]]));
        }
        p += largo.next_multiple_of(4);
    }
    None
}

pub struct Nl80211 {
    s: File,
    seq: u32,
    familia: u16,
}

impl Nl80211 {
    pub fn abrir() -> Result<Self, String> {
        extern "C" {
            fn socket(d: c_int, t: c_int, p: c_int) -> c_int;
            fn setsockopt(fd: c_int, nivel: c_int, op: c_int, v: *const std::ffi::c_void, l: u32) -> c_int;
        }
        // AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_GENERIC
        let fd = unsafe { socket(16, 3 | 0o2000000, 16) };
        if fd < 0 {
            return Err(format!("netlink: {}", std::io::Error::last_os_error()));
        }
        let espera: [i64; 2] = [5, 0]; // que una respuesta perdida no deje esto colgado
        unsafe { setsockopt(fd, 1, 20, espera.as_ptr().cast(), 16) };
        let mut n = Self { s: unsafe { File::from_raw_fd(fd) }, seq: 0, familia: 0x10 }; // nlctrl
        let r = n.pedir(3, &attr(2, b"nl80211\0"))?; // CTRL_CMD_GETFAMILY por nombre
        n.familia = r.iter().find_map(|m| leer_u16(m, 1)).ok_or("el núcleo no tiene nl80211")?;
        Ok(n)
    }

    fn pedir(&mut self, cmd: u8, attrs: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        self.seq += 1;
        self.s.write_all(&mensaje(self.familia, self.seq, cmd, attrs)).map_err(|e| format!("netlink: {e}"))?;
        let mut resp = Vec::new();
        let mut buf = vec![0u8; 65536];
        loop {
            let n = self.s.read(&mut buf).map_err(|e| format!("netlink: {e}"))?;
            let mut p = 0;
            while p + 16 <= n {
                let largo = u32::from_le_bytes(buf[p..p + 4].try_into().unwrap()) as usize;
                if largo < 16 || p + largo > n {
                    break;
                }
                let datos = &buf[p + 16..p + largo];
                if u16::from_le_bytes([buf[p + 4], buf[p + 5]]) == NLMSG_ERROR {
                    let e = datos.get(..4).map_or(0, |e| i32::from_le_bytes(e.try_into().unwrap()));
                    return if e == 0 { Ok(resp) } else { Err(std::io::Error::from_raw_os_error(-e).to_string()) };
                }
                resp.push(datos.to_vec());
                p += largo.next_multiple_of(4);
            }
        }
    }

    /// Alta de `mando` en el AP `ifindex`, autorizado y con `clave` como clave de par.
    pub fn alta(&mut self, ifindex: u32, mando: &Mac, clave: &[u8; 16]) -> Result<(), String> {
        let base = [attr(3, &ifindex.to_le_bytes()), attr(6, mando)].concat();
        let tasas = [0x8c, 0x12, 0x98, 0x24, 0xb0, 0x48, 0x60, 0x6c]; // 6-54 Mb/s
        let est = [&base[..], &attr(16, &7u16.to_le_bytes()), &attr(18, &10u16.to_le_bytes()), &attr(19, &tasas), &banderas(&[3, 5, 7])];
        self.pedir(NUEVA_ESTACION, &est.concat()).map_err(|e| format!("alta de la estación: {e}"))?;
        let ccmp = 0x000f_ac04u32.to_le_bytes();
        let k = [&base[..], &attr(7, clave), &attr(8, &[0]), &attr(9, &ccmp), &attr(55, &1u32.to_le_bytes())];
        self.pedir(NUEVA_CLAVE, &k.concat()).map_err(|e| format!("clave de la estación: {e}"))?;
        self.pedir(CAMBIAR_ESTACION, &[base, banderas(&[1])].concat()).map_err(|e| format!("autorizar la estación: {e}"))?;
        Ok(())
    }

    pub fn baja(&mut self, ifindex: u32, mando: &Mac) {
        let _ = self.pedir(BORRAR_ESTACION, &[attr(3, &ifindex.to_le_bytes()), attr(6, mando)].concat());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mensajes_bien_formados() {
        assert_eq!(attr(8, &[0]), [5, 0, 8, 0, 0, 0, 0, 0]);
        assert_eq!(banderas(&[1]), [12, 0, 67, 0, 2, 0, 0, 0, 2, 0, 0, 0]);
        let m = mensaje(0x1c, 9, 20, &attr(3, &7u32.to_le_bytes()));
        assert_eq!(m, [28, 0, 0, 0, 0x1c, 0, 5, 0, 9, 0, 0, 0, 0, 0, 0, 0, 20, 1, 0, 0, 8, 0, 3, 0, 7, 0, 0, 0]);
        let r = [vec![1, 2, 0, 0], attr(2, b"nl80211\0"), attr(1, &0x1cu16.to_le_bytes())].concat();
        assert_eq!((leer_u16(&r, 1), leer_u16(&r, 9)), (Some(0x1c), None));
    }

    #[test]
    fn el_nucleo_contesta() {
        if let Ok(n) = Nl80211::abrir() {
            assert!(n.familia > 0x10);
        }
    }
}
