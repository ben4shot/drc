//! Elección del canal de 5 GHz del AP del GamePad según lo que hay en uso.
//!
//! Con `WIFI_CHANNEL=auto`, antes de levantar el AP (el mando aún no está conectado, así que escanear no corta nada)
//! se escanean los 5 GHz y se puntúa cada canal candidato:
//!   * redes vecinas que ocupan ese canal de 20 MHz (primario o parte de su canal de 40/80/160 MHz), según su señal;
//!   * fuga de las muy fuertes a los canales contiguos;
//!   * ocupación medida por la radio (`iw survey dump`: tiempo ocupado menos el transmitido por nosotros);
//!   * penalizaciones externas de `DRC_CHANNEL_PENALTY_CMD` (p. ej. interferencia del módem LTE/5G del teléfono),
//!     líneas «canal valor» con valor 0 (limpio) a 1 (inutilizable).
//!
//! Candidatos: `DRC_CHANNELS` (por defecto los no DFS: 36 40 44 48 149 153 157 161).

use std::collections::{BTreeMap, HashMap};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

pub const CANALES_POR_DEFECTO: [u32; 8] = [36, 40, 44, 48, 149, 153, 157, 161];

/// Canal Wi-Fi a partir de la frecuencia central en MHz (2,4 y 5 GHz).
pub fn canal_de_freq(mhz: u32) -> Option<u32> {
    match mhz {
        2484 => Some(14),
        2412..=2472 => Some((mhz - 2407) / 5),
        5000..=5895 => Some((mhz - 5000) / 5),
        _ => None,
    }
}

pub fn freq_de_canal(canal: u32) -> u32 {
    match canal {
        14 => 2484,
        1..=13 => 2407 + canal * 5,
        _ => 5000 + canal * 5,
    }
}

/// Una red vista en el escaneo.
#[derive(Debug, Clone, PartialEq)]
pub struct Red {
    pub bssid: String,
    pub freq: u32,
    pub senal_dbm: f32,
    /// Canales de 20 MHz que ocupa (primario y secundarios).
    pub canales: Vec<u32>,
}

#[derive(Default)]
struct RedEnCurso {
    bssid: String,
    freq: u32,
    senal: f32,
    primario: Option<u32>,
    sec: i32, // +1 arriba, -1 abajo, 0 sin secundario
    ancho_vht: u32,
    seg1: u32,
    seg2: u32,
}

impl RedEnCurso {
    fn cerrar(self) -> Option<Red> {
        let primario = self.primario.or_else(|| canal_de_freq(self.freq))?;
        let mut canales = vec![primario];
        let grupo = |centro: u32, mitad: u32| -> Vec<u32> {
            // canales de 20 MHz de un bloque centrado en `centro` que se extiende ±mitad (en números de canal)
            let ini = centro.saturating_sub(mitad) + 2;
            (0..)
                .map(|k| ini + 4 * k)
                .take_while(|c| *c <= centro + mitad - 2)
                .collect()
        };
        if primario > 14 {
            match self.ancho_vht {
                1 if self.seg1 > 0 => {
                    if self.seg2 > 0 && self.seg2.abs_diff(self.seg1) == 8 {
                        canales = grupo(self.seg2, 16); // 160 MHz con la notación nueva
                    } else {
                        canales = grupo(self.seg1, 8);
                        if self.seg2 > 0 {
                            canales.extend(grupo(self.seg2, 8)); // 80+80
                        }
                    }
                }
                2 if self.seg1 > 0 => canales = grupo(self.seg1, 16),
                3 if self.seg1 > 0 => {
                    canales = grupo(self.seg1, 8);
                    if self.seg2 > 0 {
                        canales.extend(grupo(self.seg2, 8));
                    }
                }
                _ => {
                    if self.sec > 0 {
                        canales.push(primario + 4);
                    } else if self.sec < 0 {
                        canales.push(primario - 4);
                    }
                }
            }
        } else if self.sec != 0 {
            canales.push((primario as i32 + 4 * self.sec) as u32);
        }
        if !canales.contains(&primario) {
            canales.push(primario);
        }
        canales.sort_unstable();
        canales.dedup();
        Some(Red { bssid: self.bssid, freq: self.freq, senal_dbm: self.senal, canales })
    }
}

fn numero_tras(linea: &str, clave: &str) -> Option<f32> {
    let resto = linea.split_once(clave)?.1.trim();
    let num: String = resto
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    num.parse().ok()
}

/// Analiza la salida de `iw dev X scan` / `scan dump`.
pub fn analizar_escaneo(texto: &str) -> Vec<Red> {
    let mut redes = Vec::new();
    let mut cur: Option<RedEnCurso> = None;
    for linea in texto.lines() {
        if let Some(resto) = linea.strip_prefix("BSS ") {
            if let Some(r) = cur.take().and_then(RedEnCurso::cerrar) {
                redes.push(r);
            }
            let bssid: String = resto.chars().take(17).collect::<String>().to_ascii_lowercase();
            cur = Some(RedEnCurso { bssid, ..Default::default() });
            continue;
        }
        let Some(r) = cur.as_mut() else { continue };
        let l = linea.trim();
        if l.starts_with("freq:") {
            r.freq = numero_tras(l, "freq:").unwrap_or(0.0) as u32;
        } else if l.starts_with("signal:") {
            r.senal = numero_tras(l, "signal:").unwrap_or(-100.0);
        } else if l.contains("primary channel:") {
            r.primario = numero_tras(l, "primary channel:").map(|v| v as u32);
        } else if l.contains("secondary channel offset:") {
            r.sec = if l.ends_with("above") {
                1
            } else if l.ends_with("below") {
                -1
            } else {
                0
            };
        } else if l.contains("* channel width:") && !l.contains("trigger") {
            r.ancho_vht = numero_tras(l, "channel width:").unwrap_or(0.0) as u32;
        } else if l.contains("center freq segment 1:") {
            r.seg1 = numero_tras(l, "center freq segment 1:").unwrap_or(0.0) as u32;
        } else if l.contains("center freq segment 2:") {
            r.seg2 = numero_tras(l, "center freq segment 2:").unwrap_or(0.0) as u32;
        }
    }
    if let Some(r) = cur.take().and_then(RedEnCurso::cerrar) {
        redes.push(r);
    }
    redes
}

/// Fracción del tiempo que el canal estuvo ocupado por otros (0..1), por frecuencia, de `iw dev X survey dump`.
pub fn analizar_survey(texto: &str) -> HashMap<u32, f32> {
    let mut out = HashMap::new();
    let (mut freq, mut activo, mut ocupado, mut tx) = (0u32, 0f32, 0f32, 0f32);
    let cerrar = |f: u32, a: f32, o: f32, t: f32, out: &mut HashMap<u32, f32>| {
        if f > 0 && a > 0.0 {
            out.insert(f, ((o - t).max(0.0) / a).clamp(0.0, 1.0));
        }
    };
    for linea in texto.lines() {
        let l = linea.trim();
        if l.starts_with("frequency:") {
            cerrar(freq, activo, ocupado, tx, &mut out);
            freq = numero_tras(l, "frequency:").unwrap_or(0.0) as u32;
            (activo, ocupado, tx) = (0.0, 0.0, 0.0);
        } else if l.starts_with("channel active time:") {
            activo = numero_tras(l, "time:").unwrap_or(0.0);
        } else if l.starts_with("channel busy time:") {
            ocupado = numero_tras(l, "time:").unwrap_or(0.0);
        } else if l.starts_with("channel transmit time:") {
            tx = numero_tras(l, "time:").unwrap_or(0.0);
        }
    }
    cerrar(freq, activo, ocupado, tx, &mut out);
    out
}

/// Líneas «canal valor» (valor 0..1) de la orden de penalizaciones externas.
pub fn analizar_penalizaciones(texto: &str) -> HashMap<u32, f32> {
    texto
        .lines()
        .filter_map(|l| {
            let mut p = l.split_whitespace();
            let c = p.next()?.parse().ok()?;
            let v: f32 = p.next()?.parse().ok()?;
            Some((c, v.clamp(0.0, 1.0)))
        })
        .collect()
}

/// Peso de una red según su señal: 0 en −95 dBm, 1 en −50 dBm, sigue subiendo si es más fuerte.
fn peso_senal(dbm: f32) -> f32 {
    ((dbm + 95.0) / 45.0).max(0.0)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Puntaje {
    pub redes: f32,
    pub ocupacion: f32,
    pub externo: f32,
    pub total: f32,
    pub n_redes: usize,
}

/// Puntúa cada candidato (menor es mejor). `propio` = BSSID del propio AP (se ignora).
pub fn puntuar(
    candidatos: &[u32],
    redes: &[Red],
    ocupacion: &HashMap<u32, f32>,
    externo: &HashMap<u32, f32>,
    propio: &str,
) -> BTreeMap<u32, Puntaje> {
    let propio = propio.to_ascii_lowercase();
    candidatos
        .iter()
        .map(|&c| {
            let mut p = Puntaje::default();
            for r in redes.iter().filter(|r| r.bssid != propio) {
                let w = peso_senal(r.senal_dbm);
                if r.canales.contains(&c) {
                    p.redes += w;
                    p.n_redes += 1;
                } else if r.canales.iter().any(|&o| o.abs_diff(c) == 4) {
                    // contiguo: solo cuenta si es muy fuerte (fuga fuera de banda)
                    p.redes += 0.25 * (w - 0.5).max(0.0);
                }
            }
            p.ocupacion = *ocupacion.get(&freq_de_canal(c)).unwrap_or(&0.0);
            p.externo = *externo.get(&c).unwrap_or(&0.0);
            p.total = p.redes + 2.0 * p.ocupacion + 3.0 * p.externo;
            (c, p)
        })
        .collect()
}

/// El mejor candidato; a igualdad, el primero de la lista (el orden de `DRC_CHANNELS` desempata).
pub fn elegir(candidatos: &[u32], puntajes: &BTreeMap<u32, Puntaje>) -> Option<u32> {
    let mut mejor: Option<(u32, f32)> = None;
    for &c in candidatos {
        let t = puntajes.get(&c)?.total;
        if mejor.map_or(true, |(_, m)| t < m - 1e-6) {
            mejor = Some((c, t));
        }
    }
    mejor.map(|(c, _)| c)
}

pub fn candidatos_de_conf(m: &HashMap<String, String>) -> Vec<u32> {
    let v: Vec<u32> = m
        .get("DRC_CHANNELS")
        .map(|s| {
            s.split(|c: char| c == ',' || c.is_whitespace())
                .filter_map(|x| x.parse().ok())
                .filter(|c| *c >= 36)
                .collect()
        })
        .unwrap_or_default();
    if v.is_empty() {
        CANALES_POR_DEFECTO.to_vec()
    } else {
        v
    }
}

fn salida(prog: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{prog}: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!("{prog} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()))
    }
}

fn silencio(prog: &str, args: &[&str]) {
    let _ = Command::new(prog).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// Escanea los 5 GHz desde `iface` (debe estar libre: sin AP levantado). Deja la interfaz en modo managed y arriba.
pub fn escanear(iface: &str) -> Result<(Vec<Red>, HashMap<u32, f32>), String> {
    // Solo se baja la interfaz si hay que cambiarle el tipo (quedó en AP de una sesión anterior): si ya es managed
    // (p. ej. la Wi-Fi del PC conectada a casa) se escanea sin tocarla.
    let info = salida("iw", &["dev", iface, "info"]).unwrap_or_default();
    if !info.contains("type managed") {
        silencio("ip", &["link", "set", iface, "down"]);
        silencio("iw", &["dev", iface, "set", "type", "managed"]);
    }
    silencio("ip", &["link", "set", iface, "up"]);
    // Todos los canales de 5 GHz (también DFS: una red de 160 MHz en 36-64 tapa el 36-48). Si el núcleo rechaza
    // la lista (algún canal no existe en este dominio), se escanea sin lista.
    let freqs: Vec<String> = [36u32, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136,
        140, 144, 149, 153, 157, 161, 165]
        .iter()
        .map(|c| freq_de_canal(*c).to_string())
        .collect();
    let mut ultimo = String::new();
    for intento in 0..4 {
        let mut args = vec!["dev", iface, "scan"];
        if intento < 2 {
            args.push("freq");
            args.extend(freqs.iter().map(String::as_str));
        }
        match salida("iw", &args) {
            Ok(txt) => {
                let survey = salida("iw", &["dev", iface, "survey", "dump"]).unwrap_or_default();
                return Ok((analizar_escaneo(&txt), analizar_survey(&survey)));
            }
            Err(e) => {
                ultimo = e; // EBUSY si otro escaneo está en curso
                thread::sleep(Duration::from_millis(800));
            }
        }
    }
    Err(ultimo)
}

/// Ejecuta `DRC_CHANNEL_PENALTY_CMD` (con plazo de 8 s) y lee sus penalizaciones.
pub fn penalizaciones_externas(m: &HashMap<String, String>) -> HashMap<u32, f32> {
    let Some(cmd) = m.get("DRC_CHANNEL_PENALTY_CMD").filter(|s| !s.trim().is_empty()) else {
        return HashMap::new();
    };
    match salida("timeout", &["-k", "2", "8", "sh", "-c", cmd]) {
        Ok(t) => analizar_penalizaciones(&t),
        Err(e) => {
            eprintln!("[drcd/canal] Aviso: DRC_CHANNEL_PENALTY_CMD falló: {e}");
            HashMap::new()
        }
    }
}

/// Resuelve el canal del AP: el de `WIFI_CHANNEL` si es un número; si es «auto» (o falta), escanea y elige.
/// Si el escaneo falla, cae al primer candidato.
pub fn resolver_canal(m: &HashMap<String, String>, iface: &str, propio: &str) -> u32 {
    let fijo = m.get("WIFI_CHANNEL").map(|s| s.trim().to_ascii_lowercase());
    if let Some(n) = fijo.as_deref().and_then(|s| s.parse::<u32>().ok()) {
        return n;
    }
    let candidatos = candidatos_de_conf(m);
    let externo = penalizaciones_externas(m);
    let (redes, ocupacion) = match escanear(iface) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("[drcd/canal] Escaneo fallido ({e}): elijo solo con ocupación y penalizaciones externas");
            (Vec::new(), HashMap::new())
        }
    };
    let puntajes = puntuar(&candidatos, &redes, &ocupacion, &externo, propio);
    for (c, p) in &puntajes {
        eprintln!(
            "[drcd/canal] {c:>3}: total {:.2} (redes {} → {:.2}, ocupación {:.0} %, externo {:.2})",
            p.total,
            p.n_redes,
            p.redes,
            p.ocupacion * 100.0,
            p.externo
        );
    }
    let c = elegir(&candidatos, &puntajes).unwrap_or(candidatos[0]);
    eprintln!("[drcd/canal] Elegido el canal {c} ({} redes vistas en 5 GHz)", redes.len());
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const ESCANEO: &str = "\
BSS e4:57:40:9a:43:a7(on wlp3s0) -- associated
\tfreq: 5745.0
\tsignal: -63.00 dBm
\tHT operation:
\t\t * primary channel: 149
\t\t * secondary channel offset: above
\t\t * STA channel width: any
\tVHT operation:
\t\t * channel width trigger scan interval: 300 s
\t\t * channel width: 1 (80 MHz)
\t\t * center freq segment 1: 155
\t\t * center freq segment 2: 0
BSS d8:3a:dd:56:c5:00(on wlp3s0)
\tfreq: 5180.0
\tsignal: -5.00 dBm
\t\t * primary channel: 36
\t\t * secondary channel offset: no secondary
BSS 88:66:9f:cb:7e:48(on wlp3s0)
\tfreq: 5200.0
\tsignal: -84.00 dBm
\t\t * primary channel: 40
\t\t * secondary channel offset: below
\t\t * STA channel width: any
BSS 88:66:9f:cb:7e:40(on wlp3s0)
\tfreq: 2422.0
\tsignal: -86.00 dBm
\t\t * primary channel: 3
\t\t * secondary channel offset: no secondary
\t\t * channel width: 0 (20 or 40 MHz)
\t\t * center freq segment 1: 3
\t\t * center freq segment 2: 0
BSS 00:11:22:33:44:55(on wlp3s0)
\tfreq: 5260.0
\tsignal: -60.00 dBm
\t\t * primary channel: 52
\t\t * secondary channel offset: above
\t\t * channel width: 1 (80 MHz)
\t\t * center freq segment 1: 58
\t\t * center freq segment 2: 50
";

    #[test]
    fn canales_ocupados_por_ancho() {
        let r = analizar_escaneo(ESCANEO);
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].canales, vec![149, 153, 157, 161]); // 80 MHz
        assert_eq!(r[0].senal_dbm, -63.0);
        assert_eq!(r[1].canales, vec![36]);
        assert_eq!(r[2].canales, vec![36, 40]); // 40 MHz por debajo
        assert_eq!(r[3].canales, vec![3]); // 2,4 GHz, «20 or 40» sin secundario
        assert_eq!(r[4].canales, (36..=64).step_by(4).collect::<Vec<_>>()); // 160 MHz (seg2 = centro)
    }

    #[test]
    fn evita_la_red_de_80_mhz_y_el_propio_ap() {
        let redes = analizar_escaneo(ESCANEO);
        let cand = CANALES_POR_DEFECTO.to_vec();
        let p = puntuar(&cand, &redes, &HashMap::new(), &HashMap::new(), "d8:3a:dd:56:c5:00");
        assert_eq!(p[&36].n_redes, 2); // la de 40 MHz y la de 160, no el propio AP
        assert_eq!(p[&161].n_redes, 1);
        assert!(p[&149].total > 0.5);
        // 44 y 48: solo la de 160 MHz (−60 dBm); 36/40 tienen además la de −84
        let c = elegir(&cand, &p).unwrap();
        assert!(c == 44 || c == 48 || c >= 149, "{c}");
        assert!(p[&44].total < p[&36].total);
    }

    #[test]
    fn ocupacion_y_externo_desempatan() {
        let cand = vec![36, 40, 44];
        let mut occ = HashMap::new();
        occ.insert(5180, 0.6);
        let mut ext = HashMap::new();
        ext.insert(40, 0.5);
        let p = puntuar(&cand, &[], &occ, &ext, "");
        assert_eq!(elegir(&cand, &p), Some(44));
        let p = puntuar(&cand, &[], &HashMap::new(), &HashMap::new(), "");
        assert_eq!(elegir(&cand, &p), Some(36)); // a igualdad, el orden de la lista
    }

    #[test]
    fn survey_descuenta_lo_propio() {
        let s = "Survey data from wlp1s0\n\tfrequency:\t\t\t5180 MHz [in use]\n\tnoise:\t\t\t\t-95 dBm\n\
                 \tchannel active time:\t\t1000 ms\n\tchannel busy time:\t\t500 ms\n\tchannel receive time:\t\t100 ms\n\
                 \tchannel transmit time:\t\t300 ms\n\tfrequency:\t\t\t5200 MHz\n";
        let o = analizar_survey(s);
        assert!((o[&5180] - 0.2).abs() < 1e-6);
        assert!(!o.contains_key(&5200)); // sin datos
    }

    #[test]
    fn conf_y_penalizaciones() {
        let mut m = HashMap::new();
        assert_eq!(candidatos_de_conf(&m), CANALES_POR_DEFECTO.to_vec());
        m.insert("DRC_CHANNELS".into(), "40, 36 149 6".into());
        assert_eq!(candidatos_de_conf(&m), vec![40, 36, 149]);
        m.insert("WIFI_CHANNEL".into(), "44".into());
        assert_eq!(resolver_canal(&m, "no-existe", ""), 44);
        let p = analizar_penalizaciones("36 0.2\n# nada\n40 7\nbasura\n");
        assert_eq!(p[&36], 0.2);
        assert_eq!(p[&40], 1.0);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn frecuencias() {
        assert_eq!(canal_de_freq(5745), Some(149));
        assert_eq!(canal_de_freq(2462), Some(11));
        assert_eq!(freq_de_canal(36), 5180);
        assert_eq!(freq_de_canal(1), 2412);
    }
}
