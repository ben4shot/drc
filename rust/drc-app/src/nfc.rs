//! Lector y escritor NFC del GamePad: orden (5,16) del mando.
//!
//! Detección: 0x0d (empezar, plazo en ms) y 0x0e (consultar). Etiquetas NFC Forum tipo 4 (ISO-DEP): 0x0a envía un APDU y
//! 0x0b recoge la respuesta; la lectura normal del mando (0x01/0x02) no sirve con ellas.

use std::thread;
use std::time::{Duration, Instant};

use crate::enlace;

const LARGO: usize = 592;
const APP_NDEF: [u8; 7] = [0xd2, 0x76, 0, 0, 0x85, 1, 1];
const PREFIJOS: [&str; 7] = ["", "http://www.", "https://www.", "http://", "https://", "tel:", "mailto:"];

#[derive(Clone, Debug, PartialEq)]
pub enum Registro {
    Texto(String),
    Url(String),
    Datos(String, String),
    Otro(String),
}

impl Registro {
    pub fn partes(&self) -> (&str, &str) {
        match self {
            Registro::Texto(t) => ("TEXTO", t),
            Registro::Url(t) => ("URL", t),
            Registro::Datos(_, t) => ("DATOS", t),
            Registro::Otro(t) => ("OTRO", t),
        }
    }
}

// ---------------------------------------------------------------- NDEF

fn registro(tipo: u8, carga: &[u8]) -> Vec<u8> {
    let corto = carga.len() < 256;
    let mut v = vec![0xc1 | if corto { 0x10 } else { 0 }, 1];
    if corto {
        v.push(carga.len() as u8);
    } else {
        v.extend((carga.len() as u32).to_be_bytes());
    }
    v.push(tipo);
    v.extend(carga);
    v
}

pub fn ndef_texto(t: &str) -> Vec<u8> {
    registro(b'T', &[b"\x02es", t.as_bytes()].concat())
}

pub fn ndef_url(u: &str) -> Vec<u8> {
    let i = (0..PREFIJOS.len()).filter(|i| u.starts_with(PREFIJOS[*i])).max_by_key(|i| PREFIJOS[*i].len()).unwrap_or(0);
    registro(b'U', &[&[i as u8], &u.as_bytes()[PREFIJOS[i].len()..]].concat())
}

fn interpretar(tnf: u8, tipo: &[u8], c: &[u8]) -> Registro {
    let txt = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    match (tnf, tipo, c.first()) {
        (1, b"T", Some(n)) => Registro::Texto(txt(c.get(1 + (*n & 0x3f) as usize..).unwrap_or(&[]))),
        (1, b"U", Some(n)) => Registro::Url(format!("{}{}", PREFIJOS.get(*n as usize).unwrap_or(&""), txt(&c[1..]))),
        (2, ..) => Registro::Datos(txt(tipo), txt(c)),
        _ => Registro::Otro(c.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")),
    }
}

/// Registros de un mensaje NDEF; si está corrupto, los que se puedan leer.
pub fn leer_ndef(d: &[u8]) -> Vec<Registro> {
    fn uno(d: &[u8]) -> Option<(Registro, usize, bool)> {
        let f = *d.first()?;
        let lt = *d.get(1)? as usize;
        let (carga, mut i) = if f & 0x10 != 0 {
            (*d.get(2)? as usize, 3)
        } else {
            (u32::from_be_bytes(d.get(2..6)?.try_into().ok()?) as usize, 6)
        };
        let mut lid = 0;
        if f & 0x08 != 0 {
            lid = *d.get(i)? as usize;
            i += 1;
        }
        let tipo = d.get(i..i + lt)?;
        i += lt + lid;
        let fin = i.checked_add(carga)?;
        Some((interpretar(f & 7, tipo, d.get(i..fin)?), fin, f & 0x40 != 0))
    }
    let (mut v, mut i) = (vec![], 0);
    while let Some((r, n, ultimo)) = d.get(i..).and_then(uno) {
        v.push(r);
        i += n;
        if ultimo {
            break;
        }
    }
    v
}

// ---------------------------------------------------------------- mando

#[derive(Clone, Debug, PartialEq)]
pub struct Etiqueta {
    pub uid: String,
    pub solo_lectura: bool,
    pub bloqueada: bool,
}

/// «raw ok <8 B> <largo u32 BE> <carga>» -> carga.
fn carga(linea: &str) -> Option<Vec<u8>> {
    let b = enlace::bytes_de(linea)?;
    let n = u32::from_be_bytes(b.get(8..12)?.try_into().ok()?) as usize;
    Some(b[12..b.len().min(12 + n)].to_vec())
}

fn etiqueta(r: &[u8]) -> Option<Etiqueta> {
    if r.len() < 11 || r[0] != 0 {
        return None;
    }
    let uid = if r[5..8] == [0; 3] { &r[1..5] } else { &r[1..8] };
    Some(Etiqueta {
        uid: uid.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"),
        solo_lectura: r[8] != 0,
        bloqueada: r[9] != 0,
    })
}

/// Una orden al lector, ya rellenada a 592 B, y su respuesta.
type Via<'a> = &'a mut dyn FnMut(&[u8]) -> Option<Vec<u8>>;

pub fn por_drcd(p: &[u8]) -> Option<Vec<u8>> {
    let hex: Vec<String> = p.iter().map(|b| format!("{b:02x}")).collect();
    carga(&enlace::preguntar(&format!("raw 5 16 {}", hex.join(" ")), "raw ", Duration::from_secs(4))?)
}

struct Lector<'a> {
    via: Via<'a>,
    pausa: Duration,
}

impl Drop for Lector<'_> {
    fn drop(&mut self) {
        self.cmd(&[5]);
        self.cmd(&[6]);
    }
}

impl<'a> Lector<'a> {
    fn encender(via: Via<'a>, pausa: Duration) -> Self {
        let mut l = Self { via, pausa };
        l.cmd(&[0]);
        l.cmd(&[0x0c, 1]);
        l
    }

    fn cmd(&mut self, c: &[u8]) -> Option<Vec<u8>> {
        let mut p = c.to_vec();
        p.resize(LARGO, 0);
        (self.via)(&p)
    }

    fn apdu(&mut self, d: &[u8], activar: bool, respuesta: u16, plazo: Duration) -> Option<Vec<u8>> {
        let mut c = vec![0x0a, activar as u8];
        c.extend(30_000u16.to_be_bytes()); // búsqueda, ms
        c.extend(1500u32.to_be_bytes()); // orden, ms
        c.extend((d.len() as u16).to_be_bytes());
        c.extend(respuesta.to_be_bytes());
        c.extend(d);
        self.cmd(&c)?;
        let fin = Instant::now() + plazo;
        while Instant::now() < fin {
            if let Some(r) = self.cmd(&[0x0b]).filter(|r| r.len() >= 3 && r[0] == 0) {
                let n = u16::from_be_bytes([r[1], r[2]]) as usize;
                return Some(r[3..r.len().min(3 + n)].to_vec());
            }
            thread::sleep(self.pausa);
        }
        None
    }

    /// APDU que tiene que acabar en 90 00; devuelve los datos sin ese final.
    fn bien(&mut self, d: &[u8], respuesta: u16) -> Option<Vec<u8>> {
        let mut r = self.apdu(d, false, respuesta, Duration::from_secs(6))?;
        r.ends_with(&[0x90, 0]).then(|| {
            r.truncate(r.len() - 2);
            r
        })
    }

    /// Activa la etiqueta y selecciona su fichero NDEF. Devuelve su tamaño máximo.
    fn abrir(&mut self, plazo: Duration) -> Result<usize, String> {
        let app = [&[0, 0xa4, 4, 0, 7][..], &APP_NDEF, &[0]].concat();
        self.apdu(&app, true, 16, plazo).ok_or("No se detectó ninguna etiqueta (acércala al GamePad)")?;
        self.bien(&app, 8).ok_or("La etiqueta no es NFC Forum tipo 4 (no tiene la aplicación NDEF)")?;
        self.bien(&[0, 0xa4, 0, 0x0c, 2, 0xe1, 3], 8).ok_or("Falta el fichero de capacidades")?;
        let cc = self.bien(&[0, 0xb0, 0, 0, 15], 17).filter(|c| c.len() >= 15).ok_or("No se pudo leer el fichero de capacidades")?;
        self.bien(&[0, 0xa4, 0, 0x0c, 2, 0xe1, 4], 8).ok_or("Falta el fichero NDEF")?;
        Ok(u16::from_be_bytes([cc[11], cc[12]]) as usize)
    }

    fn poner(&mut self, pos: usize, d: &[u8]) -> bool {
        self.bien(&[&[0, 0xd6, (pos >> 8) as u8, pos as u8, d.len() as u8][..], d].concat(), 8).is_some()
    }
}

const TROZO: usize = 200;

pub fn detectar(via: Via, plazo: Duration) -> Option<Etiqueta> {
    let mut l = Lector::encender(via, Duration::from_millis(500));
    l.cmd(&[&[0x0d][..], &(plazo.as_millis() as u32).to_be_bytes()].concat());
    let fin = Instant::now() + plazo;
    while Instant::now() < fin {
        if let Some(e) = l.cmd(&[0x0e]).as_deref().and_then(etiqueta) {
            return Some(e);
        }
        thread::sleep(l.pausa);
    }
    None
}

pub fn leer(via: Via, plazo: Duration) -> Result<Vec<Registro>, String> {
    let mut l = Lector::encender(via, Duration::from_millis(200));
    l.abrir(plazo)?;
    let n = l.bien(&[0, 0xb0, 0, 0, 2], 4).filter(|n| n.len() >= 2).ok_or("No se pudo leer la longitud del mensaje")?;
    let n = u16::from_be_bytes([n[0], n[1]]) as usize;
    let mut d = Vec::new();
    while d.len() < n {
        let (pos, le) = (2 + d.len(), TROZO.min(n - d.len()));
        let r = l
            .bien(&[0, 0xb0, (pos >> 8) as u8, pos as u8, le as u8], le as u16 + 2)
            .filter(|r| !r.is_empty())
            .ok_or("Lectura interrumpida (¿se movió la etiqueta?)")?;
        d.extend(r);
    }
    Ok(leer_ndef(&d))
}

pub fn escribir(via: Via, mensaje: &[u8], plazo: Duration) -> Result<(), String> {
    let mut l = Lector::encender(via, Duration::from_millis(200));
    let max = l.abrir(plazo)?;
    if mensaje.len() + 2 > max {
        return Err(format!("El mensaje no cabe en la etiqueta ({} B, máximo {})", mensaje.len(), max.saturating_sub(2)));
    }
    // Largo 0 mientras se escribe: si se corta a medias, queda vacía y no corrupta
    if !l.poner(0, &[0, 0]) {
        return Err("La etiqueta no permite escribir (¿protegida?)".into());
    }
    for (i, t) in mensaje.chunks(TROZO).enumerate() {
        if !l.poner(2 + i * TROZO, t) {
            return Err("Escritura interrumpida (¿se movió la etiqueta?)".into());
        }
    }
    if !l.poner(0, &(mensaje.len() as u16).to_be_bytes()) {
        return Err("No se pudo cerrar la escritura".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Etiqueta tipo 4 simulada detrás del lector del mando.
    struct Falsa {
        ndef: Vec<u8>,
        fichero: u16,
        pendiente: Option<Vec<u8>>,
        protegida: bool,
        apagada: bool,
    }

    impl Falsa {
        fn nueva(mensaje: &[u8]) -> Self {
            let mut ndef = (mensaje.len() as u16).to_be_bytes().to_vec();
            ndef.extend(mensaje);
            ndef.resize(1024, 0);
            Self { ndef, fichero: 0, pendiente: None, protegida: false, apagada: false }
        }

        fn via(&mut self, p: &[u8]) -> Option<Vec<u8>> {
            assert_eq!(p.len(), LARGO);
            match p[0] {
                0x0a => {
                    let a = &p[12..12 + u16::from_be_bytes([p[8], p[9]]) as usize];
                    let pos = u16::from_be_bytes([a[2], a[3]]) as usize;
                    let mut r = match a[1] {
                        0xa4 => {
                            if a[2] == 0 {
                                self.fichero = u16::from_be_bytes([a[5], a[6]]);
                            }
                            vec![]
                        }
                        0xb0 if self.fichero == 0xe103 => vec![0, 15, 32, 0, 0xff, 0, 0xff, 4, 6, 0xe1, 4, 4, 0, 0, 0],
                        0xb0 => self.ndef[pos..pos + a[4] as usize].to_vec(),
                        0xd6 if !self.protegida => {
                            self.ndef[pos..pos + a[4] as usize].copy_from_slice(&a[5..]);
                            vec![]
                        }
                        _ => {
                            self.pendiente = Some(vec![0x69, 0x82]);
                            return Some(vec![0]);
                        }
                    };
                    r.extend([0x90, 0]);
                    self.pendiente = Some(r);
                    Some(vec![0])
                }
                0x0b => {
                    let r = self.pendiente.take()?;
                    Some([&[0][..], &(r.len() as u16).to_be_bytes(), &r].concat())
                }
                0x0e => Some(vec![0, 4, 0xa1, 0xb2, 0xc3, 0, 0, 0, 1, 0, 0]),
                6 => {
                    self.apagada = true;
                    Some(vec![0])
                }
                _ => Some(vec![0]),
            }
        }
    }

    const S: Duration = Duration::from_secs(2);

    #[test]
    fn escribe_y_lee_un_mensaje_largo() {
        let texto = "ñandú ".repeat(80); // 640 B: varios trozos y registro no corto
        let mut e = Falsa::nueva(&[]);
        escribir(&mut |p| e.via(p), &ndef_texto(&texto), S).unwrap();
        assert!(e.apagada);
        assert_eq!(leer(&mut |p| e.via(p), S).unwrap(), [Registro::Texto(texto)]);
    }

    #[test]
    fn errores_claros_y_lector_siempre_apagado() {
        let mut e = Falsa::nueva(&[]);
        assert!(escribir(&mut |p| e.via(p), &[0; 1023], S).unwrap_err().contains("no cabe"));
        e.protegida = true;
        assert!(escribir(&mut |p| e.via(p), &[0; 9], S).unwrap_err().contains("protegida"));
        assert!(e.apagada);
        assert!(leer(&mut |_| None, S).unwrap_err().contains("No se detectó"));
        assert_eq!(leer(&mut |p| e.via(p), S).unwrap(), []);
    }

    #[test]
    fn urls_y_mensajes_corruptos() {
        for u in ["https://www.a.cl/x", "https://a.cl", "tel:123", "ftp://z"] {
            assert_eq!(leer_ndef(&ndef_url(u)), [Registro::Url(u.into())]);
        }
        let m = ndef_url("https://a.cl");
        assert_eq!(m[4], 4); // prefijo abreviado
        assert!(leer_ndef(&m[..6]).is_empty());
        assert!(leer_ndef(&[0xc1, 1, 0xff, 0xff, 0xff, 0xff, b'T']).is_empty());
        assert!(leer_ndef(&[]).is_empty());
        assert_eq!(leer_ndef(&[0xd1, 1, 1, b'T', 5]), [Registro::Texto("".into())]);
    }

    #[test]
    fn deteccion() {
        let mut e = Falsa::nueva(&[]);
        let d = detectar(&mut |p| e.via(p), S).unwrap();
        assert_eq!((d.uid.as_str(), d.solo_lectura, d.bloqueada), ("04:A1:B2:C3", true, false));
        assert_eq!(carga("raw ok 7e 01 00 08 00 09 05 10 00 00 00 02 aa bb cc"), Some(vec![0xaa, 0xbb]));
        assert_eq!(carga("raw ok 7e"), None);
    }
}
