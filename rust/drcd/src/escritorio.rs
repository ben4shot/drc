//! `drcd --escritorio [extended|mirror|separate]`: prepara lo que se ve y se oye en el GamePad y lo deshace al salir.
//!
//! - extended: un monitor virtual más de la sesión Hyprland del usuario, o la pantalla de otro compositor
//!   (DRC_ESCRITORIO_DISPLAY).
//! - mirror: duplica un monitor de esa sesión.
//! - separate: un escritorio propio del mando: cage con una sola aplicación (Steam...), otro compositor sin pantalla
//!   (labwc, DESKTOP_COMMAND) o un segundo Hyprland dentro de un monitor virtual.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::entrada::Aislada;
use crate::json::Json;
use crate::padbinds::PadBind;
use crate::sys::es_root;
use crate::usuario::Usuario;

const ANCHO: u32 = 854;
const ALTO: u32 = 480;
const SUMIDERO: &str = "drc-gamepad";

type Conf = HashMap<String, String>;

/// Del entorno solo cuentan las DRC_*: DESKTOP_SESSION, por ejemplo, la pone también el propio sistema.
fn valor(conf: &Conf, k: &str) -> Option<String> {
    env::var(k).ok().filter(|_| k.starts_with("DRC_")).or_else(|| conf.get(k).cloned()).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

// ---------------------------------------------------------------- ajustes de libdrc

/// Lo que libdrc espera en DRC_* a partir de los nombres del perfil de hardware y de drc.conf.
pub fn ajustes_libdrc(conf: &Conf) -> Vec<(&'static str, String)> {
    let v = |k: &str| valor(conf, k);
    let ts = v("DRC_TS_OFFSET_US").or_else(|| v("TS_OFFSET_US")).unwrap_or_else(|| "22000".into());
    let mut a = vec![
        ("DRC_VSTRM_PAYLOAD", v("DRC_VSTRM_PAYLOAD").or_else(|| v("VSTRM_PAYLOAD_SIZE")).unwrap_or_else(|| "1456".into())),
        ("DRC_TS_OFFSET_US", ts),
        ("DRC_TSF_SAWTOOTH", v("DRC_TSF_SAWTOOTH").or_else(|| v("TSF_SAWTOOTH_FILTER")).unwrap_or_else(|| "0".into())),
        ("DRC_TSF_RTT_GATE", v("DRC_TSF_RTT_GATE").or_else(|| v("TSF_RTT_GATE")).unwrap_or_else(|| "0".into())),
        ("DRC_MV_RANGE", v("DRC_MV_RANGE").unwrap_or_else(|| "64".into())),
        ("DRC_FILLER", v("DRC_FILLER").unwrap_or_else(|| "1".into())),
        ("DRC_STREAM_STATS", v("DRC_STREAM_STATS").unwrap_or_else(|| "1".into())),
    ];
    let tasa = v("DRC_RATE_MODE").or_else(|| v("VIDEO_BITRATE_MODE")).unwrap_or_else(|| "max".into());
    a.push(("DRC_RATE_MODE", if tasa == "fija" { tasa } else { "max".into() }));
    if let Some(k) = v("DRC_VBV_KBPS").or_else(|| v("VIDEO_BITRATE_KBPS")) {
        a.push(("DRC_VBV_KBPS", k));
    }
    a
}

/// Antes de arrancar libdrc. Borra también los ajustes en caliente que quedaran de una prueba anterior.
pub fn aplicar_ajustes_libdrc(conf: &Conf) {
    for f in ["ts_offset_us", "audio_ts_offset_us", "astrm_ts_delta_us", "idr_ts_shift_us", "kick"] {
        let _ = fs::remove_file(format!("/tmp/drc_{f}"));
    }
    for (k, v) in ajustes_libdrc(conf) {
        if k == "DRC_TS_OFFSET_US" {
            // libdrc resta 25000 µs al sello del audio por defecto: alinearlo con el del vídeo
            let audio = valor(conf, "DRC_AUDIO_TS_OFFSET_US").unwrap_or_else(|| format!("-{v}"));
            let _ = fs::write("/tmp/drc_audio_ts_offset_us", format!("{audio}\n"));
        }
        env::set_var(k, v);
    }
}

// ---------------------------------------------------------------- Hyprland

/// Una instancia de Hyprland a la que se le habla con hyprctl.
#[derive(Clone)]
struct Hypr {
    u: Usuario,
    firma: String,
    socket: String,
}

impl Hypr {
    /// La sesión del PC: la instancia viva más antigua (las del GamePad son posteriores).
    fn detectar(u: &Usuario) -> Option<Self> {
        let h = Self { u: u.clone(), firma: String::new(), socket: String::new() };
        let i = h.json("instances")?;
        let i = i.lista().iter().min_by_key(|x| x.get("time").and_then(Json::num).unwrap_or(i64::MAX))?;
        let h = Self {
            firma: i.get("instance")?.txt()?.into(),
            socket: i.get("wl_socket")?.txt()?.into(),
            ..h
        };
        u.runtime.join(&h.socket).exists().then_some(h)
    }

    fn ctl(&self, args: &[&str]) -> Option<String> {
        let o = self
            .u
            .orden("hyprctl", None)
            .env("HYPRLAND_INSTANCE_SIGNATURE", &self.firma)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    fn json(&self, que: &str) -> Option<Json> {
        Json::leer(self.ctl(&["-j", que])?.trim())
    }

    /// Con configuración en Lua, `eval`; en las anteriores, `keyword` o `dispatch`.
    fn eval(&self, lua: &str, clasica: &[&str]) {
        if !self.ctl(&["eval", lua]).is_some_and(|r| r.starts_with("ok")) {
            self.ctl(clasica);
        }
    }

    fn despachar(&self, lua: &str, orden: &str, arg: &str) {
        self.eval(&format!("hl.dispatch({lua})"), &["dispatch", orden, arg]);
    }

    fn monitores(&self) -> Vec<Json> {
        self.json("monitors").map(|j| j.lista().to_vec()).unwrap_or_default()
    }

    fn poner_modo(&self, salida: &str, pos: &str) {
        self.eval(
            &format!("hl.monitor({{ output = \"{salida}\", mode = \"{ANCHO}x{ALTO}@60\", position = \"{pos}\", scale = 1 }})"),
            &["keyword", "monitor", &format!("{salida},{ANCHO}x{ALTO}@60,{pos},1")],
        );
    }

    /// El entorno de systemd/D-Bus vuelve a ser el de la sesión del PC (un segundo Hyprland puede pisarlo).
    fn restaurar_entorno(&self) {
        let v = [
            format!("WAYLAND_DISPLAY={}", self.socket),
            format!("HYPRLAND_INSTANCE_SIGNATURE={}", self.firma),
        ];
        for (p, a) in [("systemctl", &["--user", "set-environment"][..]), ("dbus-update-activation-environment", &[])] {
            callada(self.u.orden(p, None).args(a).args(&v));
        }
    }
}

// ---------------------------------------------------------------- pantalla ajena

/// DRC_ESCRITORIO_*: la pantalla del mando ya la da otro compositor (wlroots o compatible), que no hace falta conocer.
#[derive(Debug, PartialEq)]
struct PantallaAjena {
    display: String,
    preparar: Option<String>,
    cerrar: Option<String>,
}

impl PantallaAjena {
    fn de(conf: &Conf) -> Option<Self> {
        Some(Self {
            display: valor(conf, "DRC_ESCRITORIO_DISPLAY")?,
            preparar: valor(conf, "DRC_ESCRITORIO_PREPARAR"),
            cerrar: valor(conf, "DRC_ESCRITORIO_CERRAR"),
        })
    }

    /// Comprueba que está el compositor y ejecuta, como el usuario, la orden que deja lista la salida.
    fn preparar(&self, u: &Usuario, salida: &str) -> Result<PathBuf, String> {
        let zocalo = u.runtime.join(&self.display); // con una ruta absoluta, join la deja tal cual
        if !zocalo.exists() {
            return Err(format!("DRC_ESCRITORIO_DISPLAY: no hay ningún compositor en {}", zocalo.display()));
        }
        if let Some(orden) = &self.preparar {
            let r = u
                .orden("timeout", None)
                .args(["-k", "2", "8", "sh", "-c", orden])
                .env("WAYLAND_DISPLAY", &zocalo)
                .env("DRC_SALIDA", salida)
                .env("DRC_ANCHO", ANCHO.to_string())
                .env("DRC_ALTO", ALTO.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .status()
                .map_err(|e| format!("DRC_ESCRITORIO_PREPARAR: {e}"))?;
            if !r.success() {
                return Err(format!("DRC_ESCRITORIO_PREPARAR no pudo preparar la salida {salida} ({r})"));
            }
        }
        Ok(zocalo)
    }
}

/// Al soltarlo, tras cerrar la sesión anidada, deja el entorno como estaba.
struct EntornoDelPc(Hypr);

impl Drop for EntornoDelPc {
    fn drop(&mut self) {
        self.0.restaurar_entorno();
    }
}

fn nombre(m: &Json) -> &str {
    m.get("name").and_then(Json::txt).unwrap_or("")
}

fn callada(c: &mut Command) -> bool {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Monitor virtual; se quita al soltarlo.
struct MonitorVirtual {
    h: Hypr,
    nombre: String,
}

impl MonitorVirtual {
    fn crear(h: &Hypr, nombre_salida: &str, espacio: Option<&str>) -> Result<Self, String> {
        let foco = h
            .monitores()
            .iter()
            .filter(|m| nombre(m) != nombre_salida)
            .max_by_key(|m| m.get("focused") == Some(&Json::Bool(true)))
            .map(|m| nombre(m).to_string());
        if h.monitores().iter().any(|m| nombre(m) == nombre_salida) {
            h.ctl(&["output", "remove", nombre_salida]); // de una sesión cortada
        }
        h.ctl(&["output", "create", "headless", nombre_salida]).ok_or("Hyprland no creó el monitor virtual")?;
        let mv = Self { h: h.clone(), nombre: nombre_salida.into() };
        h.poner_modo(nombre_salida, "auto");
        if let Some(e) = espacio {
            h.eval(
                &format!("hl.workspace_rule({{ workspace = \"{e}\", monitor = \"{nombre_salida}\", default = true }})"),
                &["keyword", "workspace", &format!("{e},monitor:{nombre_salida},default:true")],
            );
            h.despachar(&format!("hl.dsp.focus({{ monitor = \"{nombre_salida}\" }})"), "focusmonitor", nombre_salida);
            h.despachar(&format!("hl.dsp.focus({{ workspace = {e} }})"), "workspace", e);
        }
        if let Some(f) = foco {
            h.despachar(&format!("hl.dsp.focus({{ monitor = \"{f}\" }})"), "focusmonitor", &f);
        }
        let t = Instant::now();
        while !h.monitores().iter().any(|m| nombre(m) == nombre_salida) {
            if t.elapsed() > Duration::from_secs(3) {
                return Err(format!("no aparece el monitor virtual {nombre_salida}"));
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(mv)
    }

    fn espacio_actual(&self) -> Option<i64> {
        self.h.monitores().iter().find(|m| nombre(m) == self.nombre)?.get("activeWorkspace")?.get("id")?.num()
    }
}

impl Drop for MonitorVirtual {
    fn drop(&mut self) {
        self.h.ctl(&["output", "remove", &self.nombre]);
    }
}

// ---------------------------------------------------------------- audio

/// Salida «GamePad» de PipeWire. Al soltarla se descarga y lo que sonara en ella vuelve a la del PC.
struct Audio {
    u: Usuario,
    modulo: String,
    previa: Option<String>,
    fin: Arc<AtomicBool>,
    hilo: Option<JoinHandle<()>>,
}

fn pactl(u: &Usuario, args: &[&str]) -> Option<String> {
    let o = u.orden("pactl", None).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn padre(pid: i64) -> Option<i64> {
    let t = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    t.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// ¿Es `pid` uno de `buscados` o desciende de uno?
fn desciende(mut pid: i64, buscados: &HashSet<i64>, padre: impl Fn(i64) -> Option<i64>) -> bool {
    for _ in 0..64 {
        if pid <= 1 {
            return false;
        }
        if buscados.contains(&pid) {
            return true;
        }
        match padre(pid) {
            Some(p) => pid = p,
            None => return false,
        }
    }
    false
}

/// Una pasada del reparto: lo que suene desde el espacio de trabajo del mando va a él; el resto, al PC.
fn repartir(h: &Hypr, espacio: &str, previa: &str, movidos: &mut HashMap<i64, bool>) {
    let (Some(ventanas), Some(sonando)) = (
        h.json("clients"),
        pactl(&h.u, &["-f", "json", "list", "sink-inputs"]).and_then(|t| Json::leer(&t)),
    ) else {
        return;
    };
    let pids = |del_mando: bool| -> HashSet<i64> {
        ventanas
            .lista()
            .iter()
            .filter(|v| {
                let e = v.get("workspace").and_then(|w| w.get("id")).and_then(Json::num).unwrap_or(0);
                (e.to_string() == espacio) == del_mando
            })
            .filter_map(|v| v.get("pid").and_then(Json::num))
            .collect()
    };
    let (mando, pc) = (pids(true), pids(false));
    let mut vivos = HashSet::new();
    for s in sonando.lista() {
        let Some(id) = s.get("index").and_then(Json::num) else { continue };
        vivos.insert(id);
        let pid = s.get("properties").and_then(|p| p.get("application.process.id")).and_then(Json::txt);
        let Some(pid) = pid.and_then(|p| p.parse().ok()) else { continue };
        let al_mando = desciende(pid, &mando, padre);
        if (al_mando || desciende(pid, &pc, padre)) && movidos.get(&id) != Some(&al_mando) {
            pactl(&h.u, &["move-sink-input", &id.to_string(), if al_mando { SUMIDERO } else { previa }]);
            movidos.insert(id, al_mando);
        }
    }
    movidos.retain(|id, _| vivos.contains(id));
}

/// Qué suena en el mando.
enum Reparto {
    /// Solo lo que se lance hacia él (PULSE_SINK): escritorio propio.
    Propio,
    /// Lo que suene desde ese espacio de trabajo.
    Espacio(Hypr, String),
    /// Todo lo del PC, que deja de sonar en él.
    Todo,
    /// La salida por defecto pasa a ser la del mando, sin mover después nada: el usuario puede elegir otra.
    PorDefecto,
}

/// Streams de `sink-inputs` que siguen en la salida `sumidero` (índice).
fn en_salida(sonando: &Json, sumidero: i64) -> Vec<i64> {
    sonando
        .lista()
        .iter()
        .filter(|s| s.get("sink").and_then(Json::num) == Some(sumidero))
        .filter_map(|s| s.get("index").and_then(Json::num))
        .collect()
}

fn indice_de_salida(u: &Usuario, nombre: &str) -> Option<i64> {
    pactl(u, &["list", "short", "sinks"])?.lines().find_map(|l| {
        let mut c = l.split_whitespace();
        let i = c.next()?.parse().ok()?;
        (c.next() == Some(nombre)).then_some(i)
    })
}

impl Audio {
    fn crear(u: &Usuario, reparto: Reparto) -> Result<Self, String> {
        for l in pactl(u, &["list", "modules", "short"]).ok_or("no hay PipeWire/PulseAudio del usuario")?.lines() {
            if l.contains(&format!("sink_name={SUMIDERO}")) {
                pactl(u, &["unload-module", l.split_whitespace().next().unwrap_or("")]); // de una sesión cortada
            }
        }
        let previa = pactl(u, &["get-default-sink"]).filter(|s| !s.is_empty() && s != SUMIDERO);
        let modulo = pactl(
            u,
            &[
                "load-module", "module-null-sink", &format!("sink_name={SUMIDERO}"),
                "sink_properties=device.description=GamePad", "rate=48000", "channels=2",
            ],
        )
        .ok_or("no se pudo crear la salida «GamePad»")?;
        let mut a = Self { u: u.clone(), modulo, previa, fin: Arc::default(), hilo: None };
        let destino = if matches!(reparto, Reparto::Todo | Reparto::PorDefecto) { Some(SUMIDERO) } else { a.previa.as_deref() };
        if let Some(d) = destino {
            if pactl(u, &["get-default-sink"]).as_deref() != Some(d) {
                pactl(u, &["set-default-sink", d]);
            }
        }
        let fin = Arc::clone(&a.fin);
        if let (Reparto::Todo, Some(previa)) = (&reparto, a.previa.clone()) {
            // Casi todo sigue a la salida por defecto; lo que esté fijado a la del PC hay que moverlo, y devolverlo.
            let u = u.clone();
            a.hilo = thread::Builder::new()
                .name("drcd-reparto".into())
                .spawn(move || {
                    let mut movidos = HashSet::new();
                    while !fin.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(500));
                        let Some(i) = indice_de_salida(&u, &previa) else { continue };
                        let Some(s) = pactl(&u, &["-f", "json", "list", "sink-inputs"]).and_then(|t| Json::leer(&t)) else { continue };
                        for id in en_salida(&s, i) {
                            pactl(&u, &["move-sink-input", &id.to_string(), SUMIDERO]);
                            movidos.insert(id);
                        }
                    }
                    for id in movidos {
                        pactl(&u, &["move-sink-input", &id.to_string(), &previa]);
                    }
                })
                .ok();
        } else if let (Reparto::Espacio(h, espacio), Some(previa)) = (reparto, a.previa.clone()) {
            a.hilo = thread::Builder::new()
                .name("drcd-reparto".into())
                .spawn(move || {
                    let mut movidos = HashMap::new();
                    while !fin.load(Ordering::Relaxed) {
                        repartir(&h, &espacio, &previa, &mut movidos);
                        thread::sleep(Duration::from_millis(500));
                    }
                })
                .ok();
        }
        Ok(a)
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.fin.store(true, Ordering::Relaxed);
        if let Some(h) = self.hilo.take() {
            let _ = h.join();
        }
        if let Some(p) = &self.previa {
            pactl(&self.u, &["set-default-sink", p]);
        }
        // Al descargarla, PipeWire pasa lo que sonara en ella a la salida por defecto
        pactl(&self.u, &["unload-module", &self.modulo]);
    }
}

// ---------------------------------------------------------------- Steam con su propio HOME

/// Procesos del Steam que corre con ese HOME.
fn procesos_de_steam(home: &Path) -> Vec<i32> {
    let marca = format!("{}/.local/share/Steam", home.display());
    let yo = std::process::id() as i32;
    fs::read_dir("/proc")
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
                .filter(|p| *p != yo)
                .filter(|p| {
                    fs::read(format!("/proc/{p}/cmdline"))
                        .is_ok_and(|c| String::from_utf8_lossy(&c).replace('\0', " ").contains(&marca))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn senal(pid: i32, s: i32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(pid, s) };
}

/// Al empezar (uno viejo se quedaría con el nuevo y cage se cerraría) y al terminar (cage no se lleva a sus hijos).
fn cerrar_steam(home: &Path) {
    let pids = procesos_de_steam(home);
    pids.iter().for_each(|p| senal(*p, 15));
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(4) && pids.iter().any(|p| Path::new(&format!("/proc/{p}")).exists()) {
        thread::sleep(Duration::from_millis(100));
    }
    // Volver a mirarlos: un PID que ya no es de Steam no se toca
    procesos_de_steam(home).iter().filter(|p| pids.contains(p)).for_each(|p| senal(*p, 9));
}

/// Rutas de `libraryfolders.vdf`.
fn bibliotecas(vdf: &str) -> Vec<String> {
    vdf.lines()
        .filter_map(|l| l.trim().strip_prefix("\"path\"")?.trim().strip_prefix('"')?.strip_suffix('"').map(String::from))
        .collect()
}

fn vdf_de(rutas: &[String]) -> String {
    let cuerpo: String =
        rutas.iter().enumerate().map(|(i, r)| format!("\t\"{}\"\n\t{{\n\t\t\"path\"\t\t\"{r}\"\n\t}}\n", i + 1)).collect();
    format!("\"libraryfolders\"\n{{\n{cuerpo}}}\n")
}

/// Steam admite una instancia por usuario y la del PC puede estar abierta: la del mando usa otro HOME y comparte las
/// bibliotecas de juegos (se apuntan solo la primera vez).
fn preparar_steam(u: &Usuario, home: &Path) -> Result<(), String> {
    let cfg = home.join(".local/share/Steam/config");
    let nuevos: Vec<PathBuf> =
        cfg.ancestors().take_while(|d| d.starts_with(home)).filter(|d| !d.exists()).map(Path::to_path_buf).collect();
    fs::create_dir_all(&cfg).map_err(|e| format!("{}: {e}", cfg.display()))?;
    nuevos.iter().for_each(|d| u.ceder(d));
    let vdf = cfg.join("libraryfolders.vdf");
    let suya = u.home.join(".local/share/Steam");
    let rutas: Vec<String> = fs::read_to_string(suya.join("config/libraryfolders.vdf"))
        .map(|t| bibliotecas(&t))
        .unwrap_or_default()
        .into_iter()
        .filter(|r| Path::new(r) != suya && Path::new(r).is_dir())
        .collect();
    if !vdf.exists() && !rutas.is_empty() {
        fs::write(&vdf, vdf_de(&rutas)).map_err(|e| format!("{}: {e}", vdf.display()))?;
        u.ceder(&vdf);
    }
    Ok(())
}

// ---------------------------------------------------------------- compositor propio (separate)

#[derive(Debug, PartialEq, Clone)]
enum Sesion {
    /// cage con una sola aplicación.
    Kiosco,
    /// Segundo Hyprland dentro de un monitor virtual de la sesión del PC.
    Anidada(String),
    /// Otro compositor wlroots sin pantalla.
    Otro(String),
}

fn elegir_sesion(conf: &Conf, hay_hyprland: bool) -> Sesion {
    let orden = valor(conf, "DESKTOP_COMMAND");
    let comp = valor(conf, "DRC_COMPOSITOR");
    let sesion = valor(conf, "DESKTOP_SESSION").unwrap_or_else(|| "auto".into()).to_lowercase();
    if let Some(o) = &orden {
        if o.split_whitespace().next() == Some("Hyprland") && hay_hyprland {
            return Sesion::Anidada(o.clone());
        }
        return Sesion::Otro(o.clone());
    }
    match (comp.as_deref(), sesion.as_str()) {
        (Some("cage"), _) | (None, "cage" | "kiosk" | "steam") => Sesion::Kiosco,
        (Some(c), _) => Sesion::Otro(c.into()),
        (None, "auto" | "hyprland") if hay_hyprland => Sesion::Anidada("Hyprland".into()),
        (None, "auto") => Sesion::Otro("labwc".into()),
        (None, s) => Sesion::Otro(s.into()),
    }
}

/// Proceso del escritorio del mando. Al soltarlo se cierra con todo su grupo.
struct Compositor {
    hijo: Child,
    steam: Option<PathBuf>,
}

impl Drop for Compositor {
    fn drop(&mut self) {
        let grupo = -(self.hijo.id() as i32); // setsid(): el grupo lleva su PID
        senal(grupo, 15);
        if let Some(h) = &self.steam {
            cerrar_steam(h);
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) && matches!(self.hijo.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(50));
        }
        senal(grupo, 9);
        let _ = self.hijo.wait();
    }
}

/// Fuera de /tmp/drc_conf, que se borra al cerrar: hace falta después, para saber por qué algo no arrancó.
fn ruta_registro() -> &'static str {
    if es_root() { "/run/drc_escritorio.log" } else { "/tmp/drc_escritorio.log" }
}

fn registro() -> Stdio {
    fs::File::create(ruta_registro()).map(Stdio::from).unwrap_or_else(|_| Stdio::null())
}

fn cola_del_registro() -> String {
    let t = fs::read_to_string(ruta_registro()).unwrap_or_default();
    let l: Vec<&str> = t.lines().collect();
    l[l.len().saturating_sub(8)..].join("\n    ")
}

/// Lo primero que corre dentro del compositor: publica su socket con un nombre fijo, ajusta la pantalla al tamaño del
/// mando (los juegos ofrecen la resolución que ven) y sigue con la aplicación.
fn dentro(app: &str) -> String {
    format!(
        "ln -sfn \"$WAYLAND_DISPLAY\" \"$XDG_RUNTIME_DIR/wayland-drc\"; \
         wlr-randr --output HEADLESS-1 --custom-mode {ANCHO}x{ALTO}@60Hz \
         || echo '[!] falta wlr-randr: la pantalla del GamePad queda en 1280x720' >&2; exec {app}"
    )
}

fn arrancar_compositor(
    u: &Usuario, conf: &Conf, sesion: &Sesion, entrada: Option<&Path>, hay_audio: bool,
) -> Result<(Compositor, PathBuf), String> {
    // Directorio aparte: sus sockets no se mezclan con los de la sesión del PC
    let dir = PathBuf::from(format!("/tmp/drc_runtime_{}", u.uid));
    let _ = fs::create_dir(&dir);
    let m = fs::symlink_metadata(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if !m.is_dir() || (m.uid() != u.uid && m.uid() != 0) {
        return Err(format!("{} no es de {}: bórralo", dir.display(), u.nombre));
    }
    u.ceder(&dir);
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let socket = dir.join("wayland-drc");
    let _ = fs::remove_file(&socket);

    let app = valor(conf, "GAMEPAD_AUTOSTART").unwrap_or_else(|| "foot".into());
    let mut steam = None;
    let mut c = match sesion {
        Sesion::Kiosco => {
            let mut c = u.orden("cage", entrada);
            c.args(["--", "sh", "-c", &dentro(&app)]).env("XDG_CURRENT_DESKTOP", "cage");
            if let Some(h) = valor(conf, "GAMEPAD_STEAM_HOME").filter(|_| app.split_whitespace().next() == Some("steam")) {
                let h = u.expandir(&h);
                cerrar_steam(&h);
                preparar_steam(u, &h)?;
                c.env("HOME", &h);
                for v in ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"] {
                    c.env_remove(v);
                }
                steam = Some(h);
            }
            c
        }
        Sesion::Otro(o) => {
            let mut p = o.split_whitespace();
            let prog = p.next().unwrap_or("labwc");
            let mut c = u.orden(prog, entrada);
            c.args(p);
            if matches!(prog, "labwc" | "wiiu-wm") {
                c.args(["-s", &format!("sh -c '{}'", dentro(&app).replace('\'', "'\\''"))]);
            }
            c
        }
        Sesion::Anidada(_) => unreachable!("la anidada no pasa por aquí"),
    };
    // La aplicación del mando no debe hablar con la sesión del PC
    for v in ["WAYLAND_DISPLAY", "DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE", "HYPRLAND_CMD", "SWAYSOCK"] {
        c.env_remove(v);
    }
    c.env("XDG_RUNTIME_DIR", &dir)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("PIPEWIRE_RUNTIME_DIR", &u.runtime)
        .env("WLR_HEADLESS_OUTPUTS", "1")
        .env("LIBSEAT_BACKEND", "noop");
    // La misma GPU con la que drcd convierte la captura (gpu_init en wl_capture.c): sin copias entre tarjetas.
    // GBM_BACKEND del escritorio (nvidia-drm) impediría usar otra.
    let gpu = valor(conf, "DRC_GPU")
        .or_else(|| (128..=129).map(|n| format!("/dev/dri/renderD{n}")).find(|n| Path::new(n).exists()));
    if let Some(g) = gpu {
        c.env("WLR_RENDER_DRM_DEVICE", g).env_remove("GBM_BACKEND");
    }
    if hay_audio {
        c.env("PULSE_SINK", SUMIDERO).env("PIPEWIRE_NODE", SUMIDERO);
    }
    // Solo sin pantalla: así no lee el teclado ni el ratón del PC. El táctil entra como puntero virtual, salvo en los
    // modos nativos (touch, pen), que son un dispositivo y necesitan libinput.
    let nativo = matches!(valor(conf, "DRC_TOUCH_MODE").as_deref(), Some("touch" | "pen")) && *sesion != Sesion::Kiosco;
    c.env("WLR_BACKENDS", if nativo { "headless,libinput" } else { "headless" });

    let prog = c.get_program().to_string_lossy().into_owned();
    let salida = registro();
    let copia = fs::OpenOptions::new().append(true).open(ruta_registro()).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let hijo = c
        .stdin(Stdio::null())
        .stdout(salida)
        .stderr(copia)
        .spawn()
        .map_err(|e| format!("no se pudo lanzar «{prog}» (¿instalado?): {e}"))?;
    let mut comp = Compositor { hijo, steam };
    let t = Instant::now();
    loop {
        if socket.exists() {
            return Ok((comp, socket));
        }
        // Los que no admiten -s no publican el nombre fijo: vale su primer socket
        if matches!(sesion, Sesion::Otro(_)) && t.elapsed() > Duration::from_secs(2) {
            let otro = fs::read_dir(&dir).ok().and_then(|d| {
                d.flatten().map(|e| e.path()).find(|p| {
                    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    n.starts_with("wayland-") && !n.ends_with(".lock") && n != "wayland-drc"
                })
            });
            if let Some(s) = otro {
                return Ok((comp, s));
            }
        }
        if let Ok(Some(s)) = comp.hijo.try_wait() {
            return Err(format!("{prog} terminó nada más empezar ({s}):\n    {}", cola_del_registro()));
        }
        // En frío, labwc llegó a tardar 21 s en la Pi
        if t.elapsed() > Duration::from_secs(60) || !crate::sys::RUNNING.load(Ordering::Relaxed) {
            return Err(format!("{prog} no creó su pantalla"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn arrancar_anidada(
    h: &Hypr, conf: &Conf, orden: &str, mv: &MonitorVirtual, entrada: Option<&Path>, hay_audio: bool,
) -> Result<(Compositor, Hypr), String> {
    let u = &h.u;
    let mut p = orden.split_whitespace();
    let mut c = u.orden(p.next().unwrap_or("Hyprland"), entrada);
    c.args(p);
    if orden.trim() == "Hyprland" {
        let propia = valor(conf, "DESKTOP_CONFIG").map(|d| u.expandir(&d)).into_iter();
        let repo = crate::config::raices_repo().into_iter().map(|r| r.join("config/hyprland-gamepad.conf"));
        if let Some(f) = propia.chain(repo).chain(["/etc/drc/hyprland-gamepad.conf".into()]).find(|f| f.is_file()) {
            c.arg("-c").arg(fs::canonicalize(&f).unwrap_or(f));
        }
    }
    for v in ["DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE", "HYPRLAND_CMD"] {
        c.env_remove(v);
    }
    c.env("WAYLAND_DISPLAY", &h.socket)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "Hyprland")
        .env("DRC_GAMEPAD_SESSION", "1")
        .env("HYPRLAND_NO_SD_VARS", "1");
    if hay_audio {
        c.env("PULSE_SINK", SUMIDERO).env("PIPEWIRE_NODE", SUMIDERO);
    }
    let hijo = c
        .stdin(Stdio::null())
        .stdout(registro())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("no se pudo lanzar Hyprland: {e}"))?;
    let mut comp = Compositor { hijo, steam: None };
    let pid = comp.hijo.id() as i64;
    let limite = Instant::now() + Duration::from_secs(12);
    let mut dos: (bool, Option<Hypr>) = (false, None);
    while Instant::now() < limite && !(dos.0 && dos.1.is_some()) {
        if let Ok(Some(s)) = comp.hijo.try_wait() {
            return Err(format!("el Hyprland del mando terminó nada más empezar ({s}):\n    {}", cola_del_registro()));
        }
        thread::sleep(Duration::from_millis(200));
        let suyo = |j: &&Json| j.get("pid").and_then(Json::num).is_some_and(|p| desciende(p, &[pid].into(), padre));
        dos.0 = h.json("clients").is_some_and(|c| c.lista().iter().any(|v| suyo(&v)));
        dos.1 = h.json("instances").and_then(|i| {
            let i = i.lista().iter().find(suyo).cloned()?;
            Some(Hypr {
                u: u.clone(),
                firma: i.get("instance")?.txt()?.into(),
                socket: i.get("wl_socket")?.txt()?.into(),
            })
        });
    }
    let (true, Some(dentro)) = dos else {
        return Err("la segunda sesión de Hyprland no abrió su ventana".into());
    };
    let ventana = h
        .json("clients")
        .and_then(|c| {
            c.lista().iter().filter_map(|v| v.get("pid")?.num()).find(|p| desciende(*p, &[pid].into(), padre))
        })
        .unwrap_or(pid);
    let e = mv.espacio_actual().ok_or("el monitor virtual no tiene espacio de trabajo")?;
    h.despachar(
        &format!("hl.dsp.window.move({{ workspace = {e}, window = \"pid:{ventana}\", follow = false }})"),
        "movetoworkspacesilent",
        &format!("{e},pid:{ventana}"),
    );
    h.despachar(
        &format!("hl.dsp.window.fullscreen({{ window = \"pid:{ventana}\", mode = \"fullscreen\" }})"),
        "fullscreenstate",
        &format!("2 2,pid:{ventana}"),
    );
    thread::sleep(Duration::from_millis(500));
    // Hyprland le pone escala 2 por su cuenta («pantalla pequeña») y todo saldría al doble
    for m in dentro.monitores() {
        dentro.poner_modo(nombre(&m), "0x0");
    }
    h.restaurar_entorno();
    if let Some(app) = valor(conf, "GAMEPAD_AUTOSTART") {
        let _ = u
            .orden("sh", entrada)
            .args(["-c", &app])
            .env("WAYLAND_DISPLAY", &dentro.socket)
            .env("HYPRLAND_INSTANCE_SIGNATURE", &dentro.firma)
            .env_remove("DISPLAY")
            .env("PULSE_SINK", SUMIDERO)
            .env("PIPEWIRE_NODE", SUMIDERO)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    Ok((comp, dentro))
}

// ---------------------------------------------------------------- todo junto

pub struct Escritorio {
    /// Salida que se captura y WAYLAND_DISPLAY (ruta completa) donde está.
    pub salida: String,
    pub pantalla: PathBuf,
    /// Dónde entra el táctil, si no es en `pantalla`; y en qué salida.
    pub puntero: Option<PathBuf>,
    pub salida_puntero: String,
    /// Nodo de PipeWire que se manda al mando: `None` sin audio, vacío = lo que suene por defecto.
    pub audio: Option<String>,
    pub usuario: Usuario,
    /// Hyprland al que se dirige el atajo «close».
    cerrar_en: Option<Hypr>,
    cerrar_ajena: Option<String>,
    // El orden importa: se sueltan de arriba abajo
    compositor: Option<Compositor>,
    _entorno: Option<EntornoDelPc>,
    _monitor: Option<MonitorVirtual>,
    _audio: Option<Audio>,
    _entrada: Option<Aislada>,
}

impl Escritorio {
    pub fn preparar(modo: &str, conf: &Conf) -> Result<Self, String> {
        let u = Usuario::del_escritorio(conf)?;
        let ajena = PantallaAjena::de(conf).filter(|_| matches!(modo, "extended" | "mirror"));
        let h = if ajena.is_some() { None } else { Hypr::detectar(&u) };
        let con_sonido = valor(conf, "AUDIO_OUTPUT").as_deref() != Some("aux");
        let espacio = valor(conf, "DRC_WORKSPACE").unwrap_or_else(|| "10".into());
        let virtual_ = valor(conf, "DRC_HYPR_OUTPUT").unwrap_or_else(|| "DRC-1".into());
        let sonido = |reparto: Reparto| {
            if !con_sonido {
                return None;
            }
            Audio::crear(&u, reparto)
                .map_err(|e| eprintln!("[drcd/audio] Aviso: {e}; el mando irá sin sonido"))
                .ok()
        };
        let falta = "no encuentro una sesión de Hyprland abierta: este modo duplica o amplía tu escritorio. \
                     Con --escritorio separate el mando tiene uno propio";
        let e = Self {
            salida: virtual_.clone(),
            pantalla: PathBuf::new(),
            puntero: None,
            salida_puntero: virtual_.clone(),
            audio: None,
            usuario: u.clone(),
            cerrar_en: h.clone(),
            cerrar_ajena: ajena.as_ref().and_then(|p| p.cerrar.clone()),
            compositor: None,
            _entorno: None,
            _monitor: None,
            _audio: None,
            _entrada: None,
        };
        if let Some(p) = ajena {
            let pantalla = p.preparar(&u, &virtual_)?;
            let audio = sonido(Reparto::PorDefecto);
            eprintln!("[drcd/escritorio] El GamePad es la pantalla {virtual_} de {}", pantalla.display());
            return Ok(Self { pantalla, audio: audio.is_some().then(|| SUMIDERO.into()), _audio: audio, ..e });
        }
        match modo {
            "extended" => {
                let h = h.ok_or(falta)?;
                let mv = MonitorVirtual::crear(&h, &virtual_, Some(&espacio))?;
                let audio = sonido(Reparto::Espacio(h.clone(), espacio.clone()));
                if let Some(app) = valor(conf, "GAMEPAD_AUTOSTART") {
                    let regla = format!("[workspace {espacio} silent] {app}");
                    h.despachar(&format!("hl.dsp.exec_cmd({:?})", regla), "exec", &regla);
                }
                eprintln!("[drcd/escritorio] El GamePad es el monitor {virtual_} de tu Hyprland (espacio {espacio})");
                Ok(Self {
                    pantalla: u.runtime.join(&h.socket),
                    audio: audio.is_some().then(|| SUMIDERO.into()),
                    _monitor: Some(mv),
                    _audio: audio,
                    ..e
                })
            }
            "mirror" => {
                let h = h.ok_or(falta)?;
                let ms = h.monitores();
                let pedida = valor(conf, "DRC_MIRROR_OUTPUT");
                let m = match &pedida {
                    Some(p) => ms.iter().find(|m| nombre(m) == p),
                    None => ms.iter().min_by_key(|m| m.get("id").and_then(Json::num).unwrap_or(i64::MAX)),
                };
                let salida = m.map(|m| nombre(m).to_string()).ok_or("no encuentro el monitor que duplicar (DRC_MIRROR_OUTPUT)")?;
                eprintln!("[drcd/escritorio] El GamePad duplica el monitor {salida}");
                // DRC_MIRROR_AUDIO=ambos: se copia lo que suena en el PC, sin quitarlo de él
                let ambos = valor(conf, "DRC_MIRROR_AUDIO").as_deref() == Some("ambos");
                let audio = if ambos { None } else { sonido(Reparto::Todo) };
                Ok(Self {
                    pantalla: u.runtime.join(&h.socket),
                    salida_puntero: salida.clone(),
                    salida,
                    audio: if ambos {
                        con_sonido.then(String::new)
                    } else {
                        audio.is_some().then(|| SUMIDERO.into())
                    },
                    _audio: audio,
                    ..e
                })
            }
            "separate" => {
                let s = elegir_sesion(conf, h.is_some());
                let entrada = if es_root() && u.uid != 0 {
                    Aislada::nueva(&u)
                        .map_err(|e| eprintln!("[drcd/entrada] Aviso: {e}; el escritorio del PC también verá el mando"))
                        .ok()
                } else {
                    None
                };
                let dir = entrada.as_ref().map(Aislada::dir);
                let audio = sonido(Reparto::Propio);
                let nodo = audio.is_some().then(|| SUMIDERO.into());
                if let (Sesion::Anidada(orden), Some(h)) = (&s, &h) {
                    let mv = MonitorVirtual::crear(h, &virtual_, None)?;
                    let (comp, dentro) = arrancar_anidada(h, conf, orden, &mv, dir.as_deref(), audio.is_some())?;
                    eprintln!("[drcd/escritorio] El GamePad tiene su propia sesión de Hyprland");
                    return Ok(Self {
                        pantalla: u.runtime.join(&h.socket),
                        puntero: Some(u.runtime.join(&dentro.socket)),
                        salida_puntero: String::new(),
                        audio: nodo,
                        cerrar_en: Some(dentro),
                        compositor: Some(comp),
                        _entorno: Some(EntornoDelPc(h.clone())),
                        _monitor: Some(mv),
                        _audio: audio,
                        _entrada: entrada,
                        ..e
                    });
                }
                let (comp, socket) = arrancar_compositor(&u, conf, &s, dir.as_deref(), audio.is_some())?;
                eprintln!("[drcd/escritorio] El GamePad tiene su propio escritorio ({s:?}; registro en {})", ruta_registro());
                Ok(Self {
                    salida: "HEADLESS-1".into(),
                    salida_puntero: "HEADLESS-1".into(),
                    pantalla: socket,
                    audio: nodo,
                    cerrar_en: None,
                    compositor: Some(comp),
                    _audio: audio,
                    _entrada: entrada,
                    ..e
                })
            }
            m => Err(format!("--escritorio {m}: usa extended, mirror o separate")),
        }
    }

    /// Dónde se conectan la captura, el puntero y el audio de este proceso.
    pub fn exportar_entorno(&self) {
        env::set_var("XDG_RUNTIME_DIR", &self.usuario.runtime);
        env::set_var("WAYLAND_DISPLAY", &self.pantalla);
        if let Some(p) = &self.puntero {
            env::set_var("DRC_PUNTERO_DISPLAY", p);
        }
    }

    /// PID del compositor propio: si termina, se acabó la sesión.
    pub fn pid(&self) -> Option<u32> {
        self.compositor.as_ref().map(|c| c.hijo.id())
    }

    /// Traduce «close» a lo que cierra la ventana activa; en un kiosco no hay ventanas que cerrar.
    pub fn atajos(&self, binds: Vec<PadBind>) -> Vec<PadBind> {
        if let Some(cerrar) = &self.cerrar_ajena {
            let binds = binds.into_iter().map(|b| if b.cmd == "close" { PadBind { cmd: cerrar.clone(), ..b } } else { b });
            return traducir_atajos(binds.collect(), None);
        }
        traducir_atajos(binds, self.cerrar_en.as_ref().map(|h| h.firma.as_str()))
    }
}

/// Atajos de GAMEPAD_BINDS: `close` o `cmd:<orden>` (o la orden a secas).
pub fn traducir_atajos(binds: Vec<PadBind>, firma: Option<&str>) -> Vec<PadBind> {
    binds
        .into_iter()
        .filter_map(|mut b| {
            if b.cmd == "close" {
                b.cmd = format!(
                    "export HYPRLAND_INSTANCE_SIGNATURE='{}'; \
                     hyprctl eval 'hl.dispatch(hl.dsp.window.close())' 2>/dev/null | grep -q '^ok' || hyprctl dispatch killactive",
                    firma?
                );
            } else if let Some(c) = b.cmd.strip_prefix("cmd:") {
                b.cmd = c.trim().to_string();
            }
            Some(b)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::padbinds::parse_binds_list;

    fn conf(p: &[(&str, &str)]) -> Conf {
        p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn sesion_segun_drc_conf() {
        assert_eq!(elegir_sesion(&conf(&[("DESKTOP_SESSION", "cage")]), true), Sesion::Kiosco);
        assert_eq!(elegir_sesion(&conf(&[("DESKTOP_SESSION", "steam")]), false), Sesion::Kiosco);
        assert_eq!(elegir_sesion(&conf(&[]), true), Sesion::Anidada("Hyprland".into()));
        assert_eq!(elegir_sesion(&conf(&[]), false), Sesion::Otro("labwc".into()));
        assert_eq!(elegir_sesion(&conf(&[("DRC_COMPOSITOR", "labwc")]), true), Sesion::Otro("labwc".into()));
        assert_eq!(elegir_sesion(&conf(&[("DESKTOP_COMMAND", "sway -d")]), true), Sesion::Otro("sway -d".into()));
        assert_eq!(elegir_sesion(&conf(&[("DESKTOP_COMMAND", "Hyprland -c x")]), true), Sesion::Anidada("Hyprland -c x".into()));
    }

    #[test]
    fn pantalla_ajena_segun_drc_conf() {
        assert_eq!(PantallaAjena::de(&conf(&[("DRC_ESCRITORIO_CERRAR", "x")])), None);
        let p = PantallaAjena::de(&conf(&[("DRC_ESCRITORIO_DISPLAY", "wayland-1"), ("DRC_ESCRITORIO_CERRAR", "x cerrar")])).unwrap();
        assert_eq!((p.display.as_str(), p.preparar, p.cerrar.as_deref()), ("wayland-1", None, Some("x cerrar")));
    }

    #[test]
    fn ajustes_del_perfil_y_drc_conf_manda() {
        let a: HashMap<_, _> = ajustes_libdrc(&conf(&[
            ("VSTRM_PAYLOAD_SIZE", "1694"), ("TS_OFFSET_US", "17000"), ("VIDEO_BITRATE_KBPS", "9300"),
        ])).into_iter().collect();
        assert_eq!((a["DRC_VSTRM_PAYLOAD"].as_str(), a["DRC_TS_OFFSET_US"].as_str()), ("1694", "17000"));
        assert_eq!((a["DRC_VBV_KBPS"].as_str(), a["DRC_RATE_MODE"].as_str()), ("9300", "max"));
        let a: HashMap<_, _> = ajustes_libdrc(&conf(&[("TS_OFFSET_US", "1"), ("DRC_TS_OFFSET_US", "2")])).into_iter().collect();
        assert_eq!(a["DRC_TS_OFFSET_US"], "2");
        assert!(!a.contains_key("DRC_VBV_KBPS"));
    }

    #[test]
    fn atajos_close_y_cmd() {
        let b = || parse_binds_list("HOME+X=close;HOME+A=cmd:foot -m");
        let t = traducir_atajos(b(), Some("abc"));
        assert!(t[0].cmd.contains("SIGNATURE='abc'") && t[0].cmd.contains("killactive"));
        assert_eq!(t[1].cmd, "foot -m");
        assert_eq!(traducir_atajos(b(), None).len(), 1);
    }

    #[test]
    fn bibliotecas_de_steam_ida_y_vuelta() {
        let r = vec!["/media/a b/Steam".to_string(), "/x".to_string()];
        assert_eq!(bibliotecas(&vdf_de(&r)), r);
    }

    #[test]
    fn streams_que_siguen_en_la_salida_del_pc() {
        let j = Json::leer(r#"[{"index":7,"sink":50},{"index":8,"sink":61},{"index":9,"sink":50}]"#).unwrap();
        assert_eq!(en_salida(&j, 50), [7, 9]);
        assert!(en_salida(&j, 1).is_empty());
    }

    /// Con un PipeWire de pruebas (XDG_RUNTIME_DIR), su salida «pc» y sonidos en marcha: cargo test -- --ignored todo_el
    #[test]
    #[ignore]
    fn todo_el_sonido_al_mando_y_vuelta() {
        let u = Usuario::del_escritorio(&HashMap::new()).unwrap();
        let streams = || Json::leer(&pactl(&u, &["-f", "json", "list", "sink-inputs"]).unwrap()).unwrap();
        let en = |n: &str| indice_de_salida(&u, n).map_or(0, |i| en_salida(&streams(), i).len());
        let total = en("pc");
        assert!(total >= 2, "hacen falta dos sonidos en «pc»");
        let a = Audio::crear(&u, Reparto::Todo).unwrap();
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(pactl(&u, &["get-default-sink"]).unwrap(), SUMIDERO);
        assert_eq!((en("pc"), en(SUMIDERO)), (0, total));
        drop(a);
        thread::sleep(Duration::from_millis(500));
        assert_eq!(pactl(&u, &["get-default-sink"]).unwrap(), "pc");
        assert_eq!((en("pc"), indice_de_salida(&u, SUMIDERO)), (total, None));
    }

    #[test]
    fn audio_por_antepasados() {
        let padres = |p| match p { 30 => Some(20), 20 => Some(10), _ => Some(1) };
        assert!(desciende(30, &[10].into(), padres) && desciende(10, &[10].into(), padres));
        assert!(!desciende(40, &[10].into(), padres) && !desciende(30, &HashSet::new(), padres));
    }
}
