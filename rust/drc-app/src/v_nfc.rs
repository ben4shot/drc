//! Leer, escribir y detectar etiquetas NFC con el GamePad.

use std::time::Duration;

use eframe::egui::{self, RichText};

use crate::nfc::{self, Registro};
use crate::ui;

enum Hecho {
    Leido(Vec<Registro>),
    Escrito,
    Detectado(nfc::Etiqueta),
}

struct Nfc {
    pagina: usize,
    texto: String,
    url: bool,
    teclado: ui::Teclado,
    tarea: ui::Tarea<Result<Hecho, String>>,
    ultimo: Option<Result<Hecho, String>>,
}

const PLAZO: Duration = Duration::from_secs(20);

fn hacer(pagina: usize, texto: &str, url: bool) -> Result<Hecho, String> {
    if crate::enlace::estado().get("valid") != Some(&1) {
        return Err("El GamePad no está conectado".into());
    }
    let mut via = nfc::por_drcd;
    match pagina {
        0 => nfc::leer(&mut via, PLAZO).map(Hecho::Leido),
        1 => {
            let m = if url { nfc::ndef_url(texto.trim()) } else { nfc::ndef_texto(texto) };
            nfc::escribir(&mut via, &m, PLAZO).map(|_| Hecho::Escrito)
        }
        _ => nfc::detectar(&mut via, PLAZO).map(Hecho::Detectado).ok_or("No se detectó ninguna etiqueta".into()),
    }
}

impl eframe::App for Nfc {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(r) = self.tarea.lista() {
            self.ultimo = Some(r);
        }
        let antes = self.pagina;
        ui::barra(ctx, "NFC", &["Leer", "Escribir", "Detectar"], &mut self.pagina);
        if self.tarea.activa() {
            self.pagina = antes;
        } else if self.pagina != antes {
            self.ultimo = None;
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            let activa = self.tarea.activa();
            if self.pagina == 1 {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.url, false, "Texto");
                    ui.selectable_value(&mut self.url, true, "Enlace");
                    let ancho = ui.available_width() - 170.0;
                    ui.add_sized([ancho, 40.0], egui::TextEdit::singleline(&mut self.texto).hint_text(if self.url { "https://…" } else { "Lo que se guardará" }));
                    let puede = !activa && !self.texto.trim().is_empty();
                    if ui.add_enabled_ui(puede, |ui| ui::grande(ui, "Escribir")).inner {
                        self.empezar(ctx);
                    }
                });
            } else if ui.add_enabled_ui(!activa, |ui| ui::grande(ui, if self.pagina == 0 { "Leer etiqueta" } else { "Buscar etiqueta" })).inner {
                self.empezar(ctx);
            }
            if activa {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Acerca la etiqueta al logotipo NFC del GamePad y no la muevas…");
                });
            }
            match &self.ultimo {
                _ if activa => {}
                None => {}
                Some(Err(e)) => {
                    ui.colored_label(ui::ROJO, e);
                }
                Some(Ok(Hecho::Escrito)) => {
                    ui.colored_label(ui::VERDE, "Etiqueta escrita.");
                }
                Some(Ok(Hecho::Detectado(e))) => {
                    ui.heading(&e.uid);
                    ui.label(if e.solo_lectura { "Solo lectura" } else { "Se puede escribir" });
                    if e.bloqueada {
                        ui.label("Bloqueada");
                    }
                }
                Some(Ok(Hecho::Leido(v))) => {
                    if v.is_empty() {
                        ui.label("La etiqueta está vacía.");
                    }
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for r in v {
                            let (tipo, dato) = r.partes();
                            ui::nota(ui, tipo);
                            ui.add(egui::Label::new(RichText::new(dato).size(20.0)).wrap());
                        }
                    });
                }
            }
            if self.pagina == 1 && !activa {
                self.teclado.mostrar(ui, &mut self.texto);
            }
        });
    }
}

impl Nfc {
    fn empezar(&mut self, ctx: &egui::Context) {
        let (p, t, u) = (self.pagina, self.texto.clone(), self.url);
        self.ultimo = None;
        self.tarea.lanzar(ctx, move || hacer(p, &t, u));
    }
}

pub fn abrir(op: ui::Opciones) -> Result<(), String> {
    ui::ventana("NFC del GamePad", [854.0, 480.0], op, move |_| Nfc {
        pagina: op.pagina,
        texto: String::new(),
        url: false,
        teclado: Default::default(),
        tarea: Default::default(),
        ultimo: None,
    })
}
