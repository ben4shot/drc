use std::ffi::{c_void, CString};
use std::fs::File;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use crate::ffi::{
    drc_bridge_push_audio, pw_capture_free, pw_capture_run, pw_capture_start, pw_capture_stop,
    DrcBridgeRaw, DrcStreamer, PwCaptureRaw,
};
use crate::sys::{set_realtime_fifo, RUNNING};

extern "C" fn on_pw_audio(samples: *const i16, count: usize, user_data: *mut c_void) {
    if samples.is_null() || count == 0 || user_data.is_null() {
        return;
    }
    let bridge = user_data as *mut DrcBridgeRaw;
    unsafe { drc_bridge_push_audio(bridge, samples, count) };
}

pub struct AudioHandle {
    pw_raw: Option<usize>, // pointer stored as usize for Send across stop
    thread: Option<thread::JoinHandle<()>>,
}

impl AudioHandle {
    /// Arranca captura nativa PipeWire dirigida a `target` (p.ej. "drc-gamepad").
    pub fn start_pipewire(
        streamer: Arc<DrcStreamer>,
        target: &str,
        rt_prio: i32,
    ) -> Result<Self, String> {
        let tgt = CString::new(target).map_err(|e| e.to_string())?;
        let bridge_ptr = streamer.raw_ptr() as *mut c_void;
        let raw = unsafe { pw_capture_start(tgt.as_ptr(), on_pw_audio, bridge_ptr) };
        if raw.is_null() {
            return Err(format!("No se pudo abrir flujo PipeWire hacia '{target}'"));
        }
        let raw_addr = raw as usize;
        let handle = thread::Builder::new()
            .name("drcd-pw-audio".into())
            .spawn(move || {
                let _keep_alive = streamer;
                if rt_prio > 0 {
                    let _ = set_realtime_fifo(rt_prio);
                }
                unsafe { pw_capture_run(raw_addr as *mut PwCaptureRaw) };
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            pw_raw: Some(raw_addr),
            thread: Some(handle),
        })
    }

    /// Respaldo clásico: leer PCM s16le 48 kHz estéreo de un descriptor de archivo (`--audio-fd`).
    pub fn start_fd(streamer: Arc<DrcStreamer>, fd: i32, rt_prio: i32) -> Result<Self, String> {
        let handle = thread::Builder::new()
            .name("drcd-fd-audio".into())
            .spawn(move || {
                if rt_prio > 0 {
                    let _ = set_realtime_fifo(rt_prio);
                }
                let mut file = unsafe { File::from_raw_fd(fd) };
                // 336 muestras (168 frames estéreo = 3,5 ms a 48 kHz), alineado con drc_stream
                let mut raw_buf = [0u8; 336 * 2];
                let mut samples = [0i16; 336];
                while RUNNING.load(Ordering::Relaxed) {
                    match file.read_exact(&mut raw_buf) {
                        Ok(()) => {
                            for (i, ch) in raw_buf.chunks_exact(2).enumerate() {
                                samples[i] = i16::from_le_bytes([ch[0], ch[1]]);
                            }
                            streamer.push_audio(&samples);
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            pw_raw: None,
            thread: Some(handle),
        })
    }

    pub fn stop(mut self) {
        if let Some(addr) = self.pw_raw.take() {
            unsafe { pw_capture_stop(addr as *mut PwCaptureRaw) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            unsafe { pw_capture_free(addr as *mut PwCaptureRaw) };
        }
    }
}
