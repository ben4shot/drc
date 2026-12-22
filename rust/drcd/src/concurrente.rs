//! Concurrencia Wi-Fi (AP 5 GHz + STA cliente) para cualquier tarjeta dual-band en Linux.
//!
//! Inspecciona las capacidades del phy con `iw phy <phy> info` (`valid interface combinations`)
//! y el estado de la interfaz cliente (`iw dev <iface> info` / `link`):
//!
//!   * **Multicanal (`#channels >= 2` con `managed` + `AP`)**: crea una interfaz virtual AP (`drcap0`
//!     por defecto) en el mismo phy sin tocar ni desconectar la interfaz Wi-Fi principal. Que el phy
//!     admita 2 canales no garantiza 2 radios (DBS): puede ser MCC, una sola radio saltando de canal,
//!     lo que da tirones al vídeo. Por eso, si el cliente está en un canal de 5 GHz válido para el
//!     GamePad, el AP se fuerza a ese mismo canal (nunca hay salto de canal); si está en 2,4 GHz, el
//!     AP va al canal elegido y, si `wpa_cli` responde, se restringen en RAM los escaneos del
//!     cliente a 2,4 GHz (se restauran al cerrar).
//!   * **SCC (`#channels == 1` con `managed` + `AP`)**: si la interfaz cliente ya está conectada
//!     en un canal de 5 GHz compatible con el GamePad (`36/40/44/48/149/153/157/161`), crea
//!     `drcap0` y fuerza el AP en ese mismo canal (compartiendo tiempo de aire).
//!   * **Dedicado**: cuando la tarjeta no soporta `AP + managed`, no está en un canal compatible
//!     (en modo `auto`) o `WIFI_CONCURRENT=off`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::canal::{canal_de_freq, CANALES_POR_DEFECTO};

pub const AP_IFACE_POR_DEFECTO: &str = "drcap0";
pub const FREQS_24GHZ: &str =
    "2412 2417 2422 2427 2432 2437 2442 2447 2452 2457 2462 2467 2472";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModoReq {
    Auto,
    On,
    Off,
}

impl ModoReq {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" | "si" | "yes" => Self::On,
            "off" | "0" | "false" | "no" => Self::Off,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModoResuelto {
    Dbs,
    Scc,
    Dedicado,
}

impl ModoResuelto {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dbs => "dbs",
            Self::Scc => "scc",
            Self::Dedicado => "dedicated",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapacidadesPhy {
    pub soporta_ap_sta: bool,
    pub max_canales: u32,
    pub tiene_24ghz: bool,
    pub tiene_5ghz: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EstadoSta {
    pub tipo: Option<String>,
    pub conectado: bool,
    pub canal: Option<u32>,
    pub freq_mhz: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanConcurrente {
    pub modo: ModoResuelto,
    pub ap_iface: String,
    pub sta_iface: String,
    pub crear_vif: bool,
    pub canal_forzado: Option<u32>,
    pub restringir_escaneo_24: bool,
    pub avisos: Vec<String>,
}

/// Extrae el número entero que sigue a `clave` (saltando espacios y `<=`).
fn extraer_limite_tras(texto: &str, clave: &str) -> Option<u32> {
    let pos = texto.find(clave)?;
    let resto = &texto[pos + clave.len()..];
    let resto = resto.trim_start();
    let resto = resto.strip_prefix("<=").unwrap_or(resto).trim_start();
    let digits: String = resto.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Si una entrada de `valid interface combinations` permite 1 `managed` + 1 `AP` simultáneos,
/// devuelve su `#channels` (por defecto 1); si no, `None`.
fn combinacion_permite_ap_sta(combo: &str) -> Option<u32> {
    let mut grupos: Vec<(Vec<String>, u32)> = Vec::new();
    let mut resto = combo;
    while let Some(ini) = resto.find("#{") {
        let despues = &resto[ini + 2..];
        let Some(fin) = despues.find('}') else { break };
        let tipos: Vec<String> = despues[..fin]
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let tras_llave = &despues[fin + 1..];
        if let Some(lim) = extraer_limite_tras(tras_llave, "<=") {
            grupos.push((tipos, lim));
        }
        resto = tras_llave;
    }

    if grupos.is_empty() {
        return None;
    }

    let total_limite = extraer_limite_tras(combo, "total")
        .unwrap_or_else(|| grupos.iter().map(|(_, l)| *l).sum());
    if total_limite < 2 {
        return None;
    }

    let canales = extraer_limite_tras(combo, "#channels").unwrap_or(1);

    let managed_grupos: Vec<(usize, u32)> = grupos
        .iter()
        .enumerate()
        .filter(|(_, (tipos, lim))| *lim >= 1 && tipos.iter().any(|t| t == "managed"))
        .map(|(i, (_, lim))| (i, *lim))
        .collect();
    let ap_grupos: Vec<(usize, u32)> = grupos
        .iter()
        .enumerate()
        .filter(|(_, (tipos, lim))| *lim >= 1 && tipos.iter().any(|t| t == "AP"))
        .map(|(i, (_, lim))| (i, *lim))
        .collect();

    let posible = managed_grupos.iter().any(|&(mi, mlim)| {
        ap_grupos
            .iter()
            .any(|&(ai, _)| mi != ai || mlim >= 2)
    });

    if posible {
        Some(canales)
    } else {
        None
    }
}

/// Analiza la salida de `iw phy <phy> info`.
pub fn analizar_phy_info(texto: &str) -> CapacidadesPhy {
    let mut max_canales = 0u32;
    let mut en_combos = false;
    let mut indent_combos = 0usize;
    let mut combo_actual = String::new();
    let mut tiene_24 = false;
    let mut tiene_5 = false;

    let cerrar_combo = |combo: &mut String, max_ch: &mut u32| {
        if combo.is_empty() {
            return;
        }
        if let Some(ch) = combinacion_permite_ap_sta(combo) {
            if ch > *max_ch {
                *max_ch = ch;
            }
        }
        combo.clear();
    };

    for linea in texto.lines() {
        let trimmed = linea.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Frecuencias activas: "* 2412.0 MHz [1] ..." o "* 5180 MHz [36] ..."
        if let Some(tras_ast) = trimmed.strip_prefix('*') {
            if !trimmed.contains("(disabled)") {
                let tok = tras_ast.trim_start().split_whitespace().next().unwrap_or("");
                let mhz_str = tok.split('.').next().unwrap_or("");
                if let Ok(mhz) = mhz_str.parse::<u32>() {
                    if tras_ast.contains("MHz") {
                        if (2400..=2500).contains(&mhz) {
                            tiene_24 = true;
                        } else if (5000..=5900).contains(&mhz) {
                            tiene_5 = true;
                        }
                    }
                }
            }
        }

        let indent = linea.len() - linea.trim_start_matches([' ', '\t']).len();
        if trimmed
            .to_ascii_lowercase()
            .starts_with("valid interface combinations:")
        {
            en_combos = true;
            indent_combos = indent;
            continue;
        }

        if en_combos {
            if indent <= indent_combos {
                cerrar_combo(&mut combo_actual, &mut max_canales);
                en_combos = false;
                continue;
            }
            if let Some(tras_ast) = trimmed.strip_prefix('*') {
                cerrar_combo(&mut combo_actual, &mut max_canales);
                combo_actual.push_str(tras_ast.trim());
            } else if !combo_actual.is_empty() {
                combo_actual.push(' ');
                combo_actual.push_str(trimmed);
            }
        }
    }
    cerrar_combo(&mut combo_actual, &mut max_canales);

    CapacidadesPhy {
        soporta_ap_sta: max_canales > 0,
        max_canales,
        tiene_24ghz: tiene_24,
        tiene_5ghz: tiene_5,
    }
}

/// Analiza la salida de `iw dev <iface> info` y `iw dev <iface> link`.
pub fn analizar_estado_sta(info: &str, link: &str) -> EstadoSta {
    let mut st = EstadoSta::default();

    for linea in info.lines() {
        let l = linea.trim();
        if let Some(t) = l.strip_prefix("type ") {
            st.tipo = Some(t.trim().to_string());
        } else if let Some(resto) = l.strip_prefix("channel ") {
            let mut partes = resto.split_whitespace();
            if let Some(ch_s) = partes.next() {
                if let Ok(ch) = ch_s.parse::<u32>() {
                    st.canal = Some(ch);
                }
            }
            if let Some(p_ini) = resto.find('(') {
                let mhz_s: String = resto[p_ini + 1..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(mhz) = mhz_s.parse::<u32>() {
                    st.freq_mhz = Some(mhz);
                }
            }
        }
    }

    if !link.trim().is_empty() {
        if link.contains("Connected to ") {
            st.conectado = true;
        }
        for linea in link.lines() {
            let l = linea.trim();
            if let Some(resto) = l.strip_prefix("freq:") {
                let mhz_s: String = resto
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(mhz) = mhz_s.parse::<u32>() {
                    st.freq_mhz = Some(mhz);
                    if st.canal.is_none() {
                        st.canal = canal_de_freq(mhz);
                    }
                }
            }
        }
    } else if st.tipo.as_deref() == Some("managed") && st.canal.is_some() {
        st.conectado = true;
    }

    st
}

/// Extrae los canales candidatos de `DRC_CHANNELS` (o los 8 no-DFS por defecto).
pub fn canales_candidatos(conf: &HashMap<String, String>) -> Vec<u32> {
    let lista: Vec<u32> = std::env::var("DRC_CHANNELS")
        .ok()
        .or_else(|| conf.get("DRC_CHANNELS").cloned())
        .map(|s| {
            s.split(|c: char| c.is_whitespace() || c == ',')
                .filter_map(|t| t.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    if lista.is_empty() {
        CANALES_POR_DEFECTO.to_vec()
    } else {
        lista
    }
}

/// Decide el plan Wi-Fi (DBS, SCC o dedicado) a partir de las capacidades y estado actual.
pub fn decidir_plan(
    req: ModoReq,
    sta_iface: &str,
    ap_iface: &str,
    caps: &CapacidadesPhy,
    sta: &EstadoSta,
    canales_gamepad: &[u32],
) -> Result<PlanConcurrente, String> {
    if req == ModoReq::Off {
        return Ok(PlanConcurrente {
            modo: ModoResuelto::Dedicado,
            ap_iface: sta_iface.to_string(),
            sta_iface: sta_iface.to_string(),
            crear_vif: false,
            canal_forzado: None,
            restringir_escaneo_24: false,
            avisos: Vec::new(),
        });
    }

    // Si ya nos pasaron una interfaz en modo AP, no crear otro nivel
    if sta.tipo.as_deref() == Some("AP") {
        return Ok(PlanConcurrente {
            modo: ModoResuelto::Dedicado,
            ap_iface: sta_iface.to_string(),
            sta_iface: sta_iface.to_string(),
            crear_vif: false,
            canal_forzado: None,
            restringir_escaneo_24: false,
            avisos: Vec::new(),
        });
    }

    let ap_if = if ap_iface.is_empty() || ap_iface == sta_iface {
        AP_IFACE_POR_DEFECTO
    } else {
        ap_iface
    };

    let mut avisos = Vec::new();

    if caps.soporta_ap_sta && caps.max_canales >= 2 {
        let mut restringir_24 = true;
        let mut canal_forzado = None;
        if sta.conectado {
            if let Some(ch) = sta.canal {
                if ch > 14 && canales_gamepad.contains(&ch) {
                    // Mismo canal: sin salto de canal aunque el phy sea MCC (una sola radio)
                    restringir_24 = false;
                    canal_forzado = Some(ch);
                    avisos.push(format!(
                        "[drcd/wifi] {sta_iface} está en 5 GHz (canal {ch}): el AP {ap_if} usa el mismo \
                         canal para no saltar de canal (comparten tiempo de aire; mejor Wi-Fi en 2,4 GHz)."
                    ));
                } else if ch > 14 {
                    restringir_24 = false;
                    avisos.push(format!(
                        "[drcd/wifi] Aviso: {sta_iface} está en 5 GHz (canal {ch}, no válido para el GamePad): \
                         el AP irá a otro canal de 5 GHz y, si la tarjeta no es DBS, la radio saltará entre \
                         ambos (tirones). Conecta el Wi-Fi en 2,4 GHz o en {}.",
                        canales_gamepad.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("/")
                    ));
                } else {
                    avisos.push(format!(
                        "[drcd/wifi] Concurrencia DBS (#channels <= {}): AP {ap_if} en 5 GHz \
                         mientras {sta_iface} sigue en 2,4 GHz (canal {ch}).",
                        caps.max_canales
                    ));
                }
            }
        } else {
            avisos.push(format!(
                "[drcd/wifi] Concurrencia DBS (#channels <= {}): AP virtual {ap_if} en 5 GHz; \
                 {sta_iface} queda libre para Wi-Fi cliente (2,4 GHz recomendado).",
                caps.max_canales
            ));
        }
        return Ok(PlanConcurrente {
            modo: ModoResuelto::Dbs,
            ap_iface: ap_if.to_string(),
            sta_iface: sta_iface.to_string(),
            crear_vif: true,
            canal_forzado,
            restringir_escaneo_24: restringir_24,
            avisos,
        });
    }

    if caps.soporta_ap_sta && caps.max_canales == 1 {
        if sta.conectado {
            if let Some(ch) = sta.canal {
                if canales_gamepad.contains(&ch) {
                    avisos.push(format!(
                        "[drcd/wifi] Concurrencia mismo canal (#channels <= 1): AP {ap_if} \
                         compartirá el canal 5 GHz {ch} con {sta_iface} (comparten tiempo de aire)."
                    ));
                    return Ok(PlanConcurrente {
                        modo: ModoResuelto::Scc,
                        ap_iface: ap_if.to_string(),
                        sta_iface: sta_iface.to_string(),
                        crear_vif: true,
                        canal_forzado: Some(ch),
                        restringir_escaneo_24: false,
                        avisos,
                    });
                }
            }
        }

        let ch_desc = match (sta.conectado, sta.canal) {
            (true, Some(ch)) => format!("canal {ch}"),
            _ => "sin conexión".into(),
        };
        let lista_ch: Vec<String> = canales_gamepad.iter().map(|c| c.to_string()).collect();
        let motivo = format!(
            "La tarjeta de {sta_iface} solo soporta 1 canal a la vez (#channels <= 1) y está en {ch_desc}. \
             Para Wi-Fi simultáneo en esta tarjeta, conecta {sta_iface} a una red de 5 GHz en canal {}.",
            lista_ch.join("/")
        );
        if req == ModoReq::On {
            return Err(motivo);
        }
        avisos.push(format!(
            "[drcd/wifi] {motivo} Se usa modo dedicado en {sta_iface}."
        ));
        return Ok(PlanConcurrente {
            modo: ModoResuelto::Dedicado,
            ap_iface: sta_iface.to_string(),
            sta_iface: sta_iface.to_string(),
            crear_vif: false,
            canal_forzado: None,
            restringir_escaneo_24: false,
            avisos,
        });
    }

    let motivo =
        format!("La tarjeta de {sta_iface} no soporta AP + managed simultáneos (iw phy info).");
    if req == ModoReq::On {
        return Err(motivo);
    }
    avisos.push(format!(
        "[drcd/wifi] {motivo} Se usa modo dedicado en {sta_iface}."
    ));
    Ok(PlanConcurrente {
        modo: ModoResuelto::Dedicado,
        ap_iface: sta_iface.to_string(),
        sta_iface: sta_iface.to_string(),
        crear_vif: false,
        canal_forzado: None,
        restringir_escaneo_24: false,
        avisos,
    })
}

fn ejecutar_texto(prog: &str, args: &[&str]) -> String {
    Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn ejecutar_silencioso(prog: &str, args: &[&str]) {
    let _ = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn phy_de_iface(iface: &str) -> Option<String> {
    let ruta = format!("/sys/class/net/{iface}/phy80211");
    let destino = fs::canonicalize(ruta).ok()?;
    destino.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Sondea el hardware real (`iw`) y resuelve el plan concurrente o dedicado.
pub fn sondear_plan(
    req: ModoReq,
    sta_iface: &str,
    ap_iface: &str,
    canales_gamepad: &[u32],
) -> Result<PlanConcurrente, String> {
    if req == ModoReq::Off {
        return decidir_plan(
            ModoReq::Off,
            sta_iface,
            ap_iface,
            &CapacidadesPhy::default(),
            &EstadoSta::default(),
            canales_gamepad,
        );
    }
    let Some(phy) = phy_de_iface(sta_iface) else {
        if req == ModoReq::On {
            return Err(format!("No se encontró phy80211 para {sta_iface}."));
        }
        return Ok(PlanConcurrente {
            modo: ModoResuelto::Dedicado,
            ap_iface: sta_iface.to_string(),
            sta_iface: sta_iface.to_string(),
            crear_vif: false,
            canal_forzado: None,
            restringir_escaneo_24: false,
            avisos: Vec::new(),
        });
    };

    let phy_info = ejecutar_texto("iw", &["phy", &phy, "info"]);
    let dev_info = ejecutar_texto("iw", &["dev", sta_iface, "info"]);
    let dev_link = ejecutar_texto("iw", &["dev", sta_iface, "link"]);

    let caps = analizar_phy_info(&phy_info);
    let sta = analizar_estado_sta(&dev_info, &dev_link);
    decidir_plan(req, sta_iface, ap_iface, &caps, &sta, canales_gamepad)
}

/// Crea la interfaz virtual AP en el mismo phy que `sta_iface` y la deja fuera de NetworkManager.
/// Si ya existe en ese phy es un resto de una sesión anterior (cierre con `kill -9`): se borra y se
/// crea de nuevo, así siempre es nuestra y se borra al cerrar. Si existe en otro phy (o es la propia
/// interfaz cliente) es una interfaz ajena y no se toca: error. Devuelve `Ok(true)` al crearla.
pub fn crear_vif_ap(
    sta_iface: &str,
    ap_iface: &str,
    mac: Option<&str>,
) -> Result<bool, String> {
    let Some(phy) = phy_de_iface(sta_iface) else {
        return Err(format!("No se encontró phy80211 para {sta_iface}."));
    };
    if ap_iface == sta_iface {
        return Err(format!("La interfaz AP no puede ser la cliente ({sta_iface})."));
    }

    let mut creada = false;
    if Path::new(&format!("/sys/class/net/{ap_iface}")).exists() {
        match phy_de_iface(ap_iface) {
            Some(p) if p == phy => {
                eprintln!("[drcd/wifi] {ap_iface} quedó de una sesión anterior: se vuelve a crear.");
                eliminar_vif_ap(ap_iface);
            }
            otro => {
                return Err(format!(
                    "{ap_iface} ya existe y no es una interfaz virtual de {phy} ({}); \
                     elige otro WIFI_AP_IFACE.",
                    otro.unwrap_or_else(|| "sin phy80211".into())
                ));
            }
        }
    }
    if !Path::new(&format!("/sys/class/net/{ap_iface}")).exists() {
        let mut args = vec!["phy", &phy, "interface", "add", ap_iface, "type", "__ap"];
        if let Some(m) = mac.filter(|s| !s.is_empty()) {
            args.push("addr");
            args.push(m);
        }
        let mut res = Command::new("iw")
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("No se pudo ejecutar iw: {e}"))?;

        if !res.status.success() && mac.is_some() {
            // Algunos drivers no aceptan `addr` al crear la VIF; crear sin MAC y fijarla luego con `ip`
            res = Command::new("iw")
                .args(["phy", &phy, "interface", "add", ap_iface, "type", "__ap"])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("No se pudo ejecutar iw: {e}"))?;
        }
        if !res.status.success() {
            let err = String::from_utf8_lossy(&res.stderr);
            let out = String::from_utf8_lossy(&res.stdout);
            return Err(format!(
                "No se pudo crear {ap_iface} en {phy}: {}",
                if err.trim().is_empty() { out.trim() } else { err.trim() }
            ));
        }
        creada = true;
    }

    // Dejar la VIF fuera de NetworkManager sin tocar la interfaz cliente
    ejecutar_silencioso("nmcli", &["device", "set", ap_iface, "managed", "no"]);
    Ok(creada)
}

/// Elimina la interfaz virtual AP si existe.
pub fn eliminar_vif_ap(ap_iface: &str) {
    if !Path::new(&format!("/sys/class/net/{ap_iface}")).exists() {
        return;
    }
    ejecutar_silencioso("ip", &["addr", "flush", "dev", ap_iface]);
    ejecutar_silencioso("ip", &["link", "set", "dev", ap_iface, "down"]);
    ejecutar_silencioso("iw", &["dev", ap_iface, "del"]);
}

/// Restringe temporalmente (solo en RAM, sin modificar perfiles de NM) el escaneo de
/// `wpa_supplicant` en `sta_iface` a 2,4 GHz. Devuelve `true` si `wpa_cli` aceptó el cambio.
pub fn restringir_escaneo_24ghz(sta_iface: &str, activar: bool) -> bool {
    let val = if activar { FREQS_24GHZ } else { "" };
    Command::new("wpa_cli")
        .args(["-i", sta_iface, "set", "freq_list", val])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("OK"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHY_QCA6390_DBS: &str = "\
Wiphy phy0
\tBand 1:
\t\tFrequencies:
\t\t\t* 2412.0 MHz [1] (20.0 dBm)
\t\t\t* 2462.0 MHz [11] (20.0 dBm)
\tBand 2:
\t\tFrequencies:
\t\t\t* 5180.0 MHz [36] (20.0 dBm)
\t\t\t* 5805.0 MHz [161] (20.0 dBm)
\tvalid interface combinations:
\t\t * #{ managed } <= 1, #{ AP, P2P-client, P2P-GO } <= 1, #{ P2P-device } <= 1,
\t\t   total <= 3, #channels <= 2, STA/AP BI must match
\tHT Capability overrides:
";

    const PHY_RTW89_SCC: &str = "\
Wiphy phy1
\tBand 1:
\t\tFrequencies:
\t\t\t* 2412 MHz [1] (20.0 dBm)
\tBand 2:
\t\tFrequencies:
\t\t\t* 5180 MHz [36] (20.0 dBm)
\tvalid interface combinations:
\t\t * #{ managed, AP } <= 2,
\t\t   total <= 2, #channels <= 1
\tDevice supports scan flush.
";

    const PHY_SOLO_UNO: &str = "\
Wiphy phy2
\tvalid interface combinations:
\t\t * #{ managed, AP } <= 1,
\t\t   total <= 1, #channels <= 1
";

    const PHY_SIN_AP: &str = "\
Wiphy phy3
\tvalid interface combinations:
\t\t * #{ managed } <= 1, #{ P2P-device } <= 1,
\t\t   total <= 2, #channels <= 1
";

    #[test]
    fn parsea_dbs_ath11k() {
        let c = analizar_phy_info(PHY_QCA6390_DBS);
        assert!(c.soporta_ap_sta);
        assert_eq!(c.max_canales, 2);
        assert!(c.tiene_24ghz);
        assert!(c.tiene_5ghz);
    }

    #[test]
    fn parsea_grupo_compartido_scc() {
        let c = analizar_phy_info(PHY_RTW89_SCC);
        assert!(c.soporta_ap_sta);
        assert_eq!(c.max_canales, 1);
    }

    #[test]
    fn rechaza_grupo_compartido_con_limite_uno() {
        let c = analizar_phy_info(PHY_SOLO_UNO);
        assert!(!c.soporta_ap_sta);
        assert_eq!(c.max_canales, 0);
    }

    #[test]
    fn rechaza_phy_sin_ap() {
        let c = analizar_phy_info(PHY_SIN_AP);
        assert!(!c.soporta_ap_sta);
        assert_eq!(c.max_canales, 0);
    }

    #[test]
    fn parsea_estado_sta_conectado_24_y_5() {
        let info24 = "Interface wlsta0\n\ttype managed\n\tchannel 6 (2437 MHz), width: 20 MHz\n";
        let link24 = "Connected to 02:00:00:00:00:01 (on wlsta0)\n\tSSID: mi-red\n\tfreq: 2437\n";
        let s = analizar_estado_sta(info24, link24);
        assert_eq!(s.tipo.as_deref(), Some("managed"));
        assert!(s.conectado);
        assert_eq!(s.canal, Some(6));
        assert_eq!(s.freq_mhz, Some(2437));

        let info5 = "Interface wlan0\n\ttype managed\n";
        let link5 = "Connected to aa:bb:cc:dd:ee:ff (on wlan0)\n\tfreq: 5180\n";
        let s5 = analizar_estado_sta(info5, link5);
        assert!(s5.conectado);
        assert_eq!(s5.canal, Some(36));
    }

    #[test]
    fn plan_dbs_con_sta_en_24ghz() {
        let caps = analizar_phy_info(PHY_QCA6390_DBS);
        let sta = EstadoSta {
            tipo: Some("managed".into()),
            conectado: true,
            canal: Some(11),
            freq_mhz: Some(2462),
        };
        let p = decidir_plan(ModoReq::Auto, "wlan0", "drcap0", &caps, &sta, &CANALES_POR_DEFECTO)
            .unwrap();
        assert_eq!(p.modo, ModoResuelto::Dbs);
        assert_eq!(p.ap_iface, "drcap0");
        assert!(p.crear_vif);
        assert_eq!(p.canal_forzado, None);
        assert!(p.restringir_escaneo_24);
    }

    #[test]
    fn plan_multicanal_con_sta_en_5ghz_valido_fuerza_mismo_canal() {
        let caps = analizar_phy_info(PHY_QCA6390_DBS);
        let sta = EstadoSta {
            tipo: Some("managed".into()),
            conectado: true,
            canal: Some(149),
            freq_mhz: Some(5745),
        };
        let p = decidir_plan(ModoReq::Auto, "wlan0", "drcap0", &caps, &sta, &CANALES_POR_DEFECTO)
            .unwrap();
        assert_eq!(p.modo, ModoResuelto::Dbs);
        assert!(!p.restringir_escaneo_24);
        assert_eq!(p.canal_forzado, Some(149));
        assert!(p.avisos.iter().any(|a| a.contains("5 GHz")));
    }

    #[test]
    fn plan_multicanal_con_sta_en_5ghz_no_valido_avisa_sin_forzar() {
        let caps = analizar_phy_info(PHY_QCA6390_DBS);
        let sta = EstadoSta {
            tipo: Some("managed".into()),
            conectado: true,
            canal: Some(100),
            freq_mhz: Some(5500),
        };
        let p = decidir_plan(ModoReq::Auto, "wlan0", "drcap0", &caps, &sta, &CANALES_POR_DEFECTO)
            .unwrap();
        assert_eq!(p.modo, ModoResuelto::Dbs);
        assert_eq!(p.canal_forzado, None);
        assert!(!p.restringir_escaneo_24);
        assert!(p.avisos.iter().any(|a| a.contains("saltará")));
    }

    #[test]
    fn plan_scc_en_canal_5ghz_valido_fuerza_mismo_canal() {
        let caps = analizar_phy_info(PHY_RTW89_SCC);
        let sta = EstadoSta {
            tipo: Some("managed".into()),
            conectado: true,
            canal: Some(40),
            freq_mhz: Some(5200),
        };
        let p = decidir_plan(ModoReq::Auto, "wlan0", "drcap0", &caps, &sta, &CANALES_POR_DEFECTO)
            .unwrap();
        assert_eq!(p.modo, ModoResuelto::Scc);
        assert_eq!(p.ap_iface, "drcap0");
        assert!(p.crear_vif);
        assert_eq!(p.canal_forzado, Some(40));
    }

    #[test]
    fn plan_scc_en_24ghz_cae_a_dedicado_en_auto_y_falla_en_on() {
        let caps = analizar_phy_info(PHY_RTW89_SCC);
        let sta = EstadoSta {
            tipo: Some("managed".into()),
            conectado: true,
            canal: Some(6),
            freq_mhz: Some(2437),
        };
        let p = decidir_plan(ModoReq::Auto, "wlan0", "drcap0", &caps, &sta, &CANALES_POR_DEFECTO)
            .unwrap();
        assert_eq!(p.modo, ModoResuelto::Dedicado);
        assert_eq!(p.ap_iface, "wlan0");
        assert!(!p.crear_vif);

        let err = decidir_plan(ModoReq::On, "wlan0", "drcap0", &caps, &sta, &CANALES_POR_DEFECTO);
        assert!(err.is_err());
    }

    #[test]
    fn plan_off_siempre_dedicado() {
        let caps = analizar_phy_info(PHY_QCA6390_DBS);
        let sta = EstadoSta {
            tipo: Some("managed".into()),
            conectado: true,
            canal: Some(6),
            freq_mhz: Some(2437),
        };
        let p = decidir_plan(ModoReq::Off, "wlan0", "drcap0", &caps, &sta, &CANALES_POR_DEFECTO)
            .unwrap();
        assert_eq!(p.modo, ModoResuelto::Dedicado);
        assert!(!p.crear_vif);
    }
}
