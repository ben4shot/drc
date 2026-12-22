//! Lo común de las ventanas: aspecto, botones grandes para el dedo, tareas en segundo plano y teclado en pantalla.

use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::Duration;

use eframe::egui::{self, Color32, RichText, Vec2};

pub const ACENTO: Color32 = Color32::from_rgb(0x2b, 0x9f, 0xd8);
pub const VERDE: Color32 = Color32::from_rgb(0x5c, 0xc8, 0x7a);
pub const ROJO: Color32 = Color32::from_rgb(0xf0, 0x70, 0x70);
pub const GRIS: Color32 = Color32::from_rgb(0xa0, 0xa8, 0xb4);

#[derive(Default, Clone, Copy)]
pub struct Opciones {
    pub completa: bool,
    pub pagina: usize,
}

/// `tam` por defecto es el de la pantalla del mando, 854x480.
pub fn ventana<A: eframe::App + 'static>(
    titulo: &str,
    tam: [f32; 2],
    op: Opciones,
    crear: impl FnOnce(&egui::Context) -> A + 'static,
) -> Result<(), String> {
    let v = egui::ViewportBuilder::default()
        .with_title(titulo)
        .with_app_id("drc-app")
        .with_inner_size(tam)
        .with_fullscreen(op.completa);
    let o = eframe::NativeOptions { viewport: v, ..Default::default() };
    eframe::run_native(titulo, o, Box::new(move |cc| {
        aspecto(&cc.egui_ctx);
        Ok(Box::new(crear(&cc.egui_ctx)))
    }))
    .map_err(|e| format!("no se pudo abrir la ventana: {e}"))
}

fn aspecto(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        for (t, f) in s.text_styles.iter_mut() {
            f.size = match t {
                egui::TextStyle::Heading => 22.0,
                egui::TextStyle::Small => 13.0,
                _ => 16.0,
            };
        }
        s.spacing.button_padding = Vec2::new(12.0, 8.0);
        s.spacing.item_spacing = Vec2::new(8.0, 8.0);
        s.spacing.interact_size.y = 36.0;
        s.spacing.scroll.floating = false;
        s.visuals.panel_fill = Color32::from_rgb(0x16, 0x1a, 0x21);
        s.visuals.selection.bg_fill = ACENTO;
        s.visuals.selection.stroke.color = Color32::WHITE;
        s.visuals.override_text_color = Some(Color32::from_rgb(0xec, 0xef, 0xf4));
    });
}

/// Barra superior con pestañas y botón de cerrar.
pub fn barra(ctx: &egui::Context, titulo: &str, pestanas: &[&str], cual: &mut usize) {
    *cual = (*cual).min(pestanas.len().saturating_sub(1));
    egui::TopBottomPanel::top("barra").show(ctx, |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if !titulo.is_empty() {
                ui.heading(titulo);
            }
            for (i, p) in pestanas.iter().enumerate() {
                ui.selectable_value(cual, i, *p);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Salir").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        ui.add_space(2.0);
    });
}

pub fn grande(ui: &mut egui::Ui, texto: &str) -> bool {
    ui.add_sized([150.0, 44.0], egui::Button::new(RichText::new(texto).strong()).fill(ACENTO)).clicked()
}

pub fn nota(ui: &mut egui::Ui, texto: impl Into<String>) {
    ui.label(RichText::new(texto).color(GRIS).size(14.0));
}

/// Algo lento en otro hilo; la ventana sigue respondiendo.
pub struct Tarea<T>(Option<Receiver<T>>);

impl<T> Default for Tarea<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Send + 'static> Tarea<T> {
    pub fn lanzar(&mut self, ctx: &egui::Context, f: impl FnOnce() -> T + Send + 'static) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        self.0 = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    pub fn activa(&self) -> bool {
        self.0.is_some()
    }

    pub fn lista(&mut self) -> Option<T> {
        use std::sync::mpsc::TryRecvError::*;
        match self.0.as_ref()?.try_recv() {
            Ok(v) => {
                self.0 = None;
                Some(v)
            }
            Err(Empty) => None,
            Err(Disconnected) => {
                self.0 = None;
                None
            }
        }
    }
}

/// Repite `f` cada `cada` mientras la ventana siga abierta; llega el último valor.
pub fn vigilar<T: Send + 'static>(ctx: &egui::Context, cada: Duration, f: impl Fn() -> T + Send + 'static) -> Receiver<T> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    thread::spawn(move || {
        while tx.send(f()).is_ok() {
            ctx.request_repaint();
            thread::sleep(cada);
        }
    });
    rx
}

/// Teclado táctil: el mando no tiene otro.
#[derive(Default)]
pub struct Teclado {
    mayus: bool,
    simbolos: bool,
}

impl Teclado {
    pub fn mostrar(&mut self, ui: &mut egui::Ui, texto: &mut String) {
        let filas = if self.simbolos {
            ["1234567890", "@#&%-+()=_", "/:;.,?!'\"", "áéíóúü~*"]
        } else {
            ["1234567890", "qwertyuiop", "asdfghjklñ", "zxcvbnm.-/"]
        };
        ui.spacing_mut().item_spacing = Vec2::splat(4.0);
        let ancho = ((ui.available_width() - 40.0) / 10.0).min(80.0);
        let tecla = |ui: &mut egui::Ui, t: &str, n: f32| {
            ui.add_sized([ancho * n + 4.0 * (n - 1.0), 40.0], egui::Button::new(RichText::new(t).size(19.0))).clicked()
        };
        for f in filas {
            ui.horizontal(|ui| {
                for c in f.chars() {
                    let t: String = if self.mayus { c.to_uppercase().collect() } else { c.into() };
                    if tecla(ui, &t, 1.0) {
                        texto.push_str(&t);
                        self.mayus = false;
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if tecla(ui, if self.mayus { "MAYÚS" } else { "Mayús" }, 1.5) {
                self.mayus = !self.mayus;
            }
            if tecla(ui, if self.simbolos { "abc" } else { "@#á" }, 1.5) {
                self.simbolos = !self.simbolos;
            }
            if tecla(ui, "espacio", 4.0) {
                texto.push(' ');
            }
            if tecla(ui, "Borrar", 1.5) {
                texto.pop();
            }
            if tecla(ui, "Vaciar", 1.5) {
                texto.clear();
            }
        });
    }
}
