use std::ffi::{c_int, c_ulong};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;

use crate::ffi::DrcInputC;

// Linux input / uinput constants (x86_64 & aarch64 identical)
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0x00;

const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;
const BTN_TOOL_PEN: u16 = 0x140;
const BTN_TOUCH: u16 = 0x14a;
const KEY_KEYBOARD: u16 = 374; // 0x176 (usado por h3ds para BTN_TV)
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const ABS_PRESSURE: u16 = 0x18;

const BUS_USB: u16 = 0x03;
const BUS_VIRTUAL: u16 = 0x06;
const INPUT_PROP_DIRECT: c_int = 0x01;

// ioctl numbers for uinput ('U' = 0x55)
const UI_DEV_CREATE: c_ulong = 0x5501;
const UI_DEV_DESTROY: c_ulong = 0x5502;
const UI_SET_EVBIT: c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: c_ulong = 0x4004_5565;
const UI_SET_ABSBIT: c_ulong = 0x4004_5567;
const UI_SET_PROPBIT: c_ulong = 0x4004_556e;

// Wii U GamePad button bitmasks (libdrc/input.h)
pub const BTN_HOME: u32 = 0x2;
pub const BTN_MINUS: u32 = 0x4;
pub const BTN_PLUS: u32 = 0x8;
pub const BTN_R: u32 = 0x10;
pub const BTN_L: u32 = 0x20;
pub const BTN_ZR: u32 = 0x40;
pub const BTN_ZL: u32 = 0x80;
pub const BTN_DOWN: u32 = 0x100;
pub const BTN_UP: u32 = 0x200;
pub const BTN_RIGHT: u32 = 0x400;
pub const BTN_LEFT: u32 = 0x800;
pub const BTN_Y: u32 = 0x1000;
pub const BTN_X: u32 = 0x2000;
pub const BTN_B: u32 = 0x4000;
pub const BTN_A: u32 = 0x8000;
pub const BTN_TV: u32 = 0x20_0000;
pub const BTN_R3: u32 = 0x40_0000;
pub const BTN_L3: u32 = 0x80_0000;

extern "C" {
    fn ioctl(fd: c_int, req: c_ulong, ...) -> c_int;
}

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputUserDev {
    name: [u8; 80],
    id: InputId,
    ff_effects_max: u32,
    absmax: [i32; 64],
    absmin: [i32; 64],
    absfuzz: [i32; 64],
    absflat: [i32; 64],
}

#[repr(C)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    type_: u16,
    code: u16,
    value: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct CanvasMapping {
    pub total_w: i32,
    pub total_h: i32,
    pub offset_x: i32,
    pub offset_y: i32,
}

impl Default for CanvasMapping {
    fn default() -> Self {
        Self {
            total_w: 854,
            total_h: 480,
            offset_x: 0,
            offset_y: 0,
        }
    }
}

pub fn resolve_canvas(mode: &str, canvas: CanvasMapping, explicit: bool) -> CanvasMapping {
    if mode == "extended" && !explicit {
        CanvasMapping {
            total_w: 2774,
            total_h: 1080,
            offset_x: 1920,
            offset_y: 0,
        }
    } else {
        canvas
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TouchCalib {
    pub x_min: f32,
    pub x_max: f32,
    pub y_min: f32,
    pub y_max: f32,
}

impl Default for TouchCalib {
    fn default() -> Self {
        Self {
            x_min: 0.0,
            x_max: 1.0,
            y_min: 0.0,
            y_max: 1.0,
        }
    }
}

pub fn load_touch_calib() -> TouchCalib {
    let mut c = TouchCalib::default();
    if let Ok(txt) = std::fs::read_to_string("/etc/drc_touch_calib.conf") {
        for line in txt.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if let Ok(val) = v.trim().parse::<f32>() {
                    match k.trim() {
                        "x_min" => c.x_min = val,
                        "x_max" => c.x_max = val,
                        "y_min" => c.y_min = val,
                        "y_max" => c.y_max = val,
                        _ => {}
                    }
                }
            }
        }
    }
    c
}

pub fn map_stick(v: f32) -> i32 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i32
}

pub fn map_touch_extended(ts_x: f32, ts_y: f32, calib: TouchCalib, canvas: CanvasMapping) -> (i32, i32) {
    let nx = ((ts_x - calib.x_min) / (calib.x_max - calib.x_min)).clamp(0.0, 1.0);
    let ny = ((ts_y - calib.y_min) / (calib.y_max - calib.y_min)).clamp(0.0, 1.0);
    let lx = (nx * 853.0).round().clamp(0.0, 853.0) as i32;
    let ly = (ny * 479.0).round().clamp(0.0, 479.0) as i32;
    let max_x = (canvas.offset_x + 853).min(canvas.total_w - 1);
    let max_y = (canvas.offset_y + 479).min(canvas.total_h - 1);
    (
        (lx + canvas.offset_x).clamp(canvas.offset_x, max_x),
        (ly + canvas.offset_y).clamp(canvas.offset_y, max_y),
    )
}

fn emit(file: &mut File, type_: u16, code: u16, value: i32) {
    let ev = InputEvent {
        tv_sec: 0,
        tv_usec: 0,
        type_,
        code,
        value,
    };
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&ev as *const InputEvent) as *const u8,
            std::mem::size_of::<InputEvent>(),
        )
    };
    let _ = file.write_all(bytes);
}

fn write_uinput_dev(file: &mut File, dev: &UinputUserDev) -> std::io::Result<()> {
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (dev as *const UinputUserDev) as *const u8,
            std::mem::size_of::<UinputUserDev>(),
        )
    };
    file.write_all(bytes)
}

pub struct UinputGamepad {
    file: Option<File>,
    prev_buttons: u32,
}

impl UinputGamepad {
    pub fn open() -> Self {
        let mut f = match OpenOptions::new().write(true).open("/dev/uinput") {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[drcd/uinput] No se pudo abrir /dev/uinput para gamepad: {e}");
                return Self {
                    file: None,
                    prev_buttons: 0,
                };
            }
        };
        let fd = f.as_raw_fd();
        unsafe {
            ioctl(fd, UI_SET_EVBIT, EV_KEY as c_int);
            ioctl(fd, UI_SET_EVBIT, EV_ABS as c_int);
            for btn in [
                BTN_SOUTH,
                BTN_EAST,
                BTN_NORTH,
                BTN_WEST,
                BTN_TL,
                BTN_TR,
                BTN_TL2,
                BTN_TR2,
                BTN_SELECT,
                BTN_START,
                BTN_MODE,
                BTN_THUMBL,
                BTN_THUMBR,
                KEY_KEYBOARD,
                BTN_DPAD_UP,
                BTN_DPAD_DOWN,
                BTN_DPAD_LEFT,
                BTN_DPAD_RIGHT,
            ] {
                ioctl(fd, UI_SET_KEYBIT, btn as c_int);
            }
            for abs in [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y] {
                ioctl(fd, UI_SET_ABSBIT, abs as c_int);
            }
        }
        let mut dev = UinputUserDev {
            name: [0; 80],
            id: InputId {
                bustype: BUS_USB,
                vendor: 0x057e,
                product: 0x0330,
                version: 1,
            },
            ff_effects_max: 0,
            absmax: [0; 64],
            absmin: [0; 64],
            absfuzz: [0; 64],
            absflat: [0; 64],
        };
        let name = b"Wii U GamePad";
        dev.name[..name.len()].copy_from_slice(name);
        for axis in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
            dev.absmin[axis as usize] = -32767;
            dev.absmax[axis as usize] = 32767;
        }
        for trig in [ABS_Z, ABS_RZ] {
            dev.absmin[trig as usize] = 0;
            dev.absmax[trig as usize] = 255;
        }
        for hat in [ABS_HAT0X, ABS_HAT0Y] {
            dev.absmin[hat as usize] = -1;
            dev.absmax[hat as usize] = 1;
        }
        if write_uinput_dev(&mut f, &dev).is_ok() && unsafe { ioctl(fd, UI_DEV_CREATE) } == 0 {
            Self {
                file: Some(f),
                prev_buttons: 0,
            }
        } else {
            Self {
                file: None,
                prev_buttons: 0,
            }
        }
    }

    pub fn update(&mut self, inp: &DrcInputC) {
        let Some(f) = self.file.as_mut() else {
            return;
        };
        let b = inp.buttons;
        let diff = b ^ self.prev_buttons;
        if diff != 0 {
            let pairs = [
                (BTN_A, BTN_EAST),
                (BTN_B, BTN_SOUTH),
                (BTN_X, BTN_NORTH),
                (BTN_Y, BTN_WEST),
                (BTN_L, BTN_TL),
                (BTN_R, BTN_TR),
                (BTN_ZL, BTN_TL2),
                (BTN_ZR, BTN_TR2),
                (BTN_MINUS, BTN_SELECT),
                (BTN_PLUS, BTN_START),
                (BTN_HOME, BTN_MODE),
                (BTN_L3, BTN_THUMBL),
                (BTN_R3, BTN_THUMBR),
                (BTN_TV, KEY_KEYBOARD),
                (BTN_UP, BTN_DPAD_UP),
                (BTN_DOWN, BTN_DPAD_DOWN),
                (BTN_LEFT, BTN_DPAD_LEFT),
                (BTN_RIGHT, BTN_DPAD_RIGHT),
            ];
            for (mask, code) in pairs {
                if (diff & mask) != 0 {
                    emit(f, EV_KEY, code, if (b & mask) != 0 { 1 } else { 0 });
                }
            }
            if (diff & BTN_ZL) != 0 {
                emit(f, EV_ABS, ABS_Z, if (b & BTN_ZL) != 0 { 255 } else { 0 });
            }
            if (diff & BTN_ZR) != 0 {
                emit(f, EV_ABS, ABS_RZ, if (b & BTN_ZR) != 0 { 255 } else { 0 });
            }
            let hat_x = ((b & BTN_RIGHT) != 0) as i32 - ((b & BTN_LEFT) != 0) as i32;
            let hat_y = ((b & BTN_DOWN) != 0) as i32 - ((b & BTN_UP) != 0) as i32;
            emit(f, EV_ABS, ABS_HAT0X, hat_x);
            emit(f, EV_ABS, ABS_HAT0Y, hat_y);
            self.prev_buttons = b;
        }
        emit(f, EV_ABS, ABS_X, map_stick(inp.left_stick_x));
        emit(f, EV_ABS, ABS_Y, map_stick(-inp.left_stick_y));
        emit(f, EV_ABS, ABS_RX, map_stick(inp.right_stick_x));
        emit(f, EV_ABS, ABS_RY, map_stick(-inp.right_stick_y));
        emit(f, EV_SYN, SYN_REPORT, 0);
    }
}

impl Drop for UinputGamepad {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            unsafe { ioctl(f.as_raw_fd(), UI_DEV_DESTROY) };
        }
    }
}

pub struct UinputTouch {
    file: Option<File>,
    canvas: CanvasMapping,
    was_pressed: bool,
}

impl UinputTouch {
    pub fn open(canvas: CanvasMapping) -> Self {
        let mut f = match OpenOptions::new().write(true).open("/dev/uinput") {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[drcd/uinput] No se pudo abrir /dev/uinput para touch: {e}");
                return Self {
                    file: None,
                    canvas,
                    was_pressed: false,
                };
            }
        };
        let fd = f.as_raw_fd();
        unsafe {
            ioctl(fd, UI_SET_EVBIT, EV_KEY as c_int);
            ioctl(fd, UI_SET_EVBIT, EV_ABS as c_int);
            ioctl(fd, UI_SET_KEYBIT, BTN_TOUCH as c_int);
            ioctl(fd, UI_SET_ABSBIT, ABS_X as c_int);
            ioctl(fd, UI_SET_ABSBIT, ABS_Y as c_int);
            ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT);
        }
        let mut dev = UinputUserDev {
            name: [0; 80],
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0x057e,
                product: 0x0307,
                version: 1,
            },
            ff_effects_max: 0,
            absmax: [0; 64],
            absmin: [0; 64],
            absfuzz: [0; 64],
            absflat: [0; 64],
        };
        let name = b"Wii U GamePad Touchscreen";
        dev.name[..name.len()].copy_from_slice(name);
        dev.absmax[ABS_X as usize] = canvas.total_w - 1;
        dev.absmax[ABS_Y as usize] = canvas.total_h - 1;

        if write_uinput_dev(&mut f, &dev).is_ok() && unsafe { ioctl(fd, UI_DEV_CREATE) } == 0 {
            Self {
                file: Some(f),
                canvas,
                was_pressed: false,
            }
        } else {
            Self {
                file: None,
                canvas,
                was_pressed: false,
            }
        }
    }

    pub fn update(&mut self, inp: &DrcInputC, calib: TouchCalib) {
        let Some(f) = self.file.as_mut() else {
            return;
        };
        let pressed = inp.ts_pressed != 0;
        if pressed {
            let (x, y) = map_touch_extended(inp.ts_x, inp.ts_y, calib, self.canvas);
            emit(f, EV_ABS, ABS_X, x);
            emit(f, EV_ABS, ABS_Y, y);
            if !self.was_pressed {
                emit(f, EV_KEY, BTN_TOUCH, 1);
            }
            emit(f, EV_SYN, SYN_REPORT, 0);
            self.was_pressed = true;
        } else if self.was_pressed {
            emit(f, EV_KEY, BTN_TOUCH, 0);
            emit(f, EV_SYN, SYN_REPORT, 0);
            self.was_pressed = false;
        }
    }
}

impl Drop for UinputTouch {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            unsafe { ioctl(f.as_raw_fd(), UI_DEV_DESTROY) };
        }
    }
}

/// Curva de presión cuadrática del panel resistivo (equivalente a pen_pressure.h).
#[derive(Debug, Clone, Copy)]
pub struct PenConfig {
    pub kx: f64,
    pub ky: f64,
    pub kxx: f64,
    pub kyy: f64,
    pub kxy: f64,
    pub min: f64,
    pub max: f64,
    pub curve: f64,
    pub smooth: f64,
}

impl Default for PenConfig {
    fn default() -> Self {
        Self {
            kx: 0.7538,
            ky: 0.0071,
            kxx: -8.68e-5,
            kyy: 8.0e-6,
            kxy: 2.51e-5,
            min: -350.0,
            max: 20.0,
            curve: 2.0,
            smooth: 0.3,
        }
    }
}

impl PenConfig {
    pub fn from_env() -> Self {
        let mut c = Self::default();
        let env_f64 = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite());
        if let Some(v) = env_f64("DRC_PEN_PRESSURE_KX") { c.kx = v; }
        if let Some(v) = env_f64("DRC_PEN_PRESSURE_KY") { c.ky = v; }
        if let Some(v) = env_f64("DRC_PEN_PRESSURE_KXX") { c.kxx = v; }
        if let Some(v) = env_f64("DRC_PEN_PRESSURE_KYY") { c.kyy = v; }
        if let Some(v) = env_f64("DRC_PEN_PRESSURE_KXY") { c.kxy = v; }
        let lo = env_f64("DRC_PEN_PRESSURE_MIN").unwrap_or(c.min);
        let hi = env_f64("DRC_PEN_PRESSURE_MAX").unwrap_or(c.max);
        if hi > lo { c.min = lo; c.max = hi; }
        if let Some(v) = env_f64("DRC_PEN_PRESSURE_CURVE") {
            if v > 0.05 && v < 20.0 { c.curve = v; }
        }
        if let Some(v) = env_f64("DRC_PEN_PRESSURE_SMOOTH") {
            if (0.0..1.0).contains(&v) { c.smooth = v; }
        }
        c
    }
}

pub struct PenPressure {
    cfg: PenConfig,
    down: bool,
    t: f64,
}

impl PenPressure {
    pub fn new(cfg: PenConfig) -> Self {
        Self { cfg, down: false, t: 0.0 }
    }

    pub fn update(&mut self, touching: bool, raw: i32, rx: i32, ry: i32) -> i32 {
        if !touching {
            self.down = false;
            return 0;
        }
        let x = rx as f64;
        let y = ry as f64;
        let level = raw as f64
            - (self.cfg.kx * x + self.cfg.ky * y + self.cfg.kxx * x * x + self.cfg.kyy * y * y + self.cfg.kxy * x * y);
        let mut t = ((level - self.cfg.min) / (self.cfg.max - self.cfg.min)).clamp(0.0, 1.0);
        t = t.powf(self.cfg.curve);
        self.t = if self.down {
            self.cfg.smooth * self.t + (1.0 - self.cfg.smooth) * t
        } else {
            t
        };
        self.down = true;
        1 + (self.t * 1022.0).round() as i32
    }
}

pub struct UinputPen {
    file: Option<File>,
    canvas: CanvasMapping,
    pressure: PenPressure,
    was_pressed: bool,
}

impl UinputPen {
    pub fn open(canvas: CanvasMapping) -> Self {
        let mut f = match OpenOptions::new().write(true).open("/dev/uinput") {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[drcd/uinput] No se pudo abrir /dev/uinput para pen: {e}");
                return Self {
                    file: None,
                    canvas,
                    pressure: PenPressure::new(PenConfig::from_env()),
                    was_pressed: false,
                };
            }
        };
        let fd = f.as_raw_fd();
        unsafe {
            ioctl(fd, UI_SET_EVBIT, EV_KEY as c_int);
            ioctl(fd, UI_SET_EVBIT, EV_ABS as c_int);
            ioctl(fd, UI_SET_KEYBIT, BTN_TOOL_PEN as c_int);
            ioctl(fd, UI_SET_KEYBIT, BTN_TOUCH as c_int);
            ioctl(fd, UI_SET_ABSBIT, ABS_X as c_int);
            ioctl(fd, UI_SET_ABSBIT, ABS_Y as c_int);
            ioctl(fd, UI_SET_ABSBIT, ABS_PRESSURE as c_int);
            ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT);
        }
        let mut dev = UinputUserDev {
            name: [0; 80],
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0x057e,
                product: 0x0308,
                version: 1,
            },
            ff_effects_max: 0,
            absmax: [0; 64],
            absmin: [0; 64],
            absfuzz: [0; 64],
            absflat: [0; 64],
        };
        let name = b"Wii U GamePad Pen";
        dev.name[..name.len()].copy_from_slice(name);
        dev.absmax[ABS_X as usize] = canvas.total_w - 1;
        dev.absmax[ABS_Y as usize] = canvas.total_h - 1;
        dev.absmax[ABS_PRESSURE as usize] = 1023;

        if write_uinput_dev(&mut f, &dev).is_ok() && unsafe { ioctl(fd, UI_DEV_CREATE) } == 0 {
            Self {
                file: Some(f),
                canvas,
                pressure: PenPressure::new(PenConfig::from_env()),
                was_pressed: false,
            }
        } else {
            Self {
                file: None,
                canvas,
                pressure: PenPressure::new(PenConfig::from_env()),
                was_pressed: false,
            }
        }
    }

    pub fn update(&mut self, inp: &DrcInputC, calib: TouchCalib) {
        let Some(f) = self.file.as_mut() else {
            return;
        };
        let pressed = inp.ts_pressed != 0;
        let p = self.pressure.update(pressed, inp.ts_pressure as i32, inp.ts_raw_x, inp.ts_raw_y);
        if p > 0 {
            let (x, y) = map_touch_extended(inp.ts_x, inp.ts_y, calib, self.canvas);
            emit(f, EV_ABS, ABS_X, x);
            emit(f, EV_ABS, ABS_Y, y);
            emit(f, EV_ABS, ABS_PRESSURE, p);
            if !self.was_pressed {
                emit(f, EV_KEY, BTN_TOOL_PEN, 1);
                emit(f, EV_KEY, BTN_TOUCH, 1);
            }
            emit(f, EV_SYN, SYN_REPORT, 0);
            self.was_pressed = true;
        } else if self.was_pressed {
            emit(f, EV_ABS, ABS_PRESSURE, 0);
            emit(f, EV_KEY, BTN_TOUCH, 0);
            emit(f, EV_KEY, BTN_TOOL_PEN, 0);
            emit(f, EV_SYN, SYN_REPORT, 0);
            self.was_pressed = false;
        }
    }
}

impl Drop for UinputPen {
    fn drop(&mut self) {
        if let Some(f) = self.file.take() {
            unsafe { ioctl(f.as_raw_fd(), UI_DEV_DESTROY) };
        }
    }
}

pub fn write_status_file(inp: &DrcInputC, volume: i32) {
    let charging = (inp.power_status & 0x40) != 0;
    let ac = (inp.power_status & 0x01) != 0;
    let text = format!(
        "valid={}\nbattery={}\npower={}\ncharging={}\nac={}\nslider={}\nvolume={}\n",
        inp.valid, inp.battery_charge, inp.power_status, charging as u8, ac as u8, inp.audio_volume, volume
    );
    let _ = std::fs::write("/tmp/drc_status", text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stick_and_touch_mapping_matches_cpp() {
        assert_eq!(map_stick(1.0), 32767);
        assert_eq!(map_stick(-1.0), -32767);
        assert_eq!(map_stick(1.5), 32767);
        let c = resolve_canvas("extended", CanvasMapping::default(), false);
        assert_eq!((c.total_w, c.offset_x), (2774, 1920));
        let (x, y) = map_touch_extended(0.5, 0.5, TouchCalib::default(), c);
        assert_eq!(x, 1920 + 427);
        assert_eq!(y, 240);

        let mut pp = PenPressure::new(PenConfig::default());
        assert_eq!(pp.update(false, 1000, 2000, 2000), 0);
        let soft = pp.update(true, 1000, 2000, 2000);
        let hard = pp.update(true, 1200, 2000, 2000);
        assert!((1..=1023).contains(&soft));
        assert!(hard >= soft);
    }
}
