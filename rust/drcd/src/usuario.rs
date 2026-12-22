//! Lanzar programas como el usuario del escritorio aunque drcd corra como root.

use std::collections::HashMap;
use std::env;
use std::ffi::{c_char, c_int, c_ulong, c_void, CString};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ap::salida;
use crate::sys::{es_root, SchedParam};

extern "C" {
    fn getuid() -> u32;
    fn setgroups(n: usize, g: *const u32) -> c_int;
    fn setgid(g: u32) -> c_int;
    fn setuid(u: u32) -> c_int;
    fn setsid() -> c_int;
    fn unshare(f: c_int) -> c_int;
    fn mount(src: *const c_char, dst: *const c_char, tipo: *const c_char, f: c_ulong, d: *const c_void) -> c_int;
    fn sched_setscheduler(pid: c_int, pol: c_int, p: *const SchedParam) -> c_int;
}

/// Quien lanzó drcd con sudo (nombre) o pkexec (uid).
pub fn quien_llamo() -> Option<String> {
    ["SUDO_USER", "PKEXEC_UID"].iter().filter(|_| es_root()).find_map(|v| env::var(v).ok())
}

#[derive(Clone, Debug)]
pub struct Usuario {
    pub nombre: String,
    pub uid: u32,
    pub gid: u32,
    pub grupos: Vec<u32>,
    pub home: PathBuf,
    /// Su XDG_RUNTIME_DIR: ahí están sus sockets de Wayland, PipeWire y D-Bus.
    pub runtime: PathBuf,
    /// Hay que cambiar de usuario (drcd es root y él no).
    cambiar: bool,
}

impl Usuario {
    /// DRC_DESKTOP_USER, quien llamó a sudo o pkexec o, si no, el que ejecuta drcd.
    pub fn del_escritorio(conf: &HashMap<String, String>) -> Result<Self, String> {
        let yo = unsafe { getuid() };
        let nombre = env::var("DRC_DESKTOP_USER")
            .ok()
            .or_else(|| conf.get("DRC_DESKTOP_USER").cloned())
            .or_else(quien_llamo)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| yo.to_string());
        let linea = salida("getent", &["passwd", &nombre]).ok_or_else(|| format!("no existe el usuario «{nombre}»"))?;
        let c: Vec<&str> = linea.trim().split(':').collect();
        let (Some(nombre), Some(uid), Some(gid), Some(home)) = (
            c.first(),
            c.get(2).and_then(|v| v.parse().ok()),
            c.get(3).and_then(|v| v.parse().ok()),
            c.get(5),
        ) else {
            return Err(format!("no entiendo la ficha del usuario «{nombre}»"));
        };
        let grupos = salida("id", &["-G", nombre])
            .map(|t| t.split_whitespace().filter_map(|g| g.parse().ok()).collect())
            .unwrap_or_default();
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .filter(|_| uid == yo)
            .map(PathBuf::from)
            .unwrap_or_else(|| format!("/run/user/{uid}").into());
        Ok(Self { nombre: nombre.to_string(), uid, gid, grupos, home: home.into(), runtime, cambiar: es_root() && uid != 0 })
    }

    /// Una orden suya, en su propia sesión (un Ctrl+C en la terminal no le llega) y con prioridad normal (drcd corre en
    /// tiempo real). Con `entrada`, ve ese directorio como /dev/input y tiene su propio /dev/shm: dos Steam del mismo
    /// usuario comparten memoria con nombre fijo.
    pub fn orden(&self, prog: &str, entrada: Option<&Path>) -> Command {
        let mut c = Command::new(prog);
        if self.cambiar {
            c.env("HOME", &self.home).env("USER", &self.nombre).env("LOGNAME", &self.nombre);
            for v in ["PKEXEC_UID", "SUDO_USER", "SUDO_UID", "SUDO_GID", "SUDO_COMMAND", "SUDO_HOME"] {
                c.env_remove(v);
            }
        }
        c.env("XDG_RUNTIME_DIR", &self.runtime)
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/bus", self.runtime.display()))
            .env("PULSE_SERVER", format!("unix:{}/pulse/native", self.runtime.display()));
        let (uid, gid, grupos, cambiar) = (self.uid, self.gid, self.grupos.clone(), self.cambiar);
        let entrada = entrada
            .filter(|_| es_root())
            .map(|p| CString::new(p.as_os_str().as_encoded_bytes()).unwrap_or_default());
        // SAFETY: entre fork y exec solo hay llamadas al sistema; la memoria está reservada antes.
        unsafe {
            c.pre_exec(move || {
                let ok = |r: c_int| if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
                let _ = setsid();
                let _ = sched_setscheduler(0, 0, &SchedParam { sched_priority: 0 }); // SCHED_OTHER
                if let Some(d) = &entrada {
                    const NS_MONTAJE: c_int = 0x20000;
                    const BIND: c_ulong = 0x1000;
                    const ESCLAVO_REC: c_ulong = 0x80000 | 0x4000;
                    const NOSUID_NODEV: c_ulong = 2 | 4;
                    ok(unshare(NS_MONTAJE))?;
                    ok(mount(c"none".as_ptr(), c"/".as_ptr(), std::ptr::null(), ESCLAVO_REC, std::ptr::null()))?;
                    ok(mount(d.as_ptr(), c"/dev/input".as_ptr(), std::ptr::null(), BIND, std::ptr::null()))?;
                    ok(mount(
                        c"drc-shm".as_ptr(), c"/dev/shm".as_ptr(), c"tmpfs".as_ptr(), NOSUID_NODEV,
                        c"mode=1777".as_ptr().cast(),
                    ))?;
                }
                if cambiar {
                    ok(setgroups(grupos.len(), grupos.as_ptr()))?;
                    ok(setgid(gid))?;
                    ok(setuid(uid))?;
                }
                Ok(())
            });
        }
        c
    }

    /// `~` y `~/x` son su HOME, no el de root.
    pub fn expandir(&self, p: &str) -> PathBuf {
        match p.strip_prefix('~') {
            Some(r) => self.home.join(r.trim_start_matches('/')),
            None => p.into(),
        }
    }

    /// Le da la propiedad de algo creado como root (sin seguir enlaces).
    pub fn ceder(&self, p: &Path) {
        if self.cambiar {
            let _ = std::os::unix::fs::lchown(p, Some(self.uid), Some(self.gid));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_propio_usuario_sin_cambiar_nada() {
        let u = Usuario::del_escritorio(&HashMap::new()).unwrap();
        assert_eq!(u.uid, unsafe { getuid() });
        assert_eq!(u.expandir("~/a/b"), u.home.join("a/b"));
        assert_eq!(u.expandir("/x"), Path::new("/x"));
        let o = u.orden("sh", None).args(["-c", "echo $XDG_RUNTIME_DIR"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), u.runtime.to_str().unwrap());
    }
}
