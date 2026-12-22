//! `--esperar`: abre la sesión cuando el GamePad se enciende con su botón, y vuelve a esperar cuando termina.
//!
//! Al encenderse, el mando emite hacia la MAC de su red una ráfaga cifrada con PN = 1, o la busca con probes
//! (docs/gamepad/wowl.md). Se oyen con el adaptador en monitor, sin emitir nada. Si no admite monitor, o también da
//! Wi-Fi al equipo, se deja levantado el punto de acceso y se espera a que el mando se asocie.

use std::env;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::ap::{comprobar_interfaz, run_quiet, salida, ApConfig, ApGuard, RedPreparada, CANAL_HEREDADO, RECIEN_ELEGIDO};
use crate::wowl::{self, mac_txt, Mac, Monitor};
use crate::{boton, concurrente, control};

/// La pone en el entorno de las sesiones que abre `--esperar`.
pub const LANZADA: &str = "DRC_LANZADA_POR_ESPERA";

/// ¿Es el mando encendiéndose? `p` lleva la cabecera radiotap delante.
fn se_enciende(p: &[u8], ap: &Mac, mando: &Mac) -> bool {
    if p.len() < 4 {
        return false;
    }
    let Some(d) = p.get(u16::from_le_bytes([p[2], p[3]]) as usize..).filter(|d| d.len() >= 24) else {
        return false;
    };
    if &d[10..16] != mando {
        return false;
    }
    // Probe request: sin nombre de red o con el nuestro (buscando otra es que se vinculó con otro equipo)
    if d[0] == 0x40 {
        let ssid = match d.get(24..26) {
            Some([0, n]) => d.get(26..26 + *n as usize).unwrap_or(&[]),
            _ => &[],
        };
        return ssid.is_empty() || ssid == format!("WiiU{}", mac_txt(ap).replace(':', "")).as_bytes();
    }
    // Ráfaga: QoS data ToDS protegida, 67 B (71 si el driver entrega el FCS), con la clave recién puesta (PN = 1)
    matches!(d.len(), 67 | 71)
        && d[0] == 0x88
        && d[1] & 0x43 == 0x41
        && &d[4..10] == ap
        && [d[26], d[27], d[30], d[31], d[32], d[33]] == [1, 0, 0, 0, 0, 0]
}

fn escuchar(s: &mut File, ap: &Mac, mando: &Mac, corriendo: &AtomicBool) -> Result<bool, String> {
    let mut buf = [0u8; 4096];
    while corriendo.load(Ordering::Relaxed) {
        match s.read(&mut buf) {
            Ok(n) if se_enciende(&buf[..n], ap, mando) => return Ok(true),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(format!("se dejó de oír el adaptador: {e}")),
        }
    }
    Ok(false)
}

/// Da el mando por encendido mientras la sesión no escriba su propio estado (una vez por segundo). Quien ahorra energía
/// con el mando apagado puede congelar el audio, y la sesión lo necesita antes de llegar a escribirlo.
fn avisar_encendido() {
    use crate::uinput::{escribir_estado, ESTADO};
    let edad = std::fs::metadata(ESTADO).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if edad.map_or(true, |e| e > Duration::from_millis(1500)) {
        let _ = escribir_estado(ESTADO, "valid=1\n");
    }
}

fn dormir(t: Duration, corriendo: &AtomicBool) {
    let fin = Instant::now() + t;
    while Instant::now() < fin && corriendo.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(200));
    }
}

/// `Ok(true)` = el mando se está encendiendo; `Ok(false)` = hay que terminar.
fn esperar_encendido(cfg: &ApConfig, red: &mut Option<RedPreparada>, corriendo: &AtomicBool) -> Result<bool, String> {
    comprobar_interfaz(&cfg.iface)?;
    let (ap, mando) = wowl::pareja(&cfg.base_mac)
        .ok_or("no se sabe qué GamePad está vinculado: usa antes «drcd --vincular», o abre una sesión con él")?;
    let candidatos = concurrente::canales_candidatos(&cfg.conf);
    let plan = concurrente::sondear_plan(cfg.concurrent, &cfg.iface, &cfg.ap_iface, &candidatos)?;
    if !plan.crear_vif {
        // Se retiene entre sesiones: devolverla a NetworkManager en cada una costaría varios segundos
        red.get_or_insert_with(|| RedPreparada::dedicada(&cfg.iface));
        run_quiet("rfkill", &["unblock", "wifi"]);
        let canal = wowl::ultimo_canal().or((cfg.channel != 0).then_some(cfg.channel)).unwrap_or(36);
        let _mon = Monitor(&cfg.iface);
        if let Some(mut s) = wowl::en_monitor(&cfg.iface, canal, 200)? {
            eprintln!("[drcd/espera] Esperando a que se encienda el GamePad {} (canal {canal})", mac_txt(&mando));
            return escuchar(&mut s, &ap, &mando, corriendo);
        }
        eprintln!("[drcd/espera] {} no admite el modo monitor: se espera con la red del mando levantada", cfg.iface);
    }
    ApGuard::start(cfg, None, corriendo)?.wait_for_gamepad(corriendo)
}

/// Bucle de `--esperar`. `args` son los de la sesión que se abre.
pub fn bucle(cfg: &ApConfig, args: &[String], corriendo: &AtomicBool) -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let mut red = None;
    let mut ultimo_error = String::new();
    if let Some(b) = cfg.conf.get("DRC_BOTON_ENCENDER").map(|b| b.trim().to_string()).filter(|b| !b.is_empty()) {
        thread::Builder::new().name("drcd-boton".into()).spawn(move || boton::atender(&b)).map_err(|e| e.to_string())?;
    }
    while corriendo.load(Ordering::Relaxed) {
        if control::hay_sesion() {
            dormir(Duration::from_secs(2), corriendo);
            continue;
        }
        match esperar_encendido(cfg, &mut red, corriendo) {
            Ok(true) => ultimo_error.clear(),
            Ok(false) => break,
            Err(e) => {
                // Adaptador desenchufado, equipo recién despertado...: se sigue intentando
                if e != ultimo_error {
                    eprintln!("[drcd/espera] {e}. Se reintenta cada 5 s");
                    ultimo_error = e;
                }
                red = None;
                dormir(Duration::from_secs(5), corriendo);
                continue;
            }
        }
        eprintln!("[drcd/espera] El GamePad se está encendiendo: se abre la sesión");
        wowl::olvidar_peticion();
        wowl::olvidar_dormido(); // ya está despierto: que la sesión no intente encenderlo
        let mut c = Command::new(&exe);
        c.args(args).env(LANZADA, "1");
        for (k, v) in [("DRC_IDLE_EXIT_SECS", "30"), ("DRC_ESPERA_MANDO_SECS", "60")] {
            if env::var_os(k).is_none() {
                c.env(k, v);
            }
        }
        let canal = RECIEN_ELEGIDO.swap(0, Ordering::SeqCst);
        if canal != 0 {
            c.env(CANAL_HEREDADO, canal.to_string());
        }
        let abierta = Instant::now();
        avisar_encendido();
        let mut sesion = c.spawn().map_err(|e| format!("no se pudo abrir la sesión: {e}"))?;
        let mut avisada = false;
        let bien = loop {
            if let Ok(Some(r)) = sesion.try_wait() {
                break r.success();
            }
            if !avisada && !corriendo.load(Ordering::Relaxed) {
                avisada = true; // con systemd la señal solo llega a este proceso
                run_quiet("kill", &["-TERM", &sesion.id().to_string()]);
            }
            if abierta.elapsed() < Duration::from_secs(20) && !avisada {
                avisar_encendido();
            }
            thread::sleep(Duration::from_millis(100));
        };
        if !bien && corriendo.load(Ordering::Relaxed) {
            eprintln!("[drcd/espera] La sesión falló; se vuelve a esperar en 30 s");
            dormir(Duration::from_secs(30), corriendo);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- servicio

const UNIDAD: &str = "drcd.service";
const DIR_UNIDADES: &str = "/etc/systemd/system";
/// Copia que solo root puede cambiar: el servicio corre como root. Misma disposición que el repo, así drcd se orienta.
const DIR_COPIA: &str = "/usr/local/lib/drcd";

fn entre_comillas(a: &str) -> String {
    format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%").replace('$', "$$"))
}

fn unidad(bin: &Path, args: &[String], conf: Option<&Path>, usuario: Option<&str>) -> String {
    let mut orden = vec![entre_comillas(&bin.join("drcd").to_string_lossy()), "--esperar".into()];
    orden.extend(args.iter().map(|a| entre_comillas(a)));
    let mut montaje = String::new();
    if let Some(c) = conf {
        orden.extend(["--conf".into(), entre_comillas(&c.to_string_lossy())]);
        montaje = format!("RequiresMountsFor={}\n", entre_comillas(&c.to_string_lossy()));
    }
    let usuario = usuario.map(|u| format!("Environment=DRC_DESKTOP_USER={u}\n")).unwrap_or_default();
    format!(
        "# Lo escribe `drcd --instalar-servicio`. Se quita con `drcd --quitar-servicio`.\n\
         [Unit]\nDescription=Abre la sesión del Wii U GamePad al encenderlo\nAfter=NetworkManager.service\n{montaje}\n\
         [Service]\n{usuario}Environment=DRC_HOSTAPD={}\nExecStart={}\n\
         # Solo a drcd: él cierra la sesión y apaga el mando antes de parar el punto de acceso\n\
         KillMode=mixed\nTimeoutStopSec=40\nRestart=on-failure\nRestartSec=10\n\n\
         [Install]\nWantedBy=multi-user.target\n",
        bin.join("hostapd").display(),
        orden.join(" ")
    )
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    match Command::new("systemctl").args(args).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(format!("falló «systemctl {}»", args.join(" "))),
        Err(e) => Err(format!("no se pudo ejecutar systemctl: {e}")),
    }
}

/// Copia con permisos de root y cambio atómico: el servicio puede estar usando la anterior.
fn copiar(de: &Path, a: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = a.with_extension("nuevo");
    fs::copy(de, &tmp)
        .and_then(|_| fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)))
        .and_then(|_| fs::rename(&tmp, a))
        .map_err(|e| format!("no se pudo copiar {} a {}: {e}", de.display(), a.display()))
}

pub fn instalar(cfg: &ApConfig, args: &[String], conf: Option<&Path>) -> Result<(), String> {
    let bin: PathBuf = Path::new(DIR_COPIA).join("build_local/prefix/bin");
    fs::create_dir_all(&bin).map_err(|e| format!("no se pudo crear {}: {e}", bin.display()))?;
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let hostapd = if cfg.hostapd_bin.contains('/') {
        PathBuf::from(&cfg.hostapd_bin)
    } else {
        salida("which", &[&cfg.hostapd_bin]).map(|t| t.trim().into()).ok_or("no se encuentra hostapd")?
    };
    for (de, nombre) in [(exe, "drcd"), (hostapd, "hostapd")] {
        let a = bin.join(nombre);
        if de != a {
            copiar(&de, &a)?;
        }
    }
    let conf = conf.map(|p| p.canonicalize().unwrap_or_else(|_| p.into()));
    let usuario = env::var("DRC_DESKTOP_USER").ok().or_else(crate::usuario::quien_llamo);
    let ruta = Path::new(DIR_UNIDADES).join(UNIDAD);
    fs::write(&ruta, unidad(&bin, args, conf.as_deref(), usuario.as_deref()))
        .map_err(|e| format!("no se pudo escribir {}: {e}", ruta.display()))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIDAD])?;
    systemctl(&["restart", UNIDAD])?;
    eprintln!("[drcd/espera] Servicio en marcha: enciende el GamePad con POWER y se abrirá la sesión, también tras reiniciar.");
    eprintln!("[drcd/espera] Mensajes: journalctl -u drcd -f     Quitarlo: drcd --quitar-servicio");
    eprintln!("[drcd/espera] Usa una copia de drcd en {DIR_COPIA}: repite esta orden si lo recompilas.");
    Ok(())
}

pub fn quitar() -> Result<(), String> {
    let ruta = Path::new(DIR_UNIDADES).join(UNIDAD);
    if !ruta.exists() {
        eprintln!("[drcd/espera] El servicio no estaba instalado.");
        return Ok(());
    }
    systemctl(&["disable", "--now", UNIDAD])?;
    fs::remove_file(&ruta).map_err(|e| format!("no se pudo borrar {}: {e}", ruta.display()))?;
    systemctl(&["daemon-reload"])?;
    // Solo lo que copió `instalar`; las carpetas, si quedan vacías
    let mut d = Path::new(DIR_COPIA).join("build_local/prefix/bin");
    for f in ["drcd", "hostapd"] {
        let _ = fs::remove_file(d.join(f));
    }
    while d.starts_with(DIR_COPIA) && fs::remove_dir(&d).is_ok() {
        d.pop();
    }
    eprintln!("[drcd/espera] Servicio quitado.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const AP: Mac = [0xd8, 0x3a, 0xdd, 0x12, 0x34, 0];
    const PAD: Mac = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 1];
    const OTRO: Mac = [2, 0x11, 0x22, 0x33, 0x44, 0x55];

    fn con_radiotap(d: Vec<u8>) -> Vec<u8> {
        [vec![0, 0, 8, 0, 0, 0, 0, 0], d].concat()
    }

    fn aviso(ap: Mac, mando: Mac, fc1: u8, pn: u8, largo: usize) -> Vec<u8> {
        let mut d = [&[0x88, fc1, 0x2c, 0][..], &ap, &mando, &ap, &[0x10, 0, 7, 0, pn, 0, 0, 0x20, 0, 0, 0, 0]].concat();
        d.resize(largo, 0);
        con_radiotap(d)
    }

    fn probe(mando: Mac, ssid: &str) -> Vec<u8> {
        con_radiotap([&[0x40, 0, 0, 0][..], &[0xff; 6], &mando, &[0xff; 6], &[0, 0, 0, ssid.len() as u8], ssid.as_bytes()].concat())
    }

    #[test]
    fn reconoce_la_rafaga_con_y_sin_fcs() {
        assert!(se_enciende(&aviso(AP, PAD, 0x41, 1, 67), &AP, &PAD));
        assert!(se_enciende(&aviso(AP, PAD, 0x49, 1, 71), &AP, &PAD)); // reintento
    }

    #[test]
    fn ignora_lo_que_no_es_el_mando_encendiendose() {
        for t in [
            aviso(OTRO, PAD, 0x41, 1, 67),  // vinculado con otro equipo
            aviso(AP, OTRO, 0x41, 1, 67),   // otro mando
            aviso(AP, PAD, 0x42, 1, 67),    // en sentido contrario
            aviso(AP, PAD, 0x01, 1, 67),    // sin cifrar
            aviso(AP, PAD, 0x41, 9, 67),    // sesión en curso
            aviso(AP, PAD, 0x41, 1, 300),
            aviso(AP, PAD, 0x41, 1, 67)[..40].to_vec(),
            vec![0, 0],
            vec![0, 0, 0xff, 0xff, 0, 0, 0, 0],
        ] {
            assert!(!se_enciende(&t, &AP, &PAD));
        }
    }

    #[test]
    fn probes_del_mando_a_su_red() {
        assert!(se_enciende(&probe(PAD, ""), &AP, &PAD));
        assert!(se_enciende(&probe(PAD, "WiiUd83add123400"), &AP, &PAD));
        assert!(!se_enciende(&probe(PAD, "WiiU021122334455"), &AP, &PAD));
        assert!(!se_enciende(&probe(OTRO, ""), &AP, &PAD));
    }

    #[test]
    fn unidad_de_systemd() {
        let u = unidad(Path::new("/b"), &["--escritorio".into(), "mirror".into()], Some(Path::new("/a b/100%.conf")), Some("ana"));
        assert!(u.contains("\nExecStart=\"/b/drcd\" --esperar \"--escritorio\" \"mirror\" --conf \"/a b/100%%.conf\"\n"));
        assert!(u.contains("\nRequiresMountsFor=\"/a b/100%%.conf\"\n") && u.contains("\nEnvironment=DRC_DESKTOP_USER=ana\n"));
        assert!(!unidad(Path::new("/b"), &[], None, None).contains("DRC_DESKTOP_USER"));
    }
}
