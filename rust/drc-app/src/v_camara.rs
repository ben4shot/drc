//! Cámara del GamePad: vista, fotos, ajustes del sensor y galería.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

use crate::camara::{self, Ajuste, Decodificador, Montador, Vista, ALTO, ANCHO};
use crate::enlace::{self, Tipo};
use crate::ui;

/// La cámara encendida y decodificándose; se apaga al soltarla.
pub struct Directo {
    pub vista: Arc<Mutex<Vista>>,
    sigue: Arc<AtomicBool>,
    textura: Option<TextureHandle>,
    numero: u64,
}

impl Directo {
    pub fn nuevo(ctx: &egui::Context) -> Self {
        let dec = Decodificador::nuevo();
        let vista = Arc::clone(&dec.vista);
        let sigue = Arc::new(AtomicBool::new(true));
        let (s, s2, v, ctx) = (Arc::clone(&sigue), Arc::clone(&sigue), Arc::clone(&vista), ctx.clone());
        thread::spawn(move || {
            let mut m = Montador::default();
            enlace::paquetes(
                |t, d| {
                    if let Some(c) = (t == Tipo::Camara).then(|| m.paquete(d)).flatten() {
                        dec.cuadro(c);
                    }
                    s.load(Ordering::Relaxed)
                },
                |a| {
                    if a.is_empty() {
                        enlace::enviar("set camera 1");
                    }
                    let mut v = v.lock().unwrap();
                    if !v.aviso.starts_with("Falta") {
                        v.aviso = a.into();
                    }
                    ctx.request_repaint();
                    s2.load(Ordering::Relaxed)
                },
            );
        });
        Self { vista, sigue, textura: None, numero: 0 }
    }

    pub fn mostrar(&mut self, ui: &mut egui::Ui, tam: egui::Vec2, espejo: bool) {
        let v = self.vista.lock().unwrap();
        if v.numero != self.numero {
            self.numero = v.numero;
            let i = ColorImage::from_rgb([ANCHO, ALTO], &v.rgb);
            match &mut self.textura {
                Some(t) => t.set(i, TextureOptions::LINEAR),
                None => self.textura = Some(ui.ctx().load_texture("camara", i, TextureOptions::LINEAR)),
            }
        }
        match &self.textura {
            Some(t) if v.aviso.is_empty() => {
                let (a, b) = if espejo { (1.0, 0.0) } else { (0.0, 1.0) };
                let uv = egui::Rect::from_min_max(egui::pos2(a, 0.0), egui::pos2(b, 1.0));
                ui.add(egui::Image::new((t.id(), tam)).uv(uv));
            }
            _ => {
                let t = if v.aviso.is_empty() { "Esperando la imagen de la cámara…" } else { &v.aviso };
                ui.add_sized(tam, egui::Label::new(t));
            }
        }
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }
}

impl Drop for Directo {
    fn drop(&mut self) {
        self.sigue.store(false, Ordering::Relaxed);
        enlace::enviar("set camera 0");
    }
}

struct Camara {
    pagina: usize,
    directo: Directo,
    ajustes: Vec<Ajuste>,
    espejo: bool,
    aviso: Option<(String, Instant)>,
    dir: PathBuf,
    fotos: Vec<PathBuf>,
    cual: usize,
    foto: Option<(PathBuf, TextureHandle)>,
    borrar: bool,
}

impl Camara {
    fn sacar(&mut self) {
        let rgb = self.directo.vista.lock().unwrap().rgb.clone();
        let t = if rgb.is_empty() {
            "Aún no hay imagen".into()
        } else {
            match camara::guardar(&self.dir, &if self.espejo { camara::espejar(&rgb) } else { rgb }) {
                Ok(p) => format!("Guardada: {}", p.display()),
                Err(e) => format!("No se pudo guardar: {e}"),
            }
        };
        self.aviso = Some((t, Instant::now()));
    }

    fn galeria(&mut self, ui: &mut egui::Ui) {
        let Some(ruta) = self.fotos.get(self.cual).cloned() else {
            ui.label(format!("Todavía no hay fotos en {}", self.dir.display()));
            return;
        };
        if self.foto.as_ref().is_none_or(|(p, _)| *p != ruta) {
            self.foto = camara::abrir(&ruta).map(|(w, h, rgb)| {
                (ruta.clone(), ui.ctx().load_texture("foto", ColorImage::from_rgb([w, h], &rgb), TextureOptions::LINEAR))
            });
        }
        let mut ir = self.cual;
        ui.horizontal(|ui| {
            if ui.add_enabled(self.cual > 0, egui::Button::new("Más nueva")).clicked() {
                ir -= 1;
            }
            if ui.add_enabled(self.cual + 1 < self.fotos.len(), egui::Button::new("Más antigua")).clicked() {
                ir += 1;
            }
            ui.label(format!("{} de {}", self.cual + 1, self.fotos.len()));
            if ui.button(if self.borrar { "¿Seguro? Borrar" } else { "Borrar" }).clicked() {
                if self.borrar {
                    if let Err(e) = std::fs::remove_file(&ruta) {
                        self.aviso = Some((format!("No se pudo borrar: {e}"), Instant::now()));
                    }
                    self.fotos = camara::fotos(&self.dir);
                    ir = ir.min(self.fotos.len().saturating_sub(1));
                }
                self.borrar = !self.borrar;
            }
        });
        if ir != self.cual {
            self.cual = ir;
            self.borrar = false;
        }
        match &self.foto {
            Some((_, t)) => {
                ui.add(egui::Image::new(t).max_size(ui.available_size()));
            }
            None => {
                ui.label("No se puede abrir esta foto.");
            }
        }
    }
}

impl eframe::App for Camara {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let antes = self.pagina;
        ui::barra(ctx, "Cámara", &["Directo", "Fotos"], &mut self.pagina);
        if self.pagina != antes {
            (self.fotos, self.cual, self.borrar) = (camara::fotos(&self.dir), 0, false);
        }
        if let Some((t, _)) = self.aviso.as_ref().filter(|(_, t)| t.elapsed() < Duration::from_secs(4)) {
            egui::TopBottomPanel::bottom("aviso").show(ctx, |ui| ui.label(t));
        }
        if self.pagina == 1 {
            egui::CentralPanel::default().show(ctx, |ui| self.galeria(ui));
            return;
        }
        egui::SidePanel::right("ajustes").exact_width(290.0).resizable(false).show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui::grande(ui, "Hacer foto") {
                    self.sacar();
                }
                ui.checkbox(&mut self.espejo, "Espejo");
            });
            egui::Grid::new("sensor").show(ui, |ui| {
                for a in &mut self.ajustes {
                    ui.label(a.nombre);
                    let orden = if ui.button("−").clicked() {
                        Some(a.mover(-1))
                    } else if ui.add(egui::Button::new(a.texto()).min_size(egui::vec2(66.0, 0.0))).clicked() {
                        Some(a.restablecer())
                    } else if ui.button("+").clicked() {
                        Some(a.mover(1))
                    } else {
                        None
                    };
                    if let Some(o) = orden {
                        enlace::enviar(&o);
                    }
                    ui.end_row();
                }
            });
            ui::nota(ui, format!("Toca un valor para restablecerlo.  {:.0} fps", self.directo.vista.lock().unwrap().fps));
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            let d = ui.available_size();
            let k = (d.x / ANCHO as f32).min(d.y / ALTO as f32);
            self.directo.mostrar(ui, egui::vec2(ANCHO as f32 * k, ALTO as f32 * k), self.espejo);
        });
    }
}

pub fn abrir(op: ui::Opciones) -> Result<(), String> {
    ui::ventana("Cámara del GamePad", [854.0, 480.0], op, move |ctx| {
        let dir = camara::carpeta();
        Camara {
            pagina: op.pagina,
            directo: Directo::nuevo(ctx),
            ajustes: camara::ajustes(),
            espejo: false,
            aviso: None,
            fotos: camara::fotos(&dir),
            dir,
            cual: 0,
            foto: None,
            borrar: false,
        }
    })
}
