//! `--reservar-wifi` / `--liberar-wifi`: que NetworkManager ignore (o vuelva a llevar) el adaptador del GamePad.
//! Que lo suelte en cada arranque cuesta ~2,7 s con rtw89. Va por su MAC de fábrica: el nombre de la interfaz cambia
//! con el puerto USB.

use std::fs;
use std::path::{Path, PathBuf};

use crate::ap::{comprobar_interfaz, mac_de_fabrica, run_quiet, salida};

const DIR: &str = "/etc/NetworkManager/conf.d";

fn ruta(dir: &Path, mac: &str) -> PathBuf {
    dir.join(format!("90-drcd-{}.conf", mac.replace(':', "")))
}

/// Sección [device] propia: no pisa el `unmanaged-devices` que tenga el usuario en otro archivo.
fn contenido(mac: &str) -> String {
    format!(
        "# Lo escribe `drcd --reservar-wifi`: este adaptador es solo para el GamePad. Se quita con `drcd --liberar-wifi`.\n\
         [device-drcd-{}]\nmatch-device=mac:{mac}\nmanaged=0\n",
        mac.replace(':', "")
    )
}

/// Tramo inicial de GENERAL.STATE de nmcli («100 (conectado)» -> 100).
fn estado(t: &str) -> Option<u32> {
    t.split_whitespace().next()?.parse().ok()
}

fn estado_nm(iface: &str) -> Result<u32, String> {
    salida("nmcli", &["-g", "GENERAL.STATE", "device", "show", iface])
        .as_deref()
        .and_then(estado)
        .ok_or_else(|| "NetworkManager no está en marcha o no conoce el adaptador: no hay nada que cambiar".into())
}

pub fn reservar(iface: &str) -> Result<(), String> {
    comprobar_interfaz(iface)?;
    // de 40 a 100: conectándose o conectado
    if estado_nm(iface)? >= 40 {
        return Err(format!(
            "{iface} está conectado a una red Wi-Fi: reservarlo te cortaría la conexión. \
             Desconéctalo antes, o usa otro adaptador con --iface"
        ));
    }
    let mac = mac_de_fabrica(iface).ok_or_else(|| format!("no se pudo leer la MAC de fábrica de {iface}"))?;
    let p = ruta(Path::new(DIR), &mac);
    fs::create_dir_all(DIR)
        .and_then(|_| fs::write(&p, contenido(&mac)))
        .map_err(|e| format!("no se pudo escribir {}: {e}", p.display()))?;
    run_quiet("nmcli", &["general", "reload", "conf"]);
    run_quiet("nmcli", &["device", "set", iface, "managed", "no"]); // efecto inmediato
    eprintln!("[drcd/wifi] {iface} ({mac}) reservado para el GamePad: NetworkManager ya no lo usará.");
    eprintln!("[drcd/wifi] Para volver a usarlo como Wi-Fi: drcd --liberar-wifi   (configuración en {})", p.display());
    Ok(())
}

pub fn liberar(iface: &str) -> Result<(), String> {
    comprobar_interfaz(iface)?;
    let mac = mac_de_fabrica(iface).ok_or_else(|| format!("no se pudo leer la MAC de fábrica de {iface}"))?;
    let p = ruta(Path::new(DIR), &mac);
    if !p.exists() {
        eprintln!("[drcd/wifi] {iface} no estaba reservado.");
        return Ok(());
    }
    fs::remove_file(&p).map_err(|e| format!("no se pudo borrar {}: {e}", p.display()))?;
    run_quiet("nmcli", &["general", "reload", "conf"]);
    run_quiet("nmcli", &["device", "set", iface, "managed", "yes"]);
    eprintln!("[drcd/wifi] {iface} ({mac}) devuelto a NetworkManager.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn va_por_mac_y_no_por_nombre() {
        let m = "02:75:0c:00:00:4f";
        assert_eq!(ruta(Path::new("/x"), m), Path::new("/x/90-drcd-02750c00004f.conf"));
        let c = contenido(m);
        assert!(c.contains("\n[device-drcd-02750c00004f]\nmatch-device=mac:02:75:0c:00:00:4f\nmanaged=0\n"));
    }

    #[test]
    fn estado_de_nmcli() {
        assert_eq!(estado("100 (conectado)\n"), Some(100));
        assert_eq!(estado("30 (disconnected)"), Some(30));
        assert_eq!(estado(""), None);
    }
}
