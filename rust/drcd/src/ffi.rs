use std::ffi::{c_char, c_int, c_void, CString};
use std::ptr;

#[repr(C)]
pub struct DrcBridgeRaw {
    _private: [u8; 0],
}

#[repr(C)]
pub struct WlCaptureRaw {
    _private: [u8; 0],
}

#[repr(C)]
pub struct PwCaptureRaw {
    _private: [u8; 0],
}

#[repr(C)]
pub struct WlPointerRaw {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct DrcInputC {
    pub valid: u8,
    pub buttons: u32,
    pub left_stick_x: f32,
    pub left_stick_y: f32,
    pub right_stick_x: f32,
    pub right_stick_y: f32,
    pub ts_pressed: u8,
    pub ts_x: f32,
    pub ts_y: f32,
    pub ts_pressure: f32,
    pub ts_raw_x: i32,
    pub ts_raw_y: i32,
    pub battery_charge: u8,
    pub audio_volume: u8,
    pub power_status: u8,
    pub acc: [i32; 3],
    pub gyro: [i32; 3],
}

pub type PwAudioCb = extern "C" fn(samples: *const i16, count: usize, user_data: *mut c_void);

extern "C" {
    pub fn drc_bridge_new(bind_ip: *const c_char, dest_ip: *const c_char) -> *mut DrcBridgeRaw;
    pub fn drc_bridge_free(h: *mut DrcBridgeRaw);
    pub fn drc_bridge_start(h: *mut DrcBridgeRaw, fps: c_int) -> c_int;
    pub fn drc_bridge_stop(h: *mut DrcBridgeRaw);
    pub fn drc_bridge_shutdown_pad(h: *mut DrcBridgeRaw);
    pub fn drc_bridge_push_yuv420p(h: *mut DrcBridgeRaw, data: *const u8, len: usize);
    pub fn drc_bridge_push_audio(h: *mut DrcBridgeRaw, samples: *const i16, count: usize);
    pub fn drc_bridge_poll_input(h: *mut DrcBridgeRaw, out: *mut DrcInputC);
    pub fn drc_bridge_get_volume() -> c_int;
    pub fn drc_bridge_ctl_loop(h: *mut DrcBridgeRaw);
    pub fn drc_bridge_ctl_line(h: *mut DrcBridgeRaw, line: *const c_char);
    pub fn drc_bridge_command(
        h: *mut DrcBridgeRaw, service: c_int, method: c_int, payload: *const u8, len: usize, out: *mut u8, cap: usize,
        timeout_ms: c_int,
    ) -> c_int;
    pub fn drc_bridge_ctl_stop(h: *mut DrcBridgeRaw);

    pub fn wl_capture_open(
        output_name: *const c_char,
        use_damage: c_int,
        prefer_gpu: c_int,
    ) -> *mut WlCaptureRaw;
    pub fn wl_capture_close(c: *mut WlCaptureRaw);
    pub fn wl_capture_dead(c: *mut WlCaptureRaw) -> c_int;
    pub fn wl_capture_grab(
        c: *mut WlCaptureRaw,
        out_yuv: *mut u8,
        out_raw: *mut *const u8,
        out_w: *mut u32,
        out_h: *mut u32,
        out_stride: *mut u32,
        out_fmt: *mut u32,
        out_yinv: *mut c_int,
    ) -> c_int;

    pub fn pw_capture_start(
        target: *const c_char,
        cb: PwAudioCb,
        user_data: *mut c_void,
    ) -> *mut PwCaptureRaw;
    pub fn pw_capture_run(cap: *mut PwCaptureRaw);
    pub fn pw_capture_stop(cap: *mut PwCaptureRaw);
    pub fn pw_capture_free(cap: *mut PwCaptureRaw);

    pub fn wl_pointer_open(output_name: *const c_char) -> *mut WlPointerRaw;
    pub fn wl_pointer_update(
        p: *mut WlPointerRaw,
        pressed: c_int,
        x: u32,
        y: u32,
        extent_x: u32,
        extent_y: u32,
    );
    pub fn wl_pointer_close(p: *mut WlPointerRaw);
    pub fn wl_pointer_dead(p: *mut WlPointerRaw) -> c_int;
}

pub struct DrcStreamer {
    raw: *mut DrcBridgeRaw,
}

unsafe impl Send for DrcStreamer {}
unsafe impl Sync for DrcStreamer {}

impl DrcStreamer {
    pub fn new(bind_ip: &str, dest_ip: &str) -> Result<Self, String> {
        let b = CString::new(bind_ip).map_err(|e| e.to_string())?;
        let d = CString::new(dest_ip).map_err(|e| e.to_string())?;
        let raw = unsafe { drc_bridge_new(b.as_ptr(), d.as_ptr()) };
        if raw.is_null() {
            return Err("drc_bridge_new returned null".into());
        }
        Ok(Self { raw })
    }

    pub fn raw_ptr(&self) -> *mut DrcBridgeRaw {
        self.raw
    }

    pub fn start(&self, fps: i32) -> bool {
        unsafe { drc_bridge_start(self.raw, fps) != 0 }
    }

    pub fn stop(&self) {
        unsafe { drc_bridge_stop(self.raw) }
    }

    pub fn shutdown_pad(&self) {
        unsafe { drc_bridge_shutdown_pad(self.raw) }
    }

    pub fn push_yuv420p(&self, yuv: &[u8]) {
        unsafe { drc_bridge_push_yuv420p(self.raw, yuv.as_ptr(), yuv.len()) }
    }

    pub fn push_audio(&self, samples: &[i16]) {
        unsafe { drc_bridge_push_audio(self.raw, samples.as_ptr(), samples.len()) }
    }

    pub fn poll_input(&self) -> DrcInputC {
        let mut out = DrcInputC::default();
        unsafe { drc_bridge_poll_input(self.raw, &mut out) };
        out
    }

    pub fn volume(&self) -> i32 {
        unsafe { drc_bridge_get_volume() }
    }

    pub fn ctl_loop(&self) {
        unsafe { drc_bridge_ctl_loop(self.raw) }
    }

    /// Una orden de /tmp/drc_ctl enviada desde dentro (`set lcd_on 0`...).
    pub fn ctl_line(&self, orden: &str) {
        if let Ok(c) = CString::new(orden) {
            unsafe { drc_bridge_ctl_line(self.raw, c.as_ptr()) }
        }
    }

    /// Manda un comando al mando y espera su respuesta; `None` si falla o no contesta en `ms`.
    pub fn comando(&self, servicio: i32, metodo: i32, datos: &[u8], ms: i32) -> Option<Vec<u8>> {
        let mut out = vec![0u8; 2048];
        let n = unsafe {
            drc_bridge_command(self.raw, servicio, metodo, datos.as_ptr(), datos.len(), out.as_mut_ptr(), out.len(), ms)
        };
        out.truncate(usize::try_from(n).ok()?);
        Some(out)
    }

    pub fn ctl_stop(&self) {
        unsafe { drc_bridge_ctl_stop(self.raw) }
    }
}

impl Drop for DrcStreamer {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { drc_bridge_free(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

pub struct WlCapture {
    raw: *mut WlCaptureRaw,
}

unsafe impl Send for WlCapture {}

pub enum GrabResult<'a> {
    GpuYuv,
    ShmRaw {
        data: &'a [u8],
        w: u32,
        h: u32,
        stride: u32,
        fmt: u32,
        y_invert: bool,
    },
}

impl WlCapture {
    pub fn open(output_name: &str, use_damage: bool, prefer_gpu: bool) -> Result<Self, String> {
        let name = CString::new(output_name).map_err(|e| e.to_string())?;
        let raw = unsafe {
            wl_capture_open(
                name.as_ptr(),
                if use_damage { 1 } else { 0 },
                if prefer_gpu { 1 } else { 0 },
            )
        };
        if raw.is_null() {
            return Err(format!(
                "No se pudo abrir captura Wayland para salida '{output_name}'"
            ));
        }
        Ok(Self { raw })
    }

    /// La conexión con el compositor se cortó (p. ej. se reinició el compositor): hay que reabrir.
    pub fn is_dead(&self) -> bool {
        unsafe { wl_capture_dead(self.raw) != 0 }
    }

    pub fn grab<'a>(&'a mut self, out_yuv: &mut [u8]) -> Option<GrabResult<'a>> {
        let mut raw_ptr: *const u8 = ptr::null();
        let mut w = 0u32;
        let mut h = 0u32;
        let mut stride = 0u32;
        let mut fmt = 0u32;
        let mut yinv = 0i32;

        let rc = unsafe {
            wl_capture_grab(
                self.raw,
                out_yuv.as_mut_ptr(),
                &mut raw_ptr,
                &mut w,
                &mut h,
                &mut stride,
                &mut fmt,
                &mut yinv,
            )
        };
        match rc {
            1 => Some(GrabResult::GpuYuv),
            2 if !raw_ptr.is_null() => {
                let len = (stride as usize).saturating_mul(h as usize);
                let data = unsafe { std::slice::from_raw_parts(raw_ptr, len) };
                Some(GrabResult::ShmRaw {
                    data,
                    w,
                    h,
                    stride,
                    fmt,
                    y_invert: yinv != 0,
                })
            }
            _ => None,
        }
    }
}

impl Drop for WlCapture {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { wl_capture_close(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

pub struct WlPointer {
    raw: *mut WlPointerRaw,
}

unsafe impl Send for WlPointer {}

impl WlPointer {
    pub fn open(output_name: &str) -> Option<Self> {
        let name = CString::new(output_name).ok()?;
        let raw = unsafe { wl_pointer_open(name.as_ptr()) };
        if raw.is_null() {
            None
        } else {
            Some(Self { raw })
        }
    }

    pub fn is_dead(&self) -> bool {
        unsafe { wl_pointer_dead(self.raw) != 0 }
    }

    pub fn update(&mut self, pressed: bool, x: i32, y: i32, extent_x: u32, extent_y: u32) {
        unsafe {
            wl_pointer_update(
                self.raw,
                if pressed { 1 } else { 0 },
                x.max(0) as u32,
                y.max(0) as u32,
                extent_x,
                extent_y,
            );
        }
    }
}

impl Drop for WlPointer {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { wl_pointer_close(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}
