use std::process::{Command, Stdio};

use crate::usuario::Usuario;
use crate::uinput::{
    BTN_A, BTN_B, BTN_DOWN, BTN_HOME, BTN_L, BTN_L3, BTN_LEFT, BTN_MINUS, BTN_PLUS, BTN_R, BTN_R3,
    BTN_RIGHT, BTN_TV, BTN_UP, BTN_X, BTN_Y, BTN_ZL, BTN_ZR,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadBind {
    pub mods_mask: u32,
    pub trigger_mask: u32,
    pub cmd: String,
}

fn button_mask(name: &str) -> Option<u32> {
    match name.trim().to_ascii_uppercase().as_str() {
        "A" => Some(BTN_A),
        "B" => Some(BTN_B),
        "X" => Some(BTN_X),
        "Y" => Some(BTN_Y),
        "L" => Some(BTN_L),
        "R" => Some(BTN_R),
        "ZL" => Some(BTN_ZL),
        "ZR" => Some(BTN_ZR),
        "MINUS" => Some(BTN_MINUS),
        "PLUS" => Some(BTN_PLUS),
        "HOME" => Some(BTN_HOME),
        "L3" => Some(BTN_L3),
        "R3" => Some(BTN_R3),
        "UP" => Some(BTN_UP),
        "DOWN" => Some(BTN_DOWN),
        "LEFT" => Some(BTN_LEFT),
        "RIGHT" => Some(BTN_RIGHT),
        "TV" => Some(BTN_TV),
        _ => None,
    }
}

/// Parsea una regla "HOME+X=orden" (compatible con drc_padbinds.py).
/// La última tecla dispara; las anteriores deben estar mantenidas.
pub fn parse_bind(spec: &str) -> Result<PadBind, String> {
    let (combo, cmd) = spec
        .split_once('=')
        .ok_or_else(|| format!("atajo mal escrito: '{spec}' (se espera BOTON+BOTON=orden)"))?;
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return Err(format!("orden vacía en atajo '{spec}'"));
    }
    let parts: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(format!("sin botones en atajo '{spec}'"));
    }
    let mut masks = Vec::with_capacity(parts.len());
    for p in parts {
        let m = button_mask(p).ok_or_else(|| format!("botón desconocido '{p}' en '{spec}'"))?;
        masks.push(m);
    }
    let trigger_mask = *masks.last().unwrap();
    let mut mods_mask = 0u32;
    for &m in &masks[..masks.len() - 1] {
        mods_mask |= m;
    }
    Ok(PadBind {
        mods_mask,
        trigger_mask,
        cmd: cmd.to_string(),
    })
}

/// Parsea una cadena GAMEPAD_BINDS (separada por ';' o saltos de línea).
pub fn parse_binds_list(text: &str) -> Vec<PadBind> {
    let mut out = Vec::new();
    for entry in text.split([';', '\n']) {
        let e = entry.trim();
        if e.is_empty() {
            continue;
        }
        match parse_bind(e) {
            Ok(b) => out.push(b),
            Err(err) => eprintln!("[drcd/padbinds] {err}"),
        }
    }
    out
}

pub struct ComboMatcher {
    binds: Vec<PadBind>,
    prev_buttons: u32,
    usuario: Option<Usuario>,
}

impl ComboMatcher {
    pub fn new(binds: Vec<PadBind>) -> Self {
        Self {
            binds,
            prev_buttons: 0,
            usuario: None,
        }
    }

    /// Las órdenes se lanzan como el usuario del escritorio, no como root.
    pub fn como(mut self, u: Option<Usuario>) -> Self {
        self.usuario = u;
        self
    }

    /// Devuelve las órdenes disparadas en la transición `prev_buttons -> buttons`.
    pub fn update(&mut self, buttons: u32) -> Vec<&str> {
        let newly_pressed = buttons & !self.prev_buttons;
        let held_before = self.prev_buttons;
        self.prev_buttons = buttons;
        if newly_pressed == 0 || self.binds.is_empty() {
            return Vec::new();
        }
        self.binds
            .iter()
            .filter(|b| {
                (newly_pressed & b.trigger_mask) != 0 && (held_before & b.mods_mask) == b.mods_mask
            })
            .map(|b| b.cmd.as_str())
            .collect()
    }

    pub fn update_and_run(&mut self, buttons: u32) {
        let cmds: Vec<String> = self.update(buttons).into_iter().map(str::to_string).collect();
        for cmd in cmds {
            let mut sh = match &self.usuario {
                Some(u) => u.orden("sh", None),
                None => Command::new("sh"),
            };
            let _ = sh
                .arg("-c")
                .arg(&cmd)
                .stdin(Stdio::null())
                .spawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_fires_only_when_mod_held_before_trigger() {
        let binds = parse_binds_list("HOME+X=cerrar-ventana ya; HOME+A=launcher");
        assert_eq!(binds.len(), 2);
        let mut m = ComboMatcher::new(binds);

        // Pulsar X solo no dispara
        assert!(m.update(BTN_X).is_empty());
        assert!(m.update(0).is_empty());

        // Mantener HOME y luego pulsar X dispara HOME+X
        assert!(m.update(BTN_HOME).is_empty());
        assert_eq!(m.update(BTN_HOME | BTN_X), vec!["cerrar-ventana ya"]);
        // Mantener pulsado no vuelve a disparar
        assert!(m.update(BTN_HOME | BTN_X).is_empty());
        // Soltar X y pulsar A mientras HOME sigue pulsado dispara HOME+A
        assert!(m.update(BTN_HOME).is_empty());
        assert_eq!(m.update(BTN_HOME | BTN_A), vec!["launcher"]);
    }
}
