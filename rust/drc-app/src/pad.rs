//! Lógica del probador: lo que dice el paquete de entrada del mando y la lista de comprobaciones.
//! Se lee del propio mando, no de los dispositivos de Linux: así vale también en su sesión aislada.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use crate::enlace;

pub const BOTONES: [(&str, u32); 19] = [
    ("A", 0x8000), ("B", 0x4000), ("X", 0x2000), ("Y", 0x1000), ("L", 0x20), ("R", 0x10), ("ZL", 0x80), ("ZR", 0x40),
    ("-", 4), ("+", 8), ("HOME", 2), ("TV", 0x20_0000), ("L3", 0x80_0000), ("R3", 0x40_0000), ("Arriba", 0x200),
    ("Abajo", 0x100), ("Izq", 0x800), ("Der", 0x400), ("POWER", 0x200_0000),
];

/// Un paquete de entrada (128 B), interpretado como en `libdrc/src/input-receiver.cpp`.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Entrada {
    pub botones: u32,
    /// Izquierdo x, y; derecho x, y. -1 a 1, con la y hacia arriba.
    pub sticks: [f32; 4],
    /// Punto tocado en 854x480 y presión en crudo.
    pub toque: Option<(f32, f32, u16)>,
    /// En g.
    pub acel: [f32; 3],
    /// En °/s.
    pub giro: [f32; 3],
}

pub fn entrada(m: &[u8]) -> Option<Entrada> {
    if m.len() != 128 {
        return None;
    }
    let le = |i: usize| u16::from_le_bytes([m[i], m[i + 1]]);
    let sticks = std::array::from_fn(|i| {
        let v = (le(6 + 2 * i) as i16).clamp(900, 3200) as f32;
        let v = (v - 2050.0) / 1150.0;
        if v.abs() < 0.1 { 0.0 } else { v }
    });
    let media = |o: usize| (0..10).map(|i| (le(o + 4 * i) & 0xfff) as f32).sum::<f32>() / 10.0;
    let presion = [37, 39, 41, 43].iter().enumerate().map(|(k, i)| ((m[*i] >> 4 & 7) as u16) << (3 * k)).sum::<u16>();
    // Calibración de fábrica: (195, 3818) -> (20, 20) y (3877, 373) -> (834, 460)
    let x = 20.0 + (media(36) - 195.0) * 814.0 / 3682.0;
    let y = 20.0 + (media(38) - 3818.0) * 440.0 / -3445.0;
    Some(Entrada {
        botones: (m[80] as u32) << 16 | (m[2] as u32) << 8 | m[3] as u32 | if m[4] & 2 != 0 { 0x200_0000 } else { 0 },
        sticks,
        toque: (presion > 0).then_some((x.clamp(0.0, 853.0), y.clamp(0.0, 479.0), presion)),
        acel: std::array::from_fn(|i| le(15 + 2 * i) as i16 as f32 / 8192.0),
        giro: std::array::from_fn(|i| (i32::from_le_bytes([0, m[21 + 3 * i], m[22 + 3 * i], m[23 + 3 * i]]) >> 8) as f32 / 115.0),
    })
}

/// Nivel 0-1 y muestras (16 kHz, mono) de un paquete del micrófono.
pub fn micro(m: &[u8]) -> Option<(f32, Vec<i16>)> {
    if m.len() < 10 || m[0] & 0xf0 != 0xd0 {
        return None;
    }
    let s: Vec<i16> = m[8..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let rms = (s.iter().map(|v| (*v as f32).powi(2)).sum::<f32>() / s.len() as f32).sqrt();
    Some((((rms - 120.0) / 2500.0).clamp(0.0, 1.0), s)) // ~120 es el ruido de fondo
}

pub fn wav(muestras: &[i16], hz: u32) -> Vec<u8> {
    let n = muestras.len() as u32 * 2;
    let mut v = b"RIFF".to_vec();
    v.extend((36 + n).to_le_bytes());
    v.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    v.extend(hz.to_le_bytes());
    v.extend((hz * 2).to_le_bytes());
    v.extend(b"\x02\0\x10\0data");
    v.extend(n.to_le_bytes());
    v.extend(muestras.iter().flat_map(|m| m.to_le_bytes()));
    v
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Marca {
    Pendiente,
    Bien,
    Fallo,
}

impl Marca {
    pub fn texto(self) -> &'static str {
        ["pendiente", "ok", "fallo"][self as usize]
    }
}

pub struct Prueba {
    pub clave: &'static str,
    pub titulo: &'static str,
    pub grupo: &'static str,
    pub marca: Marca,
    pub detalle: String,
}

/// Todo lo visto del mando desde que se abrió el probador.
pub struct Probador {
    pub ahora: Entrada,
    pub paquetes: u64,
    pub pulsados: u32,
    direcciones: BTreeSet<u8>,
    pub zonas: BTreeSet<u8>,
    pub trazo: Vec<Option<(f32, f32)>>,
    reposo: Option<[f32; 3]>,
    pub micro: f32,
    pub grabando: Option<Vec<i16>>,
    pub aviso: String,
    pub pruebas: Vec<Prueba>,
}

impl Probador {
    pub fn nuevo() -> Self {
        let p = |clave, titulo, grupo| Prueba { clave, titulo, grupo, marca: Marca::Pendiente, detalle: String::new() };
        Self {
            ahora: Entrada::default(),
            paquetes: 0,
            pulsados: 0,
            direcciones: BTreeSet::new(),
            zonas: BTreeSet::new(),
            trazo: vec![],
            reposo: None,
            micro: 0.0,
            grabando: None,
            aviso: String::new(),
            pruebas: vec![
                p("enlace", "Conexión con el mando", "Enlace"),
                p("firmware", "Versión de firmware", "Enlace"),
                p("rssi", "Señal Wi-Fi", "Enlace"),
                p("botones", "Todos los botones y la cruceta", "Entradas"),
                p("sticks", "Sticks: 4 direcciones cada uno", "Entradas"),
                p("tactil", "Pantalla táctil: las 9 zonas", "Entradas"),
                p("acel", "Acelerómetro", "Sensores"),
                p("giro", "Giroscopio", "Sensores"),
                p("micro", "Micrófono", "Audio"),
                p("altavoces", "Altavoces (lo dices tú)", "Audio"),
                p("volumen", "Volumen y deslizador", "Audio"),
                p("camara", "Cámara", "Otros"),
                p("brillo", "Brillo: lectura", "Otros"),
                p("pantalla", "Retroiluminación (lo dices tú)", "Otros"),
                p("vibracion", "Vibración (lo dices tú)", "Otros"),
                p("ir", "Barra de luces infrarrojas", "Otros"),
                p("bateria", "Batería", "Otros"),
                p("nfc", "NFC detecta una etiqueta", "Otros"),
            ],
        }
    }

    pub fn marcar(&mut self, clave: &str, bien: bool, detalle: impl Into<String>) {
        self.poner(clave, if bien { Marca::Bien } else { Marca::Fallo }, detalle.into());
    }

    fn poner(&mut self, clave: &str, marca: Marca, detalle: String) {
        if let Some(p) = self.pruebas.iter_mut().find(|p| p.clave == clave) {
            p.marca = marca;
            p.detalle = detalle;
        }
    }

    pub fn prueba(&self, clave: &str) -> &Prueba {
        self.pruebas.iter().find(|p| p.clave == clave).expect("clave de prueba")
    }

    pub fn direcciones(&self) -> usize {
        self.direcciones.len()
    }

    pub fn entrada(&mut self, e: Entrada) {
        self.paquetes += 1;
        self.pulsados |= e.botones;
        let faltan: Vec<&str> = BOTONES.iter().filter(|(_, b)| self.pulsados & b == 0).map(|(n, _)| *n).collect();
        let (m, d) = if faltan.is_empty() { (Marca::Bien, "todos".into()) } else { (Marca::Pendiente, format!("faltan: {}", faltan.join(", "))) };
        self.poner("botones", m, d);

        for (i, v) in e.sticks.iter().enumerate().filter(|(_, v)| v.abs() >= 0.8) {
            self.direcciones.insert(2 * i as u8 + (*v > 0.0) as u8);
        }
        let n = self.direcciones.len();
        self.poner("sticks", if n == 8 { Marca::Bien } else { Marca::Pendiente }, format!("{n}/8 direcciones"));

        match e.toque {
            Some((x, y, _)) => {
                self.zonas.insert((y / 160.0) as u8 * 3 + (x / 284.7) as u8);
                self.trazo.push(Some((x, y)));
            }
            None if self.trazo.last().is_some_and(Option::is_some) => self.trazo.push(None),
            None => {}
        }
        let sobran = self.trazo.len().saturating_sub(600);
        self.trazo.drain(..sobran);
        let n = self.zonas.len();
        self.poner("tactil", if n == 9 { Marca::Bien } else { Marca::Pendiente }, format!("{n}/9 zonas"));

        let r = *self.reposo.get_or_insert(e.acel);
        let cambio = (0..3).map(|i| (e.acel[i] - r[i]).abs()).fold(0.0, f32::max);
        if cambio > 0.2 && self.prueba("acel").marca != Marca::Bien {
            self.marcar("acel", true, format!("cambio de {cambio:.1} g"));
        }
        let g = e.giro.iter().fold(0.0f32, |a, v| a.max(v.abs()));
        if g > 20.0 && self.prueba("giro").marca != Marca::Bien {
            self.marcar("giro", true, format!("{g:.0} °/s"));
        }
        self.ahora = e;
    }

    pub fn sonido(&mut self, nivel: f32, muestras: &[i16]) {
        self.micro = nivel.max(self.micro * 0.85);
        if nivel > 0.05 && self.prueba("micro").marca != Marca::Bien {
            self.marcar("micro", true, format!("nivel {:.0}%", nivel * 100.0));
        }
        if let Some(g) = &mut self.grabando {
            g.extend(muestras);
        }
    }

    pub fn cuadros(&mut self, n: u64) {
        self.marcar("camara", true, format!("{n} imágenes"));
    }

    pub fn cuenta(&self, m: Marca) -> usize {
        self.pruebas.iter().filter(|p| p.marca == m).count()
    }

    pub fn informe(&self) -> String {
        let mut t = format!(
            "Informe del Wii U GamePad\n{} ok, {} con fallo, {} pendientes\n",
            self.cuenta(Marca::Bien), self.cuenta(Marca::Fallo), self.cuenta(Marca::Pendiente)
        );
        let mut grupo = "";
        for p in &self.pruebas {
            if p.grupo != grupo {
                grupo = p.grupo;
                t += &format!("\n{grupo}\n");
            }
            t += &format!("  [{}] {}{}\n", p.marca.texto(), p.titulo, if p.detalle.is_empty() { String::new() } else { format!(": {}", p.detalle) });
        }
        t
    }
}

/// Las que no necesitan a la persona: (clave, bien, detalle). `preguntar(orden, prefijo)` habla con el mando.
pub fn automaticas(estado: &HashMap<String, i64>, preguntar: impl Fn(&str, &str) -> Option<String>) -> Vec<(&'static str, bool, String)> {
    let e = |k: &str| estado.get(k).copied().unwrap_or(0);
    let mut v = vec![];
    if e("valid") == 1 {
        v.push(("enlace", true, "conectado".to_string()));
        v.push(("bateria", true, format!("valor {}{}", e("battery"), if e("charging") == 1 { ", cargando" } else { "" })));
        v.push(("volumen", true, format!("{}%, deslizador en {}", e("volume"), e("slider"))));
    } else {
        v.push(("enlace", false, "no hay ninguna sesión con el mando conectado".into()));
    }
    for (clave, orden, prefijo) in [("firmware", "get fw_version", "fw_version"), ("rssi", "get rssi", "rssi"), ("brillo", "get brightness", "brightness")] {
        let r = preguntar(orden, prefijo).and_then(|l| enlace::bytes_de(&l));
        let bien = r.as_ref().is_some_and(|b| !b.is_empty());
        v.push((clave, bien, if bien { r.unwrap().iter().map(|b| format!("{b:02x}")).collect() } else { "sin respuesta".into() }));
    }
    let r = preguntar("set sensorbar 1", "sensorbar");
    preguntar("set sensorbar 0", "sensorbar");
    v.push(("ir", r.as_ref().is_some_and(|l| l.contains(" ok")), r.map_or("sin respuesta".into(), |_| "orden aceptada".into())));
    v
}

pub fn preguntar_al_mando(orden: &str, prefijo: &str) -> Option<String> {
    enlace::preguntar(orden, prefijo, Duration::from_secs(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paquete() -> Vec<u8> {
        let mut m = vec![0u8; 128];
        for i in 0..4 {
            m[6 + 2 * i..8 + 2 * i].copy_from_slice(&2050u16.to_le_bytes());
        }
        m[19..21].copy_from_slice(&8192u16.to_le_bytes());
        m
    }

    #[test]
    fn interpreta_el_paquete() {
        let mut m = paquete();
        m[2] = 0x80;
        m[3] = 2;
        m[4] = 2;
        m[80] = 0x80;
        m[6..8].copy_from_slice(&3200u16.to_le_bytes());
        m[24..27].copy_from_slice(&[0x8d, 0xff, 0xff]); // -115
        for i in 0..10 {
            m[36 + 4 * i..38 + 4 * i].copy_from_slice(&195u16.to_le_bytes());
            m[38 + 4 * i..40 + 4 * i].copy_from_slice(&3818u16.to_le_bytes());
        }
        assert_eq!(entrada(&m).unwrap().toque, None); // sin presión no hay toque
        m[39] |= 0x20;
        let e = entrada(&m).unwrap();
        let nombres: Vec<&str> = BOTONES.iter().filter(|(_, b)| e.botones & b != 0).map(|(n, _)| *n).collect();
        assert_eq!(nombres, ["A", "HOME", "L3", "POWER"]);
        assert_eq!(e.sticks, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!((e.acel, e.giro), ([0.0, 0.0, 1.0], [0.0, -1.0, 0.0]));
        assert_eq!(e.toque, Some((20.0, 20.0, 16)));
        assert_eq!(entrada(&m[..127]), None);
    }

    #[test]
    fn se_marcan_al_usar_el_mando() {
        let mut p = Probador::nuevo();
        p.entrada(entrada(&paquete()).unwrap());
        assert_eq!(p.cuenta(Marca::Bien), 0);
        for (_, b) in BOTONES {
            p.entrada(Entrada { botones: b, ..Default::default() });
        }
        for i in 0..8 {
            let mut e = Entrada::default();
            e.sticks[i / 2] = if i % 2 == 0 { -1.0 } else { 1.0 };
            p.entrada(e);
        }
        for i in 0..9 {
            let t = (10.0 + 284.0 * (i % 3) as f32, 10.0 + 160.0 * (i / 3) as f32, 9);
            p.entrada(Entrada { toque: Some(t), giro: [0.0, 50.0, 0.0], ..Default::default() });
        }
        p.entrada(Entrada { toque: Some((853.0, 479.0, 1)), ..Default::default() });
        assert_eq!(p.zonas.len(), 9);
        for c in ["botones", "sticks", "tactil", "giro", "acel"] {
            assert_eq!(p.prueba(c).marca, Marca::Bien, "{c}");
        }
        assert!(p.informe().contains("[ok] Todos los botones"));
    }

    #[test]
    fn microfono_y_wav() {
        let mut m = vec![0xd0, 0, 0, 0, 0, 0, 0, 0];
        m.extend([1000i16.to_le_bytes(); 64].concat());
        let (n, s) = micro(&m).unwrap();
        assert!((n - 0.352).abs() < 0.001 && s.len() == 64);
        assert_eq!(micro(&m[..9]), None);
        let w = wav(&s, 16000);
        assert_eq!((w.len(), &w[36..40]), (44 + 128, &b"data"[..]));
    }

    #[test]
    fn comprobaciones_automaticas() {
        let sin = automaticas(&HashMap::new(), |_, _| None);
        assert!(sin.iter().all(|(_, bien, _)| !bien) && sin.len() == 5);
        let e = HashMap::from([("valid".to_string(), 1), ("volume".into(), 80)]);
        let con = automaticas(&e, |_, p| Some(format!("{p} ok 01")));
        assert!(con.iter().all(|(_, bien, _)| *bien) && con.len() == 7);
    }
}
