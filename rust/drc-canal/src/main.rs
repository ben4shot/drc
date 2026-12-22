//! drc-canal: elige el canal de 5 GHz del AP del GamePad (lo mismo que `drcd --elegir-canal`, sin libdrc ni
//! Wayland/PipeWire, para poder compilarlo cruzado y estático). Imprime el canal por la salida estándar.
//! Uso: drc-canal [--conf drc.conf] [--iface wlan0]

#[path = "../../drcd/src/canal.rs"]
mod canal;
#[path = "../../drcd/src/config.rs"]
#[allow(dead_code)]
mod config;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut conf: Option<PathBuf> = None;
    let mut iface: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--conf" if i + 1 < args.len() => {
                i += 1;
                conf = Some(PathBuf::from(&args[i]));
            }
            "--iface" if i + 1 < args.len() => {
                i += 1;
                iface = Some(args[i].clone());
            }
            _ => {
                eprintln!("Uso: drc-canal [--conf drc.conf] [--iface wlan0]");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let m = conf
        .or_else(config::default_conf_path)
        .and_then(|p| config::load_conf_file(&p).map_err(|e| eprintln!("[drc-canal] Aviso: {e}")).ok())
        .unwrap_or_default();
    let iface = iface.or_else(|| m.get("WIFI_IFACE").cloned()).unwrap_or_else(|| "wlan0".into());
    let propio = m.get("WIFI_BASE_MAC").cloned().unwrap_or_default();
    println!("{}", canal::resolver_canal(&m, &iface, &propio));
}
