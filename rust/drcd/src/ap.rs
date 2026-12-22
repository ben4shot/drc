use std::collections::HashMap;
use std::fs;
use std::net::Ipv4Addr;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::concurrente::{self, ModoReq, AP_IFACE_POR_DEFECTO};
use crate::dhcp::run_dhcp_server;
use crate::sys;
use crate::wowl::{self, Llamada};

#[derive(Debug, Clone)]
pub struct ApConfig {
    pub iface: String,
    pub ap_iface: String,
    pub concurrent: ModoReq,
    pub regdom: String,
    pub channel: u32,
    pub base_mac: String,
    pub psk: String,
    pub mtu: u32,
    pub server_ip: Ipv4Addr,
    pub client_ip: Ipv4Addr,
    pub hostapd_bin: String,
    /// drc.conf completo: con `WIFI_CHANNEL=auto` (channel == 0) el canal se elige al arrancar (canal.rs).
    pub conf: HashMap<String, String>,
}

pub(crate) const DIR_VINCULACION: &str = "/var/lib/drc";
pub(crate) const RED_GUARDADA: &str = "generated_ap_normal.conf";
/// Dónde deja `--vincular` la red que aprendió el mando, por orden de búsqueda.
const VINCULACION: [&str; 3] = [
    "/var/lib/drc/generated_ap_normal.conf",
    "/root/drc/config/generated_ap_normal.conf",
    "config/generated_ap_normal.conf",
];
/// Solo si no hay vinculación, ni WIFI_BASE_MAC, ni se puede leer la MAC de fábrica (lo de antes).
const MAC_DE_RESERVA: &str = "d8:3a:dd:56:c5:00";

/// MAC del AP y PSK de una vinculación guardada: el SSID es `WiiU<mac en hex>` (de ahí sale la MAC, como hace
/// `start_normal_ap` en Python) y `wpa_psk` es la clave que el mando recibió por WPS.
pub fn red_de_vinculacion(texto: &str) -> Option<(String, Option<String>)> {
    let mut mac = None;
    let mut psk = None;
    for l in texto.lines() {
        if let Some(hex) = l.trim().strip_prefix("ssid=WiiU") {
            let hex = hex.trim();
            if hex.len() == 12 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                let h = hex.to_ascii_lowercase();
                mac = Some((0..6).map(|i| &h[2 * i..2 * i + 2]).collect::<Vec<_>>().join(":"));
            }
        } else if let Some(k) = l.trim().strip_prefix("wpa_psk=") {
            psk = Some(k.trim().to_string()).filter(|k| !k.is_empty());
        }
    }
    mac.map(|m| (m, psk))
}

/// MAC de fábrica del adaptador (la primera de `phy80211/addresses`: no cambia aunque se le ponga otra con `ip link`).
pub fn mac_de_fabrica(iface: &str) -> Option<String> {
    let t = fs::read_to_string(format!("/sys/class/net/{iface}/phy80211/addresses")).ok()?;
    let m = t.lines().next()?.trim().to_ascii_lowercase();
    (m.len() == 17 && m.split(':').all(|b| b.len() == 2 && b.chars().all(|c| c.is_ascii_hexdigit()))).then_some(m)
}

/// MAC del AP: 1) la de la vinculación guardada (la que el mando conoce), 2) WIFI_BASE_MAC, 3) la MAC de fábrica del
/// adaptador con el último byte de ♠♠♠♠ (00), como `--pair` sin opciones, 4) la de antes. Con la MAC entera de
/// otro equipo (la de la Pi) el TP-Link no confirmaba las tramas del mando (2026-12-13), por eso no va fija.
pub fn resolver_mac_ap(
    vinculacion: Option<&str>,
    m: &HashMap<String, String>,
    fabrica: Option<String>,
) -> (String, Option<String>) {
    if let Some(red) = vinculacion.and_then(red_de_vinculacion) {
        return red;
    }
    if let Some(mac) = m.get("WIFI_BASE_MAC").map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty()) {
        return (mac, None);
    }
    if let Some(f) = fabrica {
        return (format!("{}:00", &f[..14]), None);
    }
    (MAC_DE_RESERVA.into(), None)
}

/// Sin una red guardada. La fija es la de las vinculaciones hechas antes del 2026-12-21; `--vincular` ya no la usa.
fn psk_de_conf(m: &HashMap<String, String>) -> String {
    m.get("WIFI_WPA_PSK")
        .cloned()
        .unwrap_or_else(|| "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff".into())
}

pub(crate) fn comprobar_interfaz(iface: &str) -> Result<(), String> {
    if Path::new(&format!("/sys/class/net/{iface}")).exists() {
        return Ok(());
    }
    Err(format!(
        "no existe la interfaz {iface} (WIFI_IFACE). ¿Está enchufado el adaptador y cargado su driver? \
         El driver parcheado hay que reinstalarlo tras cada actualización del kernel."
    ))
}

/// Dominio regulatorio, MAC del AP e interfaz arriba, sin IP: lo que necesita hostapd para vincular.
pub(crate) fn preparar_radio(cfg: &ApConfig, iface: &str, mac: &str) {
    run_quiet("rfkill", &["unblock", "wifi"]);
    run_quiet("iw", &["reg", "set", &cfg.regdom]);
    run_quiet("ip", &["link", "set", iface, "down"]);
    run_quiet("ip", &["link", "set", iface, "address", mac]);
    run_quiet("ip", &["link", "set", iface, "mtu", &cfg.mtu.to_string(), "up"]);
    run_quiet("iw", &["dev", iface, "set", "power_save", "off"]);
}

/// SIGTERM primero: hostapd se despide del mando y devuelve la interfaz a su tipo.
pub(crate) fn parar_hostapd(h: &mut Child) {
    if matches!(h.try_wait(), Ok(None)) {
        run_quiet("kill", &["-TERM", &h.id().to_string()]);
        for _ in 0..30 {
            if !matches!(h.try_wait(), Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    let _ = h.kill();
    let _ = h.wait();
}

impl ApConfig {
    /// Recalcula la MAC (y la PSK de la vinculación) para `self.iface`; se llama de nuevo si `--iface` la cambia.
    pub fn resolver_red(&mut self) {
        // WIFI_VINCULACION: la red que recuerda el mando si se vinculó con otro equipo (evita repetir --pair)
        let elegida = self.conf.get("WIFI_VINCULACION").filter(|v| !v.trim().is_empty());
        let vinc = match elegida {
            Some(p) => {
                let t = fs::read_to_string(p).ok().filter(|t| red_de_vinculacion(t).is_some());
                if t.is_none() {
                    eprintln!("[drcd/ap] Aviso: WIFI_VINCULACION={p} no se puede leer o no es una vinculación; se usa la de este equipo");
                }
                t
            }
            None => None,
        }
        .or_else(|| VINCULACION.iter().find_map(|p| fs::read_to_string(p).ok()));
        let (mac, psk) = resolver_mac_ap(vinc.as_deref(), &self.conf, mac_de_fabrica(&self.iface));
        self.base_mac = mac;
        if let Some(k) = psk {
            self.psk = k;
        }
    }

    pub fn from_conf_map(m: &HashMap<String, String>) -> Self {
        let mut cfg = Self::desde_conf_sin_red(m);
        cfg.resolver_red();
        cfg
    }

    fn desde_conf_sin_red(m: &HashMap<String, String>) -> Self {
        // DRC_HOSTAPD: la copia del servicio (espera.rs) manda sobre drc.conf, que puede escribir el usuario
        let hostapd_bin = std::env::var("DRC_HOSTAPD")
            .ok()
            .or_else(|| m.get("HOSTAPD_BIN").cloned())
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                crate::config::raices_repo()
                    .into_iter()
                    .map(|r| r.join("build_local/prefix/bin/hostapd"))
                    .find(|p| p.exists())
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "hostapd".into());

        let concurrent = std::env::var("DRC_WIFI_CONCURRENT")
            .ok()
            .or_else(|| m.get("WIFI_CONCURRENT").cloned())
            .map(|v| ModoReq::parse(&v))
            .unwrap_or(ModoReq::Auto);
        let ap_iface = std::env::var("DRC_AP_IFACE")
            .ok()
            .or_else(|| m.get("WIFI_AP_IFACE").cloned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| AP_IFACE_POR_DEFECTO.into());

        Self {
            iface: m
                .get("WIFI_IFACE")
                .cloned()
                .unwrap_or_else(|| "wlp1s0".into()),
            ap_iface,
            concurrent,
            regdom: m
                .get("WIFI_REGDOM")
                .cloned()
                .unwrap_or_else(|| "CL".into()),
            // 0 = «auto» (o sin definir): se resuelve en ApGuard::start escaneando
            channel: m
                .get("WIFI_CHANNEL")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0),
            base_mac: MAC_DE_RESERVA.into(), // la pone resolver_red()
            psk: psk_de_conf(m),
            mtu: m
                .get("DRC_MTU")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1756),
            server_ip: Ipv4Addr::new(192, 168, 1, 10),
            client_ip: Ipv4Addr::new(192, 168, 1, 11),
            hostapd_bin,
            conf: m.clone(),
        }
    }
}

/// Ajustes de radio y WMM de la consola, comunes a la red normal y a la de vinculación.
pub(crate) fn bloque_radio(canal: u32) -> String {
    format!(
        "hw_mode=a\n\
         channel={canal}\n\
         beacon_int=100\n\
         dtim_period=3\n\
         macaddr_acl=0\n\
         auth_algs=3\n\
         wmm_enabled=1\n\
         uapsd_advertisement_enabled=1\n\
         wmm_ac_be_acm=0\n\
         wmm_ac_be_aifs=2\n\
         wmm_ac_be_cwmin=4\n\
         wmm_ac_be_cwmax=5\n\
         wmm_ac_be_txop_limit=47\n\
         wmm_ac_bk_acm=0\n\
         wmm_ac_bk_aifs=7\n\
         wmm_ac_bk_cwmin=4\n\
         wmm_ac_bk_cwmax=10\n\
         wmm_ac_bk_txop_limit=0\n\
         wmm_ac_vi_acm=0\n\
         wmm_ac_vi_aifs=3\n\
         wmm_ac_vi_cwmin=4\n\
         wmm_ac_vi_cwmax=5\n\
         wmm_ac_vi_txop_limit=94\n\
         wmm_ac_vo_acm=0\n\
         wmm_ac_vo_aifs=3\n\
         wmm_ac_vo_cwmin=4\n\
         wmm_ac_vo_cwmax=5\n\
         wmm_ac_vo_txop_limit=47\n\
         ieee80211n=1\n"
    )
}

/// Genera el contenido de `hostapd.conf` compatible con Wii U GamePad (WMM + WPA2-CCMP).
pub fn render_hostapd_conf(cfg: &ApConfig) -> String {
    let mac_hex: String = cfg
        .base_mac
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase();
    format!(
        "# Generado por drcd\n\
         ssid=WiiU{mac_hex}\n\
         wpa_psk={psk}\n\
         interface={iface}\n\
         driver=nl80211\n\
         logger_stdout=-1\n\
         logger_stdout_level=2\n\
         ctrl_interface=/var/run/hostapd\n\
         ctrl_interface_group=wheel\n\
         {radio}\
         ignore_broadcast_ssid=2\n\
         wpa=2\n\
         wpa_key_mgmt=WPA-PSK\n\
         wpa_pairwise=CCMP\n",
        psk = cfg.psk,
        iface = cfg.iface,
        radio = bloque_radio(cfg.channel)
    )
}

pub(crate) fn run_quiet(prog: &str, args: &[&str]) {
    let _ = Command::new(prog)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub(crate) fn salida(prog: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(prog).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// ¿Filtra algo la cadena INPUT? (salida de `iptables -S INPUT`). Con la política ACCEPT y sin reglas, no.
fn cortafuegos_filtra(reglas: &str) -> bool {
    let l: Vec<&str> = reglas.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    l != ["-P INPUT ACCEPT"]
}

/// Lo que hay que dejar entrar por la interfaz del AP: todo lo del mando y su DHCP (que sale de 0.0.0.0).
fn reglas_cortafuegos(iface: &str, cliente: &str) -> [Vec<String>; 2] {
    let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    [
        v(&["INPUT", "-i", iface, "-s", cliente, "-j", "ACCEPT"]),
        v(&["INPUT", "-i", iface, "-p", "udp", "--dport", "67", "-j", "ACCEPT"]),
    ]
}

fn iptables(accion: &str, regla: &[String]) {
    let mut a = vec![accion];
    a.extend(regla.iter().map(String::as_str));
    run_quiet("iptables", &a);
}

/// Cambios hechos en la red del equipo. Se deshacen al soltarlo, también si `ApGuard::start` falla a medias.
#[derive(Default)]
pub(crate) struct RedPreparada {
    iface: String,
    sta_iface: String,
    vif_creada: bool,
    escaneo_restringido: bool,
    devolver_a_nm: bool,
    mac_mtu_previas: Option<(String, String)>,
    rp_filter: Vec<(String, String)>,
    cortafuegos: Vec<Vec<String>>,
}

impl RedPreparada {
    /// Interfaz solo para el AP: se quita a NetworkManager y se recuerdan su MAC y su MTU.
    pub(crate) fn dedicada(iface: &str) -> Self {
        let mut red = Self::default();
        red.iface = iface.into();
        red.sta_iface = iface.into();
        red.tomar();
        red
    }

    fn tomar(&mut self) {
        self.soltar_de_nm();
        let leer = |f: &str| {
            fs::read_to_string(format!("/sys/class/net/{}/{f}", self.iface)).map(|s| s.trim().to_string())
        };
        if let (Ok(mac), Ok(mtu)) = (leer("address"), leer("mtu")) {
            self.mac_mtu_previas = Some((mac, mtu));
        }
    }

    /// Modo dedicado: NetworkManager suelta la interfaz (si la llevaba) mientras dure la sesión.
    fn soltar_de_nm(&mut self) {
        let estado = salida("nmcli", &["-g", "GENERAL.STATE", "device", "show", &self.iface]);
        if estado.is_some_and(|e| !e.trim().is_empty() && !e.trim().starts_with("10 ")) {
            run_quiet("nmcli", &["device", "disconnect", &self.iface]);
            run_quiet("nmcli", &["device", "set", &self.iface, "managed", "no"]);
            self.devolver_a_nm = true;
            eprintln!("[drcd/ap] Consejo: si {} es solo para el GamePad, «drcd --reservar-wifi» (una vez) ahorra unos segundos en cada arranque", self.iface);
        }
    }

    /// El DHCP del mando llega con origen 0.0.0.0: rp_filter lo descartaría.
    fn quitar_rp_filter(&mut self) {
        for c in ["all", self.iface.as_str()] {
            let ruta = format!("/proc/sys/net/ipv4/conf/{c}/rp_filter");
            if let Ok(v) = fs::read_to_string(&ruta) {
                if v.trim() != "0" && fs::write(&ruta, "0").is_ok() {
                    self.rp_filter.push((ruta, v));
                }
            }
        }
    }

    /// FIREWALL_OPEN de drc.conf: auto (por defecto, solo si INPUT filtra algo) | 1 | 0.
    fn abrir_cortafuegos(&mut self, modo: &str, cliente: &str) {
        let modo = modo.trim().to_ascii_lowercase();
        if matches!(modo.as_str(), "0" | "no" | "none") {
            return;
        }
        let Some(reglas) = salida("iptables", &["-S", "INPUT"]) else {
            return;
        };
        if matches!(modo.as_str(), "" | "auto") && !cortafuegos_filtra(&reglas) {
            return;
        }
        for r in reglas_cortafuegos(&self.iface, cliente) {
            iptables("-D", &r); // resto de una sesión cortada
            iptables("-I", &r);
            self.cortafuegos.push(r);
        }
        eprintln!("[drcd/ap] Cortafuegos abierto al GamePad en {} mientras dure la sesión", self.iface);
    }
}

impl Drop for RedPreparada {
    fn drop(&mut self) {
        for r in &self.cortafuegos {
            iptables("-D", r);
        }
        for (ruta, v) in &self.rp_filter {
            let _ = fs::write(ruta, v);
        }
        if self.vif_creada {
            concurrente::eliminar_vif_ap(&self.iface);
        } else if let Some((mac, mtu)) = &self.mac_mtu_previas {
            run_quiet("ip", &["addr", "flush", "dev", &self.iface]);
            run_quiet("ip", &["link", "set", &self.iface, "down"]);
            run_quiet("ip", &["link", "set", &self.iface, "address", mac, "mtu", mtu]);
        }
        if self.escaneo_restringido {
            concurrente::restringir_escaneo_24ghz(&self.sta_iface, false);
        }
        if self.devolver_a_nm {
            run_quiet("nmcli", &["device", "set", &self.iface, "managed", "yes"]);
        }
    }
}

/// Canal que `--esperar` pasa a la sesión que abre tras encender el mando.
pub const CANAL_HEREDADO: &str = "DRC_CANAL_ELEGIDO";
/// El de `encender_mando` hasta que la espera lo recoge; 0 = ninguno.
pub static RECIEN_ELEGIDO: AtomicU32 = AtomicU32::new(0);

const CONF_HOSTAPD: &str = "/tmp/drc_conf/generated_ap_normal.conf";

/// Solo para root: lleva la clave de la red.
fn escribir_conf_hostapd(cfg: &ApConfig) -> Result<(), String> {
    crate::vincular::escribir_privado(Path::new(CONF_HOSTAPD), render_hostapd_conf(cfg).as_bytes())
}

fn lanzar_hostapd(cfg: &ApConfig) -> Result<Child, String> {
    Command::new(&cfg.hostapd_bin)
        .arg(CONF_HOSTAPD)
        .stdin(Stdio::null())
        // Grupo propio: un Ctrl+C no debe tumbar el AP antes de que drcd se despida del mando
        .process_group(0)
        .spawn()
        .map_err(|e| format!("No se pudo lanzar {}: {e}", cfg.hostapd_bin))
}

pub struct ApGuard {
    hostapd: Child,
    dhcp_running: Arc<AtomicBool>,
    pub client_ready: Arc<AtomicBool>,
    pub canal: u32,
    cfg: ApConfig,
    elige_canal: bool,
    dhcp_thread: Option<thread::JoinHandle<()>>,
    red: RedPreparada, // se deshace después de parar hostapd y el DHCP (Drop de ApGuard)
}

impl ApGuard {
    /// `llamada`: mando dormido al que despertar antes de emitir la red.
    pub fn start(cfg: &ApConfig, llamada: Option<&Llamada>, corriendo: &AtomicBool) -> Result<Self, String> {
        let mut cfg = cfg.clone();
        comprobar_interfaz(&cfg.iface)?;
        let candidatos = concurrente::canales_candidatos(&cfg.conf);
        let plan =
            concurrente::sondear_plan(cfg.concurrent, &cfg.iface, &cfg.ap_iface, &candidatos)?;
        for aviso in &plan.avisos {
            eprintln!("{aviso}");
        }

        run_quiet("rfkill", &["unblock", "wifi"]);
        let mut red = RedPreparada::default();
        red.iface = cfg.iface.clone();
        red.sta_iface = plan.sta_iface.clone();
        if plan.crear_vif {
            red.vif_creada =
                concurrente::crear_vif_ap(&plan.sta_iface, &plan.ap_iface, Some(&cfg.base_mac))?;
            red.iface = plan.ap_iface.clone();
            if plan.restringir_escaneo_24 {
                red.escaneo_restringido =
                    concurrente::restringir_escaneo_24ghz(&plan.sta_iface, true);
            }
            cfg.iface = plan.ap_iface.clone();
        } else {
            red.tomar();
            // Solo en modo dedicado: con el Wi-Fi compartido, pasar a monitor cortaría la conexión del equipo
            if let Some(l) = llamada {
                eprintln!("[drcd/wowl] ({}) Encendiendo el GamePad...", sys::t());
                match wowl::despertar(&cfg.iface, l, &cfg.conf, corriendo) {
                    Ok(true) => eprintln!("[drcd/wowl] ({}) El GamePad ha contestado: se está encendiendo", sys::t()),
                    Ok(false) => eprintln!("[drcd/wowl] ({}) El GamePad no contesta: enciéndelo con su botón POWER", sys::t()),
                    Err(e) => eprintln!("[drcd/wowl] No se pudo emitir ({e}): enciéndelo con su botón POWER"),
                }
            }
        }

        let auto = cfg.channel == 0;
        if auto {
            // La espera acaba de elegirlo y el mando ya está en él: no repetir la búsqueda (~5 s)
            cfg.channel = std::env::var(CANAL_HEREDADO).ok().and_then(|c| c.parse().ok()).unwrap_or(0);
        }
        if let Some(ch) = plan.canal_forzado {
            cfg.channel = ch;
        } else if cfg.channel == 0 {
            cfg.channel = crate::canal::resolver_canal(&cfg.conf, &red.sta_iface, &cfg.base_mac);
        }

        wowl::anotar_canal(cfg.channel);
        let elige_canal = plan.canal_forzado.is_none() && auto;

        let cfg = &cfg;
        let _ = fs::create_dir_all("/tmp/drc_conf");
        escribir_conf_hostapd(cfg)?;

        run_quiet("iw", &["reg", "set", &cfg.regdom]);
        run_quiet("ip", &["link", "set", &cfg.iface, "down"]);
        run_quiet("ip", &["link", "set", &cfg.iface, "address", &cfg.base_mac]);
        run_quiet("ip", &["addr", "flush", "dev", &cfg.iface]);
        // /29: así no choca con una red de casa 192.168.1.0/24
        run_quiet(
            "ip",
            &["addr", "add", &format!("{}/29", cfg.server_ip), "broadcast", "192.168.1.15", "dev", &cfg.iface],
        );
        // Se deja bajada: la sube hostapd al pasarla a AP. Subirla aquí le obligaría a repetirlo, y con rtw89 cada
        // subida cuesta 2,6 s
        run_quiet("ip", &["link", "set", &cfg.iface, "mtu", &cfg.mtu.to_string()]);
        red.quitar_rp_filter();
        let modo_fw = cfg.conf.get("FIREWALL_OPEN").map(String::as_str).unwrap_or("auto");
        red.abrir_cortafuegos(modo_fw, &cfg.client_ip.to_string());

        eprintln!(
            "[drcd/ap] ({}) Lanzando {} en {} (canal {}, MTU {})",
            sys::t(), cfg.hostapd_bin, cfg.iface, cfg.channel, cfg.mtu
        );
        let hostapd = lanzar_hostapd(cfg)?;

        let dhcp_running = Arc::new(AtomicBool::new(true));
        let client_ready = Arc::new(AtomicBool::new(false));
        let mut guard = Self {
            hostapd,
            dhcp_running: Arc::clone(&dhcp_running),
            client_ready: Arc::clone(&client_ready),
            canal: cfg.channel,
            cfg: cfg.clone(),
            elige_canal,
            dhcp_thread: None,
            red,
        };
        let iface_c = cfg.iface.clone();
        let srv = cfg.server_ip;
        let cli = cfg.client_ip;
        guard.dhcp_thread = Some(
            thread::Builder::new()
                .name("drcd-dhcp".into())
                .spawn(move || {
                    if let Err(e) = run_dhcp_server(&iface_c, srv, cli, dhcp_running, client_ready) {
                        eprintln!("[drcd/dhcp] Error: {e}");
                    }
                })
                .map_err(|e| e.to_string())?,
        );
        Ok(guard)
    }

    /// Búferes de red amplios y cola fq, que reparte cada cuadro según el ritmo del socket en vez de en ráfaga.
    pub fn preparar_transmision(&self, cola_fq: bool) {
        for (k, v) in [("wmem_max", "16777216"), ("rmem_max", "16777216"), ("wmem_default", "2097152")] {
            let _ = fs::write(format!("/proc/sys/net/core/{k}"), v);
        }
        if cola_fq {
            run_quiet("tc", &["qdisc", "replace", "dev", &self.red.iface, "root", "fq"]);
        }
    }

    pub fn iface(&self) -> &str {
        &self.red.iface
    }

    pub fn pid_hostapd(&self) -> u32 {
        self.hostapd.id()
    }

    /// MAC del mando asociado.
    pub fn mac_mando(&self) -> Option<String> {
        let t = salida("iw", &["dev", &self.red.iface, "station", "dump"])?;
        t.split_once("Station ")?.1.split_whitespace().next().map(str::to_string)
    }

    /// `false` si hostapd ha terminado: sin punto de acceso el mando no puede (volver a) conectarse.
    pub fn vivo(&mut self) -> bool {
        matches!(self.hostapd.try_wait(), Ok(None))
    }

    /// Vuelve a levantar la red en `canal`, sin el mando conectado. (El cambio en caliente no termina en ath11k.)
    fn pasar_a_canal(&mut self, canal: u32) -> Result<(), String> {
        parar_hostapd(&mut self.hostapd);
        self.cfg.channel = canal;
        self.canal = canal;
        escribir_conf_hostapd(&self.cfg)?;
        run_quiet("ip", &["link", "set", &self.red.iface, "down"]);
        self.hostapd = lanzar_hostapd(&self.cfg)?;
        wowl::anotar_canal(canal);
        let fin = std::time::Instant::now() + Duration::from_secs(8);
        while std::time::Instant::now() < fin && self.vivo() {
            let info = salida("iw", &["dev", &self.red.iface, "info"]).unwrap_or_default();
            if info.contains("type AP") && info.contains(&format!("channel {canal} ")) {
                eprintln!("[drcd/ap] ({}) Red del GamePad en el canal {canal}", sys::t());
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(format!("la red del GamePad no se levantó en el canal {canal}"))
    }

    fn conectado(&self) -> bool {
        self.client_ready.load(Ordering::SeqCst)
            || salida("iw", &["dev", &self.red.iface, "station", "dump"]).is_some_and(|o| o.contains("Station "))
    }

    fn conectado_antes_de(&mut self, plazo: Duration, running: &AtomicBool) -> bool {
        let fin = std::time::Instant::now() + plazo;
        while std::time::Instant::now() < fin && running.load(Ordering::Relaxed) && self.vivo() {
            if self.conectado() {
                return true;
            }
            thread::sleep(Duration::from_millis(200));
        }
        false
    }

    /// Despierta al mando en el canal donde se durmió y le da la red en el que mejor esté ahora según el tráfico.
    fn encender_mando(&mut self, running: &AtomicBool) -> Result<String, String> {
        let l = wowl::pendiente(&self.cfg.base_mac)
            .ok_or("no consta que drcd dejara dormido el GamePad: enciéndelo con su botón POWER")?;
        // Antes de llamarlo: despierto, solo busca la red unos segundos
        let elegido = if self.elige_canal {
            parar_hostapd(&mut self.hostapd);
            crate::canal::resolver_canal(&self.cfg.conf, &self.red.sta_iface, &self.cfg.base_mac)
        } else {
            self.canal
        };
        // Al final, otra vez en el anotado y ya sin moverse, por si no llega a encontrar la red en el elegido
        let rondas = wowl::orden_de_llamada(&self.cfg.conf, l.canal())
            .into_iter()
            .map(|c| if c == l.canal() { (c, elegido, 8) } else { (c, c, 5) })
            .chain([(l.canal(), l.canal(), 15)]);
        for (canal, destino, segundos) in rondas {
            if !running.load(Ordering::Relaxed) {
                break;
            }
            if self.canal != canal || !self.vivo() {
                if let Err(e) = self.pasar_a_canal(canal) {
                    eprintln!("[drcd/wowl] {e}"); // p. ej. un canal que no permite el país
                    continue;
                }
                // Despierto por la llamada anterior, puede entrar justo ahora
                if self.conectado_antes_de(Duration::from_millis(300), running) {
                    RECIEN_ELEGIDO.store(self.canal, Ordering::SeqCst);
                    return Ok(format!("El GamePad se ha encendido (canal {})", self.canal));
                }
            }
            wowl::llamar_desde_ap(&self.red.iface, &l, canal)?;
            if destino != canal {
                self.pasar_a_canal(destino)?;
            }
            if self.conectado_antes_de(Duration::from_secs(segundos), running) {
                RECIEN_ELEGIDO.store(self.canal, Ordering::SeqCst);
                return Ok(format!("El GamePad se ha encendido (canal {})", self.canal));
            }
        }
        if self.canal != elegido {
            self.pasar_a_canal(elegido)?;
        }
        Err("el GamePad no contesta: enciéndelo con su botón POWER".into())
    }

    /// Espera hasta que el GamePad reciba IP por DHCP (o aparezca asociado en `iw`). `Ok(false)` = hay que terminar, o
    /// pasaron DRC_ESPERA_MANDO_SECS (por defecto, sin límite).
    pub fn wait_for_gamepad(&mut self, running: &AtomicBool) -> Result<bool, String> {
        eprintln!(
            "[drcd/ap] Esperando al GamePad en {} (si no está encendido, pulsa POWER)...",
            self.red.iface
        );
        let plazo = std::env::var("DRC_ESPERA_MANDO_SECS").ok().and_then(|v| v.parse().ok()).map(Duration::from_secs);
        let inicio = std::time::Instant::now();
        while running.load(Ordering::Relaxed) {
            if plazo.is_some_and(|p| inicio.elapsed() > p) {
                eprintln!("[drcd/ap] El GamePad no se ha conectado: se cierra la sesión");
                return Ok(false);
            }
            if self.client_ready.load(Ordering::SeqCst) {
                return Ok(true);
            }
            if let Some(p) = wowl::peticion_de_encender() {
                let r = self.encender_mando(running);
                if let Err(e) = &r {
                    eprintln!("[drcd/wowl] {e}");
                }
                match p {
                    wowl::Peticion::Orden => wowl::responder_encender(&r),
                    // Si hay que terminar, la atiende el siguiente proceso
                    wowl::Peticion::Boton if running.load(Ordering::Relaxed) => wowl::olvidar_peticion(),
                    wowl::Peticion::Boton => {}
                }
                continue;
            }
            if !self.vivo() {
                return Err("hostapd ha terminado; mira sus mensajes más arriba".into());
            }
            // La marca se mira después: la estación provisional se borra antes que ella
            if let Some(out) = salida("iw", &["dev", &self.red.iface, "station", "dump"]).filter(|_| !wowl::llamando()) {
                if out.contains("Station ") {
                    // Dar un instante al intercambio DHCP
                    thread::sleep(Duration::from_millis(500));
                    return Ok(true);
                }
            }
            thread::sleep(Duration::from_millis(300));
        }
        Ok(false)
    }
}

impl Drop for ApGuard {
    fn drop(&mut self) {
        self.dhcp_running.store(false, Ordering::SeqCst);
        if let Some(t) = self.dhcp_thread.take() {
            let _ = t.join();
        }
        parar_hostapd(&mut self.hostapd);
        run_quiet("tc", &["qdisc", "del", "dev", &self.red.iface, "root"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_wiiu_hostapd_conf() {
        let mut m = HashMap::new();
        m.insert("WIFI_IFACE".into(), "wlp1s0".into());
        m.insert("WIFI_CHANNEL".into(), "161".into());
        m.insert("WIFI_BASE_MAC".into(), "d8:3a:dd:56:c5:00".into());
        let mut cfg = ApConfig::desde_conf_sin_red(&m);
        cfg.base_mac = resolver_mac_ap(None, &m, None).0;
        let conf = render_hostapd_conf(&cfg);
        assert!(conf.contains("ssid=WiiUd83add56c500\n"));
        assert!(conf.contains("channel=161\n"));
        assert!(conf.contains("interface=wlp1s0\n"));
        assert!(conf.contains("wpa_pairwise=CCMP\n"));
    }

    #[test]
    fn la_mac_sale_de_la_vinculacion_y_si_no_del_adaptador() {
        let vacio = HashMap::new();
        let fab = Some("02:75:0c:00:00:4f".to_string());
        // la vinculación guardada manda: es la red que conoce el mando (y su PSK)
        let v = "ssid=WiiU02750C000000\nwpa_psk=abcd\n";
        let mut con_base = HashMap::new();
        con_base.insert("WIFI_BASE_MAC".to_string(), "d8:3a:dd:56:c5:00".to_string());
        assert_eq!(
            resolver_mac_ap(Some(v), &con_base, fab.clone()),
            ("02:75:0c:00:00:00".to_string(), Some("abcd".to_string()))
        );
        // sin vinculación: WIFI_BASE_MAC; sin ella, la de fábrica con el byte de ♠♠♠♠
        assert_eq!(resolver_mac_ap(None, &con_base, fab.clone()).0, "d8:3a:dd:56:c5:00");
        assert_eq!(resolver_mac_ap(None, &vacio, fab).0, "02:75:0c:00:00:00");
        assert_eq!(resolver_mac_ap(Some("ssid=otra\n"), &vacio, None).0, MAC_DE_RESERVA);
    }

    #[test]
    fn cortafuegos_solo_si_filtra_y_deja_pasar_el_dhcp() {
        assert!(!cortafuegos_filtra("-P INPUT ACCEPT\n"));
        assert!(cortafuegos_filtra("-P INPUT DROP\n"));
        assert!(cortafuegos_filtra("-P INPUT ACCEPT\n-A INPUT -j ufw-before-input\n"));
        let r = reglas_cortafuegos("wl0", "192.168.1.11");
        assert_eq!(r[0].join(" "), "INPUT -i wl0 -s 192.168.1.11 -j ACCEPT");
        // el DISCOVER sale de 0.0.0.0: la primera regla no lo cubre
        assert_eq!(r[1].join(" "), "INPUT -i wl0 -p udp --dport 67 -j ACCEPT");
    }

    #[test]
    fn vinculacion_de_otro_equipo_manda() {
        let f = std::env::temp_dir().join(format!("drcd-vinc-{}.conf", std::process::id()));
        fs::write(&f, "ssid=WiiUd83add56c500\nwpa_psk=beef\n").unwrap();
        let mut m = HashMap::new();
        m.insert("WIFI_VINCULACION".into(), f.to_string_lossy().into_owned());
        let cfg = ApConfig::from_conf_map(&m);
        let _ = fs::remove_file(&f);
        assert_eq!((cfg.base_mac.as_str(), cfg.psk.as_str()), ("d8:3a:dd:56:c5:00", "beef"));
    }

    #[test]
    fn interfaz_inexistente_es_un_error_claro() {
        let mut m = HashMap::new();
        m.insert("WIFI_IFACE".into(), "noexiste0".into());
        let e = ApGuard::start(&ApConfig::from_conf_map(&m), None, &AtomicBool::new(true)).err().unwrap();
        assert!(e.contains("noexiste0"));
    }

    #[test]
    fn canal_auto_queda_en_cero() {
        let mut m = HashMap::new();
        m.insert("WIFI_CHANNEL".into(), "auto".into());
        assert_eq!(ApConfig::from_conf_map(&m).channel, 0);
        m.remove("WIFI_CHANNEL");
        assert_eq!(ApConfig::from_conf_map(&m).channel, 0);
    }
}
