use std::ffi::{c_int, c_ulong};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;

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
const UI_DEV_SETUP: c_ulong = 0x405c_5503;
const UI_ABS_SETUP: c_ulong = 0x401c_5504;
const INPUT_PROP_ACCELEROMETER: c_int = 0x06;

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

/// Acelerómetro y giroscopio del GamePad como un dispositivo evdev aparte (INPUT_PROP_ACCELEROMETER), igual que
/// los de DualSense o Switch Pro: h3ds lo abre y se lo da a los juegos de 3DS. Ejes de la 3DS (los de Azahar): x+ =
/// izquierda, y+ = sale de la pantalla, z+ = arriba; ABS_X/Y/Z = gravedad (plano boca arriba = 0,-1,0),
/// ABS_RX/RY/RZ = giro alrededor de esos mismos ejes. Resolución = cuentas por g y por grado/s.
/// Ajustes: DRC_IMU=0 lo apaga; DRC_ACC_PER_G (8192, medido); DRC_GYRO_PER_DPS (250);
/// DRC_IMU_SIGNS="1,1,1,1,1,1" (±1 para ax,ay,az,gx,gy,gz).
pub struct UinputImu {
    file: Option<File>,
    signs: [i32; 6],
    prev: [i32; 6],
    sesgo: SesgoGiro,
}

/// Cero del giroscopio: el del GamePad marca unos 4 °/s estando quieto y los juegos lo integran (deriva).
/// Se aprende la media de cada ventana (~0,5 s) en la que ni el giro ni la gravedad se mueven.
#[derive(Default)]
struct SesgoGiro {
    n: i32,
    min: [i32; 6],
    max: [i32; 6],
    suma: [i64; 3],
    cero: [i32; 3],
}

impl SesgoGiro {
    const VENTANA: i32 = 90; // muestras, a ~180/s
    const RUIDO_ACC: i32 = 600; // cuentas (8192 = 1 g)
    const RUIDO_GIRO: i32 = 450; // cuentas (~115 = 1 °/s)
    const MAXIMO: i32 = 1200; // más que esto no es sesgo: es un giro lento de verdad

    /// v = acelerómetro (3) y giro (3) sin corregir; devuelve el giro sin sesgo.
    fn corregir(&mut self, v: &[i32; 6]) -> [i32; 3] {
        if self.n == 0 {
            self.min = *v;
            self.max = *v;
            self.suma = [0; 3];
        }
        for i in 0..6 {
            self.min[i] = self.min[i].min(v[i]);
            self.max[i] = self.max[i].max(v[i]);
        }
        for i in 0..3 {
            self.suma[i] += v[3 + i] as i64;
        }
        self.n += 1;
        if self.n >= Self::VENTANA {
            let media = self.suma.map(|s| (s / Self::VENTANA as i64) as i32);
            let quieto = (0..6).all(|i| {
                self.max[i] - self.min[i] < if i < 3 { Self::RUIDO_ACC } else { Self::RUIDO_GIRO }
            });
            if quieto && media.iter().all(|m| m.abs() < Self::MAXIMO) {
                self.cero = media;
            }
            self.n = 0;
        }
        [v[3] - self.cero[0], v[4] - self.cero[1], v[5] - self.cero[2]]
    }
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: AbsInfo,
}

impl UinputImu {
    pub fn open() -> Self {
        let vacio = Self { file: None, signs: [1; 6], prev: [i32::MIN; 6], sesgo: SesgoGiro::default() };
        if std::env::var("DRC_IMU").map(|v| v == "0").unwrap_or(false) {
            return vacio;
        }
        let acc_g: i32 = std::env::var("DRC_ACC_PER_G").ok().and_then(|v| v.parse().ok()).unwrap_or(8192);
        let gyro_dps: i32 = std::env::var("DRC_GYRO_PER_DPS").ok().and_then(|v| v.parse().ok()).unwrap_or(115);
        // ~115 cuentas por °/s, medido contra la gravedad. El acelerómetro da positivo hacia la derecha y la 3DS lo
        // quiere hacia la izquierda; al reflejar ese eje, el giro que concuerda con la gravedad es (-x, +y, -z).
        let mut signs = [-1, 1, 1, -1, 1, -1];
        if let Ok(v) = std::env::var("DRC_IMU_SIGNS") {
            for (i, t) in v.split(',').take(6).enumerate() {
                signs[i] = if t.trim().starts_with('-') { -1 } else { 1 };
            }
        }
        let f = match OpenOptions::new().write(true).open("/dev/uinput") {
            Ok(f) => f,
            Err(e) => {
                eprintln!("[drcd/uinput] No se pudo abrir /dev/uinput para el IMU: {e}");
                return vacio;
            }
        };
        let fd = f.as_raw_fd();
        unsafe {
            ioctl(fd, UI_SET_EVBIT, EV_ABS as c_int);
            ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_ACCELEROMETER);
            for abs in [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ] {
                ioctl(fd, UI_SET_ABSBIT, abs as c_int);
            }
        }
        let mut setup = UinputSetup {
            id: InputId { bustype: BUS_USB, vendor: 0x057e, product: 0x0331, version: 1 },
            name: [0; 80],
            ff_effects_max: 0,
        };
        let name = b"Wii U GamePad IMU";
        setup.name[..name.len()].copy_from_slice(name);
        let ok = unsafe { ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup) } == 0;
        let mut ok2 = ok;
        for (code, res, lim) in [
            (ABS_X, acc_g, acc_g * 8),
            (ABS_Y, acc_g, acc_g * 8),
            (ABS_Z, acc_g, acc_g * 8),
            (ABS_RX, gyro_dps, 8_388_607),
            (ABS_RY, gyro_dps, 8_388_607),
            (ABS_RZ, gyro_dps, 8_388_607),
        ] {
            let a = UinputAbsSetup {
                code,
                absinfo: AbsInfo { value: 0, minimum: -lim, maximum: lim, fuzz: 0, flat: 0, resolution: res },
            };
            if unsafe { ioctl(fd, UI_ABS_SETUP, &a as *const UinputAbsSetup) } != 0 {
                ok2 = false;
            }
        }
        if ok2 && unsafe { ioctl(fd, UI_DEV_CREATE) } == 0 {
            eprintln!("[drcd/uinput] IMU del GamePad creado ({acc_g} por g, {gyro_dps} por grado/s)");
            Self { file: Some(f), signs, prev: [i32::MIN; 6], sesgo: SesgoGiro::default() }
        } else {
            eprintln!("[drcd/uinput] No se pudo crear el IMU del GamePad");
            vacio
        }
    }

    pub fn update(&mut self, inp: &DrcInputC) {
        let Some(f) = self.file.as_mut() else {
            return;
        };
        // El paquete trae arriba, derecha, fuera; la 3DS quiere izquierda, fuera, arriba (signos en `signs`).
        let v = [
            inp.acc[1], inp.acc[2], inp.acc[0], inp.gyro[1], inp.gyro[2], inp.gyro[0],
        ];
        let g = self.sesgo.corregir(&v);
        let v = [v[0], v[1], v[2], g[0], g[1], g[2]];
        let codes = [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ];
        let mut cambio = false;
        for i in 0..6 {
            let x = v[i] * self.signs[i];
            if x != self.prev[i] {
                emit(f, EV_ABS, codes[i], x);
                self.prev[i] = x;
                cambio = true;
            }
        }
        if cambio {
            emit(f, EV_SYN, SYN_REPORT, 0);
        }
    }
}

impl Drop for UinputImu {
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
    let _ = escribir_estado(ESTADO, &text);
}

pub const ESTADO: &str = "/tmp/drc_status";

/// Lo leen programas de otros usuarios (el panel del escritorio, drc-app). Al reescribir un fichero se conservan sus
/// permisos: si alguien lo creó cerrado seguiría así, por eso se ponen siempre.
pub fn escribir_estado(ruta: &str, texto: &str) -> std::io::Result<()> {
    let mut f = File::create(ruta)?;
    f.set_permissions(std::fs::Permissions::from_mode(0o644))?;
    f.write_all(texto.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_estado_queda_legible_aunque_ya_existiera_cerrado() {
        let r = std::env::temp_dir().join(format!("drcd_estado_{}", std::process::id()));
        std::fs::write(&r, "viejo, y mas largo que el nuevo\n").unwrap();
        std::fs::set_permissions(&r, std::fs::Permissions::from_mode(0o600)).unwrap();
        escribir_estado(r.to_str().unwrap(), "valid=1\n").unwrap();
        let modo = std::fs::metadata(&r).unwrap().permissions().mode() & 0o777;
        let texto = std::fs::read_to_string(&r).unwrap();
        let _ = std::fs::remove_file(&r);
        assert_eq!((modo, texto.as_str()), (0o644, "valid=1\n"));
    }

    #[test]
    fn sesgo_giro_quieto_y_en_movimiento() {
        let mut s = SesgoGiro::default();
        for k in 0..SesgoGiro::VENTANA {
            s.corregir(&[0, -8192, 0, 440 + k % 5, -350, 10]);
        }
        let q = s.corregir(&[0, -8192, 0, 442, -350, 10]);
        assert!(q.iter().all(|x| x.abs() <= 1), "{q:?}");
        // un giro de verdad no se aprende como cero
        for k in 0..SesgoGiro::VENTANA * 3 {
            s.corregir(&[k * 20, -8192, 0, 6000, -350, 10]);
        }
        assert_eq!(s.corregir(&[0, -8192, 0, 6442, -350, 10])[0], 6000);
    }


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
