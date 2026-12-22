//! Probador: todo lo que tiene el GamePad, comprobado en vivo.

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, vec2, Color32, Pos2, Rect, Sense, Stroke};

use crate::enlace::{self, Tipo};
use crate::pad::{self, Marca, Probador};
use crate::v_camara::Directo;
use crate::{nfc, ui};

struct Ventana {
    pagina: usize,
    p: Arc<Mutex<Probador>>,
    auto: ui::Tarea<Vec<(&'static str, bool, String)>>,
    orden: ui::Tarea<(&'static str, bool, String)>,
    camara: Option<Directo>,
    graba: Option<Instant>,
    grabado: Vec<i16>,
    aviso: String,
}

/// Suena por la salida de audio en uso (la del mando si la sesión la tiene puesta).
fn sonar(muestras: Vec<i16>, hz: u32) {
    std::thread::spawn(move || {
        let ruta = std::env::temp_dir().join(format!("drc-app-{}.wav", std::process::id()));
        if std::fs::write(&ruta, pad::wav(&muestras, hz)).is_ok() {
            for p in ["pw-play", "paplay", "aplay"] {
                if Command::new(p).arg(&ruta).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
                    break;
                }
            }
            let _ = std::fs::remove_file(&ruta);
        }
    });
}

fn tono() -> Vec<i16> {
    (0..48_000).map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 8000.0) as i16).collect()
}

fn color(m: Marca) -> Color32 {
    match m {
        Marca::Pendiente => ui::GRIS,
        Marca::Bien => ui::VERDE,
        Marca::Fallo => ui::ROJO,
    }
}

impl Ventana {
    fn resumen(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.add_enabled_ui(!self.auto.activa(), |ui| ui::grande(ui, "Comprobar")).inner {
                self.auto.lanzar(ui.ctx(), || pad::automaticas(&enlace::estado(), pad::preguntar_al_mando));
            }
            if ui.button("Guardar informe").clicked() {
                let ruta = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("informe-gamepad.txt");
                self.aviso = match std::fs::write(&ruta, self.p.lock().unwrap().informe()) {
                    Ok(_) => format!("Guardado en {}", ruta.display()),
                    Err(e) => format!("No se pudo guardar: {e}"),
                };
            }
            if self.auto.activa() {
                ui.spinner();
            }
            ui.label(&self.aviso);
        });
        let p = self.p.lock().unwrap();
        ui.label(format!("{} bien, {} con fallo, {} pendientes", p.cuenta(Marca::Bien), p.cuenta(Marca::Fallo), p.cuenta(Marca::Pendiente)));
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            egui::Grid::new("pruebas").striped(true).num_columns(3).show(ui, |ui| {
                for q in &p.pruebas {
                    ui.colored_label(color(q.marca), q.marca.texto());
                    ui.label(q.titulo);
                    ui::nota(ui, &q.detalle);
                    ui.end_row();
                }
            });
        });
    }

    fn botones(&self, ui: &mut egui::Ui) {
        let p = self.p.lock().unwrap();
        ui.horizontal_wrapped(|ui| {
            for (n, b) in pad::BOTONES {
                let c = if p.ahora.botones & b != 0 {
                    ui::ACENTO
                } else if p.pulsados & b != 0 {
                    Color32::from_rgb(0x2c, 0x5a, 0x3a)
                } else {
                    Color32::from_rgb(0x2a, 0x30, 0x3a)
                };
                ui.add(egui::Button::new(n).fill(c).min_size(vec2(72.0, 44.0)).sense(Sense::hover()));
            }
        });
        ui::nota(ui, "Azul: pulsado ahora. Verde: ya probado. POWER apaga el mando si lo mantienes pulsado.");
        ui.horizontal(|ui| {
            for (i, n) in ["Izquierdo", "Derecho"].iter().enumerate() {
                let (x, y) = (p.ahora.sticks[2 * i], p.ahora.sticks[2 * i + 1]);
                let (r, pintor) = ui.allocate_painter(vec2(170.0, 170.0), Sense::hover());
                let c = r.rect.center();
                pintor.circle_stroke(c, 78.0, Stroke::new(2.0_f32, ui::GRIS));
                pintor.circle_filled(c + vec2(x, -y) * 70.0, 12.0, ui::ACENTO);
                ui.label(format!("{n}\nx {x:+.2}\ny {y:+.2}"));
            }
            ui.label(format!("{}/8 direcciones", p.direcciones()));
        });
    }

    fn tactil(&self, ui: &mut egui::Ui) {
        let mut p = self.p.lock().unwrap();
        ui.horizontal(|ui| {
            ui.label(format!("Zonas tocadas: {}/9", p.zonas.len()));
            if let Some((x, y, f)) = p.ahora.toque {
                ui.label(format!("x {x:.0}  y {y:.0}  presión {f}"));
            }
            if ui.button("Limpiar").clicked() {
                p.trazo.clear();
            }
        });
        let d = ui.available_size();
        let k = (d.x / 854.0).min(d.y / 480.0);
        let (r, pintor) = ui.allocate_painter(vec2(854.0, 480.0) * k, Sense::hover());
        let o = r.rect.min;
        for z in 0..9u8 {
            let q = Rect::from_min_size(o + vec2((z % 3) as f32 * 854.0 / 3.0, (z / 3) as f32 * 160.0) * k, vec2(854.0 / 3.0, 160.0) * k).shrink(2.0);
            let c = if p.zonas.contains(&z) { Color32::from_rgb(0x24, 0x44, 0x2e) } else { Color32::from_rgb(0x22, 0x28, 0x31) };
            pintor.rect_filled(q, 4.0, c);
        }
        for t in p.trazo.split(Option::is_none) {
            let l: Vec<Pos2> = t.iter().flatten().map(|(x, y)| o + vec2(*x, *y) * k).collect();
            pintor.line(l, Stroke::new(3.0_f32, ui::ACENTO));
        }
    }

    fn sensores(&self, ui: &mut egui::Ui) {
        let p = self.p.lock().unwrap();
        for (titulo, v, max, u) in [("Acelerómetro", p.ahora.acel, 2.0, "g"), ("Giroscopio", p.ahora.giro, 300.0, "°/s")] {
            ui.heading(titulo);
            for (e, x) in ["X", "Y", "Z"].iter().zip(v) {
                ui.horizontal(|ui| {
                    ui.label(*e);
                    let (r, pintor) = ui.allocate_painter(vec2(400.0, 20.0), Sense::hover());
                    pintor.rect_filled(r.rect, 3.0, Color32::from_rgb(0x22, 0x28, 0x31));
                    let c = r.rect.center();
                    let f = Pos2::new(c.x + (x / max).clamp(-1.0, 1.0) * 200.0, r.rect.bottom());
                    pintor.rect_filled(Rect::from_two_pos(Pos2::new(c.x, r.rect.top()), f), 3.0, ui::ACENTO);
                    ui.label(format!("{x:+.2} {u}"));
                });
            }
        }
        ui::nota(ui, "Mueve y gira el mando para comprobarlos.");
    }

    fn audio(&mut self, ui: &mut egui::Ui) {
        let nivel = self.p.lock().unwrap().micro;
        ui.heading("Micrófono");
        ui.add(egui::ProgressBar::new(nivel).desired_width(400.0));
        ui.horizontal(|ui| {
            if let Some(t) = self.graba {
                ui.label(format!("Grabando… {:.0} s", (4.0 - t.elapsed().as_secs_f32()).max(0.0)));
                if t.elapsed() > Duration::from_secs(4) {
                    self.graba = None;
                    self.grabado = self.p.lock().unwrap().grabando.take().unwrap_or_default();
                }
            } else {
                if ui.button("Grabar 4 s").clicked() {
                    self.p.lock().unwrap().grabando = Some(vec![]);
                    self.graba = Some(Instant::now());
                }
                if ui.add_enabled(!self.grabado.is_empty(), egui::Button::new("Escuchar")).clicked() {
                    sonar(self.grabado.clone(), 16_000);
                }
            }
        });
        ui.heading("Altavoces");
        ui.horizontal(|ui| {
            if ui.button("Tocar un tono").clicked() {
                sonar(tono(), 48_000);
            }
            self.persona(ui, "altavoces", "¿Se oye en el mando?");
        });
    }

    /// Lo que solo puede decir quien tiene el mando.
    fn persona(&self, ui: &mut egui::Ui, clave: &str, pregunta: &str) {
        let mut p = self.p.lock().unwrap();
        ui.colored_label(color(p.prueba(clave).marca), pregunta);
        for (t, bien) in [("Sí", true), ("No", false)] {
            if ui.button(t).clicked() {
                p.marcar(clave, bien, "según quien lo prueba");
            }
        }
    }

    fn otros(&mut self, ui: &mut egui::Ui) {
        let mandar = |ui: &mut egui::Ui, t: &str, o: &str| {
            if ui.button(t).clicked() {
                enlace::enviar(o);
            }
        };
        ui.horizontal(|ui| {
            mandar(ui, "Vibrar", "vibrate 500");
            self.persona(ui, "vibracion", "¿Vibra?");
        });
        ui.horizontal(|ui| {
            for n in 1..=5 {
                mandar(ui, &format!("Brillo {n}"), &format!("set backlight {n}"));
            }
            self.persona(ui, "pantalla", "¿Cambia?");
        });
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.orden.activa(), egui::Button::new("Buscar etiqueta NFC (20 s)")).clicked() {
                self.orden.lanzar(ui.ctx(), || match nfc::detectar(&mut nfc::por_drcd, Duration::from_secs(20)) {
                    Some(e) => ("nfc", true, e.uid),
                    None => ("nfc", false, "ninguna etiqueta en 20 s".into()),
                });
            }
            if self.orden.activa() {
                ui.spinner();
            }
            ui::nota(ui, &self.p.lock().unwrap().prueba("nfc").detalle);
        });
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let mut e: Vec<_> = enlace::estado().into_iter().collect();
            e.sort();
            ui::nota(ui, e.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n"));
        });
    }
}

impl eframe::App for Ventana {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        for (c, b, d) in self.auto.lista().into_iter().flatten().chain(self.orden.lista()) {
            self.p.lock().unwrap().marcar(c, b, d);
        }
        ui::barra(ctx, "", &["Resumen", "Botones", "Táctil", "Sensores", "Audio", "Cámara", "Otros"], &mut self.pagina);
        let aviso = self.p.lock().unwrap().aviso.clone();
        if !aviso.is_empty() {
            egui::TopBottomPanel::bottom("aviso").show(ctx, |ui| ui.colored_label(ui::ROJO, aviso));
        }
        if self.pagina != 5 {
            self.camara = None;
        }
        egui::CentralPanel::default().show(ctx, |ui| match self.pagina {
            0 => self.resumen(ui),
            1 => self.botones(ui),
            2 => self.tactil(ui),
            3 => self.sensores(ui),
            4 => self.audio(ui),
            5 => {
                let d = ui.available_size();
                let k = (d.x / 640.0).min(d.y / 480.0);
                let c = self.camara.get_or_insert_with(|| Directo::nuevo(ctx));
                c.mostrar(ui, vec2(640.0, 480.0) * k, false);
                let n = c.vista.lock().unwrap().numero;
                if n > 0 {
                    self.p.lock().unwrap().cuadros(n);
                }
            }
            _ => self.otros(ui),
        });
        ctx.request_repaint_after(Duration::from_millis(if self.pagina == 0 { 250 } else { 33 }));
    }
}

impl Drop for Ventana {
    fn drop(&mut self) {
        enlace::enviar("set mic 0");
    }
}

pub fn abrir(op: ui::Opciones) -> Result<(), String> {
    ui::ventana("Probador del GamePad", [854.0, 480.0], op, move |_| {
        let p = Arc::new(Mutex::new(Probador::nuevo()));
        let (a, b) = (Arc::clone(&p), Arc::clone(&p));
        std::thread::spawn(move || {
            enlace::paquetes(
                |t, d| {
                    let mut p = a.lock().unwrap();
                    match t {
                        Tipo::Entrada => {
                            if let Some(e) = pad::entrada(d) {
                                p.entrada(e);
                            }
                        }
                        Tipo::Micro => {
                            if let Some((n, s)) = pad::micro(d) {
                                p.sonido(n, &s);
                            }
                        }
                        Tipo::Camara => {}
                    }
                    true
                },
                |x| {
                    if x.is_empty() {
                        enlace::enviar("set mic 1");
                    }
                    b.lock().unwrap().aviso = x.into();
                    true
                },
            )
        });
        Ventana {
            pagina: op.pagina,
            p,
            auto: Default::default(),
            orden: Default::default(),
            camara: None,
            graba: None,
            grabado: vec![],
            aviso: String::new(),
        }
    })
}
