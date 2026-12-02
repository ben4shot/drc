use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, Ordering};

pub static RUNNING: AtomicBool = AtomicBool::new(true);

const SIGINT: c_int = 2;
const SIGTERM: c_int = 15;
const SCHED_FIFO: c_int = 1;

#[repr(C)]
struct SchedParam {
    sched_priority: c_int,
}

#[repr(C)]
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

pub fn install_signal_handlers() {
    unsafe {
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
        Ok(())
    } else {
        Err(format!(
            "sched_setaffinity({spec}) falló: {}",
            std::io::Error::last_os_error()
        ))
    }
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
