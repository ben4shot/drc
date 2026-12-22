use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Parsea un archivo estilo shell `KEY=VALUE` / `KEY="VALUE"` ignorando comentarios `#`.
pub fn parse_conf_str(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let val = strip_quotes_and_comment(v.trim());
        map.insert(key.to_string(), val);
    }
    map
}

fn strip_quotes_and_comment(s: &str) -> String {
    if let Some(dentro) = s.strip_prefix('"') {
        // Como en la shell: \" \\ \$ y \` son ese carácter
        let (mut v, mut c) = (String::new(), dentro.chars().peekable());
        while let Some(ch) = c.next() {
            match ch {
                '"' => return v,
                '\\' => v.push(c.next_if(|n| matches!(n, '"' | '\\' | '$' | '`')).unwrap_or('\\')),
                _ => v.push(ch),
            }
        }
    }
    if s.starts_with('\'') {
        if let Some(end) = s[1..].find('\'') {
            return s[1..1 + end].to_string();
        }
    }
    // Sin comillas: cortar en comentario inline `#`
    match s.find('#') {
        Some(idx) => s[..idx].trim().to_string(),
        None => s.trim().to_string(),
    }
}

/// Carga `drc.conf` y, si define `DRC_PLATFORM` (distinto de "auto"), carga también
/// `<dir>/platforms/<platform>.conf` como valores base (el drc.conf sobreescribe al perfil).
/// Exporta al entorno todas las claves que `libdrc` lee (`DRC_*`, `VSTRM_*`, `TS_*`, `TSF_*`,
/// `VIDEO_BITRATE_*`, `ENABLE_PACING_FQ`) sin pisar variables ya definidas en el entorno.
pub fn load_conf_file(path: &Path) -> Result<HashMap<String, String>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("No se pudo leer {}: {e}", path.display()))?;
    let mut main_cfg = parse_conf_str(&text);

    let mut merged = HashMap::new();
    if let Some(plat) = main_cfg.get("DRC_PLATFORM").cloned() {
        let plat = match plat.as_str() {
            "auto" => {
                let i = env::var("DRC_IFACE").ok().or_else(|| main_cfg.get("WIFI_IFACE").cloned()).unwrap_or_default();
                let d = fs::read_link(format!("/sys/class/net/{i}/device/driver")).unwrap_or_default();
                perfil_del_driver(&d.file_name().unwrap_or_default().to_string_lossy()).to_string()
            }
            _ => plat,
        };
        if !plat.is_empty() {
            let plat_path = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("platforms")
                .join(format!("{plat}.conf"));
            if let Ok(ptxt) = fs::read_to_string(&plat_path) {
                merged.extend(parse_conf_str(&ptxt));
            }
        }
    }
    merged.extend(main_cfg.drain());
    // Ruta relativa = junto a drc.conf, se lance drcd desde donde se lance
    if let Some(v) = merged.get_mut("WIFI_VINCULACION").filter(|v| !v.trim().is_empty()) {
        *v = path.parent().unwrap_or_else(|| Path::new(".")).join(v.trim()).to_string_lossy().into_owned();
    }

    // Propagar variables de transporte/codificador a libdrc sin pisar el entorno explícito
    for (k, v) in &merged {
        let should_export = k.starts_with("DRC_")
            || k.starts_with("VSTRM_")
            || k.starts_with("TS_")
            || k.starts_with("TSF_")
            || k.starts_with("VIDEO_BITRATE_")
            || k == "ENABLE_PACING_FQ";
        if should_export && env::var_os(k).is_none() {
            // SAFETY: llamado al inicio de main() antes de arrancar hilos.
            unsafe { env::set_var(k, v) };
        }
    }
    Ok(merged)
}

/// `DRC_PLATFORM=auto`: perfil de hardware según el driver de la interfaz.
fn perfil_del_driver(driver: &str) -> &'static str {
    match driver {
        d if d.starts_with("rtw89") => "usb-rtw89",
        d if d.starts_with("brcmfmac") => "rpi4-internal",
        _ => "generic",
    }
}

pub fn default_conf_path() -> Option<PathBuf> {
    let etc = PathBuf::from("/etc/drc/drc.conf");
    std::iter::once(etc)
        .chain(raices_repo().into_iter().map(|r| r.join("config/drc.conf")))
        // Sin drc.conf propio, el ejemplo: es la configuración que funciona
        .chain(raices_repo().into_iter().map(|r| r.join("config/drc.conf.example")))
        .find(|p| p.exists())
}

/// Dónde puede estar el repo: /root/drc, el directorio actual y los que contienen al ejecutable
/// (build_local/prefix/bin o rust/drcd/target/release), para poder lanzar drcd desde cualquier sitio.
pub fn raices_repo() -> Vec<PathBuf> {
    let mut v = vec![PathBuf::from("/root/drc"), PathBuf::from(".")];
    if let Ok(exe) = env::current_exe() {
        v.extend(exe.ancestors().skip(1).take(6).map(Path::to_path_buf));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perfil_auto() {
        assert_eq!(perfil_del_driver("rtw89_8852au_git"), "usb-rtw89");
        assert_eq!(perfil_del_driver("brcmfmac"), "rpi4-internal");
        assert_eq!(perfil_del_driver(""), "generic");
    }

    #[test]
    fn parses_shell_style_conf_with_inline_comments() {
        let txt = r#"
# Comentario
DRC_PLATFORM="mi-equipo"
WIFI_CHANNEL=161   # comentario
DRC_SUBME=2
DRC_FRAME_MAX=15000
GAMEPAD_BINDS="HOME+X=close; HOME+A=launcher"
"#;
        let m = parse_conf_str(txt);
        assert_eq!(m.get("DRC_PLATFORM").unwrap(), "mi-equipo");
        assert_eq!(m.get("WIFI_CHANNEL").unwrap(), "161");
        assert_eq!(m.get("DRC_SUBME").unwrap(), "2");
        assert_eq!(m.get("DRC_FRAME_MAX").unwrap(), "15000");
        assert_eq!(m.get("GAMEPAD_BINDS").unwrap(), "HOME+X=close; HOME+A=launcher");
    }
}
