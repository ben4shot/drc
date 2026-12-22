//! Menú rápido: volumen, brillo, NFC e infrarrojos.

use std::sync::mpsc::Receiver;
use std::time::Duration;

use eframe::egui;

use crate::json::Json;
use crate::{enlace, ui};

#[derive(Default, Clone)]
struct Datos {
    conectado: bool,
    bateria: String,
    volumen: i64,
    brillo: i64,
    nfc: bool,
    ir: bool,
}

struct Menu {
    datos: Datos,
    llegan: Receiver<Datos>,
    orden: ui::Tarea<Result<(), String>>,
    error: String,
}

fn mando(args: &[&str]) -> Option<Json> {
    Json::leer(&enlace::orden(&[&["--mando"], args].concat()).ok()?)
}

fn leer() -> Datos {
    let e = enlace::estado();
    if e.get("valid") != Some(&1) {
        return Datos::default();
    }
    let on = |q| mando(&[q]).is_some_and(|j| j.get("class").and_then(Json::txt) == Some("on"));
    Datos {
        conectado: true,
        bateria: mando(&["bateria"]).and_then(|j| Some(j.get("tooltip")?.txt()?.to_string())).unwrap_or_default(),
        volumen: e.get("volume").copied().unwrap_or(100),
        brillo: mando(&["brillo"]).and_then(|j| j.get("percentage")?.num()).unwrap_or(60) / 20,
        nfc: on("nfc"),
        ir: on("ir"),
    }
}

impl Menu {
    fn ordenar(&mut self, ctx: &egui::Context, que: &'static str, valor: String) {
        self.orden.lanzar(ctx, move || enlace::orden(&["--mando", que, &valor]).map(|_| ()));
    }
}

impl eframe::App for Menu {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        while let Ok(d) = self.llegan.try_recv() {
            // Con una orden en marcha, lo leído puede ser anterior a ella
            if !self.orden.activa() {
                self.datos = d;
            }
        }
        if let Some(r) = self.orden.lista() {
            self.error = r.err().unwrap_or_default();
        }
        ui::barra(ctx, "GamePad", &[], &mut 0);
        egui::CentralPanel::default().show(ctx, |ui| {
            if !self.datos.conectado {
                ui.label("El GamePad no está conectado.");
                return;
            }
            let mut d = self.datos.clone();
            ui::nota(ui, &d.bateria);
            ui.add_enabled_ui(!self.orden.activa(), |ui| {
                ui.spacing_mut().slider_width = 200.0;
                ui.horizontal(|ui| {
                    ui.label("Volumen");
                    let r = ui.add(egui::Slider::new(&mut d.volumen, 0..=100).suffix("%"));
                    self.datos.volumen = d.volumen;
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        self.ordenar(ctx, "volumen", d.volumen.to_string());
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Brillo");
                    for n in 1..=5 {
                        if ui.selectable_label(n == d.brillo, format!(" {n} ")).clicked() {
                            self.datos.brillo = n;
                            self.ordenar(ctx, "brillo", n.to_string());
                        }
                    }
                });
                for (que, nombre, on) in [("nfc", "Lector NFC", d.nfc), ("ir", "Luces infrarrojas", d.ir)] {
                    let mut v = on;
                    if ui.checkbox(&mut v, nombre).changed() {
                        if que == "nfc" { self.datos.nfc = v } else { self.datos.ir = v }
                        self.ordenar(ctx, que, if v { "on" } else { "off" }.into());
                    }
                }
            });
            ui.colored_label(ui::ROJO, &self.error);
        });
    }
}

pub fn abrir(op: ui::Opciones) -> Result<(), String> {
    ui::ventana("Menú del GamePad", [400.0, 320.0], op, |ctx| Menu {
        datos: Datos::default(),
        llegan: ui::vigilar(ctx, Duration::from_secs(2), leer),
        orden: Default::default(),
        error: String::new(),
    })
}
