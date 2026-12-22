//! Lo que envía el GamePad (entrada, micrófono y cámara), para las ventanas de `drc-app`: leerlo de la red necesita root
//! y ellas corren como el usuario. Socket solo para él; cada paquete va como tipo (1 B), largo (u16 LE) y datos.

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::thread;

use crate::usuario::Usuario;

const DIR: &str = "/run/drcd";
const SOCKET: &str = "/run/drcd/paquetes.sock";

/// Datos UDP de una trama Ethernet que viene del mando, con su tipo: 0 entrada, 1 micrófono, 2 cámara.
fn del_mando(t: &[u8]) -> Option<(u8, &[u8])> {
    if t.get(12..14)? != [8, 0] || *t.get(23)? != 17 || t.get(26..30)? != [192, 168, 1, 11] {
        return None;
    }
    let udp = t.get(14 + (t[14] & 15) as usize * 4..)?;
    let n = |i: usize| Some(u16::from_be_bytes([*udp.get(i)?, *udp.get(i + 1)?]));
    let tipo = match (n(0)?, n(2)?) {
        (50122, 50022) => 0,
        (50121, 50021) => 1,
        (50120, 50020) => 2,
        _ => return None,
    };
    Some((tipo, udp.get(8..n(4)? as usize)?))
}

fn servir(mut c: UnixStream, iface: &str) -> Result<(), String> {
    let mut s = crate::wowl::abrir(iface, 500)?;
    let mut b = [0u8; 4096];
    loop {
        match s.read(&mut b) {
            Ok(n) => {
                if let Some((tipo, d)) = del_mando(&b[..n]) {
                    let mut m = vec![tipo];
                    m.extend((d.len() as u16).to_le_bytes());
                    m.extend(d);
                    c.write_all(&m).map_err(|e| e.to_string())?; // la ventana se cerró
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                // Sin paquetes no se escribe: mirar si el otro lado sigue ahí
                let _ = c.set_nonblocking(true);
                let cerrado = matches!(c.read(&mut b), Ok(0));
                let _ = c.set_nonblocking(false);
                if cerrado {
                    return Ok(());
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub fn publicar(iface: String, u: &Usuario) -> Result<(), String> {
    let _ = fs::create_dir_all(DIR);
    let _ = fs::remove_file(SOCKET);
    let l = UnixListener::bind(SOCKET).map_err(|e| format!("{SOCKET}: {e}"))?;
    let _ = fs::set_permissions(SOCKET, fs::Permissions::from_mode(0o600));
    u.ceder(Path::new(SOCKET));
    thread::Builder::new()
        .name("drcd-paquetes".into())
        .spawn(move || {
            for c in l.incoming().flatten() {
                let iface = iface.clone();
                let _ = thread::Builder::new().name("drcd-paquetes".into()).spawn(move || servir(c, &iface));
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trama(de: [u8; 4], origen: u16, destino: u16, datos: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; 42];
        t[12] = 8;
        t[14] = 0x45;
        t[23] = 17;
        t[26..30].copy_from_slice(&de);
        t[34..36].copy_from_slice(&origen.to_be_bytes());
        t[36..38].copy_from_slice(&destino.to_be_bytes());
        t[38..40].copy_from_slice(&(8 + datos.len() as u16).to_be_bytes());
        t.extend(datos);
        t
    }

    #[test]
    fn solo_lo_que_envia_el_mando() {
        let m = [192, 168, 1, 11];
        let mut t = trama(m, 50120, 50020, b"abc");
        t.extend([0; 9]); // relleno de Ethernet
        assert_eq!(del_mando(&t), Some((2, &b"abc"[..])));
        assert_eq!(del_mando(&trama(m, 50122, 50022, b"x")).unwrap().0, 0);
        assert_eq!(del_mando(&trama(m, 50010, 50010, b"x")), None);
        assert_eq!(del_mando(&trama([192, 168, 1, 10], 50120, 50020, b"x")), None);
        assert_eq!(del_mando(&t[..41]), None);
    }
}
