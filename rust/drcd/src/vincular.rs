//! `drcd --vincular [símbolos]`: empareja el GamePad por WPS con PIN (antes `drc_ap.py --pair`).
//! El protocolo está en docs/gamepad/red-y-vinculacion.md.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::ap::{self, ApConfig, RedPreparada, DIR_VINCULACION, RED_GUARDADA};

pub type Simbolos = [u8; 4];

const DIR_TRABAJO: &str = "/tmp/drc_conf";
const DIR_CONTROL: &str = "/var/run/hostapd";
const ESPERA: Duration = Duration::from_secs(180);

/// Acepta `♠♥♦♣`, `0123` y `0,1,2,3` (♠=0 ♥=1 ♦=2 ♣=3).
pub fn leer_simbolos(texto: &str) -> Option<Simbolos> {
    let v: Vec<u8> = texto
        .chars()
        .filter(|c| !matches!(c, ',' | ' ' | '\u{fe0e}' | '\u{fe0f}'))
        .map(|c| match c {
            '0' | '♠' => Some(0),
            '1' | '♥' => Some(1),
            '2' | '♦' => Some(2),
            '3' | '♣' => Some(3),
            _ => None,
        })
        .collect::<Option<_>>()?;
    v.try_into().ok()
}

/// Clave WPA2 en bruto: 64 cifras hexadecimales, lo que guarda el mando.
pub fn leer_clave(texto: &str) -> Option<String> {
    let t = texto.trim().to_ascii_lowercase();
    (t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())).then_some(t)
}

/// La pedida con `--clave`, la de WIFI_WPA_PSK o una nueva al azar para cada vinculación.
fn elegir_clave(pedida: Option<&str>, conf: &HashMap<String, String>) -> Result<String, String> {
    if let Some(k) = pedida {
        return leer_clave(k).ok_or_else(|| "--clave: son 64 cifras hexadecimales".into());
    }
    if let Some(k) = conf.get("WIFI_WPA_PSK").filter(|k| !k.trim().is_empty()) {
        return leer_clave(k).ok_or_else(|| "WIFI_WPA_PSK en drc.conf: son 64 cifras hexadecimales".into());
    }
    let mut b = [0u8; 32];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("no se pudo generar la clave: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn dibujar(s: Simbolos) -> String {
    s.iter().map(|d| ["♠", "♥", "♦", "♣"][*d as usize]).collect::<Vec<_>>().join(" ")
}

/// Lo que se deduce de los símbolos y de la MAC base.
#[derive(Debug, PartialEq)]
struct Datos {
    mac: String,
    ssid_vinculacion: String,
    ssid_normal: String,
    pin: String,
}

fn derivar(mac_base: &str, s: Simbolos) -> Result<Datos, String> {
    let hex: String = mac_base.chars().filter(|c| !matches!(c, ':' | '-')).collect::<String>().to_ascii_lowercase();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("MAC base no válida: {mac_base}"));
    }
    let ultimo = s.iter().fold(0u8, |a, d| (a << 2) | (d & 3));
    let hex = format!("{}{ultimo:02x}", &hex[..10]);
    Ok(Datos {
        mac: (0..6).map(|i| &hex[2 * i..2 * i + 2]).collect::<Vec<_>>().join(":"),
        ssid_vinculacion: format!("WiiU{}{hex}_STA1", &hex[..11]),
        ssid_normal: format!("WiiU{hex}"),
        pin: format!("{}{}{}{}5678", s[0], s[1], s[2], s[3]),
    })
}

fn tlv(tipo: u16, valor: &[u8]) -> Vec<u8> {
    let mut v = tipo.to_be_bytes().to_vec();
    v.extend((valor.len() as u16).to_be_bytes());
    v.extend(valor);
    v
}

/// Atributo WPS Credential con la red normal: es lo que el mando guarda.
fn credencial(d: &Datos, psk: &str) -> Vec<u8> {
    let mac: Vec<u8> = d.mac.split(':').filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
    let dentro = [
        tlv(0x1026, &[1]),                    // índice de red
        tlv(0x1045, d.ssid_normal.as_bytes()), // SSID
        tlv(0x1003, &[0x00, 0x20]),           // WPA2-PSK
        tlv(0x100f, &[0x00, 0x08]),           // AES
        tlv(0x1027, psk.as_bytes()),          // clave
        tlv(0x1020, &mac),                    // MAC
    ]
    .concat();
    tlv(0x100e, &dentro)
}

fn conf_vinculacion(d: &Datos, iface: &str, canal: u32, cred: &Path) -> String {
    format!(
        "# Generado por drcd --vincular\n\
         interface={iface}\n\
         driver=nl80211\n\
         logger_stdout=-1\n\
         logger_stdout_level=0\n\
         ctrl_interface={DIR_CONTROL}\n\
         {radio}\
         ssid={ssid}\n\
         ieee8021x=1\n\
         eapol_version=1\n\
         eap_server=1\n\
         wps_state=2\n\
         skip_cred_build=1\n\
         extra_cred={cred}\n\
         wps_cred_processing=1\n\
         uuid=22210203-0405-0607-0809-0a0b0c0d0e0f\n\
         manufacturer=Broadcom\n\
         model_name=SoftAP\n\
         model_number=0\n\
         serial_number=0\n\
         device_type=6-a4c0e1f4-1\n\
         device_name={nombre}\n\
         os_version=80000000\n\
         config_methods=label push_button\n\
         vendor_elements=dd0800904c0700513206dd09001018020100040000\n",
        radio = ap::bloque_radio(canal),
        ssid = d.ssid_vinculacion,
        cred = cred.display(),
        nombre = d.ssid_normal,
    )
}

/// ¿El mando busca su red normal en vez de vincularse? Solo cuentan sus tramas: un probe request («40 ..») con ese SSID
/// o un Data/PS-poll. Nuestra probe response («50 ..») también lleva el nombre, en el IE de WPS.
fn busca_red_normal(linea: &str, ssid: &str) -> bool {
    if linea.contains("Data/PS-poll") {
        return true;
    }
    if !linea.contains("MLME event frame") {
        return false;
    }
    let Some((_, trama)) = linea.split_once("): ") else {
        return false;
    };
    let hex = ssid.bytes().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
    trama.trim_start().starts_with("40 ") && trama.contains(&hex)
}

/// MAC del mando en un evento `<3>WPS-REG-SUCCESS aa:bb:.. uuid`.
fn mac_vinculada(evento: &str) -> Option<String> {
    let mac = evento.split_once("WPS-REG-SUCCESS ")?.1.split_whitespace().next()?;
    (mac.len() == 17).then(|| mac.to_ascii_lowercase())
}

/// Comenta `WIFI_VINCULACION=` en el texto de drc.conf; `None` si no estaba puesta.
fn comentar_vinculacion(texto: &str) -> Option<String> {
    let mut cambiado = false;
    let mut out = String::with_capacity(texto.len() + 80);
    for l in texto.split_inclusive('\n') {
        let t = l.trim_start();
        if t.strip_prefix("export ").unwrap_or(t).trim_start().starts_with("WIFI_VINCULACION=") {
            out.push_str("# Desactivada por drcd --vincular: el mando ya recuerda la red de este equipo.\n#");
            cambiado = true;
        }
        out.push_str(l);
    }
    cambiado.then_some(out)
}

fn error_hostapd(salida: &str) -> String {
    if salida.contains("Configured channel (") && salida.contains("not found") {
        return "hostapd no puede emitir en ese canal: el dominio regulatorio no lo permite. Mira «iw reg get» (con \
                «country 00» falta wireless-regdb) o cambia DRC_PAIR_CHANNEL en drc.conf"
            .into();
    }
    let lineas: Vec<&str> = salida.lines().collect();
    format!("hostapd ha terminado:\n{}", lineas[lineas.len().saturating_sub(15)..].join("\n"))
}

/// drc-hostap 2.1 contesta `OK` a WPS_PIN; otras versiones, el propio PIN.
fn pin_aceptado(respuesta: &str, pin: &str) -> bool {
    respuesta.trim() == "OK" || respuesta.contains(pin)
}

/// Socket de control de hostapd.
struct Control {
    s: UnixDatagram,
    ruta: PathBuf,
}

impl Control {
    fn abrir(iface: &str, nombre: &str) -> std::io::Result<Self> {
        let ruta = PathBuf::from(format!("{DIR_TRABAJO}/ctrl_{nombre}_{}", std::process::id()));
        let _ = fs::remove_file(&ruta);
        let c = Self { s: UnixDatagram::bind(&ruta)?, ruta };
        c.s.connect(format!("{DIR_CONTROL}/{iface}"))?;
        Ok(c)
    }

    fn recibir(&self, espera: Duration) -> Option<String> {
        let _ = self.s.set_read_timeout(Some(espera));
        let mut b = [0u8; 4096];
        let n = self.s.recv(&mut b).ok()?;
        Some(String::from_utf8_lossy(&b[..n]).into_owned())
    }

    fn orden(&self, texto: &str) -> Option<String> {
        self.s.send(texto.as_bytes()).ok()?;
        self.recibir(Duration::from_secs(1))
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.ruta);
    }
}

struct Hostapd(Child);

impl Hostapd {
    fn vivo(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Hostapd {
    fn drop(&mut self) {
        ap::parar_hostapd(&mut self.0);
    }
}

pub(crate) fn escribir_privado(ruta: &Path, datos: &[u8]) -> Result<(), String> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true).mode(0o600);
    o.open(ruta)
        .and_then(|mut f| {
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
            f.write_all(datos)
        })
        .map_err(|e| format!("no se pudo escribir {}: {e}", ruta.display()))
}

/// Guarda la vinculación para las siguientes sesiones; la que hubiera queda en `*.anterior`.
fn guardar(dir: &Path, conf: &str, mac_mando: &str) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("no se pudo crear {}: {e}", dir.display()))?;
    for (nombre, texto) in [(RED_GUARDADA, conf), ("generated_netboot_info.conf", &format!("{mac_mando}\n"))] {
        let destino = dir.join(nombre);
        let nuevo = dir.join(format!("{nombre}.nuevo"));
        escribir_privado(&nuevo, texto.as_bytes())?;
        if destino.exists() {
            let copia = dir.join(format!("{nombre}.anterior"));
            let _ = fs::copy(&destino, &copia);
            let _ = fs::set_permissions(&copia, fs::Permissions::from_mode(0o600)); // lleva la clave de la red
        }
        fs::rename(&nuevo, &destino).map_err(|e| format!("no se pudo guardar {}: {e}", destino.display()))?;
    }
    Ok(())
}

fn mac_base(cfg: &ApConfig) -> Result<String, String> {
    let puesta = cfg.conf.get("WIFI_BASE_MAC").map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    puesta
        .or_else(|| ap::mac_de_fabrica(&cfg.iface))
        .or_else(|| fs::read_to_string(format!("/sys/class/net/{}/address", cfg.iface)).ok().map(|m| m.trim().into()))
        .ok_or_else(|| format!("no se puede leer la MAC de {}", cfg.iface))
}

fn canal(conf: &HashMap<String, String>) -> u32 {
    // Aparte de WIFI_CHANNEL: con el AP en el 40 el mando no mandó ni una trama al vincular; en el 36, sí
    conf.get("DRC_PAIR_CHANNEL").and_then(|v| v.trim().parse().ok()).unwrap_or(36)
}

/// Empareja el mando. `Ok(None)` = cancelado con Ctrl+C.
pub fn vincular(
    cfg: &ApConfig,
    simbolos: Simbolos,
    clave: Option<&str>,
    drc_conf: Option<&Path>,
    corriendo: &AtomicBool,
) -> Result<Option<String>, String> {
    let iface = cfg.iface.as_str();
    ap::comprobar_interfaz(iface)?;
    let d = derivar(&mac_base(cfg)?, simbolos)?;
    let canal = canal(&cfg.conf);
    let psk = elegir_clave(clave, &cfg.conf)?;
    let trabajo = Path::new(DIR_TRABAJO);
    fs::create_dir_all(trabajo).map_err(|e| format!("no se pudo crear {DIR_TRABAJO}: {e}"))?;

    let socket = PathBuf::from(format!("{DIR_CONTROL}/{iface}"));
    if socket.exists() {
        if Control::abrir(iface, "prueba").ok().and_then(|c| c.orden("PING")).is_some() {
            return Err(format!("ya hay un punto de acceso en {iface}: cierra la otra sesión de drc antes de vincular"));
        }
        let _ = fs::remove_file(&socket); // resto de una sesión cortada
    }

    let cred = trabajo.join("wiiu_ap.cred");
    escribir_privado(&cred, &credencial(&d, &psk))?;
    let conf = trabajo.join("wiiu_ap_pairing.conf");
    escribir_privado(&conf, conf_vinculacion(&d, iface, canal, &cred).as_bytes())?;
    let registro = trabajo.join("hostapd_pairing.log");
    escribir_privado(&registro, b"")?;

    let _red = RedPreparada::dedicada(iface);
    ap::preparar_radio(cfg, iface, &d.mac);

    eprintln!("[drcd/vincular] Arrancando el punto de acceso en {iface} (canal {canal})...");
    let mut hijo = Command::new(&cfg.hostapd_bin)
        .arg("-dd")
        .arg(&conf)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("no se pudo lanzar {}: {e}", cfg.hostapd_bin))?;
    let salida = hijo.stdout.take().ok_or("hostapd sin salida")?;
    let mut hostapd = Hostapd(hijo);

    // hostapd -dd escribe mucho: un hilo lo pasa al registro y solo avisa de lo que interesa
    let (tx, rx) = mpsc::channel::<String>();
    let mut log = fs::OpenOptions::new().append(true).open(&registro).map_err(|e| e.to_string())?;
    let ssid = d.ssid_normal.clone();
    thread::spawn(move || {
        for l in BufReader::new(salida).split(b'\n').map_while(Result::ok) {
            let l = String::from_utf8_lossy(&l).into_owned();
            let _ = writeln!(log, "{l}");
            if l.contains("WPS-REG-SUCCESS ") || busca_red_normal(&l, &ssid) {
                let _ = tx.send(l);
            }
        }
    });

    // Listo cuando el AP emite y ha aceptado el PIN
    let pin = format!("WPS_PIN any {} 600", d.pin);
    let limite = Instant::now() + Duration::from_secs(20);
    let mut ultima = String::from("sin socket de control");
    let ctl = loop {
        if !corriendo.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if !hostapd.vivo() {
            thread::sleep(Duration::from_millis(200)); // que el hilo acabe de copiar el registro
            return Err(error_hostapd(&fs::read_to_string(&registro).unwrap_or_default()));
        }
        if let Ok(c) = Control::abrir(iface, "ordenes") {
            let estado = c.orden("STATUS").unwrap_or_default();
            if estado.contains("state=ENABLED") {
                let r = c.orden(&pin).unwrap_or_default();
                if pin_aceptado(&r, &d.pin) {
                    break c;
                }
                ultima = format!("respuesta al PIN: «{}»", r.trim());
            } else {
                ultima = estado.lines().next().unwrap_or("sin respuesta a STATUS").to_string();
            }
        }
        if Instant::now() > limite {
            return Err(format!("hostapd no quedó listo en 20 s ({ultima}); mira {}", registro.display()));
        }
        thread::sleep(Duration::from_millis(300));
    };
    let eventos = Control::abrir(iface, "eventos").map_err(|e| format!("socket de hostapd: {e}"))?;
    if eventos.orden("ATTACH").is_none() {
        return Err("hostapd no deja seguir sus eventos".into());
    }

    eprintln!("\n[drcd/vincular] Listo. Pulsa SYNC (botón rojo detrás del mando) e introduce:   {}\n", dibujar(simbolos));
    let limite = Instant::now() + ESPERA;
    let mut avisado = false;
    let mac_mando = loop {
        if !corriendo.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let evento = eventos.recibir(Duration::from_millis(200)).unwrap_or_default();
        if let Some(m) = mac_vinculada(&evento) {
            break m;
        }
        if evento.contains("WPS-FAIL") || evento.contains("WPS-TIMEOUT") {
            eprintln!("[drcd/vincular] No ha salido ({}). Comprueba los símbolos y vuelve a intentarlo.", evento.trim());
            let _ = ctl.orden(&pin); // un PIN «any» puede quedar gastado tras un fallo
        }
        let mut por_registro = None;
        for l in rx.try_iter() {
            if let Some(m) = mac_vinculada(&l) {
                por_registro = Some(m);
            } else if !avisado {
                avisado = true;
                eprintln!(
                    "[drcd/vincular] El mando está buscando su red de siempre, no vinculándose: pulsa SYNC hasta ver los \
                     cuatro símbolos en su pantalla."
                );
            }
        }
        if let Some(m) = por_registro {
            break m;
        }
        if !hostapd.vivo() {
            return Err(error_hostapd(&fs::read_to_string(&registro).unwrap_or_default()));
        }
        if Instant::now() > limite {
            return Err(format!("el mando no se vinculó en {} s; mira {}", ESPERA.as_secs(), registro.display()));
        }
    };

    let normal = ApConfig { base_mac: d.mac.clone(), psk, channel: canal, ..cfg.clone() };
    guardar(Path::new(DIR_VINCULACION), &ap::render_hostapd_conf(&normal), &mac_mando)?;
    eprintln!("[drcd/vincular] Mando {mac_mando} vinculado. Red guardada en {DIR_VINCULACION}");

    // WIFI_VINCULACION manda sobre la red guardada: con ella puesta se emitiría la que el mando acaba de olvidar
    if let Some(p) = drc_conf {
        if let Some(t) = fs::read_to_string(p).ok().and_then(|t| comentar_vinculacion(&t)) {
            match fs::write(p, t) {
                Ok(()) => eprintln!("[drcd/vincular] WIFI_VINCULACION desactivada en {}", p.display()),
                Err(e) => eprintln!("[drcd/vincular] Aviso: quita WIFI_VINCULACION de {} a mano ({e})", p.display()),
            }
        }
    }
    thread::sleep(Duration::from_millis(500)); // que el último EAP salga antes de parar el AP
    Ok(Some(mac_mando))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clave_pedida_de_conf_o_al_azar() {
        let (a, b) = ("AB".repeat(32), "cd".repeat(32));
        let conf = HashMap::from([("WIFI_WPA_PSK".to_string(), b.clone())]);
        assert_eq!(elegir_clave(Some(&a), &conf).unwrap(), a.to_lowercase());
        assert_eq!(elegir_clave(None, &conf).unwrap(), b);
        let (x, y) = (elegir_clave(None, &HashMap::new()).unwrap(), elegir_clave(None, &HashMap::new()).unwrap());
        assert!(leer_clave(&x).is_some() && x != y);
        for mal in ["", "abcd", &"zz".repeat(32), &"é".repeat(32)] {
            assert!(elegir_clave(Some(mal), &conf).is_err(), "{mal}");
        }
    }

    #[test]
    fn simbolos_en_cualquier_forma() {
        for t in ["♠♥♦♣", "0123", "0,1,2,3", "♠ ♥ ♦ ♣", "♠\u{fe0f}♥\u{fe0f}♦\u{fe0f}♣\u{fe0f}"] {
            assert_eq!(leer_simbolos(t), Some([0, 1, 2, 3]), "{t}");
        }
        for t in ["", "012", "01234", "0124", "--serve"] {
            assert_eq!(leer_simbolos(t), None, "{t}");
        }
    }

    #[test]
    fn mac_ssid_y_pin_como_en_python() {
        let d = derivar("F8:54:F6:7A:5C:00", [2, 2, 3, 2]).unwrap();
        assert_eq!(d.mac, "f8:54:f6:7a:5c:ae");
        assert_eq!(d.ssid_vinculacion, "WiiUf854f67a5caf854f67a5cae_STA1");
        assert_eq!(d.ssid_normal, "WiiUf854f67a5cae");
        assert_eq!(d.pin, "22325678");
        assert!(derivar("f8:54", [0; 4]).is_err());
    }

    #[test]
    fn credencial_bien_formada() {
        let d = derivar("dc:a6:32:01:23:45", [0; 4]).unwrap();
        let c = credencial(&d, &"a".repeat(64));
        assert_eq!(&c[..2], [0x10, 0x0e]);
        assert_eq!(u16::from_be_bytes([c[2], c[3]]) as usize, c.len() - 4);
        assert!(c.windows(6).any(|w| w == [0x10, 0x03, 0, 2, 0, 0x20]));
        assert!(c.ends_with(&[0x10, 0x20, 0, 6, 0xdc, 0xa6, 0x32, 0x01, 0x23, 0x00]));
    }

    #[test]
    fn aviso_solo_con_tramas_del_mando() {
        let hex = "WiiUab".bytes().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
        assert!(busca_red_normal(&format!("nl80211: MLME event frame - hexdump(len=9): 40 00 {hex}"), "WiiUab"));
        assert!(!busca_red_normal(&format!("nl80211: MLME event frame - hexdump(len=9): 50 00 {hex}"), "WiiUab"));
        assert!(!busca_red_normal("WPS: Device Name WiiUab", "WiiUab"));
    }

    #[test]
    fn respuesta_al_pin() {
        assert!(pin_aceptado("OK\n", "00005678") && pin_aceptado("00005678", "00005678"));
        assert!(!pin_aceptado("FAIL\n", "00005678") && !pin_aceptado("", "00005678"));
    }

    #[test]
    fn evento_de_exito() {
        assert_eq!(mac_vinculada("<3>WPS-REG-SUCCESS AA:BB:CC:DD:EE:01 2221-03").as_deref(), Some("aa:bb:cc:dd:ee:01"));
        assert_eq!(mac_vinculada("<3>WPS-FAIL msg=8"), None);
    }

    #[test]
    fn desactiva_wifi_vinculacion_y_no_toca_lo_demas() {
        let t = "A=1\n#WIFI_VINCULACION=\"x\"\nWIFI_VINCULACION=\"y\"\nB=2";
        let n = comentar_vinculacion(t).unwrap();
        let m = crate::config::parse_conf_str(&n);
        assert!(!m.contains_key("WIFI_VINCULACION") && m["A"] == "1" && m["B"] == "2");
        assert!(n.contains("\n#WIFI_VINCULACION=\"y\"\n"));
        assert_eq!(comentar_vinculacion(&n), None);
    }

    #[test]
    fn guarda_y_conserva_la_anterior() {
        let dir = std::env::temp_dir().join(format!("drcd-guardar-{}", std::process::id()));
        guardar(&dir, "ssid=WiiU000000000001\n", "aa").unwrap();
        guardar(&dir, "ssid=WiiU000000000002\n", "bb").unwrap();
        let leer = |n: &str| fs::read_to_string(dir.join(n)).unwrap();
        assert_eq!(leer(RED_GUARDADA), "ssid=WiiU000000000002\n");
        assert_eq!(leer("generated_ap_normal.conf.anterior"), "ssid=WiiU000000000001\n");
        assert_eq!(leer("generated_netboot_info.conf"), "bb\n");
        let copia = fs::metadata(dir.join("generated_ap_normal.conf.anterior")).unwrap();
        assert_eq!(copia.permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }
}
