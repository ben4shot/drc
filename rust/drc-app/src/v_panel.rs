//! Panel: abrir y cerrar la sesión, vincular, elegir el adaptador Wi-Fi y ajustar drc.conf.
//! Lo que necesita root lo ejecuta `drcd` con pkexec, que pide la contraseña.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use eframe::egui::{self, RichText};

use crate::ajustes::{self, Clase, Conf, CAMPOS};
use crate::json::Json;
use crate::{enlace, ui};

const MODOS: [(&str, &str, &str); 4] = [
    ("--solo-mando", "Solo como control", "Sin imagen: botones, sticks y sensores"),
    ("separate", "Escritorio propio", "El mando tiene su aplicación, aparte de tu pantalla"),
    ("extended", "Monitor adicional", "Un monitor más de tu escritorio (Hyprland)"),
    ("mirror", "Duplicar pantalla", "Lo mismo que se ve en tu monitor"),
];
const SIMBOLOS: [&str; 4] = ["♠", "♥", "♦", "♣"];

struct Interfaz {
    nombre: String,
    detalle: String,
    sirve: bool,
}

struct Panel {
    pagina: usize,
    estado: String,
    llega_estado: Receiver<String>,
    interfaces: Vec<Interfaz>,
    lee_interfaces: ui::Tarea<Result<Vec<Interfaz>, String>>,
    conf: Option<Conf>,
    textos: HashMap<&'static str, String>,
    modo: usize,
    codigo: Vec<usize>,
    en_marcha: ui::Tarea<Result<(), String>>,
    aviso: Result<String, String>,
}

fn registro() -> PathBuf {
    let d = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from).join("drcd");
    let _ = fs::create_dir_all(&d);
    d.join("panel.log")
}

fn interfaces() -> Result<Vec<Interfaz>, String> {
    let t = enlace::orden(&["--interfaces", "--json"])?;
    let j = Json::leer(&t).ok_or("no entiendo la respuesta de drcd")?;
    Ok(j.lista()
        .iter()
        .filter_map(|i| {
            Some(Interfaz {
                nombre: i.get("nombre")?.txt()?.into(),
                detalle: i.get("detalle")?.txt()?.into(),
                sirve: matches!(i.get("sirve")?, Json::Bool(true)),
            })
        })
        .collect())
}

/// `drcd` como root. Escribe en un fichero, no en una tubería: así la sesión sigue si se cierra el panel.
fn como_root(args: &[String]) -> Result<(), String> {
    let f = fs::File::create(registro()).map_err(|e| e.to_string())?;
    let f2 = f.try_clone().map_err(|e| e.to_string())?;
    let e = Command::new("pkexec")
        .arg(fs::canonicalize(enlace::drcd()).unwrap_or_else(|_| enlace::drcd()))
        .args(args)
        .stdin(Stdio::null())
        .stdout(f)
        .stderr(f2)
        .status()
        .map_err(|e| format!("pkexec: {e}"))?;
    match e.code() {
        Some(0) => Ok(()),
        Some(126) => Err("No se dio permiso".into()),
        Some(127) => Err("No se pudo pedir la contraseña: hace falta un agente de polkit en tu escritorio".into()),
        _ => Err("drcd terminó con un error; mira el registro".into()),
    }
}

impl Panel {
    fn lanzar(&mut self, ctx: &egui::Context, args: &[&str]) {
        let mut v: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        if let Some(c) = &self.conf {
            v.extend(["--conf".into(), c.ruta.display().to_string()]);
        }
        self.aviso = Ok(String::new());
        self.en_marcha.lanzar(ctx, move || como_root(&v));
    }

    fn sesion(&mut self, ui: &mut egui::Ui) {
        ui.add(egui::Label::new(RichText::new(&self.estado).monospace()));
        ui.separator();
        let abierta = !self.estado.contains("ninguna") && !self.estado.is_empty();
        if abierta {
            if ui::grande(ui, "Cerrar la sesión") {
                // Aparte de `en_marcha`, que sigue ocupada con la propia sesión
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = Command::new("pkexec").arg(enlace::drcd()).arg("--parar").stdin(Stdio::null()).status();
                    ctx.request_repaint();
                });
            }
        } else {
            for (i, (_, n, d)) in MODOS.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.modo, i, *n);
                    ui::nota(ui, *d);
                });
            }
            if ui.add_enabled_ui(!self.en_marcha.activa(), |ui| ui::grande(ui, "Empezar")).inner {
                let m = MODOS[self.modo].0;
                let args = if m == "--solo-mando" { vec![m] } else { vec!["--escritorio", m] };
                self.lanzar(ui.ctx(), &args);
            }
        }
        ui::nota(ui, "Al empezar, enciende el GamePad con POWER si no se enciende solo.");
    }

    fn vincular(&mut self, ui: &mut egui::Ui) {
        ui.label("Solo hace falta una vez, o si vinculaste el mando con otra consola o equipo.");
        ui.label("Elige cuatro símbolos: son los que marcarás en el mando.");
        ui.horizontal(|ui| {
            for (i, s) in SIMBOLOS.iter().enumerate() {
                let b = egui::Button::new(RichText::new(*s).size(30.0)).min_size(egui::vec2(64.0, 56.0));
                if ui.add_enabled(self.codigo.len() < 4, b).clicked() {
                    self.codigo.push(i);
                }
            }
            if ui.button("Borrar").clicked() {
                self.codigo.pop();
            }
        });
        let c: Vec<&str> = (0..4).map(|i| self.codigo.get(i).map_or("_", |s| SIMBOLOS[*s])).collect();
        ui.label(RichText::new(c.join(" ")).size(30.0));
        let puede = self.codigo.len() == 4 && !self.en_marcha.activa();
        if ui.add_enabled_ui(puede, |ui| ui::grande(ui, "Vincular")).inner {
            let c: String = self.codigo.iter().map(|i| i.to_string()).collect();
            self.lanzar(ui.ctx(), &["--vincular", &c]);
        }
        ui::nota(ui, "Cuando el registro diga «Listo», pulsa SYNC detrás del mando y marca los símbolos.");
        self.ver_registro(ui);
    }

    fn adaptador(&mut self, ui: &mut egui::Ui) {
        let actual = self.conf.as_ref().and_then(|c| c.valores.get("WIFI_IFACE").cloned()).unwrap_or_default();
        let mut elegida = None;
        for i in &self.interfaces {
            ui.horizontal(|ui| {
                if ui.add_enabled(i.sirve, egui::RadioButton::new(i.nombre == actual, &i.nombre)).clicked() {
                    elegida = Some(i.nombre.clone());
                }
                ui::nota(ui, &i.detalle);
            });
        }
        if self.interfaces.is_empty() {
            ui.label(if self.lee_interfaces.activa() { "Buscando…" } else { "No hay adaptadores Wi-Fi." });
        }
        if let Some(n) = elegida {
            self.guardar("WIFI_IFACE", &n);
        }
        ui.horizontal(|ui| {
            if ui.button("Buscar otra vez").clicked() {
                self.lee_interfaces.lanzar(ui.ctx(), interfaces);
            }
        });
        ui.separator();
        let libre = !self.en_marcha.activa();
        let modo = MODOS[self.modo];
        ui.label("Arranque más rápido: que NetworkManager no use este adaptador.");
        ui.add_enabled_ui(libre, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Reservarlo para el mando").clicked() {
                    self.lanzar(ui.ctx(), &["--reservar-wifi"]);
                }
                if ui.button("Devolverlo").clicked() {
                    self.lanzar(ui.ctx(), &["--liberar-wifi"]);
                }
            });
            ui.label(format!("Abrir la sesión sola al pulsar POWER en el mando ({}).", modo.1.to_lowercase()));
            ui.horizontal(|ui| {
                if ui.button("Activar").clicked() {
                    let mut a = vec!["--instalar-servicio"];
                    a.extend(if modo.0 == "--solo-mando" { vec![modo.0] } else { vec!["--escritorio", modo.0] });
                    self.lanzar(ui.ctx(), &a);
                }
                if ui.button("Desactivar").clicked() {
                    self.lanzar(ui.ctx(), &["--quitar-servicio"]);
                }
            });
        });
    }

    fn guardar(&mut self, clave: &str, valor: &str) {
        if let Some(c) = &mut self.conf {
            self.aviso = c.guardar(clave, valor).map(|_| "Guardado; se aplica en la próxima sesión.".into());
        }
    }

    fn ajustes(&mut self, ui: &mut egui::Ui) {
        let Some(conf) = &self.conf else {
            ui.colored_label(ui::ROJO, "No se encuentra drc.conf.");
            return;
        };
        ui::nota(ui, conf.ruta.display().to_string());
        let mut cambio: Option<(&'static str, Result<String, String>)> = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let mut grupo = "";
            for c in &CAMPOS {
                if c.grupo != grupo {
                    grupo = c.grupo;
                    ui.heading(grupo);
                }
                let v = conf.valor(c);
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(250.0, 36.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_min_width(250.0);
                        ui.label(c.nombre);
                    });
                    if let Clase::Opciones(o) = c.clase {
                        let visto = o.iter().find(|(k, _)| *k == v).map_or(v.as_str(), |(_, n)| n);
                        egui::ComboBox::from_id_salt(c.clave).selected_text(visto).width(220.0).show_ui(ui, |ui| {
                            for (k, n) in o {
                                if ui.selectable_label(*k == v, *n).clicked() && *k != v {
                                    cambio = Some((c.clave, Ok(k.to_string())));
                                }
                            }
                        });
                    } else {
                        let t = self.textos.entry(c.clave).or_insert_with(|| v.clone());
                        ui.add(egui::TextEdit::singleline(t).desired_width(210.0));
                        if t.trim() != v && ui.button("Guardar").clicked() {
                            cambio = Some((c.clave, ajustes::validar(c, t).map_err(|e| format!("{}: {e}", c.nombre))));
                        }
                    }
                    ui::nota(ui, c.ayuda);
                });
            }
        });
        match cambio {
            Some((k, Ok(v))) => {
                self.textos.insert(k, v.clone());
                self.guardar(k, &v);
            }
            Some((_, Err(e))) => self.aviso = Err(e),
            None => {}
        }
    }

    fn ver_registro(&self, ui: &mut egui::Ui) {
        let b = fs::read(registro()).unwrap_or_default();
        let t = String::from_utf8_lossy(&b[b.len().saturating_sub(16_000)..]).into_owned();
        egui::ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(t).monospace().size(13.0)).extend());
        });
    }
}

impl eframe::App for Panel {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        while let Ok(e) = self.llega_estado.try_recv() {
            self.estado = e;
        }
        match self.lee_interfaces.lista() {
            Some(Ok(v)) => self.interfaces = v,
            Some(Err(e)) => self.aviso = Err(e),
            None => {}
        }
        if let Some(r) = self.en_marcha.lista() {
            self.aviso = r.map(|_| "Terminado.".into());
            self.conf = Conf::cargar(); // vincular lo cambia
        }
        ui::barra(ctx, "", &["Sesión", "Vincular", "Adaptador", "Ajustes", "Registro"], &mut self.pagina);
        egui::TopBottomPanel::bottom("aviso").show(ctx, |ui| {
            ui.horizontal(|ui| {
                match &self.aviso {
                    Ok(t) => ui.label(t),
                    Err(e) => ui.colored_label(ui::ROJO, e),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for (n, q) in [("Probador", "probador"), ("NFC", "nfc"), ("Cámara", "camara"), ("Menú", "menu")] {
                        if ui.button(n).clicked() {
                            if let Ok(mut h) = std::env::current_exe().and_then(|e| Command::new(e).arg(q).spawn()) {
                                std::thread::spawn(move || h.wait());
                            }
                        }
                    }
                });
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| match self.pagina {
            0 => self.sesion(ui),
            1 => self.vincular(ui),
            2 => self.adaptador(ui),
            3 => self.ajustes(ui),
            _ => self.ver_registro(ui),
        });
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}

pub fn abrir(op: ui::Opciones) -> Result<(), String> {
    ui::ventana("Wii U GamePad", [900.0, 560.0], op, move |ctx| {
        let mut p = Panel {
            pagina: op.pagina,
            estado: String::new(),
            llega_estado: ui::vigilar(ctx, Duration::from_secs(3), || enlace::orden(&["--estado"]).unwrap_or_else(|e| e)),
            interfaces: vec![],
            lee_interfaces: Default::default(),
            conf: Conf::cargar(),
            textos: HashMap::new(),
            modo: 0,
            codigo: vec![],
            en_marcha: Default::default(),
            aviso: Ok(String::new()),
        };
        p.lee_interfaces.lanzar(ctx, interfaces);
        p
    })
}
