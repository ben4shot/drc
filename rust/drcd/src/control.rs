//! Órdenes sueltas sobre una sesión abierta: `--estado`, `--parar`, `--interfaces` y `--mando ...` (JSON para waybar).
//! No necesitan root, salvo `--parar` si la sesión se abrió con sudo.

use std::env;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::ap::{salida, ApConfig};
use crate::sys::proceso_vivo;

const FIFO: &str = "/tmp/drc_ctl";
const RESPUESTAS: &str = "/tmp/drc_ctl.out";
const ESTADO: &str = "/tmp/drc_status";
const ORDENES: [&str; 5] = ["--estado", "--parar", "--interfaces", "--mando", "--encender"];

const USO_MANDO: &str = "Uso: drcd --mando bateria | volumen [subir|bajar|silencio|0-100] | brillo [subir|bajar|1-5] | \
                         nfc [on|off|alternar] | ir [on|off|alternar]";

/// Código de salida si los argumentos eran una de estas órdenes.
pub fn atender(args: &[String]) -> Option<i32> {
    let i = args.iter().position(|a| ORDENES.contains(&a.as_str()))?;
    let resto: Vec<&str> = args[i + 1..].iter().map(String::as_str).collect();
    let r = match args[i].as_str() {
        "--estado" => Ok(estado()),
        "--parar" => parar(),
        "--encender" => crate::wowl::encender(),
        "--interfaces" => Ok(interfaces(resto.contains(&"--json"))),
        _ => mando(&resto),
    };
    Some(match r {
        Ok(t) => {
            println!("{t}");
            0
        }
        Err(e) => {
            eprintln!("[drcd] {e}");
            1
        }
    })
}

// ---------------------------------------------------------------- sesión

fn argumentos(pid: u32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| b.split(|c| *c == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
        .unwrap_or_default()
}

/// drcd con una sesión abierta: (PID, argumentos). El que espera al mando (`--esperar`) no cuenta.
fn sesiones() -> Vec<(u32, Vec<String>)> {
    procesos().into_iter().filter(|(_, a)| !a.iter().any(|x| x == "--esperar")).collect()
}

pub fn hay_sesion() -> bool {
    !sesiones().is_empty()
}

/// PID del drcd que espera a que se encienda el mando.
pub fn esperando() -> Option<u32> {
    procesos().into_iter().find(|(_, a)| a.iter().any(|x| x == "--esperar")).map(|(p, _)| p)
}

fn procesos() -> Vec<(u32, Vec<String>)> {
    let yo = std::process::id();
    fs::read_dir("/proc")
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().to_str()?.parse().ok())
                .filter(|p| *p != yo)
                .filter(|p| fs::read_to_string(format!("/proc/{p}/comm")).is_ok_and(|c| c.trim() == "drcd"))
                .map(|p| (p, argumentos(p)))
                .filter(|(p, a)| proceso_vivo(*p) && !a.iter().any(|x| ORDENES.contains(&x.as_str())))
                .collect()
        })
        .unwrap_or_default()
}

fn modo_de(args: &[String]) -> String {
    if args.iter().any(|a| a == "--solo-mando") {
        return "solo como control".into();
    }
    match args.iter().position(|a| a == "--escritorio") {
        Some(i) => match args.get(i + 1).filter(|a| !a.is_empty() && !a.starts_with("--")) {
            Some(m) => format!("escritorio {m}"),
            None => "escritorio".into(),
        },
        None => "transmisión".into(),
    }
}

/// Valor de /tmp/drc_status, si es reciente: el fichero sigue ahí al cerrar la sesión.
fn dato(clave: &str) -> Option<i64> {
    let reciente = fs::metadata(ESTADO).ok()?.modified().ok()?.elapsed().map_or(true, |t| t < Duration::from_secs(5));
    reciente.then(|| fs::read_to_string(ESTADO).ok()).flatten().and_then(|t| leer_dato(&t, clave))
}

fn leer_dato(texto: &str, clave: &str) -> Option<i64> {
    texto.lines().find_map(|l| l.strip_prefix(clave)?.strip_prefix('=')?.trim().parse().ok())
}

fn estado() -> String {
    let s = sesiones();
    let Some((pid, args)) = s.first() else {
        return match esperando() {
            Some(pid) => format!("Sesión:   ninguna; esperando a que se encienda el GamePad (PID {pid})"),
            None => "Sesión:   ninguna".into(),
        };
    };
    let conectado = dato("valid") == Some(1);
    let mut t = format!("Sesión:   {} (PID {pid})\nGamePad:  {}", modo_de(args), if conectado { "conectado" } else { "sin conectar" });
    if conectado {
        let carga = if dato("charging") == Some(1) { ", cargando" } else { "" };
        t += &format!(
            "\nBatería:  {}%{carga}\nVolumen:  {}%",
            porcentaje(dato("battery").unwrap_or(0), umbrales()),
            dato("volume").unwrap_or(100)
        );
    }
    t
}

fn parar() -> Result<String, String> {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let s = sesiones();
    if s.is_empty() {
        return Ok("No hay ninguna sesión abierta".into());
    }
    for (pid, _) in &s {
        if unsafe { kill(*pid as i32, 2) } != 0 {
            return Err(format!("no se puede parar la sesión (PID {pid}): ejecútalo con sudo"));
        }
    }
    let t = Instant::now();
    while s.iter().any(|(p, _)| proceso_vivo(*p)) {
        if t.elapsed() > Duration::from_secs(30) {
            return Err("la sesión no termina tras 30 s".into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok("Sesión cerrada".into())
}

// ---------------------------------------------------------------- interfaces

#[derive(Default)]
struct Interfaz {
    nombre: String,
    driver: String,
    usb: bool,
    ap: bool,
    cinco: bool,
    tsf: Option<bool>,
    internet: bool,
    red: Option<String>,
}

impl Interfaz {
    fn sirve(&self) -> bool {
        self.ap && self.cinco && !self.internet && self.tsf != Some(false)
    }

    fn linea(&self) -> String {
        let si = |b: bool, s: &str| if b { s.to_string() } else { format!("sin {s}") };
        let mut v = vec![
            if self.driver.is_empty() { "?".into() } else { self.driver.clone() },
            if self.usb { "USB" } else { "interna" }.into(),
            si(self.ap, "AP"),
            si(self.cinco, "5 GHz"),
            // El driver parcheado puede crear el atributo tsf solo al levantar la interfaz
            self.tsf.map_or("TSF sin comprobar (apagada)".into(), |b| si(b, "TSF")),
        ];
        if self.internet {
            v.push("da Internet a este equipo".into());
        } else if let Some(r) = &self.red {
            v.push(format!("conectada a «{r}»"));
        }
        v.join(", ")
    }
}

/// (modo AP, algún canal de 5 GHz donde se pueda emitir) de `iw phy X info`.
fn capacidades(info: &str) -> (bool, bool) {
    let ap = info
        .lines()
        .skip_while(|l| !l.contains("Supported interface modes:"))
        .skip(1)
        .take_while(|l| l.trim_start().starts_with('*'))
        .any(|l| l.trim() == "* AP");
    let cinco = info.lines().any(|l| {
        let l = l.trim();
        l.contains(" MHz [")
            && l.strip_prefix("* ").and_then(|l| l.split(['.', ' ']).next()?.parse::<u32>().ok()).is_some_and(|f| (5000..5900).contains(&f))
            && !["disabled", "no IR", "radar"].iter().any(|x| l.contains(x))
    });
    (ap, cinco)
}

fn interfaces(en_json: bool) -> String {
    let base = Path::new("/sys/class/net");
    let ruta = salida("ip", &["route", "show", "default"]).unwrap_or_default();
    let mut v: Vec<Interfaz> = fs::read_dir(base)
        .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|n| base.join(n).join("phy80211").exists())
        .map(|n| {
            let b = base.join(&n);
            let phy = fs::read_to_string(b.join("phy80211/name")).unwrap_or_default();
            let (ap, cinco) = capacidades(&salida("iw", &["phy", phy.trim(), "info"]).unwrap_or_default());
            let encendida = fs::read_to_string(b.join("flags"))
                .ok()
                .and_then(|f| u32::from_str_radix(f.trim().trim_start_matches("0x"), 16).ok())
                .is_some_and(|f| f & 1 == 1);
            let tsf = b.join("tsf").exists() || b.join("device/tsf").exists();
            Interfaz {
                driver: fs::read_link(b.join("device/driver"))
                    .ok()
                    .and_then(|d| Some(d.file_name()?.to_string_lossy().into_owned()))
                    .unwrap_or_default(),
                usb: fs::canonicalize(b.join("device")).is_ok_and(|d| d.to_string_lossy().contains("/usb")),
                tsf: (tsf || encendida).then_some(tsf),
                internet: ruta.split_whitespace().zip(ruta.split_whitespace().skip(1)).any(|(a, d)| a == "dev" && d == n),
                red: salida("iw", &["dev", &n, "link"])
                    .and_then(|t| t.lines().find_map(|l| Some(l.trim().strip_prefix("SSID: ")?.to_string()))),
                ap,
                cinco,
                nombre: n,
            }
        })
        .collect();
    if v.is_empty() && !en_json {
        return "No hay interfaces Wi-Fi".into();
    }
    v.sort_by_key(|i| (!i.sirve(), i.tsf != Some(true), !i.usb, i.nombre.clone()));
    if en_json {
        let filas: Vec<String> = v
            .iter()
            .map(|i| {
                format!(
                    "{{\"nombre\":{},\"detalle\":{},\"sirve\":{},\"internet\":{},\"ap\":{},\"cinco\":{},\"tsf\":{}}}",
                    cadena(&i.nombre), cadena(&i.linea()), i.sirve(), i.internet, i.ap, i.cinco,
                    i.tsf.map_or("null".into(), |b| b.to_string())
                )
            })
            .collect();
        return format!("[{}]", filas.join(","));
    }
    let actual = crate::config::default_conf_path()
        .and_then(|p| crate::config::load_conf_file(&p).ok())
        .map(|m| ApConfig::from_conf_map(&m).iface)
        .unwrap_or_default();
    v.iter()
        .enumerate()
        .map(|(n, i)| {
            let mut m = vec![];
            if i.nombre == actual {
                m.push("la de drc.conf");
            }
            if !i.sirve() {
                m.push("no sirve para el mando");
            } else if n == 0 {
                m.push("recomendada");
            }
            let m = if m.is_empty() { String::new() } else { format!("  [{}]", m.join(", ")) };
            format!("{:<14} {}{m}", i.nombre, i.linea())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------- controles del mando

/// Una orden a la sesión. Sin sesión no se cuelga: la FIFO no tiene lector y abrirla falla.
fn enviar(orden: &str) -> Result<(), String> {
    const O_NONBLOCK: i32 = 0o4000;
    let sin = |_| "no hay ninguna sesión abierta".to_string();
    if !fs::metadata(FIFO).map_err(|e| sin(e))?.file_type().is_fifo() {
        return Err(format!("{FIFO} no es el canal de control"));
    }
    let mut f = fs::OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(FIFO).map_err(sin)?;
    f.write_all(format!("{orden}\n").as_bytes()).map_err(|e| e.to_string())
}

/// Envía y espera la primera respuesta nueva que empiece por `prefijo`.
fn preguntar(orden: &str, prefijo: &str) -> Option<String> {
    let antes = fs::metadata(RESPUESTAS).map_or(0, |m| m.len() as usize);
    enviar(orden).ok()?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) {
        thread::sleep(Duration::from_millis(100));
        let b = fs::read(RESPUESTAS).unwrap_or_default();
        let nuevo = String::from_utf8_lossy(b.get(antes..).unwrap_or(&b)).into_owned();
        if let Some(l) = nuevo.lines().find(|l| l.starts_with(prefijo)) {
            return Some(l.to_string());
        }
    }
    None
}

fn guardado(clave: &str) -> PathBuf {
    let d = env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from).join("drcd");
    let _ = fs::create_dir_all(&d);
    d.join(clave)
}

fn recordar(clave: &str, v: impl std::fmt::Display) {
    let _ = fs::write(guardado(clave), v.to_string());
}

fn recordado(clave: &str) -> Option<String> {
    fs::read_to_string(guardado(clave)).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// «battery ok <12 B de cabecera> 02 t1 t2 t3 t4 t5»: calibración del propio mando.
fn leer_umbrales(respuesta: &str) -> Option<[i64; 5]> {
    let b: Vec<i64> = respuesta.split_whitespace().skip(2 + 13).filter_map(|x| i64::from_str_radix(x, 16).ok()).collect();
    let u: [i64; 5] = b.get(..5)?.try_into().ok()?;
    u.windows(2).all(|p| p[0] > p[1]).then_some(u)
}

fn umbrales() -> [i64; 5] {
    let de_texto = |t: String| -> Option<[i64; 5]> {
        t.split_whitespace().filter_map(|x| x.parse().ok()).collect::<Vec<i64>>().try_into().ok()
    };
    if let Some(u) = recordado("umbrales").and_then(de_texto) {
        return u;
    }
    match preguntar("get battery", "battery ok").and_then(|r| leer_umbrales(&r)) {
        Some(u) => {
            recordar("umbrales", u.map(|x| x.to_string()).join(" "));
            u
        }
        None => [158, 154, 151, 149, 141],
    }
}

fn porcentaje(crudo: i64, u: [i64; 5]) -> i64 {
    u.iter().position(|t| crudo >= *t).map_or(5, |i| 100 - 20 * i as i64)
}

/// Cadena JSON: un SSID puede llevar cualquier cosa.
fn cadena(t: &str) -> String {
    let mut s = String::from("\"");
    for c in t.chars() {
        match c {
            '"' | '\\' => s.extend(['\\', c]),
            c if c.is_control() => s += &format!("\\u{:04x}", c as u32),
            c => s.push(c),
        }
    }
    s + "\""
}

fn json(texto: &str, ayuda: &str, clase: &str, pct: i64) -> String {
    format!("{{\"text\":\"{texto}\",\"tooltip\":\"{ayuda}\",\"class\":\"{clase}\",\"percentage\":{pct}}}")
}

/// Nuevo valor de `subir`, `bajar` o un número; `None` si no es ninguno.
fn ajustar(actual: i64, orden: &str, paso: i64, min: i64, max: i64) -> Option<i64> {
    let v = match orden {
        "subir" | "up" => actual + paso,
        "bajar" | "down" => actual - paso,
        n => n.parse().ok().filter(|v| (min..=max).contains(v))?,
    };
    Some(v.clamp(min, max))
}

/// Tras un cambio, que waybar vuelva a pedir los datos (signal: 9 en su configuración).
fn hecho() -> Result<String, String> {
    let _ = Command::new("pkill").args(["-RTMIN+9", "-x", "waybar"]).status();
    Ok("ok".into())
}

fn mando(args: &[&str]) -> Result<String, String> {
    let orden = args.get(1).copied().filter(|a| !a.is_empty());
    match args.first().copied().unwrap_or("") {
        "bateria" | "batería" | "battery" => {
            if dato("valid") != Some(1) {
                return Ok(json("▱▱▱▱▱ --", "GamePad sin conectar", "disconnected", 0));
            }
            let crudo = dato("battery").unwrap_or(0);
            let p = porcentaje(crudo, umbrales());
            let cargando = dato("charging") == Some(1);
            let enchufado = cargando || dato("ac") == Some(1);
            let llenas = (p as usize + 10) / 20;
            let barras = "▰".repeat(llenas) + &"▱".repeat(5 - llenas);
            let clase = match p {
                _ if enchufado => "charging",
                0..=17 => "critical",
                18..=34 => "warning",
                _ => "normal",
            };
            Ok(json(
                &format!("{}{barras} {p}%", if enchufado { "⚡" } else { "" }),
                &format!("Batería del GamePad: {p}% (valor {crudo}){}", if cargando { ", cargando" } else { "" }),
                clase,
                p,
            ))
        }
        "volumen" | "volume" => {
            let v = dato("volume").unwrap_or(100);
            match orden {
                None => Ok(json(
                    &if v == 0 { "♪ silencio".into() } else { format!("♪ {v}%") },
                    "Volumen del audio del GamePad (el deslizador físico también cuenta)",
                    if v == 0 { "muted" } else { "normal" },
                    v,
                )),
                Some("silencio" | "mute") => {
                    if v > 0 {
                        recordar("volumen", v);
                        enviar("volume 0")?;
                    } else {
                        enviar(&format!("volume {}", recordado("volumen").unwrap_or_else(|| "70".into())))?;
                    }
                    hecho()
                }
                Some(o) => {
                    enviar(&format!("volume {}", ajustar(v, o, 10, 0, 100).ok_or(USO_MANDO)?))?;
                    hecho()
                }
            }
        }
        "brillo" | "brightness" => {
            let v = recordado("brillo").and_then(|b| b.parse().ok()).unwrap_or(3);
            match orden {
                None => Ok(json(&format!("☀ {v}/5"), "Brillo de la pantalla del GamePad", "normal", v * 20)),
                Some(o) => {
                    let n = ajustar(v, o, 1, 1, 5).ok_or(USO_MANDO)?;
                    enviar(&format!("set backlight {n}"))?;
                    recordar("brillo", n);
                    hecho()
                }
            }
        }
        que @ ("nfc" | "ir") => {
            let encendido = recordado(que).as_deref() == Some("on");
            let quiere = match orden {
                None => {
                    let (n, d) = if que == "nfc" { ("NFC", "Lector NFC") } else { ("IR", "Luces infrarrojas") };
                    let (p, e, c) = if encendido { ("●", "on", 100) } else { ("○", "off", 0) };
                    return Ok(json(&format!("{n} {p}"), &format!("{d}: {e}"), e, c));
                }
                Some("on") => true,
                Some("off") => false,
                Some("alternar" | "toggle") => !encendido,
                Some(_) => return Err(USO_MANDO.into()),
            };
            if que == "ir" {
                enviar(&format!("set sensorbar {}", quiere as u8))?;
            } else {
                // (5,16) con 592 B: el primero es la orden (00 encender, 06 apagar)
                let r = preguntar(&format!("raw 5 16 {}{}", if quiere { "00" } else { "06" }, " 00".repeat(591)), "raw ");
                if quiere && !r.is_some_and(|r| r.starts_with("raw ok")) {
                    return Err("el mando no encendió el lector NFC".into());
                }
            }
            recordar(que, if quiere { "on" } else { "off" });
            hecho()
        }
        _ => Err(USO_MANDO.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(t: &str) -> Vec<String> {
        t.split(' ').map(String::from).collect()
    }

    #[test]
    fn solo_atiende_sus_ordenes() {
        assert!(atender(&a("--solo-mando --iface x")).is_none());
        assert_eq!(atender(&a("--mando nada")), Some(1));
    }

    #[test]
    fn modo_segun_los_argumentos() {
        assert_eq!(modo_de(&a("drcd --solo-mando")), "solo como control");
        assert_eq!(modo_de(&a("drcd --escritorio mirror")), "escritorio mirror");
        assert_eq!(modo_de(&a("drcd --escritorio --iface x")), "escritorio");
    }

    #[test]
    fn bateria_con_la_calibracion_del_mando() {
        let r = format!("battery ok {}02 9e 9a 97 95 8d 00", "00 ".repeat(12));
        let u = leer_umbrales(&r).unwrap();
        assert_eq!(u, [158, 154, 151, 149, 141]);
        assert_eq!([170, 154, 150, 141, 100].map(|c| porcentaje(c, u)), [100, 80, 40, 20, 5]);
        assert_eq!(leer_umbrales("battery ok 00"), None);
        assert_eq!(leer_dato("valid=1\nbattery=170\n", "battery"), Some(170));
    }

    #[test]
    fn ajustes_con_tope() {
        assert_eq!(ajustar(95, "subir", 10, 0, 100), Some(100));
        assert_eq!(ajustar(1, "down", 1, 1, 5), Some(1));
        assert_eq!((ajustar(3, "4", 1, 1, 5), ajustar(3, "9", 1, 1, 5), ajustar(3, "x", 1, 1, 5)), (Some(4), None, None));
    }

    #[test]
    fn cadenas_json_con_cualquier_ssid() {
        let t = "a\"b\\c\nñ";
        assert_eq!(crate::json::Json::leer(&cadena(t)).unwrap().txt(), Some(t));
    }

    #[test]
    fn capacidades_de_iw() {
        let t = "\tSupported interface modes:\n\t\t * managed\n\t\t * AP\n\t\t * AP/VLAN\n\tBand 2:\n\t\t\t* 5180.0 MHz [36] (20.0 dBm)\n";
        assert_eq!(capacidades(t), (true, true));
        let t = "\tSupported interface modes:\n\t\t * managed\n\t\t * AP/VLAN\n\tBand 1:\n\t\t\t* 2412 MHz [1] (20.0 dBm)\n\t\t\t* 5180 MHz [36] (disabled)\n\t\t\t* 5260 MHz [52] (20.0 dBm) (no IR, radar detection)\n";
        assert_eq!(capacidades(t), (false, false));
    }
}
