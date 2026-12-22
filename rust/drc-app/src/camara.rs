//! Cámara del GamePad: 640x480 H.264 a ~10 fps. Rehace el flujo, lo decodifica con ffmpeg y guarda fotos.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::enlace::{self, Tipo};

pub const ANCHO: usize = 640;
pub const ALTO: usize = 480;

const INICIO: [u8; 4] = [0, 0, 0, 1];
/// SPS del vídeo de la consola con el ancho cambiado a 640, y su mismo PPS: el mando no los envía.
const SPS: [u8; 10] = [0x67, 0x64, 0, 0x20, 0xac, 0x2b, 0x40, 0x50, 0x1e, 0xc8];
const PPS: [u8; 5] = [0x68, 0xee, 6, 0x0c, 0xe8];

/// Paquetes de la cámara (cabecera de 16 B) -> H.264 Annex B, cuadro a cuadro.
#[derive(Default)]
pub struct Montador {
    partes: Vec<Vec<u8>>,
    siguiente: Option<u16>,
    idr: bool,
    numero: u32,
    empezado: bool,
}

impl Montador {
    pub fn paquete(&mut self, d: &[u8]) -> Option<Vec<u8>> {
        let w = u32::from_be_bytes(d.get(..4)?.try_into().ok()?);
        if d.len() < 16 || w >> 28 != 0xf {
            return None;
        }
        let sec = (w >> 16) as u16 & 0x3ff;
        if w >> 14 & 1 == 1 {
            self.partes.clear();
            self.idr = d[8..16].contains(&0x80);
            self.siguiente = Some(sec);
        }
        if self.siguiente != Some(sec) {
            self.siguiente = None; // falta un paquete: se descarta el cuadro
            return None;
        }
        self.siguiente = Some((sec + 1) & 0x3ff);
        self.partes.push(d[16..d.len().min(16 + (w & 0x7ff) as usize)].to_vec());
        if w >> 12 & 1 == 0 {
            return None;
        }
        self.siguiente = None;
        let datos = self.partes.concat();
        if self.idr {
            self.numero = 0;
            self.empezado = true;
        } else {
            self.numero = (self.numero + 1) & 0xff;
        }
        if !self.empezado || datos.len() < 2 {
            return None;
        }
        let mut s = Vec::with_capacity(datos.len() + 64);
        if self.idr {
            s.extend([&INICIO[..], &SPS, &INICIO, &PPS].concat());
        }
        s.extend(INICIO);
        s.extend(if self.idr { 0x25b8_04ffu32 } else { 0x21e0_03ff | self.numero << 13 }.to_be_bytes());
        s.extend(&datos[..2]);
        for b in &datos[2..] {
            if *b <= 3 && s.ends_with(&[0, 0]) {
                s.push(3);
            }
            s.push(*b);
        }
        Some(s)
    }
}

#[derive(Default)]
pub struct Vista {
    /// Último cuadro, RGB; `numero` cambia con cada uno.
    pub rgb: Vec<u8>,
    pub numero: u64,
    pub fps: f32,
    pub aviso: String,
}

/// Decodifica en segundo plano lo que recibe por `cuadro`.
pub struct Decodificador {
    pub vista: Arc<Mutex<Vista>>,
    cola: SyncSender<Vec<u8>>,
    sigue: Arc<AtomicBool>,
}

impl Drop for Decodificador {
    fn drop(&mut self) {
        self.sigue.store(false, Ordering::Relaxed);
    }
}

fn ffmpeg(salida: &[&str]) -> std::io::Result<Child> {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-probesize", "32", "-analyzeduration", "0", "-f", "h264", "-i", "pipe:0"])
        .args(salida)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
}

impl Decodificador {
    pub fn nuevo() -> Self {
        let vista = Arc::new(Mutex::new(Vista::default()));
        let sigue = Arc::new(AtomicBool::new(true));
        let (cola, llegan) = sync_channel::<Vec<u8>>(30);
        let (v, s) = (Arc::clone(&vista), Arc::clone(&sigue));
        thread::spawn(move || {
            while s.load(Ordering::Relaxed) {
                let Ok(mut p) = ffmpeg(&["-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "640x480", "pipe:1"]) else {
                    v.lock().unwrap().aviso = "Falta ffmpeg: instálalo para ver la cámara".into();
                    return;
                };
                let (mut entra, mut sale) = (p.stdin.take().unwrap(), p.stdout.take().unwrap());
                let v2 = Arc::clone(&v);
                let lector = thread::spawn(move || {
                    let mut b = vec![0; ANCHO * ALTO * 3];
                    let mut ultimo: Option<Instant> = None;
                    while sale.read_exact(&mut b).is_ok() {
                        let mut v = v2.lock().unwrap();
                        v.rgb.clone_from(&b);
                        v.numero += 1;
                        if let Some(t) = ultimo {
                            let f = 1.0 / t.elapsed().as_secs_f32().max(0.001);
                            v.fps = if v.fps == 0.0 { f } else { v.fps * 0.8 + f * 0.2 };
                        }
                        ultimo = Some(Instant::now());
                    }
                });
                while s.load(Ordering::Relaxed) {
                    match llegan.recv_timeout(Duration::from_millis(300)) {
                        Ok(c) if entra.write_all(&c).is_err() => break, // ffmpeg murió: otro
                        Err(RecvTimeoutError::Disconnected) => break,
                        _ => {}
                    }
                }
                drop(entra);
                let _ = p.kill();
                let _ = p.wait();
                let _ = lector.join();
            }
        });
        Self { vista, cola, sigue }
    }

    pub fn cuadro(&self, h264: Vec<u8>) {
        let _ = self.cola.try_send(h264); // si no da abasto, se pierde el cuadro
    }
}

// ---------------------------------------------------------------- ajustes del sensor

/// Parámetro con botones − y +; `valor` None = automático o normal.
pub struct Ajuste {
    clave: &'static str,
    pub nombre: &'static str,
    rango: (i32, i32),
    paso: i32,
    inicio: i32,
    auto: bool,
    valor: Option<i32>,
}

pub fn ajustes() -> Vec<Ajuste> {
    let a = |clave, nombre, rango, paso, inicio, auto| Ajuste { clave, nombre, rango, paso, inicio, auto, valor: None };
    vec![
        a("brightness", "Brillo", (-100, 100), 10, 0, false),
        a("contrast", "Contraste", (0, 100), 10, 50, false),
        a("saturation", "Color", (0, 128), 8, 64, false),
        a("exposure", "Exposición", (0, 65535), 2000, 8000, true),
        a("gain", "Ganancia", (0, 111), 8, 32, true),
    ]
}

impl Ajuste {
    pub fn mover(&mut self, sentido: i32) -> String {
        let v = match self.valor {
            None if self.auto => self.inicio, // de automático, a un valor de partida
            v => v.unwrap_or(self.inicio) + sentido * self.paso,
        };
        self.valor = Some(v.clamp(self.rango.0, self.rango.1));
        self.orden()
    }

    pub fn restablecer(&mut self) -> String {
        self.valor = None;
        self.orden()
    }

    fn orden(&self) -> String {
        match self.valor {
            None if self.auto => format!("cam {} auto", self.clave),
            v => format!("cam {} {}", self.clave, v.unwrap_or(self.inicio)),
        }
    }

    pub fn texto(&self) -> String {
        self.valor.map_or(if self.auto { "auto" } else { "normal" }.into(), |v| v.to_string())
    }
}

// ---------------------------------------------------------------- fotos

pub fn carpeta() -> PathBuf {
    let xdg = Command::new("xdg-user-dir").arg("PICTURES").output().ok().filter(|o| o.status.success());
    let xdg = xdg.map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    let casa = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    // Sin configurar, xdg-user-dir devuelve HOME
    xdg.filter(|p| p.is_absolute() && *p != casa).unwrap_or_else(|| casa.join("Pictures"))
}

pub fn espejar(rgb: &[u8]) -> Vec<u8> {
    rgb.chunks_exact(ANCHO * 3).flat_map(|f| f.chunks_exact(3).rev().flatten().copied()).collect()
}

pub fn guardar(dir: &Path, rgb: &[u8]) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let fecha = Command::new("date").arg("+%Y%m%d-%H%M%S").output().map_err(|e| e.to_string())?;
    let base = format!("gamepad-camara-{}", String::from_utf8_lossy(&fecha.stdout).trim());
    // Dos fotos en el mismo segundo no se pisan
    let ruta = (0..100)
        .map(|n| dir.join(if n == 0 { format!("{base}.png") } else { format!("{base}-{n}.png") }))
        .find(|p| !p.exists())
        .ok_or("demasiadas fotos en un segundo")?;
    let f = fs::File::create(&ruta).map_err(|e| e.to_string())?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), ANCHO as u32, ALTO as u32);
    e.set_color(png::ColorType::Rgb);
    e.write_header().and_then(|mut w| w.write_image_data(rgb)).map_err(|e| e.to_string())?;
    Ok(ruta)
}

/// Las fotos de la cámara, de la más nueva a la más antigua.
pub fn fotos(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.retain(|p| {
        let n = p.file_name().unwrap_or_default().to_string_lossy();
        n.starts_with("gamepad-camara-") && n.ends_with(".png")
    });
    v.sort();
    v.reverse();
    v
}

/// (ancho, alto, RGB) de una foto.
pub fn abrir(ruta: &Path) -> Option<(usize, usize, Vec<u8>)> {
    let mut d = png::Decoder::new(std::io::BufReader::new(fs::File::open(ruta).ok()?));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut l = d.read_info().ok()?;
    let mut b = vec![0; l.output_buffer_size()];
    let i = l.next_frame(&mut b).ok()?;
    b.truncate(i.buffer_size());
    let rgb = match i.color_type {
        png::ColorType::Rgb => b,
        png::ColorType::Rgba => b.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect(),
        png::ColorType::Grayscale => b.iter().flat_map(|g| [*g; 3]).collect(),
        _ => return None,
    };
    Some((i.width as usize, i.height as usize, rgb))
}

// ---------------------------------------------------------------- cámara web

/// `drc-app camara --v4l2 /dev/videoN`: la cámara del mando como cámara web, en un dispositivo v4l2loopback ya creado.
pub fn a_v4l2(dispositivo: &str) -> Result<(), String> {
    // Solo un loopback: en una Raspberry Pi, /dev/video10-31 son el códec
    let nombre = Path::new(dispositivo).file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !Path::new("/sys/devices/virtual/video4linux").join(&nombre).exists() {
        return Err(format!("{dispositivo} no es un dispositivo v4l2loopback (crea uno con: sudo modprobe v4l2loopback)"));
    }
    let mut p = ffmpeg(&["-pix_fmt", "yuv420p", "-f", "v4l2", dispositivo]).map_err(|e| format!("ffmpeg: {e}"))?;
    let mut entra = p.stdin.take().unwrap();
    // Ctrl+C llega también a ffmpeg: al terminar él, se apaga la cámara y se sale
    extern "C" {
        fn signal(s: i32, h: usize) -> usize;
    }
    unsafe { signal(2, 1) }; // SIGINT, SIG_IGN; después de lanzar ffmpeg, que lo heredaría
    thread::spawn(move || {
        let bien = p.wait().is_ok_and(|e| e.success() || e.code() == Some(255));
        enlace::enviar("set camera 0");
        std::process::exit(!bien as i32);
    });
    let mut m = Montador::default();
    eprintln!("Cámara del GamePad en {dispositivo}; Ctrl+C para terminar");
    enlace::paquetes(
        |t, d| {
            if let Some(c) = (t == Tipo::Camara).then(|| m.paquete(d)).flatten() {
                let _ = entra.write_all(&c);
            }
            true
        },
        |a| {
            if a.is_empty() {
                enlace::enviar("set camera 1");
            } else {
                eprintln!("{a}: esperando");
            }
            true
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paq(sec: u32, inicio: bool, fin: bool, idr: bool, d: &[u8]) -> Vec<u8> {
        let w = 0xf000_0000 | sec << 16 | (inicio as u32) << 14 | (fin as u32) << 12 | d.len() as u32;
        let mut v = w.to_be_bytes().to_vec();
        v.extend([0; 4]);
        v.extend([if idr { 0x80 } else { 0 }, 0, 0, 0, 0, 0, 0, 0]);
        v.extend(d);
        v
    }

    #[test]
    fn monta_cuadros_y_descarta_los_incompletos() {
        let mut m = Montador::default();
        assert_eq!(m.paquete(&paq(5, true, true, false, b"ab")), None); // aún sin IDR
        assert_eq!(m.paquete(&paq(1023, true, false, true, b"abc")), None);
        let c = m.paquete(&paq(0, false, true, true, &[0, 0, 1, 9])).unwrap(); // el contador da la vuelta
        assert!(c.starts_with(&[&INICIO[..], &SPS, &INICIO, &PPS, &INICIO, &[0x25, 0xb8, 4, 0xff]].concat()));
        assert!(c.ends_with(&[b'a', b'b', b'c', 0, 0, 3, 1, 9])); // con escape
        let c = m.paquete(&paq(1, true, true, false, b"xy")).unwrap();
        assert_eq!(c, [0, 0, 0, 1, 0x21, 0xe0, 0x23, 0xff, b'x', b'y']);
        m.paquete(&paq(2, true, false, false, b"xy"));
        assert_eq!(m.paquete(&paq(4, false, true, false, b"z")), None); // falta el 3
        assert_eq!(m.paquete(&[0xf0, 0, 0]), None);
    }

    /// Lo mismo que otra implementación: DRC_CAMARA_REF = fichero con <u32 LE largo><paquete>… y su .h264 al lado.
    #[test]
    #[ignore]
    fn igual_que_la_referencia() {
        let r = std::env::var("DRC_CAMARA_REF").unwrap();
        let (b, mut i, mut m, mut s) = (fs::read(&r).unwrap(), 0, Montador::default(), vec![]);
        while i < b.len() {
            let n = u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
            s.extend(m.paquete(&b[i + 4..i + 4 + n]).unwrap_or_default());
            i += 4 + n;
        }
        assert!(!s.is_empty() && s == fs::read(r + ".h264").unwrap());
    }

    #[test]
    fn ajustes_del_sensor() {
        let mut a = ajustes();
        assert_eq!(a[0].mover(1), "cam brightness 10");
        assert_eq!(a[3].mover(1), "cam exposure 8000");
        assert_eq!(a[3].mover(-1), "cam exposure 6000");
        assert_eq!(a[3].restablecer(), "cam exposure auto");
        assert_eq!(a[0].restablecer(), "cam brightness 0");
        for _ in 0..50 {
            a[4].mover(1);
        }
        assert_eq!((a[4].texto(), a[1].texto()), ("111".into(), "normal".into()));
    }

    #[test]
    fn fotos_de_ida_y_vuelta() {
        let dir = std::env::temp_dir().join(format!("drc-app-fotos-{}", std::process::id()));
        let mut rgb = vec![0; ANCHO * ALTO * 3];
        rgb[..3].copy_from_slice(&[1, 2, 3]);
        let a = guardar(&dir, &rgb).unwrap();
        let b = guardar(&dir, &espejar(&rgb)).unwrap();
        assert_ne!(a, b);
        assert_eq!(fotos(&dir).len(), 2);
        assert_eq!(abrir(&a).unwrap(), (ANCHO, ALTO, rgb));
        assert_eq!(abrir(&b).unwrap().2[ANCHO * 3 - 3..ANCHO * 3], [1, 2, 3]);
        fs::remove_dir_all(dir).unwrap();
    }
}
