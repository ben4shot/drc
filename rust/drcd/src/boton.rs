//! Botón de encendido del equipo (`DRC_BOTON_ENCENDER`): una pulsación corta sin sesión abierta enciende el GamePad.

use std::fs::{self, File};
use std::io::Read;
use std::thread;
use std::time::Duration;

use crate::{control, wowl};

const EV_KEY: u16 = 1;
const KEY_POWER: u16 = 116;
/// Más larga es para apagar el equipo (logind).
const CORTA_US: i64 = 3_000_000;

/// Detecta la pulsación corta en los `input_event` de 64 bits: segundos, microsegundos, tipo, código y valor.
#[derive(Default)]
struct Pulsacion(Option<i64>);

impl Pulsacion {
    fn evento(&mut self, e: &[u8; 24]) -> bool {
        let n = |i: usize| i64::from_ne_bytes(e[i..i + 8].try_into().unwrap());
        let t = n(0) * 1_000_000 + n(8);
        let tipo = u16::from_ne_bytes([e[16], e[17]]);
        let codigo = u16::from_ne_bytes([e[18], e[19]]);
        let valor = i32::from_ne_bytes(e[20..24].try_into().unwrap());
        if (tipo, codigo) != (EV_KEY, KEY_POWER) {
            return false;
        }
        match valor {
            1 => self.0 = Some(t),
            0 => return self.0.take().is_some_and(|t0| (0..CORTA_US).contains(&(t - t0))),
            _ => {} // repetición
        }
        false
    }
}

fn abrir(nombre: &str) -> Option<File> {
    let d = fs::read_dir("/sys/class/input").ok()?.flatten().find(|d| {
        d.file_name().to_string_lossy().starts_with("event")
            && fs::read_to_string(d.path().join("device/name")).is_ok_and(|n| n.trim() == nombre)
    })?;
    File::open(std::path::Path::new("/dev/input").join(d.file_name())).ok()
}

/// No vuelve. `nombre`: el del dispositivo de entrada.
pub fn atender(nombre: &str) {
    let mut avisado = false;
    loop {
        if let Some(mut f) = abrir(nombre) {
            eprintln!("[drcd/boton] El botón {nombre} enciende el GamePad");
            let (mut p, mut e) = (Pulsacion::default(), [0u8; 24]);
            while f.read_exact(&mut e).is_ok() {
                if p.evento(&e) && !control::hay_sesion() {
                    eprintln!("[drcd/boton] Pulsado: se enciende el GamePad");
                    wowl::pedir_por_boton();
                }
            }
        } else if !avisado {
            avisado = true;
            eprintln!("[drcd/boton] No está el dispositivo de entrada {nombre}");
        }
        thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(ms: i64, codigo: u16, valor: i32) -> [u8; 24] {
        let mut e = [0u8; 24];
        e[..8].copy_from_slice(&(ms / 1000).to_ne_bytes());
        e[8..16].copy_from_slice(&(ms % 1000 * 1000).to_ne_bytes());
        e[16..18].copy_from_slice(&EV_KEY.to_ne_bytes());
        e[18..20].copy_from_slice(&codigo.to_ne_bytes());
        e[20..].copy_from_slice(&valor.to_ne_bytes());
        e
    }

    #[test]
    fn solo_la_pulsacion_corta() {
        let mut p = Pulsacion::default();
        assert!(!p.evento(&ev(900, KEY_POWER, 0))); // soltar sin haber pulsado
        assert!(!p.evento(&ev(1900, KEY_POWER, 1)));
        assert!(p.evento(&ev(2100, KEY_POWER, 0)));
        assert!(!p.evento(&ev(3000, KEY_POWER, 1)));
        assert!(!p.evento(&ev(9000, KEY_POWER, 0))); // larga: apagar
        assert!(!p.evento(&ev(9100, 114, 1)));
        assert!(!p.evento(&ev(9200, 114, 0)));
    }
}
