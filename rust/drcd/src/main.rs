mod ap;
mod audio;
mod boton;
mod canal;
mod capture;
mod concurrente;
mod config;
mod control;
mod dhcp;
mod entrada;
mod escritorio;
mod espera;
mod ffi;
mod json;
mod nl80211;
mod padbinds;
mod paquetes;
mod sys;
mod uinput;
mod usuario;
mod reserva;
mod vincular;
mod wowl;

use std::env;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ap::{ApConfig, ApGuard};
use audio::AudioHandle;
use capture::{fast_frame_hash, rgba_to_yuv420p_limited, Y4mReader, DRC_YUV_SIZE};
use config::{default_conf_path, load_conf_file};
use ffi::{DrcStreamer, GrabResult, WlCapture, WlPointer};
use padbinds::{parse_binds_list, ComboMatcher, PadBind};
use sys::{install_signal_handlers, set_cpu_affinity, set_realtime_fifo, RUNNING};
use uinput::{
    load_touch_calib, map_touch_extended, resolve_canvas, write_status_file, CanvasMapping,
    UinputGamepad, UinputImu, UinputPen, UinputTouch,
};

/// Sube cada vez que la captura se reconecta al compositor: el hilo de entrada reabre el puntero.
static WL_GEN: AtomicU64 = AtomicU64::new(0);

/// Tasa de captura adaptativa: si el contenido cambia a ≤ ~32 cuadros/s (juego a 30 fps) mientras se
/// capturan ~60, espaciar las capturas a ~90 % del período del contenido (nunca se pierde un cuadro
/// nuevo, pero se ahorra la mitad de las conversiones GPU). Vuelve a tasa completa en cuanto el
/// contenido sube. DRC_CAPTURA_ADAPTATIVA=0 lo desactiva.
struct Ritmo {
    activo: bool,
    inicio: Instant,
    capturados: u32,
    nuevos: u32,
    intervalo: Duration,
    ultimo: Instant,
}

impl Ritmo {
    fn new(activo: bool) -> Self {
        let ahora = Instant::now();
        Self { activo, inicio: ahora, capturados: 0, nuevos: 0, intervalo: Duration::ZERO, ultimo: ahora }
    }

    /// Espera lo necesario antes de pedir la próxima captura.
    fn esperar(&mut self) {
        if self.intervalo.is_zero() {
            return;
        }
        let pasado = self.ultimo.elapsed();
        if pasado < self.intervalo {
            thread::sleep(self.intervalo - pasado);
        }
    }

    fn anotar(&mut self, nuevo: bool) {
        self.ultimo = Instant::now();
        if !self.activo {
            return;
        }
        self.capturados += 1;
        if nuevo {
            self.nuevos += 1;
        }
        let t = self.inicio.elapsed();
        if t < Duration::from_millis(1000) {
            return;
        }
        let s = t.as_secs_f64();
        let cap = self.capturados as f64 / s;
        let nue = self.nuevos as f64 / s;
        let antes = self.intervalo;
        if !self.intervalo.is_zero() && nue > 0.85 * cap {
            // casi todo lo capturado es nuevo: el contenido subió de ritmo
            self.intervalo = Duration::ZERO;
        } else if self.intervalo.is_zero() && cap >= 45.0 && nue >= 20.0 && nue <= 32.0 {
            self.intervalo = Duration::from_secs_f64(0.9 / nue.max(28.0));
        } else if !self.intervalo.is_zero() && nue < 20.0 {
            // menú/estático: la captura con daño ya espera sola
            self.intervalo = Duration::ZERO;
        }
        if antes != self.intervalo {
            if self.intervalo.is_zero() {
                eprintln!("[drcd] Captura a tasa completa (nuevos={nue:.0}/s)");
            } else {
                eprintln!(
                    "[drcd] Contenido a ~{nue:.0} fps: captura espaciada a {:.1} ms",
                    self.intervalo.as_secs_f64() * 1000.0
                );
            }
        }
        self.inicio = Instant::now();
        self.capturados = 0;
        self.nuevos = 0;
    }
}

/// Cuadro negro en YUV420p de rango limitado (Y=16, U=V=128).
fn cuadro_negro() -> Vec<u8> {
    let luma = DRC_YUV_SIZE * 2 / 3;
    let mut v = vec![16u8; DRC_YUV_SIZE];
    v[luma..].fill(128);
    v
}

fn byte_pantalla(v: &str) -> Option<&'static str> {
    match v {
        "0" => Some("00"),
        "1" => Some("01"),
        "2" => Some("02"),
        "on" => Some("ff"),
        _ => None,
    }
}

struct Config {
    bind_ip: String,
    dest_ip: String,
    mode: String,
    fps: i32,
    output: Option<String>,
    use_stdin: bool,
    use_damage: bool,
    prefer_gpu: bool,
    pw_target: Option<String>,
    audio_fd: i32,
    touch_mode: String,
    binds: Vec<PadBind>,
    canvas: CanvasMapping,
    canvas_given: bool,
    cpu_affinity: Option<String>,
    rt_prio: i32,
    shutdown_on_exit: bool,
    solo_mando: bool,
    /// `--escritorio`: drcd prepara también la pantalla y el sonido del mando (`mode` dice cuál).
    escritorio: bool,
    latido: bool,
    /// `--vincular`: emparejar el mando con estos símbolos antes de nada.
    vincular: Option<vincular::Simbolos>,
    /// `--clave`: la de la red del mando al vincular; si no, una al azar.
    clave: Option<String>,
    conf_path: Option<PathBuf>,
    /// Byte de (5,0x08): 00/01/02 apagan el LCD, ff lo deja encendido.
    pantalla: &'static str,
    serve_ap: bool,
    elegir_canal: bool,
    wifi_plan: bool,
    wifi_up: bool,
    wifi_down: bool,
    /// Some(true) = --reservar-wifi, Some(false) = --liberar-wifi
    reserva: Option<bool>,
    restrict_scan_24: bool,
    /// `--esperar`: abrir la sesión cuando el mando se encienda.
    esperar: bool,
    /// Some(true) = --instalar-servicio, Some(false) = --quitar-servicio
    servicio: Option<bool>,
    ap_cfg: ApConfig,
}

impl Config {
    fn from_args() -> Result<Self, String> {
        let args: Vec<String> = env::args().collect();

        // 1. Pre-escanear --conf para cargar drc.conf + perfil de plataforma ANTES de leer env
        let mut conf_path: Option<PathBuf> = None;
        let mut i = 1;
        while i < args.len() {
            if args[i] == "--conf" && i + 1 < args.len() {
                conf_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            } else {
                i += 1;
            }
        }
        let conf_usado = conf_path.or_else(default_conf_path);
        let conf_map = if let Some(p) = &conf_usado {
            match load_conf_file(p) {
                Ok(m) => {
                    eprintln!("[drcd] Configuración cargada desde {}", p.display());
                    m
                }
                Err(e) => {
                    eprintln!("[drcd] Aviso: {e}");
                    Default::default()
                }
            }
        } else {
            Default::default()
        };

        let mut cfg = Self {
            bind_ip: "0.0.0.0".into(),
            dest_ip: "192.168.1.11".into(),
            mode: conf_map
                .get("DRC_MODE")
                .cloned()
                .unwrap_or_else(|| "extended".into()),
            fps: 60,
            output: Some("DRC-1".into()),
            use_stdin: false,
            use_damage: env::var("DRC_WF_DAMAGE").map(|v| v != "0").unwrap_or(true),
            prefer_gpu: env::var("DRC_GPU_CAPTURE").map(|v| v != "0").unwrap_or(true),
            pw_target: Some("drc-gamepad".into()),
            audio_fd: -1,
            touch_mode: env::var("DRC_TOUCH_MODE")
                .ok()
                .or_else(|| conf_map.get("DRC_TOUCH_MODE").cloned())
                .unwrap_or_else(|| "pointer".into()),
            binds: env::var("GAMEPAD_BINDS")
                .ok()
                .or_else(|| conf_map.get("GAMEPAD_BINDS").cloned())
                .map(|s| parse_binds_list(&s))
                .unwrap_or_default(),
            canvas: CanvasMapping::default(),
            canvas_given: false,
            cpu_affinity: env::var("DRC_CPU_AFFINITY")
                .ok()
                .or_else(|| conf_map.get("DRC_CPU_AFFINITY").cloned())
                .filter(|s| !s.is_empty()),
            rt_prio: env::var("DRC_RT_PRIO")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(50),
            shutdown_on_exit: false,
            solo_mando: false,
            escritorio: false,
            latido: true,
            vincular: None,
            clave: None,
            conf_path: conf_usado,
            pantalla: "00",
            serve_ap: false,
            elegir_canal: false,
            wifi_plan: false,
            wifi_up: false,
            wifi_down: false,
            reserva: None,
            restrict_scan_24: false,
            esperar: false,
            servicio: None,
            ap_cfg: ApConfig::from_conf_map(&conf_map),
        };

        // --solo-mando: fija los valores antes de leer el resto, para que una opción explícita mande.
        if args.iter().any(|a| a == "--solo-mando") {
            cfg.solo_mando = true;
            cfg.serve_ap = true;
            cfg.output = None;
            cfg.pw_target = None;
            cfg.touch_mode = "off".into(); // sin imagen no hay a qué apuntar
        }

        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--solo-mando" => {}
                "--escritorio" => {
                    cfg.escritorio = true;
                    cfg.serve_ap = true;
                    if let Some(m) = args.get(i + 1).filter(|s| !s.starts_with("--")) {
                        i += 1;
                        cfg.mode = m.clone();
                    }
                }
                "--vincular" | "--pair" => {
                    cfg.vincular = Some([0; 4]); // ♠♠♠♠
                    if let Some(s) = args.get(i + 1).filter(|s| !s.starts_with("--")) {
                        i += 1;
                        cfg.vincular = Some(vincular::leer_simbolos(s).ok_or_else(|| {
                            format!("--vincular {s}: son 4 símbolos, p. ej. ♠♥♦♣ o 0123 (♠=0 ♥=1 ♦=2 ♣=3)")
                        })?);
                    }
                }
                "--clave" => {
                    i += 1;
                    let k = args.get(i).and_then(|k| vincular::leer_clave(k));
                    cfg.clave = Some(k.ok_or("--clave: faltan las 64 cifras hexadecimales de la clave")?);
                }
                "--latido" => cfg.latido = true, // ya es lo normal; se acepta por compatibilidad
                "--sin-latido" => cfg.latido = false,
                "--pantalla" if i + 1 < args.len() => {
                    i += 1;
                    cfg.pantalla = byte_pantalla(&args[i])
                        .ok_or_else(|| format!("--pantalla {}: usa 0, 1, 2 o on", args[i]))?;
                }
                "--conf" if i + 1 < args.len() => i += 1,
                "--bind" if i + 1 < args.len() => {
                    i += 1;
                    cfg.bind_ip = args[i].clone();
                }
                "--dest" if i + 1 < args.len() => {
                    i += 1;
                    cfg.dest_ip = args[i].clone();
                }
                "--mode" if i + 1 < args.len() => {
                    i += 1;
                    cfg.mode = args[i].clone();
                }
                "--fps" if i + 1 < args.len() => {
                    i += 1;
                    cfg.fps = args[i].parse().unwrap_or(60);
                }
                "--output" if i + 1 < args.len() => {
                    i += 1;
                    cfg.output = Some(args[i].clone());
                    cfg.use_stdin = false;
                }
                "--stdin" => {
                    cfg.use_stdin = true;
                    cfg.output = None;
                }
                "--no-damage" => cfg.use_damage = false,
                "--no-gpu" => cfg.prefer_gpu = false,
                "--touch-mode" if i + 1 < args.len() => {
                    i += 1;
                    cfg.touch_mode = args[i].clone();
                }
                "--bind-combo" if i + 1 < args.len() => {
                    i += 1;
                    cfg.binds.extend(parse_binds_list(&args[i]));
                }
                "--pw-target" if i + 1 < args.len() => {
                    i += 1;
                    cfg.pw_target = Some(args[i].clone());
                }
                "--no-audio" => {
                    cfg.pw_target = None;
                    cfg.audio_fd = -1;
                }
                "--audio-fd" if i + 1 < args.len() => {
                    i += 1;
                    cfg.audio_fd = args[i].parse().unwrap_or(-1);
                    cfg.pw_target = None;
                }
                "--canvas-w" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.total_w = args[i].parse().unwrap_or(854);
                    cfg.canvas_given = true;
                }
                "--canvas-h" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.total_h = args[i].parse().unwrap_or(480);
                    cfg.canvas_given = true;
                }
                "--offset-x" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.offset_x = args[i].parse().unwrap_or(0);
                    cfg.canvas_given = true;
                }
                "--offset-y" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.offset_y = args[i].parse().unwrap_or(0);
                    cfg.canvas_given = true;
                }
                "--cpu-affinity" if i + 1 < args.len() => {
                    i += 1;
                    cfg.cpu_affinity = Some(args[i].clone());
                }
                "--rt-prio" if i + 1 < args.len() => {
                    i += 1;
                    cfg.rt_prio = args[i].parse().unwrap_or(50);
                }
                "--shutdown-pad" => cfg.shutdown_on_exit = true,
                "--serve" => cfg.serve_ap = true,
                "--elegir-canal" => cfg.elegir_canal = true,
                "--wifi-plan" => cfg.wifi_plan = true,
                "--wifi-up" => cfg.wifi_up = true,
                "--wifi-down" => cfg.wifi_down = true,
                "--esperar" => cfg.esperar = true,
                "--instalar-servicio" => cfg.servicio = Some(true),
                "--quitar-servicio" => cfg.servicio = Some(false),
                "--reservar-wifi" => cfg.reserva = Some(true),
                "--liberar-wifi" => cfg.reserva = Some(false),
                "--restrict-scan-24" => cfg.restrict_scan_24 = true,
                "--iface" if i + 1 < args.len() => {
                    i += 1;
                    cfg.ap_cfg.iface = args[i].clone();
                    cfg.ap_cfg.resolver_red(); // la MAC de fábrica es la de esta interfaz
                }
                "--ap-iface" if i + 1 < args.len() => {
                    i += 1;
                    cfg.ap_cfg.ap_iface = args[i].clone();
                }
                "--concurrent" if i + 1 < args.len() => {
                    i += 1;
                    cfg.ap_cfg.concurrent = concurrente::ModoReq::parse(&args[i]);
                }
                "--help" | "-h" => {
                    return Err(
                        "Uso: drcd --solo-mando [--pantalla 0|1|2|on] [--sin-latido] [--iface wlan0] [--conf drc.conf]   (GamePad solo como control, sin imagen)\n\
                         Uso: drcd --escritorio [extended|mirror|separate] [--iface wlan0] [--conf drc.conf]   (GamePad con imagen y sonido; sin modo, el DRC_MODE de drc.conf)\n\
                         Uso: drcd --estado | --parar | --interfaces [--json]   (sesión abierta y adaptadores Wi-Fi)\n\
                         Uso: drcd --encender   (enciende el GamePad que drcd dejó dormido, con --esperar en marcha y el Wi-Fi compartido)\n\
                         Uso: drcd --mando bateria | volumen [..] | brillo [..] | nfc [..] | ir [..]   (JSON para waybar)\n\
                         Uso: drcd --vincular [♠♥♦♣|0123] [--clave HEX64] [--solo-mando] [--iface wlan0]   (empareja el GamePad, con una clave Wi-Fi al azar si no se da; con --solo-mando sigue como control)\n\
                         Uso: drcd --esperar | --instalar-servicio  (--solo-mando | --escritorio [modo])   (abre la sesión al pulsar POWER en el GamePad; como servicio, también tras reiniciar)\n\
                         Uso: drcd --quitar-servicio\n\
                         Uso: drcd --reservar-wifi | --liberar-wifi [--iface wlan0]   (NetworkManager deja de usar ese adaptador, o vuelve a usarlo)\n\
                         Uso: drcd [--serve] [--elegir-canal] [--wifi-plan|--wifi-up|--wifi-down] [--iface wlan0] [--ap-iface drcap0] [--concurrent auto|on|off] [--conf drc.conf] [--dest IP] [--bind IP] [--mode extended|separate] \
                         [--fps 60] [--output DRC-1 | --stdin] [--no-damage] [--no-gpu] \
                         [--touch-mode pointer|touch|pen|off] [--bind-combo 'HOME+X=cmd'] \
                         [--pw-target drc-gamepad | --audio-fd N | --no-audio] \
                         [--cpu-affinity 4-7] [--rt-prio 50] [--shutdown-pad]"
                            .into(),
                    );
                }
                other => return Err(format!("Opción desconocida: {other}")),
            }
            i += 1;
        }
        if cfg.solo_mando && (cfg.output.is_some() || cfg.use_stdin) {
            return Err("--solo-mando no transmite vídeo: quita --output/--stdin".into());
        }
        if cfg.solo_mando && cfg.escritorio {
            return Err("--solo-mando y --escritorio no van juntos: elige uno".into());
        }
        if cfg.escritorio && !matches!(cfg.mode.as_str(), "extended" | "mirror" | "separate") {
            return Err(format!("--escritorio {}: usa extended, mirror o separate", cfg.mode));
        }
        if cfg.clave.is_some() && cfg.vincular.is_none() {
            return Err("--clave solo vale con --vincular".into());
        }
        if (cfg.esperar || cfg.servicio == Some(true)) && (!(cfg.solo_mando || cfg.escritorio) || cfg.vincular.is_some()) {
            return Err("--esperar y --instalar-servicio van con --solo-mando o --escritorio [modo]".into());
        }
        cfg.canvas = resolve_canvas(&cfg.mode, cfg.canvas, cfg.canvas_given);
        Ok(cfg)
    }
}

/// Argumentos para la sesión que abrirá `--esperar`: los de esta orden sin las opciones de espera (ni `--conf`, que el
/// servicio pone aparte).
fn args_de_sesion(sin_conf: bool) -> Vec<String> {
    let mut v = Vec::new();
    let mut a = env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--esperar" | "--instalar-servicio" => {}
            "--conf" if sin_conf => {
                a.next();
            }
            _ => v.push(x),
        }
    }
    v
}

/// POWER del mando mantenido durante la sesión (bit 0x02 de `power_status`). Hay que verlo suelto antes: al encenderlo con
/// ese botón, los primeros informes aún lo traen pulsado.
#[derive(Default)]
struct BotonPower {
    suelto: bool,
    desde: Option<Instant>,
}

impl BotonPower {
    const MANTENIDO: Duration = Duration::from_millis(300);

    /// `true` una sola vez por pulsación.
    fn mantenido(&mut self, pulsado: bool, ahora: Instant) -> bool {
        if !pulsado {
            *self = Self { suelto: true, desde: None };
            return false;
        }
        if !self.suelto || ahora.duration_since(*self.desde.get_or_insert(ahora)) < Self::MANTENIDO {
            return false;
        }
        self.suelto = false;
        true
    }
}

fn main() {
    if let Some(rc) = control::atender(&env::args().skip(1).collect::<Vec<_>>()) {
        std::process::exit(rc);
    }
    sys::t();
    let mut cfg = match Config::from_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(if msg.starts_with("Uso:") { 0 } else { 2 });
        }
    };

    // --elegir-canal: escanea los 5 GHz, imprime el canal elegido para el AP (o el fijo de WIFI_CHANNEL) y sale.
    if cfg.elegir_canal {
        let c = canal::resolver_canal(&cfg.ap_cfg.conf, &cfg.ap_cfg.iface, &cfg.ap_cfg.base_mac);
        println!("{c}");
        return;
    }

    // --wifi-plan / --wifi-up / --wifi-down: gestión de concurrencia Wi-Fi (AP virtual + STA) desde drcd.
    if cfg.wifi_plan {
        let candidatos = concurrente::canales_candidatos(&cfg.ap_cfg.conf);
        match concurrente::sondear_plan(
            cfg.ap_cfg.concurrent,
            &cfg.ap_cfg.iface,
            &cfg.ap_cfg.ap_iface,
            &candidatos,
        ) {
            Ok(plan) => {
                for aviso in &plan.avisos {
                    eprintln!("{aviso}");
                }
                println!("DRC_CONCURRENT_MODE={}", plan.modo.as_str());
                println!("DRC_AP_IFACE={}", plan.ap_iface);
                println!("DRC_CREATE_VIF={}", if plan.crear_vif { 1 } else { 0 });
                println!(
                    "DRC_FORCED_CHANNEL={}",
                    plan.canal_forzado.map(|c| c.to_string()).unwrap_or_default()
                );
                println!(
                    "DRC_RESTRICT_SCAN_24={}",
                    if plan.restringir_escaneo_24 { 1 } else { 0 }
                );
                return;
            }
            Err(e) => {
                eprintln!("[drcd/wifi] Error: {e}");
                std::process::exit(2);
            }
        }
    }
    if cfg.wifi_up {
        match concurrente::crear_vif_ap(
            &cfg.ap_cfg.iface,
            &cfg.ap_cfg.ap_iface,
            Some(&cfg.ap_cfg.base_mac),
        ) {
            Ok(creada) => {
                let restr = if cfg.restrict_scan_24 {
                    concurrente::restringir_escaneo_24ghz(&cfg.ap_cfg.iface, true)
                } else {
                    false
                };
                println!("DRC_VIF_CREATED={}", if creada { 1 } else { 0 });
                println!("DRC_SCAN_24_RESTRICTED={}", if restr { 1 } else { 0 });
                return;
            }
            Err(e) => {
                eprintln!("[drcd/wifi] Error: {e}");
                std::process::exit(1);
            }
        }
    }
    if let Some(reservar) = cfg.reserva {
        if !sys::es_root() {
            eprintln!("[drcd/wifi] Hace falta root: ejecútalo con sudo.");
            std::process::exit(1);
        }
        let iface = &cfg.ap_cfg.iface;
        if let Err(e) = if reservar { reserva::reservar(iface) } else { reserva::liberar(iface) } {
            eprintln!("[drcd/wifi] Error: {e}");
            std::process::exit(1);
        }
        return;
    }
    if cfg.wifi_down {
        // Nunca borrar la interfaz cliente aunque llegue como --ap-iface
        if cfg.ap_cfg.ap_iface != cfg.ap_cfg.iface {
            concurrente::eliminar_vif_ap(&cfg.ap_cfg.ap_iface);
        }
        if cfg.restrict_scan_24 && !cfg.ap_cfg.iface.is_empty() {
            concurrente::restringir_escaneo_24ghz(&cfg.ap_cfg.iface, false);
        }
        return;
    }

    if let Some(instalar) = cfg.servicio {
        let r = if !sys::es_root() {
            Err("hace falta root: ejecútalo con sudo".into())
        } else if instalar {
            espera::instalar(&cfg.ap_cfg, &args_de_sesion(true), cfg.conf_path.as_deref())
        } else {
            espera::quitar()
        };
        if let Err(e) = r {
            eprintln!("[drcd/espera] Error: {e}");
            std::process::exit(1);
        }
        return;
    }

    install_signal_handlers();

    let lanzada = env::var_os(espera::LANZADA).is_some();
    if !lanzada && (cfg.serve_ap || cfg.vincular.is_some()) {
        if let Some(pid) = control::esperando() {
            eprintln!(
                "[drcd] Otro drcd (PID {pid}) usa el adaptador para esperar al GamePad: pulsa POWER en el mando y abrirá la \
                 sesión. Para hacerlo a mano, páralo antes (si es el servicio: sudo systemctl stop drcd)."
            );
            std::process::exit(1);
        }
    }
    if cfg.esperar {
        if !sys::es_root() {
            eprintln!("[drcd/espera] Hace falta root: ejecútalo con sudo.");
            std::process::exit(1);
        }
        if let Err(e) = espera::bucle(&cfg.ap_cfg, &args_de_sesion(false), &RUNNING) {
            eprintln!("[drcd/espera] Error: {e}");
            std::process::exit(1);
        }
        return;
    }

    // Modo --serve: levanta AP Wi-Fi + hostapd + servidor DHCP propio y espera al GamePad
    if cfg.serve_ap && !sys::es_root() {
        eprintln!("[drcd] El punto de acceso necesita root: ejecútalo con sudo.");
        std::process::exit(1);
    }
    if let Some(simbolos) = cfg.vincular {
        if !sys::es_root() {
            eprintln!("[drcd] Vincular necesita root: ejecútalo con sudo.");
            std::process::exit(1);
        }
        match vincular::vincular(&cfg.ap_cfg, simbolos, cfg.clave.as_deref(), cfg.conf_path.as_deref(), &RUNNING) {
            Ok(Some(_)) if cfg.serve_ap => {
                cfg.ap_cfg.conf.remove("WIFI_VINCULACION");
                cfg.ap_cfg.resolver_red();
            }
            Ok(_) => return, // vinculado, o cancelado con Ctrl+C
            Err(e) => {
                eprintln!("[drcd/vincular] Error: {e}");
                std::process::exit(1);
            }
        }
    }
    // Abierta por --esperar, el mando ya está buscando la red y se cansaría: la red va antes que el escritorio.
    let mut red_lista = None;
    if lanzada && cfg.serve_ap {
        match ApGuard::start(&cfg.ap_cfg, None, &RUNNING) {
            Ok(ap) => red_lista = Some(ap),
            Err(e) => {
                eprintln!("[drcd/ap] Error al iniciar AP: {e}");
                std::process::exit(1);
            }
        }
    }
    // Si no, el escritorio primero: tarda (Steam...) y así ya está listo cuando el mando conecta.
    let mut escritorio = None;
    if cfg.escritorio {
        escritorio::aplicar_ajustes_libdrc(&cfg.ap_cfg.conf);
        match escritorio::Escritorio::preparar(&cfg.mode, &cfg.ap_cfg.conf) {
            Ok(e) => {
                e.exportar_entorno();
                cfg.output = Some(e.salida.clone());
                cfg.pw_target = cfg.pw_target.and(e.audio.clone());
                escritorio = Some(e);
            }
            Err(e) => {
                eprintln!("[drcd/escritorio] Error: {e}");
                drop(red_lista.take()); // exit() no ejecuta los Drop
                std::process::exit(1);
            }
        }
    }
    let usuario = match &escritorio {
        Some(e) => {
            cfg.binds = e.atajos(std::mem::take(&mut cfg.binds));
            Some(e.usuario.clone())
        }
        None => {
            cfg.binds = escritorio::traducir_atajos(std::mem::take(&mut cfg.binds), None);
            usuario::Usuario::del_escritorio(&cfg.ap_cfg.conf).ok()
        }
    };
    let mut ap_guard = if cfg.serve_ap {
        // Recién vinculado ya está encendido
        let llamada = cfg.vincular.is_none()
            .then(|| wowl::pendiente(&cfg.ap_cfg.base_mac))
            .flatten();
        let listo = red_lista
            .take()
            .map_or_else(|| ApGuard::start(&cfg.ap_cfg, llamada.as_ref(), &RUNNING), Ok)
            .and_then(|mut ap| ap.wait_for_gamepad(&RUNNING).map(|ok| ok.then_some(ap)));
        match listo {
            Ok(Some(ap)) => Some(ap),
            Ok(None) => return, // Ctrl+C mientras se esperaba al mando
            Err(e) => {
                drop(escritorio.take()); // exit() no ejecuta los Drop
                eprintln!("[drcd/ap] Error al iniciar AP: {e}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };

    if let (Some(ap), Some(u)) = (&ap_guard, &usuario) {
        if let Err(e) = paquetes::publicar(ap.iface().to_string(), u) {
            eprintln!("[drcd] Aviso: la cámara y el probador no tendrán datos ({e})");
        }
    }
    if let (true, Some(ap)) = (cfg.escritorio, &ap_guard) {
        ap.preparar_transmision(cfg.ap_cfg.conf.get("ENABLE_PACING_FQ").map_or(true, |v| v != "0"));
    }

    // Afinidad y prioridad RT ANTES de arrancar libdrc para que los hilos x264 hereden CPUs 4-7
    if let Some(ref aff) = cfg.cpu_affinity {
        match set_cpu_affinity(aff) {
            Ok(()) => eprintln!("[drcd] Afinidad CPU fijada a {aff}"),
            Err(e) => eprintln!("[drcd] Aviso: {e}"),
        }
    }
    if cfg.rt_prio > 0 {
        if let Err(e) = set_realtime_fifo(cfg.rt_prio) {
            eprintln!("[drcd] Aviso: {e}");
        }
    }

    eprintln!(
        "[drcd] Iniciando monolito bind={} dest={} fps={} modo={} touch={} atajos={}",
        cfg.bind_ip,
        cfg.dest_ip,
        cfg.fps,
        cfg.mode,
        cfg.touch_mode,
        cfg.binds.len()
    );
    if cfg.solo_mando {
        // Audio apagado salvo mientras vibra; libdrc lo lee al arrancar.
        env::set_var("DRC_AUDIO_SEND_SILENCE", "0");
        env::set_var("DRC_AUDIO_DIAG", "0");
        if cfg.latido {
            // Tras el primer cuadro, solo el relleno P_Skip (<= 64 B por cuadro).
            for k in ["DRC_FILLER", "DRC_IDLE_FILLER", "DRC_ALLOW_PSKIP", "DRC_NO_INTRA_REFRESH"] {
                env::set_var(k, "1");
            }
        }
    }
    let streamer =
        Arc::new(DrcStreamer::new(&cfg.bind_ip, &cfg.dest_ip).expect("DrcStreamer::new"));
    if !streamer.start(cfg.fps) {
        eprintln!("[drcd] Falló drc::Streamer::Start()");
        drop(ap_guard.take()); // exit() no ejecuta los Drop: deshacer antes los cambios de red
        drop(escritorio.take());
        std::process::exit(1);
    }

    // Hilo de entrada (180 Hz): uinput gamepad + puntero virtual Wayland (o uinput touch) + padbinds + /tmp/drc_status
    let inp_streamer = Arc::clone(&streamer);
    let canvas = cfg.canvas;
    let pointer_mode = cfg.touch_mode == "pointer";
    let pen_mode = cfg.touch_mode == "pen";
    let touch_off = cfg.touch_mode == "off";
    let solo_mando = cfg.solo_mando;
    let lleva_mando = cfg.solo_mando || cfg.escritorio; // drcd levanta la red, enciende el mando y lo apaga
    let pantalla = cfg.pantalla;
    // Al entrar suele asociarse, soltarse y volver: si justo ahora no está, vale la de la vinculación
    let mac_mando = ap_guard
        .as_ref()
        .and_then(|ap| ap.mac_mando().or_else(|| wowl::pareja(&cfg.ap_cfg.base_mac).map(|p| wowl::mac_txt(&p.1))));
    // ms desde `reloj` del último informe del mando; 0 = ninguno todavía
    let ultimo_informe = Arc::new(AtomicU64::new(0));
    let informe = Arc::clone(&ultimo_informe);
    let reloj = Instant::now();
    let mando_dormido = Arc::new(AtomicBool::new(false));
    let dormido = Arc::clone(&mando_dormido);
    let canal_ap = ap_guard.as_ref().map(|ap| ap.canal);
    let clave_guardada = Arc::new(AtomicBool::new(false));
    let guardada = Arc::clone(&clave_guardada);
    let pointer_output = match &escritorio {
        Some(e) => e.salida_puntero.clone(),
        None => cfg.output.clone().unwrap_or_else(|| "DRC-1".into()),
    };
    let binds = cfg.binds.clone();
    let input_thread = thread::Builder::new()
        .name("drcd-input".into())
        .spawn(move || {
            let mut pad = UinputGamepad::open();
            let mut imu = UinputImu::open();
            let mut wl_ptr = if pointer_mode {
                let p = WlPointer::open(&pointer_output);
                if p.is_some() {
                    eprintln!("[drcd] Puntero virtual Wayland directo en '{pointer_output}'");
                }
                p
            } else {
                None
            };
            let mut pen = if pen_mode {
                Some(UinputPen::open(canvas))
            } else {
                None
            };
            let mut touch = if wl_ptr.is_none() && pen.is_none() && !touch_off {
                Some(UinputTouch::open(canvas))
            } else {
                None
            };
            let mut combos = ComboMatcher::new(binds).como(usuario);
            let calib = load_touch_calib();
            let idle_exit_secs: u64 = std::env::var("DRC_IDLE_EXIT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(if solo_mando { 0 } else { 10 }); // como control, se espera a que el mando vuelva
            let mut conectado = false;
            let mut desde = Instant::now();
            let mut clave_pedida = false;
            let mut power = BotonPower::default();
            let start_time = Instant::now();
            let mut seen_valid = false;
            let mut last_valid = start_time;
            let mut last_status = Instant::now() - Duration::from_secs(2);
            let mut ptr_gen = WL_GEN.load(Ordering::Relaxed);
            let mut ptr_reintento = Instant::now();
            while RUNNING.load(Ordering::Relaxed) {
                if pointer_mode && ptr_reintento.elapsed() >= Duration::from_millis(500) {
                    let gen = WL_GEN.load(Ordering::Relaxed);
                    let muerto = wl_ptr.as_ref().map_or(true, |p| p.is_dead());
                    if muerto || gen != ptr_gen {
                        ptr_reintento = Instant::now();
                        drop(wl_ptr.take());
                        wl_ptr = WlPointer::open(&pointer_output);
                        if wl_ptr.is_some() {
                            ptr_gen = gen;
                            eprintln!("[drcd] Puntero virtual reabierto en '{pointer_output}'");
                        }
                    }
                }
                let inp = inp_streamer.poll_input();
                let now = Instant::now();
                if now.duration_since(last_status) >= Duration::from_secs(1) {
                    last_status = now;
                    write_status_file(&inp, inp_streamer.volume());
                }
                if inp.valid != 0 {
                    seen_valid = true;
                    last_valid = now;
                    informe.store(reloj.elapsed().as_millis().max(1) as u64, Ordering::SeqCst);
                    if !conectado {
                        conectado = true;
                        desde = now;
                        power = BotonPower::default();
                        if dormido.swap(false, Ordering::SeqCst) {
                            wowl::olvidar_dormido();
                        }
                        if solo_mando {
                            eprintln!("[drcd] ({}) GamePad listo como control (pantalla: {pantalla})", sys::t());
                            inp_streamer.ctl_line(&format!("raw 5 8 {pantalla}"));
                        }
                        if lleva_mando {
                            if let (false, Some(mac)) = (clave_pedida, mac_mando.clone()) {
                                clave_pedida = true;
                                let (s, g) = (Arc::clone(&inp_streamer), Arc::clone(&guardada));
                                thread::spawn(move || {
                                    let ok = wowl::guardar_clave(&s, &mac, 5);
                                    g.store(ok, Ordering::SeqCst);
                                    if !ok {
                                        eprintln!("[drcd/wowl] Aviso: sin la clave de encendido; la próxima vez habrá que pulsar POWER");
                                    }
                                });
                            }
                        }
                    }
                    if power.mantenido(inp.power_status & 0x02 != 0, now) {
                        if let (true, Some(canal)) = (lleva_mando, canal_ap) {
                            // Si se apaga él, su radio deja de escuchar y ya no se le puede encender desde aquí
                            eprintln!("[drcd/wowl] ({}) POWER pulsado: se duerme el GamePad", sys::t());
                            dormido.store(true, Ordering::SeqCst);
                            // Donde esté: no da tiempo a llevarlo a DRC_CANAL_DORMIR
                            let s = Arc::clone(&inp_streamer);
                            thread::spawn(move || wowl::dormir(&s, canal, || false));
                        }
                    }
                    combos.update_and_run(inp.buttons);
                    pad.update(&inp);
                    imu.update(&inp);
                    if let Some(ref mut ptr) = wl_ptr {
                        let (x, y) = map_touch_extended(
                            inp.ts_x,
                            inp.ts_y,
                            calib,
                            CanvasMapping::default(),
                        );
                        ptr.update(inp.ts_pressed != 0, x, y, 854, 480);
                    } else if let Some(ref mut p) = pen {
                        p.update(&inp, calib);
                    } else if let Some(ref mut t) = touch {
                        t.update(&inp, calib);
                    }
                } else if conectado && now.duration_since(last_valid) >= Duration::from_millis(500) {
                    // Sin informes: soltar botones y centrar sticks, o el juego los vería pulsados para siempre.
                    conectado = false;
                    combos.update_and_run(0);
                    pad.update(&ffi::DrcInputC::default());
                    if lleva_mando {
                        eprintln!(
                            "[drcd] GamePad sin conexión tras {} s: se espera a que vuelva",
                            last_valid.duration_since(desde).as_secs()
                        );
                    }
                } else if idle_exit_secs > 0 {
                    let limit = if seen_valid { idle_exit_secs } else { idle_exit_secs.max(30) };
                    let since = if seen_valid { last_valid } else { start_time };
                    if now.duration_since(since) >= Duration::from_secs(limit) {
                        eprintln!("[drcd] GamePad desconectado (>{limit}s sin entrada): cerrando sesión.");
                        write_status_file(&inp, inp_streamer.volume());
                        RUNNING.store(false, Ordering::SeqCst);
                        extern "C" {
                            fn getpid() -> i32;
                            fn kill(pid: i32, sig: i32) -> i32;
                        }
                        unsafe { kill(getpid(), 15); }
                        break;
                    }
                }
                thread::sleep(Duration::from_micros(5555));
            }
        })
        .expect("spawn input thread");

    // Hilo FIFO de control (/tmp/drc_ctl)
    let ctl_streamer = Arc::clone(&streamer);
    let ctl_thread = thread::Builder::new()
        .name("drcd-ctl".into())
        .spawn(move || ctl_streamer.ctl_loop())
        .expect("spawn ctl thread");

    // Audio: PipeWire nativo (preferido) o --audio-fd
    let audio_handle = if let Some(ref target) = cfg.pw_target {
        match AudioHandle::start_pipewire(Arc::clone(&streamer), target, 55) {
            Ok(h) => {
                eprintln!("[drcd] Audio PipeWire directo desde '{target}'");
                Some(h)
            }
            Err(e) => {
                eprintln!("[drcd] Aviso audio PipeWire: {e}");
                None
            }
        }
    } else if cfg.audio_fd >= 0 {
        AudioHandle::start_fd(Arc::clone(&streamer), cfg.audio_fd, 55).ok()
    } else {
        None
    };

    // Con --escritorio, si termina el punto de acceso o el escritorio del mando no queda nada que transmitir.
    if let (Some(e), Some(ap)) = (&escritorio, &ap_guard) {
        let vigilados = [Some((ap.pid_hostapd(), "hostapd")), e.pid().map(|p| (p, "el escritorio del mando"))];
        thread::spawn(move || {
            while RUNNING.load(Ordering::Relaxed) {
                for (pid, que) in vigilados.iter().flatten() {
                    if !sys::proceso_vivo(*pid) {
                        eprintln!("[drcd] {que} ha terminado: se cierra la sesión.");
                        sys::parar();
                        return;
                    }
                }
                thread::sleep(Duration::from_millis(500));
            }
        });
    }

    // Bucle principal de captura y envío de vídeo
    let skip_identical = env::var("DRC_SALTAR_IGUALES")
        .map(|v| v != "0")
        .unwrap_or(true);
    let mut yuv = vec![0u8; DRC_YUV_SIZE];
    let mut prev_yuv: Vec<u8> = Vec::new();
    let mut total_frames = 0u64;
    let mut window_frames = 0u64;
    let mut changed = 0u64;
    let mut skipped = 0u64;
    let mut last_hash = 0u64;
    let mut last_report = Instant::now();

    let mut push_frame = |buf: &[u8], tag: &str| -> bool {
        let mut nuevo = true;
        let h = fast_frame_hash(buf);
        if h != last_hash {
            changed += 1;
            last_hash = h;
        }
        if skip_identical && prev_yuv.len() == buf.len() && prev_yuv.as_slice() == buf {
            skipped += 1;
            nuevo = false;
        } else {
            if skip_identical {
                prev_yuv.clear();
                prev_yuv.extend_from_slice(buf);
            }
            streamer.push_yuv420p(buf);
        }
        total_frames += 1;
        window_frames += 1;
        let now = Instant::now();
        let ms = now.duration_since(last_report).as_millis();
        if ms >= 5000 {
            let fps = (window_frames as f64 * 1000.0) / (ms as f64);
            eprintln!(
                "[drcd] frames={total_frames} ({fps:.1} fps, cambian={changed}, saltados={skipped}, via={tag})"
            );
            last_report = now;
            window_frames = 0;
            changed = 0;
            skipped = 0;
        }
        nuevo
    };

    if cfg.solo_mando {
        // El firmware del mando (LVC, estados «waiting streaming» → «connection failed») se apaga solo a los ~75 s
        // si no le llega vídeo, aunque se use. Con un cuadro negro libdrc sigue con relleno P_Skip (~5 KB/s).
        if cfg.latido {
            eprintln!("[drcd] Latido: una imagen negra fija (~5 KB/s) para que el mando no se apague a los 75 s");
            push_frame(&cuadro_negro(), "latido");
        }
        while RUNNING.load(Ordering::Relaxed) {
            if ap_guard.as_mut().is_some_and(|ap| !ap.vivo()) {
                eprintln!("[drcd/ap] hostapd ha terminado: se cierra la sesión.");
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        RUNNING.store(false, Ordering::SeqCst);
    } else if cfg.use_stdin {
        eprintln!("[drcd] Leyendo YUV420p/Y4M desde stdin");
        let stdin = io::stdin();
        let mut reader = Y4mReader::new(stdin.lock());
        while RUNNING.load(Ordering::Relaxed) && reader.next_frame(&mut yuv) {
            let tag = if reader.is_y4m() { "y4m" } else { "raw" };
            let _ = push_frame(&yuv, tag);
        }
    } else if let Some(ref out_name) = cfg.output {
        let adaptativa = env::var("DRC_CAPTURA_ADAPTATIVA").map(|v| v != "0").unwrap_or(true);
        let mut ritmo = Ritmo::new(adaptativa && skip_identical);
        let mut primera = true;
        let mut desde_caida: Option<Instant> = None;
        'conexion: while RUNNING.load(Ordering::Relaxed) {
            let mut wl = match WlCapture::open(out_name, cfg.use_damage, cfg.prefer_gpu) {
                Ok(wl) => wl,
                Err(e) => {
                    if primera {
                        eprintln!("[drcd] {e}");
                        RUNNING.store(false, Ordering::SeqCst);
                        break;
                    }
                    // compositor reiniciándose: reintentar hasta 60 s
                    if desde_caida.map_or(false, |t| t.elapsed() > Duration::from_secs(60)) {
                        eprintln!("[drcd] {e} (60 s sin compositor): saliendo");
                        RUNNING.store(false, Ordering::SeqCst);
                        break;
                    }
                    thread::sleep(Duration::from_millis(250));
                    continue;
                }
            };
            if primera {
                eprintln!(
                    "[drcd] Captura Wayland directa en '{out_name}' (damage={} gpu={})",
                    cfg.use_damage, cfg.prefer_gpu
                );
            } else {
                WL_GEN.fetch_add(1, Ordering::SeqCst);
                eprintln!("[drcd] Captura reconectada al compositor en '{out_name}'");
            }
            primera = false;
            while RUNNING.load(Ordering::Relaxed) {
                ritmo.esperar();
                match wl.grab(&mut yuv) {
                    Some(GrabResult::GpuYuv) => {
                        let n = push_frame(&yuv, "dmabuf+gpu");
                        ritmo.anotar(n);
                    }
                    Some(GrabResult::ShmRaw {
                        data,
                        w,
                        h,
                        stride,
                        fmt,
                        y_invert,
                    }) => {
                        rgba_to_yuv420p_limited(data, w, h, stride, fmt, y_invert, &mut yuv);
                        let n = push_frame(&yuv, "shm+cpu");
                        ritmo.anotar(n);
                    }
                    None => {
                        if !RUNNING.load(Ordering::Relaxed) {
                            break 'conexion;
                        }
                        if wl.is_dead() {
                            eprintln!("[drcd] Se cortó la conexión con el compositor: reconectando");
                            desde_caida = Some(Instant::now());
                            drop(wl);
                            thread::sleep(Duration::from_millis(250));
                            continue 'conexion;
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
            break;
        }
    }

    if lleva_mando {
        eprintln!("[drcd] ({}) Cerrando...", sys::t());
        let sin_informes = match ultimo_informe.load(Ordering::SeqCst) {
            0 => None,
            ms => Some(reloj.elapsed().saturating_sub(Duration::from_millis(ms))),
        };
        match ap_guard.as_ref() {
            // Si aún manda informes es que no hizo caso: se le vuelve a pedir más abajo
            _ if mando_dormido.load(Ordering::SeqCst) && sin_informes.is_some_and(|t| t > Duration::from_millis(500)) => {
                eprintln!("[drcd/wowl] El GamePad ya está dormido: se encenderá solo en la próxima sesión");
            }
            // hostapd lo da por asociado un buen rato después de irse: cuentan sus informes
            Some(_) if sin_informes.is_some_and(|t| t > Duration::from_secs(5)) => {
                eprintln!("[drcd/wowl] El GamePad ya no estaba conectado: la próxima vez enciéndelo con su botón POWER");
            }
            // Apagar el mando siempre que siga conectado; sin la clave solo se pierde encenderlo desde aquí
            Some(ap) if sin_informes.is_some() || ap.mac_mando().is_some() => {
                let clave = clave_guardada.load(Ordering::SeqCst)
                    || ap.mac_mando().is_some_and(|m| wowl::guardar_clave(&streamer, &m, 1));
                let canal = ap.mac_mando().map_or(ap.canal, |m| {
                    wowl::mudar_para_dormir(ap.iface(), &cfg.ap_cfg.conf, ap.canal, &m, || streamer.poll_input().valid != 0)
                });
                wowl::dormir(&streamer, canal, || ap.mac_mando().is_some());
                if clave {
                    eprintln!("[drcd/wowl] GamePad apagado: se encenderá solo en la próxima sesión");
                } else {
                    eprintln!("[drcd/wowl] GamePad apagado, pero no dio su clave: quizá haya que pulsar POWER la próxima vez");
                }
            }
            _ => {
                // Devolver la pantalla: apagada, la próxima sesión con vídeo parecería rota.
                streamer.ctl_line("set lcd_on 1");
                thread::sleep(Duration::from_millis(300));
            }
        }
    }
    if cfg.shutdown_on_exit {
        streamer.shutdown_pad();
    }
    RUNNING.store(false, Ordering::SeqCst);
    streamer.ctl_stop();
    if let Some(h) = audio_handle {
        h.stop();
    }
    let _ = input_thread.join();
    let _ = ctl_thread.join();
    if lleva_mando {
        // Con el mando apagado, Stop() tarda hasta 20 s esperando respuestas que ya no llegan. exit() no ejecuta los
        // Drop: deshacer antes los cambios de red.
        drop(ap_guard.take());
        drop(escritorio.take());
        eprintln!("[drcd] ({}) Salida limpia.", sys::t());
        std::process::exit(0);
    }
    streamer.stop();
    eprintln!("[drcd] Salida limpia.");
}

#[cfg(test)]
mod tests_power {
    use super::*;

    #[test]
    fn power_mantenido_una_vez_y_no_al_encender() {
        let t = Instant::now();
        let en = |ms| t + Duration::from_millis(ms);
        let mut b = BotonPower::default();
        assert!(!b.mantenido(true, en(0)) && !b.mantenido(true, en(2000))); // aún pulsado de encenderlo
        assert!(!b.mantenido(false, en(2100)));
        assert!(!b.mantenido(true, en(3000)) && !b.mantenido(true, en(3200)));
        assert!(!b.mantenido(false, en(3250))); // toque corto
        assert!(!b.mantenido(true, en(4000)) && b.mantenido(true, en(4300)));
        assert!(!b.mantenido(true, en(5000)));
    }
}
