//! Comunicación con la sesión de `drcd`: órdenes por su FIFO, estado y paquetes del mando.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const FIFO: &str = "/tmp/drc_ctl";
const RESPUESTAS: &str = "/tmp/drc_ctl.out";
const ESTADO: &str = "/tmp/drc_status";
const PAQUETES: &str = "/run/drcd/paquetes.sock";

/// `false` si no hay sesión: sin lector, abrir la FIFO falla en vez de colgarse.
pub fn enviar(orden: &str) -> bool {
    const O_NONBLOCK: i32 = 0o4000;
    fs::metadata(FIFO).is_ok_and(|m| m.file_type().is_fifo())
        && fs::OpenOptions::new()
            .write(true)
            .custom_flags(O_NONBLOCK)
            .open(FIFO)
            .and_then(|mut f| f.write_all(format!("{orden}\n").as_bytes()))
            .is_ok()
}

/// Envía y espera la primera respuesta nueva que empiece por `prefijo`.
pub fn preguntar(orden: &str, prefijo: &str, plazo: Duration) -> Option<String> {
    let antes = fs::metadata(RESPUESTAS).map_or(0, |m| m.len() as usize);
    if !enviar(orden) {
        return None;
    }
    let t = Instant::now();
    while t.elapsed() < plazo {
        thread::sleep(Duration::from_millis(50));
        let b = fs::read(RESPUESTAS).unwrap_or_default();
        let nuevo = String::from_utf8_lossy(b.get(antes..).unwrap_or(&b)).into_owned();
        // Solo líneas completas
        let fin = nuevo.rfind('\n').map_or(0, |i| i + 1);
        if let Some(l) = nuevo[..fin].lines().find(|l| l.starts_with(prefijo)) {
            return Some(l.to_string());
        }
    }
    None
}

/// «rssi ok 00 05» -> bytes; `None` si falló.
pub fn bytes_de(linea: &str) -> Option<Vec<u8>> {
    let mut t = linea.split_whitespace().skip(1);
    (t.next()? == "ok").then(|| t.map(|x| u8::from_str_radix(x, 16).ok()).collect())?
}

fn leer_estado(texto: &str) -> HashMap<String, i64> {
    texto.split_whitespace().filter_map(|t| t.split_once('=')).filter_map(|(k, v)| Some((k.into(), v.parse().ok()?))).collect()
}

/// /tmp/drc_status, vacío si no es reciente: el fichero sigue ahí al cerrar la sesión.
pub fn estado() -> HashMap<String, i64> {
    let reciente = fs::metadata(ESTADO)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().map_or(true, |d| d < Duration::from_secs(5)));
    if reciente { leer_estado(&fs::read_to_string(ESTADO).unwrap_or_default()) } else { HashMap::new() }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tipo {
    Entrada,
    Micro,
    Camara,
}

/// Entrega a `f` cada paquete del mando hasta que devuelva `false`; se reconecta si la sesión se cierra. `aviso` recibe
/// el motivo cuando no hay datos y "" cuando vuelve a haberlos.
pub fn paquetes(mut f: impl FnMut(Tipo, &[u8]) -> bool, mut aviso: impl FnMut(&str) -> bool) {
    loop {
        match UnixStream::connect(PAQUETES) {
            Ok(mut s) => {
                if !aviso("") {
                    return;
                }
                let mut cab = [0u8; 3];
                let mut d = Vec::new();
                while s.read_exact(&mut cab).is_ok() {
                    d.resize(u16::from_le_bytes([cab[1], cab[2]]) as usize, 0);
                    if s.read_exact(&mut d).is_err() {
                        break;
                    }
                    let tipo = match cab[0] {
                        0 => Tipo::Entrada,
                        1 => Tipo::Micro,
                        _ => Tipo::Camara,
                    };
                    if !f(tipo, &d) {
                        return;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                if !aviso("La sesión del GamePad es de otro usuario") {
                    return;
                }
            }
            Err(_) => {
                if !aviso("No hay ninguna sesión del GamePad abierta") {
                    return;
                }
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// El `drcd` que está junto a este programa o, si no, el del PATH.
pub fn drcd() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.ancestors()
        .skip(1)
        .take(6)
        .flat_map(|d| [d.join("drcd"), d.join("build_local/prefix/bin/drcd")])
        .find(|p| p.is_file())
        .unwrap_or_else(|| "drcd".into())
}

/// Salida de una orden de `drcd` que no necesita root.
pub fn orden(args: &[&str]) -> Result<String, String> {
    let o = Command::new(drcd()).args(args).output().map_err(|e| format!("no se pudo ejecutar drcd: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().trim_start_matches("[drcd] ").to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respuestas_y_estado() {
        assert_eq!(bytes_de("rssi ok 00 c5"), Some(vec![0, 0xc5]));
        assert_eq!(bytes_de("rssi error"), None);
        assert_eq!(bytes_de("rssi ok zz"), None);
        let e = leer_estado("valid=1\nbattery=150 volume=80\nx\ny=z\n");
        assert_eq!((e["valid"], e["battery"], e["volume"], e.len()), (1, 150, 80, 3));
    }
}
