//! Lector mínimo de JSON para las respuestas de `hyprctl -j` y `pactl -f json`.

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Nulo,
    Bool(bool),
    Num(f64),
    Txt(String),
    Lista(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn leer(t: &str) -> Option<Json> {
        let mut l = Lector { b: t.as_bytes(), i: 0 };
        let v = l.valor(0)?;
        l.blancos();
        (l.i == l.b.len()).then_some(v)
    }

    pub fn get(&self, k: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().find(|(n, _)| n == k).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn txt(&self) -> Option<&str> {
        match self {
            Json::Txt(s) => Some(s),
            _ => None,
        }
    }

    pub fn num(&self) -> Option<i64> {
        match self {
            Json::Num(n) => Some(*n as i64),
            _ => None,
        }
    }

    pub fn lista(&self) -> &[Json] {
        match self {
            Json::Lista(v) => v,
            _ => &[],
        }
    }
}

struct Lector<'a> {
    b: &'a [u8],
    i: usize,
}

impl Lector<'_> {
    fn blancos(&mut self) {
        while self.b.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn come(&mut self, c: u8) -> bool {
        self.blancos();
        let ok = self.b.get(self.i) == Some(&c);
        self.i += ok as usize;
        ok
    }

    fn palabra(&mut self, p: &str, v: Json) -> Option<Json> {
        self.b[self.i..].starts_with(p.as_bytes()).then(|| {
            self.i += p.len();
            v
        })
    }

    fn valor(&mut self, hondo: u32) -> Option<Json> {
        if hondo > 64 {
            return None;
        }
        self.blancos();
        match *self.b.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                if self.come(b'}') {
                    return Some(Json::Obj(v));
                }
                loop {
                    self.blancos();
                    let k = self.cadena()?;
                    if !self.come(b':') {
                        return None;
                    }
                    v.push((k, self.valor(hondo + 1)?));
                    if self.come(b'}') {
                        return Some(Json::Obj(v));
                    }
                    if !self.come(b',') {
                        return None;
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                if self.come(b']') {
                    return Some(Json::Lista(v));
                }
                loop {
                    v.push(self.valor(hondo + 1)?);
                    if self.come(b']') {
                        return Some(Json::Lista(v));
                    }
                    if !self.come(b',') {
                        return None;
                    }
                }
            }
            b'"' => self.cadena().map(Json::Txt),
            b't' => self.palabra("true", Json::Bool(true)),
            b'f' => self.palabra("false", Json::Bool(false)),
            b'n' => self.palabra("null", Json::Nulo),
            _ => {
                let ini = self.i;
                while self.b.get(self.i).is_some_and(|c| c.is_ascii_digit() || b"+-.eE".contains(c)) {
                    self.i += 1;
                }
                std::str::from_utf8(&self.b[ini..self.i]).ok()?.parse().ok().map(Json::Num)
            }
        }
    }

    fn cadena(&mut self) -> Option<String> {
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out = Vec::new();
        loop {
            let c = *self.b.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => return Some(String::from_utf8_lossy(&out).into_owned()),
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    let ch = match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let h = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
                            self.i += 4;
                            // Los pares sustitutos (emojis) quedan como U+FFFD: aquí solo importan nombres y números
                            char::from_u32(u32::from_str_radix(h, 16).ok()?).unwrap_or('\u{fffd}')
                        }
                        o => o as char,
                    };
                    out.extend(ch.encode_utf8(&mut [0; 4]).as_bytes());
                }
                c => out.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lee_lo_que_dan_hyprctl_y_pactl() {
        let j = Json::leer(r#" [{"id": 0, "name":"eDP-1","x":-1.5e1,"ok":true,"n":null,
            "activeWorkspace":{"id":3},"t":"a\"\u00f1\n","v":[] , "o":{}}] "#).unwrap();
        let m = &j.lista()[0];
        assert_eq!(m.get("name").and_then(Json::txt), Some("eDP-1"));
        assert_eq!(m.get("x").and_then(Json::num), Some(-15));
        assert_eq!(m.get("activeWorkspace").and_then(|w| w.get("id")).and_then(Json::num), Some(3));
        assert_eq!(m.get("t").and_then(Json::txt), Some("a\"ñ\n"));
    }

    #[test]
    fn rechaza_lo_roto() {
        for t in ["", "[1,", "{\"a\"}", "[1] x", "\"sin cerrar", "nul", "{\"a\":1,}"] {
            assert_eq!(Json::leer(t), None, "{t}");
        }
        assert_eq!(Json::leer(&"[".repeat(5000)), None);
    }
}
