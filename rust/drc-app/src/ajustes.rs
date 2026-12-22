//! Ajustes de drc.conf que ofrece el panel: leerlos, validarlos y guardarlos sin tocar el resto del fichero.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{default_conf_path, parse_conf_str};

pub enum Clase {
    Opciones(&'static [(&'static str, &'static str)]),
    Numero(i64, i64),
    Texto,
}

pub struct Campo {
    pub clave: &'static str,
    pub nombre: &'static str,
    pub grupo: &'static str,
    pub clase: Clase,
    pub defecto: &'static str,
    pub ayuda: &'static str,
}

const fn c(clave: &'static str, nombre: &'static str, grupo: &'static str, clase: Clase, defecto: &'static str, ayuda: &'static str) -> Campo {
    Campo { clave, nombre, grupo, clase, defecto, ayuda }
}

use Clase::{Numero, Opciones, Texto};

pub const CAMPOS: [Campo; 20] = [
    c("DESKTOP_SESSION", "Escritorio propio del mando", "Pantalla",
      Opciones(&[("cage", "solo la aplicación"), ("auto", "automático"), ("hyprland", "Hyprland"), ("sway", "Sway"), ("labwc", "labwc")]),
      "auto", "Para el modo «separate»"),
    c("GAMEPAD_AUTOSTART", "Aplicación del mando", "Pantalla", Texto, "steam -gamepadui", "Lo que se abre al empezar. Vacío: nada"),
    c("GAMEPAD_STEAM_HOME", "Carpeta del Steam del mando", "Pantalla", Texto, "", "Para un segundo Steam con su propia cuenta. Vacío: el tuyo"),
    c("GAMEPAD_BINDS", "Atajos con botones", "Pantalla", Texto, "HOME+X=close", "Separados por «;», p. ej. HOME+X=close"),
    c("AUDIO_OUTPUT", "Sonido", "Sonido", Opciones(&[("gamepad", "en el mando"), ("aux", "en el PC")]), "gamepad", ""),
    c("DRC_MIRROR_AUDIO", "Sonido al duplicar pantalla", "Sonido", Opciones(&[("", "solo en el mando"), ("ambos", "en el mando y en el PC")]), "", ""),
    c("DRC_TOUCH_MODE", "Pantalla táctil", "Táctil",
      Opciones(&[("pointer", "como ratón"), ("touch", "toques nativos"), ("pen", "lápiz con presión")]), "pointer", "El lápiz sirve para Krita o GIMP"),
    c("DRC_PEN_PRESSURE_MIN", "Lápiz: toque más suave", "Táctil", Numero(-2000, 4000), "-350", ""),
    c("DRC_PEN_PRESSURE_MAX", "Lápiz: toque más fuerte", "Táctil", Numero(-2000, 4000), "20", ""),
    c("DRC_PEN_PRESSURE_CURVE", "Lápiz: curva", "Táctil", Texto, "2.0", "Más de 1: hay que apretar más"),
    c("DRC_PEN_PRESSURE_SMOOTH", "Lápiz: suavizado", "Táctil", Texto, "0.3", "De 0 a 0.9"),
    c("WIFI_CHANNEL", "Canal de 5 GHz", "Red", Texto, "auto", "«auto» o un número, p. ej. 40"),
    c("WIFI_REGDOM", "País", "Red", Texto, "", "Código de dos letras; decide qué canales se permiten"),
    c("FIREWALL_OPEN", "Cortafuegos", "Red", Opciones(&[("auto", "abrir si hace falta"), ("1", "abrir siempre"), ("0", "no tocarlo")]), "auto", ""),
    c("VIDEO_BITRATE_MODE", "Tasa de vídeo", "Imagen", Opciones(&[("max", "variable, con tope"), ("fija", "fija")]), "max", ""),
    c("VIDEO_BITRATE_KBPS", "Tope de vídeo (kbps)", "Imagen", Numero(1000, 30000), "9300", ""),
    c("DRC_CRF", "Calidad", "Imagen", Numero(0, 51), "14", "Menor es mejor"),
    c("DRC_SUBME", "Precisión del movimiento", "Imagen", Numero(0, 11), "2", "Más alto: mejor imagen y más CPU"),
    c("DRC_FRAME_MAX", "Máximo por cuadro (bytes)", "Imagen", Numero(2000, 60000), "26000", ""),
    c("DRC_IDR_MAX", "Máximo por imagen completa (bytes)", "Imagen", Numero(0, 60000), "20000", "El mando rechaza las grandes"),
];

pub fn validar(campo: &Campo, v: &str) -> Result<String, String> {
    let v = v.trim();
    if v.chars().any(char::is_control) {
        return Err("no puede tener saltos de línea".into());
    }
    match campo.clase {
        Opciones(o) if !o.iter().any(|(k, _)| *k == v) => Err("no es una de las opciones".into()),
        Numero(a, b) if !v.parse().is_ok_and(|n: i64| (a..=b).contains(&n)) => Err(format!("tiene que ser un número de {a} a {b}")),
        _ => match campo.clave {
            "WIFI_CHANNEL" if v != "auto" && !v.parse().is_ok_and(|n: u32| (36..=165).contains(&n)) => Err("«auto» o un canal de 36 a 165".into()),
            "WIFI_REGDOM" if !(v.len() == 2 && v.chars().all(|c| c.is_ascii_uppercase())) => Err("dos letras mayúsculas, p. ej. US".into()),
            "DRC_PEN_PRESSURE_CURVE" | "DRC_PEN_PRESSURE_SMOOTH" if v.parse::<f64>().is_err() => Err("tiene que ser un número".into()),
            _ => Ok(v.into()),
        },
    }
}

/// `texto` con CLAVE="valor", conservando lo demás y el comentario de la línea.
fn cambiar(texto: &str, clave: &str, valor: &str) -> String {
    let mut limpio = String::new();
    for ch in valor.chars() {
        if matches!(ch, '"' | '\\' | '$' | '`') {
            limpio.push('\\');
        }
        limpio.push(ch);
    }
    let nueva = format!("{clave}=\"{limpio}\"");
    let mut lineas: Vec<String> = texto.lines().map(String::from).collect();
    // La última asignación es la que vale
    match lineas.iter().rposition(|l| l.trim_start().strip_prefix(clave).is_some_and(|r| r.starts_with('='))) {
        Some(i) => {
            let resto = lineas[i].split_once('=').unwrap().1.to_string();
            let fin = match resto.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let mut escape = false;
                    resto.char_indices().skip(1).find(|(_, ch)| {
                        let cierra = *ch == q && !escape;
                        escape = *ch == '\\' && !escape && q == '"';
                        cierra
                    }).map_or(resto.len(), |(i, _)| i + 1)
                }
                _ => resto.find([' ', '\t', '#']).unwrap_or(resto.len()),
            };
            lineas[i] = format!("{nueva}{}", &resto[fin..]);
        }
        None => lineas.push(nueva),
    }
    lineas.join("\n") + "\n"
}

pub struct Conf {
    pub ruta: PathBuf,
    pub valores: HashMap<String, String>,
}

impl Conf {
    /// El drc.conf que usa `drcd`; si solo está el de ejemplo, al guardar se crea uno propio a su lado.
    pub fn cargar() -> Option<Self> {
        let ruta = default_conf_path()?;
        let ruta = ruta.canonicalize().unwrap_or(ruta);
        let valores = parse_conf_str(&fs::read_to_string(&ruta).ok()?);
        Some(Self { ruta, valores })
    }

    pub fn valor(&self, campo: &Campo) -> String {
        self.valores.get(campo.clave).cloned().unwrap_or_else(|| campo.defecto.into())
    }

    pub fn guardar(&mut self, clave: &str, valor: &str) -> Result<(), String> {
        let texto = fs::read_to_string(&self.ruta).map_err(|e| e.to_string())?;
        let destino = if self.ruta.extension().is_some_and(|e| e == "example") { self.ruta.with_extension("") } else { self.ruta.clone() };
        escribir(&destino, &cambiar(&texto, clave, valor)).map_err(|e| format!("{}: {e}", destino.display()))?;
        self.ruta = destino;
        self.valores.insert(clave.into(), valor.into());
        Ok(())
    }
}

fn escribir(ruta: &Path, texto: &str) -> std::io::Result<()> {
    let tmp = ruta.with_extension("conf.nuevo");
    fs::write(&tmp, texto)?;
    if let Ok(m) = fs::metadata(ruta) {
        fs::set_permissions(&tmp, m.permissions())?;
    }
    fs::rename(&tmp, ruta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cambia_solo_su_linea() {
        let t = "# A=1\nA=\"x \\\" # y\"   # nota\nB=2 # b\nAB=3\n";
        let n = cambiar(t, "A", "a \"b\" $c");
        assert_eq!(n, "# A=1\nA=\"a \\\"b\\\" \\$c\"   # nota\nB=2 # b\nAB=3\n");
        assert_eq!(parse_conf_str(&cambiar(t, "B", "40"))["B"], "40");
        assert_eq!(parse_conf_str(&n)["A"], "a \"b\" $c");
        assert!(cambiar(t, "B", "40").contains("B=\"40\" # b\n"));
        assert!(cambiar(t, "C", "z").ends_with("AB=3\nC=\"z\"\n"));
        assert_eq!(cambiar("A=1\nA=2\n", "A", "3"), "A=1\nA=\"3\"\n");
    }

    #[test]
    fn valida() {
        let campo = |k: &str| CAMPOS.iter().find(|c| c.clave == k).unwrap();
        assert!(validar(campo("DRC_CRF"), "52").is_err());
        assert_eq!(validar(campo("DRC_CRF"), " 14 ").unwrap(), "14");
        assert!(validar(campo("WIFI_CHANNEL"), "6").is_err());
        assert!(validar(campo("WIFI_CHANNEL"), "auto").is_ok());
        assert!(validar(campo("GAMEPAD_AUTOSTART"), "a\nb").is_err());
        for c in CAMPOS.iter().filter(|c| c.clave != "WIFI_REGDOM") {
            assert!(validar(c, c.defecto).is_ok(), "{}", c.clave);
        }
    }

    #[test]
    fn el_ejemplo_no_se_toca() {
        let d = std::env::temp_dir().join(format!("drc-app-conf-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("drc.conf.example"), "A=1\n").unwrap();
        let mut c = Conf { ruta: d.join("drc.conf.example"), valores: HashMap::new() };
        c.guardar("A", "2").unwrap();
        c.guardar("B", "3").unwrap();
        assert_eq!(fs::read_to_string(d.join("drc.conf")).unwrap(), "A=\"2\"\nB=\"3\"\n");
        assert_eq!(fs::read_to_string(d.join("drc.conf.example")).unwrap(), "A=1\n");
        fs::remove_dir_all(d).unwrap();
    }
}
