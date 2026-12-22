use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, Ordering};

pub static RUNNING: AtomicBool = AtomicBool::new(true);

const SIGHUP: c_int = 1;
const SIGINT: c_int = 2;
const SIGTERM: c_int = 15;
const SCHED_FIFO: c_int = 1;

#[repr(C)]
pub struct SchedParam {
    pub sched_priority: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CpuSet {
    bits: [usize; 16], // 1024 CPUs on 64-bit Linux
}

extern "C" {
    fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
    fn sched_setscheduler(pid: c_int, policy: c_int, param: *const SchedParam) -> c_int;
    fn sched_setaffinity(pid: c_int, cpusetsize: usize, mask: *const CpuSet) -> c_int;
}

extern "C" fn on_signal(_sig: c_int) {
    RUNNING.store(false, Ordering::SeqCst);
}

pub fn es_root() -> bool {
    extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() == 0 }
}

/// Cierre ordenado desde dentro: la señal despierta también a quien esté bloqueado esperando un cuadro.
pub fn parar() {
    extern "C" {
        fn getpid() -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
    }
    RUNNING.store(false, Ordering::SeqCst);
    unsafe { kill(getpid(), 15) };
}

/// ¿Sigue en marcha? (un zombi ya ha terminado)
pub fn proceso_vivo(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|t| t.rsplit_once(')').is_some_and(|(_, r)| !r.trim_start().starts_with('Z')))
}

/// Segundos desde la primera llamada (al arrancar), para los mensajes: «3.2 s».
pub fn t() -> String {
    static INICIO: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    format!("{:.1} s", INICIO.get_or_init(std::time::Instant::now).elapsed().as_secs_f32())
}

pub fn install_signal_handlers() {
    unsafe {
        signal(SIGHUP, on_signal); // se cerró el terminal
        signal(SIGINT, on_signal);
        signal(SIGTERM, on_signal);
    }
}

pub fn set_realtime_fifo(prio: i32) -> Result<(), String> {
    if prio <= 0 {
        return Ok(());
    }
    let param = SchedParam {
        sched_priority: prio,
    };
    let rc = unsafe { sched_setscheduler(0, SCHED_FIFO, &param) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!(
            "sched_setscheduler(SCHED_FIFO, {prio}) falló: {}",
            std::io::Error::last_os_error()
        ))
    }
}

/// Parsea una lista tipo "4-7" o "4,5,6,7" en índices de CPU.
pub fn parse_cpu_list(spec: &str) -> Result<Vec<usize>, String> {
    let mut cpus = Vec::new();
    for part in spec.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            let start: usize = a.trim().parse().map_err(|_| format!("CPU inválida: {p}"))?;
            let end: usize = b.trim().parse().map_err(|_| format!("CPU inválida: {p}"))?;
            if start > end || end >= 1024 {
                return Err(format!("Rango de CPU inválido: {p}"));
            }
            for c in start..=end {
                cpus.push(c);
            }
        } else {
            let c: usize = p.parse().map_err(|_| format!("CPU inválida: {p}"))?;
            if c >= 1024 {
                return Err(format!("CPU fuera de rango: {p}"));
            }
            cpus.push(c);
        }
    }
    if cpus.is_empty() {
        return Err("Lista de CPUs vacía".into());
    }
    Ok(cpus)
}

pub fn set_cpu_affinity(spec: &str) -> Result<(), String> {
    let cpus = parse_cpu_list(spec)?;
    let mut set = CpuSet { bits: [0; 16] };
    let word_bits = usize::BITS as usize;
    for c in cpus {
        set.bits[c / word_bits] |= 1usize << (c % word_bits);
    }
    let rc = unsafe { sched_setaffinity(0, std::mem::size_of::<CpuSet>(), &set) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    // EINVAL = ninguna de las CPUs pedidas está encendida (p. ej. un teléfono en ahorro apaga varias
    // y las enciende ~1 s después de que el GamePad pasa a valid=1). Se reintenta en segundo plano y,
    // cuando entren, se aplica a TODOS los hilos del proceso (los de libdrc/x264 ya creados también).
    if err.raw_os_error() == Some(22) {
        let spec_hilo = spec.to_string();
        let _ = std::thread::Builder::new()
            .name("drcd-afinidad".into())
            .spawn(move || reintentar_afinidad(set, &spec_hilo));
        return Err(format!(
            "sched_setaffinity({spec}): CPUs apagadas por ahora; se reintenta en segundo plano"
        ));
    }
    Err(format!("sched_setaffinity({spec}) falló: {err}"))
}

fn reintentar_afinidad(set: CpuSet, spec: &str) {
    for _ in 0..120 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if !RUNNING.load(Ordering::SeqCst) {
            return;
        }
        let tareas = match std::fs::read_dir("/proc/self/task") {
            Ok(d) => d,
            Err(_) => return,
        };
        let mut ok = 0;
        let mut fallos = 0;
        for t in tareas.flatten() {
            let tid: c_int = match t.file_name().to_str().and_then(|n| n.parse().ok()) {
                Some(v) => v,
                None => continue,
            };
            let rc = unsafe { sched_setaffinity(tid, std::mem::size_of::<CpuSet>(), &set) };
            if rc == 0 {
                ok += 1;
            } else {
                fallos += 1;
            }
        }
        if ok > 0 && fallos == 0 {
            eprintln!("[drcd] Afinidad CPU fijada a {spec} en {ok} hilos (tras encenderse las CPUs)");
            return;
        }
    }
    eprintln!("[drcd] Aviso: las CPUs {spec} no se encendieron en 30 s; afinidad sin fijar");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cpu_ranges_and_singles() {
        assert_eq!(parse_cpu_list("4-7").unwrap(), vec![4, 5, 6, 7]);
        assert_eq!(parse_cpu_list("0, 2-3, 7").unwrap(), vec![0, 2, 3, 7]);
        assert!(parse_cpu_list("7-4").is_err());
        assert!(parse_cpu_list("").is_err());
    }
}
