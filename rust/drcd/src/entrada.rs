//! Modo separate: el mando solo para la sesión del GamePad. Si no, el Steam del escritorio también lo abre y se queda
//! con los botones.
//!
//! En el sistema el mando pasa a ser solo de root (regla de udev) y la sesión del mando ve como /dev/input un directorio
//! propio (`usuario::orden`): una copia de los dispositivos con sus permisos, donde el mando sí es del usuario. Este
//! módulo la mantiene al día con inotify (Steam crea mandos virtuales sobre la marcha).

use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CString};
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::ap::run_quiet;
use crate::usuario::Usuario;

/// En /dev: /run está montado con nodev y ahí los nodos copiados no se pueden abrir.
const DIR: &str = "/dev/drc_input";
/// 72: tras 70-uaccess y antes de 73-seat-late.
const REGLA: &str = "/run/udev/rules.d/72-drc-gamepad-only.rules";
const DEL_MANDO: [&str; 3] = ["Wii U GamePad", "Wii U GamePad Pen", "Wii U GamePad Touchscreen"];

extern "C" {
    fn mknod(p: *const c_char, modo: u32, dev: u64) -> c_int;
    fn getxattr(p: *const c_char, n: *const c_char, v: *mut c_void, l: usize) -> isize;
    fn setxattr(p: *const c_char, n: *const c_char, v: *const c_void, l: usize, f: c_int) -> c_int;
    fn inotify_init1(f: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, p: *const c_char, m: u32) -> c_int;
}

fn reglas() -> String {
    DEL_MANDO
        .iter()
        .map(|n| {
            format!(
                "SUBSYSTEM==\"input\", KERNEL==\"event*|js*\", ATTRS{{name}}==\"{n}\", OWNER=\"root\", GROUP=\"root\", \
                 MODE=\"0600\", TAG-=\"uaccess\"\n"
            )
        })
        .collect()
}

fn es_del_mando(nodo: &str) -> bool {
    fs::read_to_string(format!("/sys/class/input/{nodo}/device/name"))
        .is_ok_and(|n| DEL_MANDO.contains(&n.trim()))
}

fn interesa(n: &str) -> bool {
    n.starts_with("event") || n.starts_with("js")
}

fn c(p: &Path) -> CString {
    CString::new(p.as_os_str().as_encoded_bytes()).unwrap_or_default()
}

/// Copia (o quita, si ya no existe) un nodo de /dev/input.
fn copiar(nodo: &str, u: &Usuario) {
    let (de, a) = (Path::new("/dev/input").join(nodo), Path::new(DIR).join(nodo));
    let Ok(m) = fs::metadata(&de) else {
        let _ = fs::remove_file(&a);
        return;
    };
    if !m.file_type().is_char_device() {
        return;
    }
    let (dc, ac) = (c(&de), c(&a));
    if fs::metadata(&a).map(|x| x.rdev()).ok() != Some(m.rdev()) {
        let _ = fs::remove_file(&a);
        if unsafe { mknod(ac.as_ptr(), 0o020600, m.rdev()) } != 0 {
            return;
        }
    }
    if es_del_mando(nodo) {
        let _ = std::os::unix::fs::chown(&a, Some(u.uid), Some(u.gid));
        return;
    }
    let _ = std::os::unix::fs::chown(&a, Some(m.uid()), Some(m.gid()));
    let _ = fs::set_permissions(&a, fs::Permissions::from_mode(m.mode() & 0o777));
    // ACL (uaccess): lo que da acceso al usuario de la sesión
    let n = c"system.posix_acl_access";
    let mut v = [0u8; 1024];
    let l = unsafe { getxattr(dc.as_ptr(), n.as_ptr(), v.as_mut_ptr().cast(), v.len()) };
    if l > 0 {
        unsafe { setxattr(ac.as_ptr(), n.as_ptr(), v.as_ptr().cast(), l as usize, 0) };
    }
}

fn copiar_todo(u: &Usuario) {
    let nombres = |d: &str| -> HashSet<String> {
        fs::read_dir(d)
            .map(|r| r.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| interesa(n)).collect())
            .unwrap_or_default()
    };
    for n in nombres("/dev/input").union(&nombres(DIR)) {
        copiar(n, u);
    }
}

/// Mientras viva, el mando es solo de la sesión del GamePad.
pub struct Aislada {
    fin: Arc<AtomicBool>,
    hilo: Option<JoinHandle<()>>,
}

impl Aislada {
    pub fn nueva(u: &Usuario) -> Result<Self, String> {
        let _ = fs::remove_dir_all(DIR);
        fs::create_dir_all(DIR).map_err(|e| format!("{DIR}: {e}"))?;
        let guarda = Self { fin: Arc::default(), hilo: None };
        fs::create_dir_all("/run/udev/rules.d")
            .and_then(|_| fs::write(REGLA, reglas()))
            .map_err(|e| format!("{REGLA}: {e}"))?;
        run_quiet("udevadm", &["control", "--reload"]);
        // O_CLOEXEC | O_NONBLOCK; IN_ATTRIB: udev pone los permisos después de crear el nodo
        let fd = unsafe { inotify_init1(0o2004000) };
        if fd < 0 {
            return Err("inotify no disponible".into());
        }
        let mut ino = unsafe { File::from_raw_fd(fd) };
        const CREADO_BORRADO_ATRIB: u32 = 0x100 | 0x200 | 0x4;
        if unsafe { inotify_add_watch(fd, c"/dev/input".as_ptr(), CREADO_BORRADO_ATRIB) } < 0 {
            return Err("no se puede vigilar /dev/input".into());
        }
        copiar_todo(u);
        let (fin, u) = (Arc::clone(&guarda.fin), u.clone());
        let hilo = thread::Builder::new()
            .name("drcd-entrada".into())
            .spawn(move || {
                let mut b = [0u8; 4096];
                while !fin.load(Ordering::Relaxed) {
                    if ino.read(&mut b).is_ok_and(|n| n > 0) {
                        copiar_todo(&u);
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { fin: Arc::clone(&guarda.fin), hilo: Some(hilo) }.sin(guarda))
    }

    /// Todo fue bien: la guarda provisional no debe deshacer nada.
    fn sin(self, provisional: Self) -> Self {
        std::mem::forget(provisional);
        self
    }

    pub fn dir(&self) -> PathBuf {
        DIR.into()
    }
}

impl Drop for Aislada {
    fn drop(&mut self) {
        self.fin.store(true, Ordering::Relaxed);
        if let Some(h) = self.hilo.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(REGLA);
        run_quiet("udevadm", &["control", "--reload"]);
        let _ = fs::remove_dir_all(DIR);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reglas_por_nombre_exacto() {
        let r = reglas();
        assert_eq!(r.lines().count(), 3);
        assert!(r.contains("ATTRS{name}==\"Wii U GamePad\", OWNER=\"root\""));
        assert!(!r.contains("IMU"));
        assert!(interesa("event12") && interesa("js0") && !interesa("mice") && !interesa("by-id"));
    }
}
