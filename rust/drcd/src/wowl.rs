//! Encender el GamePad desde el PC (Wake-on-WLAN). La trama está descrita en docs/gamepad/wowl.md.
//!
//! Al conectarse el mando se guarda su clave; al salir, drcd lo deja en reposo con la radio escuchando (`dormir`), y la
//! siguiente sesión lo despierta (`despertar`) antes de levantar el punto de acceso.

use std::ffi::{c_int, c_void};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::ap::{run_quiet, salida, DIR_VINCULACION};
use crate::ffi::DrcStreamer;
use crate::vincular::escribir_privado;

/// Mismo formato que `drc_wowl.py`.
const CONF: &str = "wowl.conf";
/// Existe si drcd dejó el mando dormido; contiene el canal en el que escucha.
const DORMIDO: &str = "mando_dormido";

/// Canal de la última sesión: donde el mando avisa al encenderse.
const CANAL: &str = "ultimo_canal";

pub type Mac = [u8; 6];

#[derive(Clone, Debug, PartialEq)]
pub struct Llamada {
    clave: [u8; 16],
    ap: Mac,
    mando: Mac,
    canal: u32,
}

// ---- AES-CCM (CCMP): 8 B de MIC, nonce de 13 B ----

struct Aes([[u8; 16]; 11], [u8; 256]);

fn doble(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

impl Aes {
    fn new(clave: &[u8; 16]) -> Self {
        // S-box: p recorre las potencias de 3 y q las de su inverso
        let mut s = [0u8; 256];
        let (mut p, mut q) = (1u8, 1u8);
        loop {
            p ^= doble(p);
            q ^= q << 1;
            q ^= q << 2;
            q ^= q << 4;
            if q & 0x80 != 0 {
                q ^= 0x09;
            }
            s[p as usize] =
                q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
            if p == 1 {
                break;
            }
        }
        s[0] = 0x63;
        let mut k = [[0u8; 16]; 11];
        k[0] = *clave;
        let mut rcon = 1u8;
        for r in 1..11 {
            let a = k[r - 1];
            let mut t = [s[a[13] as usize] ^ rcon, s[a[14] as usize], s[a[15] as usize], s[a[12] as usize]];
            rcon = doble(rcon);
            for i in 0..16 {
                t[i % 4] ^= a[i];
                k[r][i] = t[i % 4];
            }
        }
        Self(k, s)
    }

    fn cifrar(&self, mut b: [u8; 16]) -> [u8; 16] {
        for i in 0..16 {
            b[i] ^= self.0[0][i];
        }
        for r in 1..11 {
            let mut c = [0u8; 16];
            for i in 0..16 {
                c[i] = self.1[b[(i + 4 * (i % 4)) % 16] as usize]; // SubBytes + ShiftRows
            }
            if r < 10 {
                for col in c.chunks_exact_mut(4) {
                    let a = [col[0], col[1], col[2], col[3]];
                    let t = a[0] ^ a[1] ^ a[2] ^ a[3];
                    for i in 0..4 {
                        col[i] = a[i] ^ t ^ doble(a[i] ^ a[(i + 1) % 4]);
                    }
                }
            }
            for i in 0..16 {
                b[i] = c[i] ^ self.0[r][i];
            }
        }
        b
    }
}

fn ccm(clave: &[u8; 16], nonce: &[u8; 13], aad: &[u8], claro: &[u8]) -> Vec<u8> {
    let aes = Aes::new(clave);
    let bloque = |marca: u8, n: u16| {
        let mut b = [0u8; 16];
        b[0] = marca;
        b[1..14].copy_from_slice(nonce);
        b[14..].copy_from_slice(&n.to_be_bytes());
        b
    };
    let mut mac = aes.cifrar(bloque(0x59, claro.len() as u16));
    let mut cab = (aad.len() as u16).to_be_bytes().to_vec();
    cab.extend(aad);
    for parte in cab.chunks(16).chain(claro.chunks(16)) {
        for (m, x) in mac.iter_mut().zip(parte) {
            *m ^= x;
        }
        mac = aes.cifrar(mac);
    }
    let mut out = Vec::with_capacity(claro.len() + 8);
    for (i, parte) in claro.chunks(16).enumerate() {
        let ks = aes.cifrar(bloque(1, i as u16 + 1));
        out.extend(parte.iter().zip(ks).map(|(x, k)| x ^ k));
    }
    let ks = aes.cifrar(bloque(1, 0));
    out.extend(mac.iter().zip(ks).take(8).map(|(m, k)| m ^ k));
    out
}

fn cuerpo(ap: &Mac) -> [u8; 25] {
    let mut c = [0u8; 25];
    c[1..7].copy_from_slice(ap); // lo que compara el filtro del mando
    c[7] = 1; // CCRCDCWakeState: encender. Con 0 el mando confirma la trama pero no se enciende
    c
}

/// La misma llamada para un AP levantado: 802.3 con campo de largo, a la que mac80211 no añade SNAP. Cifra la radio.
fn trama_8023(l: &Llamada) -> Vec<u8> {
    let c = cuerpo(&l.ap);
    [&l.mando[..], &l.ap, &(c.len() as u16).to_be_bytes(), &c].concat()
}

/// QoS data FromDS protegida, con PN = 1 como la de la consola. La secuencia no entra en el MIC.
fn trama(l: &Llamada, seq: u16) -> Vec<u8> {
    let cuerpo = cuerpo(&l.ap);
    let dirs = [l.mando, l.ap, l.ap].concat();

    let mut nonce = [0u8; 13];
    nonce[0] = 7; // TID
    nonce[1..7].copy_from_slice(&l.ap);
    nonce[12] = 1; // PN
    let mut aad = vec![0x88, 0x42];
    aad.extend(&dirs);
    aad.extend([0, 0, 7, 0]);

    let mut t = vec![0x88, 0x42, 0x3c, 0x00];
    t.extend(&dirs);
    t.extend(((seq & 0xfff) << 4).to_le_bytes());
    t.extend([7, 0, 1, 0, 0, 0x20, 0, 0, 0, 0]); // QoS + cabecera CCMP
    t.extend(ccm(&l.clave, &nonce, &aad, &cuerpo));
    t
}

/// ¿Es un ACK dirigido a `ap`? `p` lleva la cabecera radiotap delante.
fn es_ack(p: &[u8], ap: &Mac) -> bool {
    if p.len() < 4 {
        return false;
    }
    let n = u16::from_le_bytes([p[2], p[3]]) as usize;
    p.get(n..n + 10).is_some_and(|d| d[0] == 0xd4 && &d[4..10] == ap)
}

// ---- Clave: configuración del mando (comando 5,0x06) y wowl.conf ----

fn crc16(d: &[u8]) -> u16 {
    d.iter().fold(0xffff, |c, b| {
        (0..8).fold(c ^ *b as u16, |c, _| if c & 1 != 0 { (c >> 1) ^ 0x8408 } else { c >> 1 })
    })
}

/// Clave y MAC WoWL de la respuesta a (5,0x06), que lleva 16 B de cabecera; cada campo va seguido de su CRC16.
fn clave_de_eeprom(resp: &[u8]) -> Option<([u8; 16], Mac)> {
    let b = resp.get(16..)?;
    let campo = |o: usize, n: usize| {
        let d = b.get(o..o + n)?;
        let c = b.get(o + n..o + n + 2)?;
        (u16::from_le_bytes([c[0], c[1]]) == crc16(d)).then_some(d)
    };
    let clave: [u8; 16] = campo(0x6d, 16)?.try_into().ok()?;
    (clave != [0; 16]).then_some((clave, campo(0x7f, 6)?.try_into().ok()?))
}

fn hex<const N: usize>(t: &str) -> Option<[u8; N]> {
    let t: String = t.trim().chars().filter(|c| *c != ':').collect();
    if t.len() != 2 * N || !t.is_ascii() {
        return None;
    }
    let mut v = [0u8; N];
    for (i, x) in v.iter_mut().enumerate() {
        *x = u8::from_str_radix(&t[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(v)
}

pub fn mac_txt(m: &Mac) -> String {
    m.map(|b| format!("{b:02x}")).join(":")
}

fn conf_txt(clave: &[u8; 16], ap: &Mac, mando: &Mac) -> String {
    format!(
        "# Clave Wake-on-WLAN del GamePad vinculado; cambia con cada vinculación. La escribe drcd al conectarse el mando.\n\
         WOWL_KEY={}\nWOWL_MAC={}\nWOWL_GAMEPAD={}\n",
        clave.map(|b| format!("{b:02x}")).concat(),
        mac_txt(ap),
        mac_txt(mando)
    )
}

fn llamada(conf: &str, canal: &str, mac_ap: &str) -> Option<Llamada> {
    let m = crate::config::parse_conf_str(conf);
    let l = Llamada {
        clave: hex(m.get("WOWL_KEY")?)?,
        ap: hex(m.get("WOWL_MAC")?)?,
        mando: hex(m.get("WOWL_GAMEPAD")?)?,
        canal: canal.trim().parse().ok()?,
    };
    (hex(mac_ap) == Some(l.ap)).then_some(l) // si no, es la clave de otra vinculación
}

/// El mando que drcd dejó dormido, si sigue vinculado con la red de `mac_ap`.
pub fn pendiente(mac_ap: &str) -> Option<Llamada> {
    let d = Path::new(DIR_VINCULACION);
    llamada(&fs::read_to_string(d.join(CONF)).ok()?, &fs::read_to_string(d.join(DORMIDO)).ok()?, mac_ap)
}

/// MAC de la red y del mando vinculado con ella: la que dio el mando o, si no, la que dejó la vinculación.
pub fn pareja(mac_ap: &str) -> Option<(Mac, Mac)> {
    let d = Path::new(DIR_VINCULACION);
    let ap = hex(mac_ap)?;
    let mando = fs::read_to_string(d.join(CONF))
        .ok()
        .and_then(|t| llamada(&t, "0", mac_ap))
        .map(|l| l.mando)
        .or_else(|| hex(&fs::read_to_string(d.join("generated_netboot_info.conf")).ok()?))?;
    Some((ap, mando))
}

pub fn ultimo_canal() -> Option<u32> {
    fs::read_to_string(Path::new(DIR_VINCULACION).join(CANAL)).ok()?.trim().parse().ok()
}

pub fn anotar_canal(canal: u32) {
    let _ = fs::write(Path::new(DIR_VINCULACION).join(CANAL), format!("{canal}\n"));
}

pub fn olvidar_dormido() {
    let _ = fs::remove_file(Path::new(DIR_VINCULACION).join(DORMIDO));
}

/// Con el mando conectado: guarda su clave y borra la marca de dormido. `false` si el mando no la da.
pub fn guardar_clave(s: &DrcStreamer, mac_mando: &str, intentos: u32) -> bool {
    let d = Path::new(DIR_VINCULACION);
    let _ = fs::remove_file(d.join(DORMIDO));
    let Some(mando) = hex::<6>(mac_mando) else {
        return false;
    };
    for _ in 0..intentos {
        let Some((clave, ap)) = s.comando(5, 6, &[], 3000).as_deref().and_then(clave_de_eeprom) else {
            thread::sleep(Duration::from_secs(1));
            continue;
        };
        let nuevo = conf_txt(&clave, &ap, &mando);
        if fs::read_to_string(d.join(CONF)).is_ok_and(|t| t == nuevo) {
            return true;
        }
        let _ = fs::create_dir_all(d);
        return escribir_privado(&d.join(CONF), nuevo.as_bytes()).is_ok();
    }
    false
}

/// Apaga el mando dejando su radio a la escucha. (4,0x01) con 5 = reposo con WoWL; el 6 y su botón lo apagan del todo.
/// `conectado` dice si sigue asociado: no se quita el AP hasta que se va (o pasan 2 s).
pub fn dormir(s: &DrcStreamer, canal: u32, conectado: impl Fn() -> bool) {
    let _ = s.comando(4, 1, &[5], 4000); // puede apagarse antes de contestar
    if let Err(e) = escribir_privado(&Path::new(DIR_VINCULACION).join(DORMIDO), format!("{canal}\n").as_bytes()) {
        eprintln!("[drcd/wowl] Aviso: {e}");
    }
    let limite = Instant::now() + Duration::from_secs(2);
    while Instant::now() < limite && conectado() {
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_millis(300));
}

impl Llamada {
    pub fn canal(&self) -> u32 {
        self.canal
    }
}

// ---- Emisión desde el AP, con el Wi-Fi compartido ----

/// Existe mientras hay una estación provisional con la MAC del mando: no es él conectándose.
const LLAMANDO: &str = "/run/drcd_llamando";

/// ¿Está drcd llamando al mando? Una marca vieja (drcd muerto a medias) no cuenta.
pub fn llamando() -> bool {
    fs::metadata(LLAMANDO).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().map_or(true, |e| e < Duration::from_secs(15)))
}

struct Marca;

impl Drop for Marca {
    fn drop(&mut self) {
        let _ = fs::remove_file(LLAMANDO);
    }
}

fn en_el_ap(iface: &str) -> bool {
    salida("iw", &["dev", iface, "station", "dump"]).is_some_and(|t| t.contains("Station "))
}

/// Tramas confirmadas por el mando según `iw station get`.
fn confirmadas(st: &str) -> u32 {
    let dato = |k: &str| st.lines().find_map(|x| x.trim().strip_prefix(k)?.trim().parse::<u32>().ok()).unwrap_or(0);
    dato("tx packets:").saturating_sub(dato("tx failed:"))
}

/// Una ráfaga de llamada desde el AP `iface`, ya levantado en el canal donde escucha. `Ok(true)` = la ha confirmado.
pub fn llamar_desde_ap(iface: &str, l: &Llamada) -> Result<bool, String> {
    let ifindex: u32 = fs::read_to_string(format!("/sys/class/net/{iface}/ifindex"))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .ok_or_else(|| format!("{iface} sin ifindex"))?;
    let mut nl = crate::nl80211::Nl80211::abrir()?;
    let mut s = abrir(iface, 10)?;
    let prioridad: c_int = 256 + 7; // TID 7; SOL_SOCKET = 1, SO_PRIORITY = 12
    if unsafe { setsockopt(s.as_raw_fd(), 1, 12, (&prioridad as *const c_int).cast(), 4) } != 0 {
        return Err(format!("SO_PRIORITY en {iface}: {}", std::io::Error::last_os_error()));
    }
    let t = trama_8023(l);
    let marca = Marca;
    fs::write(LLAMANDO, "").map_err(|e| format!("{LLAMANDO}: {e}"))?;
    // Alta nueva en cada ronda: la clave vuelve a PN = 1
    let alta = nl.alta(ifindex, &l.mando, &l.clave);
    let mut n = 0;
    if alta.is_ok() {
        for _ in 0..30 {
            let _ = s.write(&t);
            thread::sleep(Duration::from_millis(4));
        }
        thread::sleep(Duration::from_millis(400)); // que salga la cola antes de la baja
        n = confirmadas(&salida("iw", &["dev", iface, "station", "get", &mac_txt(&l.mando)]).unwrap_or_default());
        eprintln!("[drcd/wowl] ({}) Llamada en el canal {}: {n} de 30 tramas confirmadas", crate::sys::t(), l.canal);
    }
    nl.baja(ifindex, &l.mando);
    thread::sleep(Duration::from_millis(300)); // quien esté leyendo la lista de estaciones aún ve la marca
    drop(marca);
    alta?;
    Ok(n > 0)
}

// `drcd --encender` se lo pide a quien tiene la red levantada (`ApGuard::wait_for_gamepad`), que es quien puede cambiarla
// de canal: solo se le puede llamar en el canal donde se durmió, pero una vez despierto busca la red en todos.
const PETICION: &str = "/run/drcd_encender";
const RESPUESTA: &str = "/run/drcd_encender.r";

const DEL_BOTON: &str = "boton";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Peticion {
    Orden, // `drcd --encender`, que espera la respuesta
    Boton,
}

/// Si la petición sigue en pie. La del botón dura más: al volver de la suspensión el servicio se reinicia y la atiende el
/// proceso nuevo, ya con la red levantada.
fn peticion_vigente(texto: &str, edad: Duration) -> Option<Peticion> {
    let (p, max) = if texto == DEL_BOTON { (Peticion::Boton, 60) } else { (Peticion::Orden, 5) };
    (edad < Duration::from_secs(max)).then_some(p)
}

/// Recoge la petición de encender el mando, si la hay. La del botón se queda hasta `olvidar_peticion`.
pub fn peticion_de_encender() -> Option<Peticion> {
    let texto = fs::read_to_string(PETICION).ok()?;
    let edad = fs::metadata(PETICION).and_then(|m| m.modified()).ok()?.elapsed().unwrap_or_default();
    let p = peticion_vigente(&texto, edad);
    if p != Some(Peticion::Boton) {
        fs::remove_file(PETICION).ok()?;
    }
    p
}

pub fn olvidar_peticion() {
    let _ = fs::remove_file(PETICION);
}

/// Lo mismo que `--encender`, sin esperar la respuesta.
pub fn pedir_por_boton() {
    if let Err(e) = fs::write(PETICION, DEL_BOTON) {
        eprintln!("[drcd/boton] {PETICION}: {e}");
    }
}

pub fn responder_encender(r: &Result<String, String>) {
    let t = match r {
        Ok(m) => format!("ok {m}"),
        Err(e) => format!("no {e}"),
    };
    let _ = fs::write(RESPUESTA, t);
}

/// `drcd --encender`: despierta al mando que drcd dejó dormido.
pub fn encender() -> Result<String, String> {
    if !crate::sys::es_root() {
        return Err("hace falta root: ejecútalo con sudo".into());
    }
    let red = fs::read_to_string("/tmp/drc_conf/generated_ap_normal.conf").unwrap_or_default();
    let m = crate::config::parse_conf_str(&red);
    let (Some(iface), Some((mac, _))) = (m.get("interface"), crate::ap::red_de_vinculacion(&red)) else {
        return Err("no hay ninguna red del GamePad levantada".into());
    };
    let info = salida("iw", &["dev", iface, "info"]).unwrap_or_default();
    if !info.contains("type AP") {
        return Err(format!("la red del GamePad no está levantada en {iface}"));
    }
    if en_el_ap(iface) && !llamando() {
        return Ok("El GamePad ya está encendido".into());
    }
    pendiente(&mac).ok_or("no consta que drcd dejara dormido el GamePad: enciéndelo con su botón POWER")?;
    let _ = fs::remove_file(RESPUESTA);
    fs::write(PETICION, "").map_err(|e| format!("{PETICION}: {e}"))?;
    let inicio = Instant::now();
    while inicio.elapsed() < Duration::from_secs(100) {
        thread::sleep(Duration::from_millis(200));
        if let Ok(r) = fs::read_to_string(RESPUESTA) {
            if let Some((bien, texto)) = r.split_once(' ') {
                let _ = fs::remove_file(RESPUESTA);
                return if bien == "ok" { Ok(texto.into()) } else { Err(texto.into()) };
            }
        }
        if inicio.elapsed() > Duration::from_secs(4) && fs::remove_file(PETICION).is_ok() {
            return Err("nadie está esperando al GamePad: abre una sesión o arranca «drcd --esperar»".into());
        }
    }
    Err("el GamePad no contesta: enciéndelo con su botón POWER".into())
}

// ---- Emisión en modo monitor ----

#[repr(C)]
struct SockaddrLl {
    familia: u16,
    protocolo: u16,
    ifindex: c_int,
    resto: [u8; 12],
}

extern "C" {
    fn socket(d: c_int, t: c_int, p: c_int) -> c_int;
    fn bind(fd: c_int, a: *const SockaddrLl, l: u32) -> c_int;
    fn setsockopt(fd: c_int, nivel: c_int, op: c_int, v: *const c_void, l: u32) -> c_int;
}

/// AF_PACKET en crudo sobre `iface`; leer espera como mucho `espera_ms`.
pub fn abrir(iface: &str, espera_ms: i64) -> Result<File, String> {
    const AF_PACKET: c_int = 17;
    const SOCK_RAW_CLOEXEC: c_int = 3 | 0o2000000;
    const ETH_P_ALL: u16 = 3;
    let err = |q: &str| format!("{q} en {iface}: {}", std::io::Error::last_os_error());
    let ifindex = fs::read_to_string(format!("/sys/class/net/{iface}/ifindex"))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .ok_or_else(|| format!("{iface} sin ifindex"))?;
    let fd = unsafe { socket(AF_PACKET, SOCK_RAW_CLOEXEC, ETH_P_ALL.to_be() as c_int) };
    if fd < 0 {
        return Err(err("socket"));
    }
    let f = unsafe { File::from_raw_fd(fd) };
    let a = SockaddrLl { familia: AF_PACKET as u16, protocolo: ETH_P_ALL.to_be(), ifindex, resto: [0; 12] };
    if unsafe { bind(fd, &a, std::mem::size_of::<SockaddrLl>() as u32) } != 0 {
        return Err(err("bind"));
    }
    let espera: [i64; 2] = [0, espera_ms * 1000]; // timeval; SOL_SOCKET = 1, SO_RCVTIMEO = 20
    if unsafe { setsockopt(fd, 1, 20, espera.as_ptr().cast(), 16) } != 0 {
        return Err(err("SO_RCVTIMEO"));
    }
    Ok(f)
}

/// Devuelve la interfaz a su tipo pase lo que pase.
pub struct Monitor<'a>(pub &'a str);

impl Drop for Monitor<'_> {
    fn drop(&mut self) {
        run_quiet("ip", &["link", "set", self.0, "down"]);
        run_quiet("iw", &["dev", self.0, "set", "type", "managed"]);
    }
}

/// Pasa `iface` a monitor en `canal` y la abre; `None` si no admite ese modo. Quien llama tiene ya un `Monitor`.
pub fn en_monitor(iface: &str, canal: u32, espera_ms: i64) -> Result<Option<File>, String> {
    run_quiet("ip", &["link", "set", iface, "down"]);
    run_quiet("iw", &["dev", iface, "set", "type", "monitor"]);
    run_quiet("iw", &["dev", iface, "set", "monitor", "control", "otherbss"]);
    run_quiet("ip", &["link", "set", iface, "up"]);
    // 803 = ARPHRD_IEEE80211_RADIOTAP. Sin monitor, la trama saldría como un paquete Ethernet cualquiera
    if fs::read_to_string(format!("/sys/class/net/{iface}/type")).map(|t| t.trim() != "803").unwrap_or(true) {
        return Ok(None);
    }
    // Pasar por otro canal: rtw89 vuelve al 1 al reiniciar la interfaz y no aplica el que cree tener ya
    let otro = if canal == 36 { "40" } else { "36" };
    run_quiet("iw", &["dev", iface, "set", "channel", otro]);
    run_quiet("iw", &["dev", iface, "set", "channel", &canal.to_string()]);
    abrir(iface, espera_ms).map(Some)
}

/// Emite la ráfaga hasta que el mando la confirma. `Ok(false)` = no contesta (no estaba escuchando).
/// `iface` ya tiene que estar fuera de NetworkManager.
pub fn despertar(iface: &str, l: &Llamada, corriendo: &AtomicBool) -> Result<bool, String> {
    let _mon = Monitor(iface);
    let mut s = en_monitor(iface, l.canal, 10)?.ok_or_else(|| format!("{iface} no admite el modo monitor"))?;
    eprintln!("[drcd/wowl] ({}) Emitiendo la trama en el canal {}", crate::sys::t(), l.canal);

    let limite = Instant::now() + Duration::from_secs(5);
    let mut fin = limite;
    let mut confirmada = false;
    let mut buf = [0u8; 4096];
    let mut seq = 0u16;
    while Instant::now() < fin && corriendo.load(Ordering::Relaxed) {
        let mut p = vec![0, 0, 8, 0, 0, 0, 0, 0]; // radiotap vacío: la tasa la pone el driver
        p.extend(trama(l, seq));
        for _ in 0..16 {
            let _ = s.write(&p); // ENOBUFS si la cola se llena: siguen las demás copias
        }
        seq += 1;
        let escucha = Instant::now() + Duration::from_millis(80);
        while Instant::now() < escucha {
            if let Ok(n) = s.read(&mut buf) {
                if !confirmada && es_ack(&buf[..n], &l.ap) {
                    confirmada = true;
                    fin = limite.min(Instant::now() + Duration::from_millis(400)); // unas cuantas más, por si acaso
                }
            }
        }
    }
    Ok(confirmada)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l() -> Llamada {
        Llamada {
            clave: std::array::from_fn(|i| i as u8),
            ap: [0x02, 0x75, 0x0c, 0, 0, 0],
            mando: [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 1],
            canal: 40,
        }
    }

    #[test]
    fn llamada_desde_el_ap() {
        let t = trama_8023(&l());
        assert_eq!((t.len(), &t[..6], &t[6..12], &t[12..14]), (39, &l().mando[..], &l().ap[..], &[0u8, 25][..]));
        assert_eq!((t[14], &t[15..21], t[21]), (0, &l().ap[..], 1));
    }

    #[test]
    fn aes_fips_197() {
        let claro = std::array::from_fn(|i| (i * 0x11) as u8);
        let c = Aes::new(&l().clave).cifrar(claro);
        assert_eq!(c, hex::<16>("69c4e0d86a7b0430d8cdb78070b4c55a").unwrap());
    }

    #[test]
    fn trama_igual_que_la_de_python() {
        // drc_wowl.trama_wake(bytes(range(16)), 02:75:0c:00:00:00, aa:bb:cc:dd:ee:01, pn=1, seq=5)
        assert_eq!(trama(&l(), 5), hex::<67>("88423c00aabbccddee0102750c00000002750c0000005000070001000020000000007e140e6f7d370850c5cee11a72729bc22ef0ce69c53fd2d93de173baf2a500e94b").unwrap());
    }

    /// Con la respuesta real del mando a `raw 5 06`: DRC_CTL_OUT=/tmp/drc_ctl.out cargo test -- --ignored
    #[test]
    #[ignore]
    fn clave_de_una_respuesta_real() {
        let t = fs::read_to_string(std::env::var("DRC_CTL_OUT").unwrap()).unwrap();
        let r = t.lines().rfind(|l| l.starts_with("raw ok") && l.len() > 2000).unwrap();
        let b: Vec<u8> = r.split(' ').skip(2).map(|x| u8::from_str_radix(x, 16).unwrap()).collect();
        assert!(clave_de_eeprom(&b).is_some());
    }

    #[test]
    fn ack_solo_si_va_al_ap() {
        let mut p = vec![0, 0, 8, 0, 0, 0, 0, 0, 0xd4, 0, 0, 0];
        p.extend(l().ap);
        assert!(es_ack(&p, &l().ap) && !es_ack(&p, &l().mando));
        assert!(!es_ack(&p[..12], &l().ap) && !es_ack(&[], &l().ap));
    }

    #[test]
    fn clave_de_la_eeprom_con_crc() {
        let mut r = vec![0u8; 16 + 0x300];
        for (o, d) in [(0x6d, &l().clave[..]), (0x7f, &l().ap[..])] {
            r[16 + o..16 + o + d.len()].copy_from_slice(d);
            r[16 + o + d.len()..18 + o + d.len()].copy_from_slice(&crc16(d).to_le_bytes());
        }
        assert_eq!(clave_de_eeprom(&r), Some((l().clave, l().ap)));
        r[16 + 0x6d] ^= 1;
        assert_eq!(clave_de_eeprom(&r), None);
        assert_eq!(clave_de_eeprom(&[0; 20]), None);
    }

    #[test]
    fn conf_ida_y_vuelta_y_solo_para_su_red() {
        let t = conf_txt(&l().clave, &l().ap, &l().mando);
        assert_eq!(llamada(&t, "40\n", "02:75:0C:00:00:00"), Some(l()));
        assert_eq!(llamada(&t, "40", "d8:3a:dd:56:c5:00"), None);
        assert_eq!(llamada(&t, "", "02:75:0c:00:00:00"), None);
    }

    #[test]
    fn caducidad_de_las_peticiones() {
        use super::{peticion_vigente as v, Peticion};
        let s = std::time::Duration::from_secs;
        assert_eq!(v("", s(1)), Some(Peticion::Orden));
        assert_eq!(v("", s(6)), None);
        assert_eq!(v("boton", s(30)), Some(Peticion::Boton));
        assert_eq!(v("boton", s(61)), None);
    }

    #[test]
    fn cuenta_las_tramas_confirmadas() {
        assert_eq!(super::confirmadas("Station x\n\ttx packets:\t30\n\ttx failed:\t8\n"), 22);
        assert_eq!(super::confirmadas("\ttx packets:\t30\n\ttx failed:\t30\n"), 0);
        assert_eq!(super::confirmadas(""), 0);
    }
}
