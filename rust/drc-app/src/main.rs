//! Ventanas del Wii U GamePad. Corren como el usuario; lo que necesita root lo hace `drcd`.

mod ajustes;
mod camara;
#[allow(dead_code)]
#[path = "../../drcd/src/config.rs"]
mod config;
mod enlace;
#[allow(dead_code)]
#[path = "../../drcd/src/json.rs"]
mod json;
mod nfc;
mod pad;
mod ui;
mod v_camara;
mod v_menu;
mod v_nfc;
mod v_panel;
mod v_probador;

use std::time::Duration;

const USO: &str = "Uso: drc-app [panel | menu | camara | nfc | probador] [--pagina N] [--pantalla-completa]
  --en-mando                                 la abre en la pantalla del mando (sesión «separate»)
  drc-app camara --v4l2 /dev/videoN          la cámara del mando como cámara web (v4l2loopback)
  drc-app nfc detectar | leer                lee una etiqueta sin abrir la ventana
  drc-app nfc escribir-texto TEXTO | escribir-url URL
  drc-app probador --auto                    comprobaciones que no necesitan usar el mando";

fn nfc_en_terminal(args: &[&str]) -> Option<Result<(), String>> {
    let plazo = Duration::from_secs(20);
    let mut via = nfc::por_drcd;
    let con_sesion = || match enlace::estado().get("valid") {
        Some(1) => Ok(()),
        _ => Err("no hay ninguna sesión con el mando conectado".to_string()),
    };
    Some(match args {
        ["detectar"] => con_sesion().and_then(|_| {
            let e = nfc::detectar(&mut via, plazo).ok_or("No se detectó ninguna etiqueta")?;
            println!("UID {}{}{}", e.uid, if e.solo_lectura { " solo-lectura" } else { "" }, if e.bloqueada { " bloqueada" } else { "" });
            Ok(())
        }),
        ["leer"] => con_sesion().and_then(|_| nfc::leer(&mut via, plazo)).map(|v| {
            for r in &v {
                let (t, d) = r.partes();
                println!("{t}: {d}");
            }
        }),
        ["escribir-texto", t] => con_sesion().and_then(|_| nfc::escribir(&mut via, &nfc::ndef_texto(t), plazo)),
        ["escribir-url", u] => con_sesion().and_then(|_| nfc::escribir(&mut via, &nfc::ndef_url(u), plazo)),
        [] => return None,
        _ => Err(USO.into()),
    })
}

/// Usar el escritorio propio del mando, que `drcd --escritorio separate` deja en /tmp/drc_runtime_<uid>.
fn en_mando() -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid();
    let dir = std::path::PathBuf::from(format!("/tmp/drc_runtime_{uid}"));
    if !dir.join("wayland-drc").exists() {
        return Err("El mando no tiene un escritorio propio abierto (drcd --escritorio separate)".into());
    }
    std::env::set_var("XDG_RUNTIME_DIR", dir);
    std::env::set_var("WAYLAND_DISPLAY", "wayland-drc");
    Ok(())
}

fn main() {
    let todos: Vec<String> = std::env::args().skip(1).collect();
    let mut op = ui::Opciones::default();
    let mut resto: Vec<&str> = vec![];
    let mut it = todos.iter().map(String::as_str);
    while let Some(a) = it.next() {
        match a {
            "-h" | "--help" | "--ayuda" => return println!("{USO}"),
            "--pantalla-completa" => op.completa = true,
            "--en-mando" => {
                op.completa = true;
                if let Err(e) = en_mando() {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
            "--pagina" => op.pagina = it.next().and_then(|n| n.parse().ok()).unwrap_or(0),
            _ => resto.push(a),
        }
    }
    let (que, resto) = resto.split_first().map_or(("panel", &[][..]), |(q, r)| (*q, r));
    let r = match (que, resto) {
        ("panel", []) => v_panel::abrir(op),
        ("menu", []) => v_menu::abrir(op),
        ("camara", []) => v_camara::abrir(op),
        ("camara", ["--v4l2", d]) => camara::a_v4l2(d),
        ("nfc", r) => nfc_en_terminal(r).unwrap_or_else(|| v_nfc::abrir(op)),
        ("probador", []) => v_probador::abrir(op),
        ("probador", ["--auto"]) => {
            let v = pad::automaticas(&enlace::estado(), pad::preguntar_al_mando);
            for (clave, bien, d) in &v {
                println!("[{}] {clave}: {d}", if *bien { "ok" } else { "fallo" });
            }
            std::process::exit(v.iter().any(|(_, b, _)| !b) as i32);
        }
        _ => Err(USO.into()),
    };
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
