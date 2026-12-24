//! Las ventanitas: propiedades, filtros, transformación, audio avanzado, transición y ajustes.
use crate::guide::TOPICS;
use crate::model::*;
use crate::ui::{ACCENT, App, bold, Capture, Tab, DIM, RED, help_button, icon_button, reorder, shift};
use crate::panes::Pane;
use crate::{audio, kit, obsws, text, video, win};
use egui::{Color32, DragValue, Grid, RichText, ScrollArea, Slider, Ui};
use std::path::PathBuf;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
pub enum Target {
    Source(Id),
    Scene(Id),
}

/// Las secciones de Ajustes. Las que traen dirección son páginas del panel.
const SECTIONS: [(&str, &str); 11] = [
    ("Plataformas", "/config"),
    ("Transmisión", ""),
    ("Bitrate", "/config#prioridades"),
    ("Delay", "/delay"),
    ("Bot", "/bot"),
    ("Grabación", ""),
    ("Video", ""),
    ("Atajos", ""),
    ("Stream Deck y celular", "/config#botonera"),
    ("Consumo", "/metricas"),
    ("General", ""),
];

pub enum Dialog {
    Source(Id),
    /// De quién, y el filtro elegido.
    Filters(Target, Id),
    /// Escena e ítem.
    Transform(Id, Id),
    Audio,
    /// De todas, o la propia de una escena.
    Transition(Option<Id>),
    /// El nombre de la sección.
    Settings(&'static str),
    /// Título y categoría del canal.
    Channel,
    /// Las colecciones de OBS que hay y, cuando ya se trajo una, qué revisar.
    Obs(Vec<(String, PathBuf)>, Option<Vec<String>>),
    Rename(Target, String),
    /// Cómo se usa la app.
    Guide,
    Quit,
}

/// Lo que hay para elegir en esta PC. Se busca en otro hilo al abrir un diálogo, porque tarda.
#[derive(Clone, Default)]
pub struct Lists {
    screens: Vec<(String, String)>,
    windows: Vec<win::Window>,
    cameras: Vec<String>,
    /// Cámara y sus modos.
    modes: (String, Vec<(u32, u32, u32)>),
    inputs: Vec<String>,
    outputs: Vec<String>,
    fonts: Vec<String>,
}

impl App {
    /// Una sección de Ajustes, por su nombre.
    pub fn open_section(&mut self, name: &'static str) {
        self.page_url = SECTIONS.iter().find(|s| s.0 == name).map_or("", |s| s.1).into();
        self.open(Dialog::Settings(name));
    }

    /// Abre el lugar donde está una página del panel: su sección de Ajustes, su ventanita o su pestaña.
    pub fn open_page(&mut self, url: &str) {
        let path = url.split('#').next().unwrap_or(url);
        let section = SECTIONS.iter().find(|s| s.1 == url).or_else(|| SECTIONS.iter().find(|s| s.1 == path));
        match path {
            "/pantallas" => return (self.tab, self.dialog) = (Tab::Screens, None),
            "/chat" => return self.layout.show(Pane::Chat, true),
            "/canal" => self.open(Dialog::Channel),
            _ => {
                let Some(s) = section else { return };
                self.open(Dialog::Settings(s.0));
            }
        }
        self.page_url = url.into();
    }

    pub fn open(&mut self, d: Dialog) {
        self.dialog = Some(d);
        let lists = self.lists.clone();
        std::thread::spawn(move || {
            let _ = wasapi::initialize_mta();
            let screens = win::screens().into_iter().map(|s| (s.id.clone(), s.label())).collect();
            let (windows, inputs, outputs) = (win::windows(), audio::devices(wasapi::Direction::Capture), audio::devices(wasapi::Direction::Render));
            let fonts = text::fonts();
            {
                let mut l = lists.lock();
                (l.screens, l.windows, l.inputs, l.outputs, l.fonts) = (screens, windows, inputs, outputs, fonts);
            }
            let cameras = video::cameras();
            lists.lock().cameras = cameras;
        });
    }

    pub fn dialogs(&mut self, ctx: &egui::Context) {
        let area = ctx.content_rect();
        let Some(mut d) = self.dialog.take() else { return };
        let name = |t: &Target| match t {
            Target::Source(id) => self.p.source(*id).map(|s| s.name.clone()),
            Target::Scene(id) => self.p.scene(*id).map(|s| s.name.clone()),
        };
        let title = match &d {
            Dialog::Source(id) => name(&Target::Source(*id)).map(|n| format!("Propiedades de {n}")),
            Dialog::Filters(t, _) => name(t).map(|n| format!("Filtros de {n}")),
            Dialog::Transform(s, i) => self.p.scene(*s).and_then(|s| s.items.iter().find(|x| x.id == *i)).map(|_| "Transformar".into()),
            Dialog::Audio => Some("Audio avanzado".into()),
            Dialog::Transition(None) => Some("Transición entre escenas".into()),
            Dialog::Transition(Some(id)) => name(&Target::Scene(*id)).map(|n| format!("Transición al entrar a {n}")),
            Dialog::Settings(_) => Some("Ajustes".into()),
            Dialog::Channel => Some("Título y categoría".into()),
            Dialog::Obs(..) => Some("Traer escenas de OBS".into()),
            Dialog::Rename(t, _) => name(t).map(|_| "Renombrar".into()),
            Dialog::Guide => Some("Cómo usar Rust Live".into()),
            Dialog::Quit => Some("¿Cortar y salir?".into()),
        };
        let Some(title) = title else { return }; // lo borraron mientras estaba abierto
        let width: f32 = match d {
            Dialog::Settings(_) => 980.,
            Dialog::Audio | Dialog::Channel | Dialog::Guide => 860.,
            Dialog::Filters(..) => 620.,
            Dialog::Rename(..) | Dialog::Quit => 300.,
            _ => 440.,
        };
        // adentro llevan una página, que tiene su propio desplazamiento
        let tall = matches!(d, Dialog::Settings(_) | Dialog::Channel | Dialog::Guide);
        let height = if matches!(d, Dialog::Quit) { 112. } else if width < 400. { 90. } else if tall { (area.height() - 120.).min(700.) } else { 400. };
        let (mut open, mut done) = (true, false);
        let shown = egui::Window::new(title)
            .id(egui::Id::new("dialogo").with(std::mem::discriminant(&d)))
            .collapsible(false)
            .default_width(width)
            .default_height(height)
            .default_pos(area.center() - egui::vec2(width / 2., if tall { height / 2. + 20. } else { 260. }))
            .constrain_to(area)
            .vscroll(!tall)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(width.min(area.width() - 40.));
                done = self.dialog_body(ui, &mut d);
            });
        self.dialog_layer = shown.map(|r| r.response.layer_id);
        let escape = !ctx.egui_wants_keyboard_input() && self.capture.is_none() && ctx.memory(|m| m.top_modal_layer().is_none()) && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if !open || done || escape {
            self.capture = None;
        } else if self.dialog.is_none() {
            self.dialog = Some(d);
        }
    }

    /// Devuelve si ya se puede cerrar.
    fn dialog_body(&mut self, ui: &mut Ui, d: &mut Dialog) -> bool {
        let lists = self.lists.lock().clone();
        match d {
            Dialog::Source(id) => {
                let Some(s) = self.p.source_mut(*id) else { return true };
                form(ui, "fuente", |ui| kind_form(ui, &mut s.kind, &lists, &self.lists));
                if matches!(s.kind, Kind::Media { .. } | Kind::Browser { .. } | Kind::Slideshow { .. }) && ui.button("Volver a empezar").clicked() {
                    self.sh.restart.lock().push(*id);
                }
            }
            Dialog::Filters(t, sel) => self.filters(ui, *t, sel),
            Dialog::Transform(scene, item) => {
                if let Some(it) = self.p.scene_mut(*scene).and_then(|s| s.items.iter_mut().find(|i| i.id == *item)) {
                    form(ui, "transformar", |ui| transform_form(ui, it));
                }
            }
            Dialog::Audio => self.advanced_audio(ui, &lists),
            Dialog::Transition(None) => transition_form(ui, &mut self.p.transition),
            Dialog::Transition(Some(id)) => {
                let general = self.p.transition.clone();
                let Some(s) = self.p.scene_mut(*id) else { return true };
                let mut own = s.transition.is_some();
                if ui.checkbox(&mut own, "Usar una transición propia para esta escena").changed() {
                    s.transition = own.then_some(general);
                }
                if let Some(t) = &mut s.transition {
                    transition_form(ui, t);
                }
            }
            Dialog::Settings(tab) => self.settings(ui, tab),
            Dialog::Channel => self.page(ui),
            Dialog::Obs(all, done) => return self.obs(ui, all, done),
            Dialog::Rename(t, text) => {
                let r = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
                if ui.memory(|m| m.focused().is_none()) && !r.lost_focus() {
                    r.request_focus();
                }
                let ok = ui.button("Listo").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                if ok && !text.trim().is_empty() {
                    let name = match t {
                        Target::Source(id) => self.p.source_mut(*id).map(|s| &mut s.name),
                        Target::Scene(id) => self.p.scene_mut(*id).map(|s| &mut s.name),
                    };
                    if let Some(n) = name {
                        *n = text.trim().into();
                    }
                }
                return ok;
            }
            Dialog::Guide => return self.guide(ui),
            Dialog::Quit => {
                ui.label("Estás transmitiendo o grabando. Si salís se corta; la grabación queda guardada.");
                let mut stay = false;
                ui.horizontal(|ui| {
                    stay = ui.button("Seguir").clicked();
                    if ui.add(egui::Button::new(RichText::new("Cortar y salir").color(Color32::WHITE)).fill(RED)).clicked() {
                        self.leave();
                    }
                });
                return stay;
            }
        }
        false
    }

    fn filters(&mut self, ui: &mut Ui, t: Target, sel: &mut Id) {
        let others: Vec<(Id, String)> =
            self.p.sources.iter().filter(|s| s.kind.has_audio() && t != Target::Source(s.id)).map(|s| (s.id, s.name.clone())).collect();
        let Project { scenes, sources, next_id, .. } = &mut self.p;
        let fx = match t {
            Target::Scene(id) => scenes.iter_mut().find(|s| s.id == id).map(|s| &mut s.fx),
            Target::Source(id) => {
                let Some(s) = sources.iter_mut().find(|s| s.id == id) else { return };
                if s.kind.has_audio() {
                    filter_list(ui, "Efectos de sonido", &mut s.afx, AudioFx::all(), AudioFx::label, next_id, sel, |ui, f| {
                        if audio_fx(ui, &mut f.fx, &others) {
                            *self.sh.open_vst.lock() = Some((id, f.id));
                        }
                    });
                }
                s.kind.has_video().then_some(&mut s.fx)
            }
        };
        if let Some(fx) = fx {
            filter_list(ui, "Efectos de video", fx, VideoFx::all(), VideoFx::label, next_id, sel, |ui, f| video_fx(ui, &mut f.fx));
        }
    }

    fn advanced_audio(&mut self, ui: &mut Ui, lists: &Lists) {
        let capture = &mut self.capture;
        ScrollArea::horizontal().show(ui, |ui| {
            Grid::new("audio").striped(true).spacing([14., 8.]).show(ui, |ui| {
                for t in ["Fuente", "Volumen (dB)", "Mono", "Balance", "Retraso (ms)", "Monitoreo", "Pistas", "Tecla para hablar"] {
                    ui.colored_label(DIM, t);
                }
                ui.end_row();
                for s in self.p.sources.iter_mut().filter(|s| s.kind.has_audio()) {
                    let a = &mut s.audio;
                    ui.add(egui::Label::new(&s.name).truncate());
                    ui.add(DragValue::new(&mut a.db).range(-100. ..=26.).speed(0.1).max_decimals(1));
                    ui.checkbox(&mut a.mono, "");
                    if ui.add(Slider::new(&mut a.balance, -1. ..=1.).show_value(false)).on_hover_text("Doble clic: centro").double_clicked() {
                        a.balance = 0.;
                    }
                    ui.add(DragValue::new(&mut a.offset_ms).range(0..=5000));
                    combo_in(ui, ("monitoreo", s.id), &mut a.monitor, Monitor::ALL, Monitor::label);
                    ui.horizontal(|ui| tracks(ui, &mut a.tracks));
                    let waiting = matches!(capture, Some((Capture::PushToTalk(id), _)) if *id == s.id);
                    let text = match a.push_to_talk {
                        _ if waiting => "Apretá una tecla…".into(),
                        0 => "Siempre abierto".into(),
                        k => win::key_name(k),
                    };
                    if ui.button(text).on_hover_text("Solo suena mientras la mantenés apretada. Escape: siempre abierto.").clicked() {
                        *capture = Some((Capture::PushToTalk(s.id), vec![]));
                    }
                    ui.end_row();
                }
            });
        });
        form(ui, "monitoreo", |ui| pick(ui, "Escuchar el monitoreo en", &mut self.p.settings.monitor_device, &names(&lists.outputs), "Predeterminado"));
    }

    /// La página de `self.page_url`, en lo que queda de la ventanita.
    fn page(&mut self, ui: &mut Ui) {
        let r = ui.available_rect_before_wrap();
        ui.allocate_rect(r, egui::Sense::hover());
        self.kit_page(ui, r);
        self.page_at = Some(r);
    }

    fn obs(&mut self, ui: &mut Ui, all: &[(String, PathBuf)], done: &Option<Vec<String>>) -> bool {
        if let Some(notes) = done {
            ui.label("Listo, tus escenas ya están acá. Con Ctrl+Z vuelve todo como estaba.");
            ui.add_space(6.);
            ui.label(RichText::new("Para revisar").strong());
            notes.iter().for_each(|n| _ = ui.label(format!("•  {n}")));
            ui.add_space(6.);
            return ui.button("Entendido").clicked();
        }
        ui.label("Trae las escenas, las fuentes, los filtros, el audio y la transición. Las escenas que ya tenés acá se quedan, y en OBS no se cambia nada.");
        ui.add_space(6.);
        let mut chosen = None;
        for (name, path) in all {
            if ui.add(egui::Button::new(name.as_str()).min_size(egui::vec2(220., 30.))).clicked() {
                chosen = Some(Some(path.clone()));
            }
        }
        if all.is_empty() {
            ui.colored_label(DIM, "No se encontró OBS en esta PC. Si tenés la colección en un archivo, en OBS es Colección de escenas → Exportar.");
        }
        ui.add_space(6.);
        if ui.button("Otro archivo…").clicked() {
            chosen = Some(None);
        }
        if let Some(path) = chosen {
            let sh = self.sh.clone();
            std::thread::spawn(move || {
                let _ = wasapi::initialize_mta();
                let Some(path) = path.or_else(|| rfd::FileDialog::new().add_filter("Colección de OBS", &["json"]).pick_file()) else { return };
                sh.send(match crate::obs::read(&path) {
                    Ok(j) => crate::Cmd::Import(Box::new((j, crate::obs::Devices::now()))),
                    Err(e) => crate::Cmd::Error(e),
                });
            });
        }
        false
    }

    fn settings(&mut self, ui: &mut Ui, tab: &mut &'static str) {
        egui::Panel::left("secciones").resizable(false).exact_size(200.).frame(egui::Frame::new().inner_margin(egui::Margin { right: 10, ..Default::default() })).show(ui, |ui| {
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                for (name, url) in SECTIONS {
                    let r = ui.add(egui::Button::selectable(*tab == name, name).min_size(egui::vec2(0., 28.)));
                    if r.clicked() {
                        (*tab, self.page_url) = (name, url.into());
                        self.capture = None;
                    }
                    if *tab == name {
                        let at = egui::Rect::from_min_max(r.rect.right_top() - egui::vec2(28., 0.), r.rect.right_bottom());
                        if ui.put(at, help_button()).on_hover_text("Cómo se usa").clicked() {
                            if url.is_empty() {
                                ui.data_mut(|d| _ = d.insert_temp(help_id(), name));
                            } else {
                                self.page_dock.help();
                            }
                        }
                    }
                }
            });
        });
        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(egui::Margin { left: 10, ..Default::default() })).show(ui, |ui| {
            if SECTIONS.iter().any(|s| s.0 == *tab && !s.1.is_empty()) {
                return self.page(ui);
            }
            page_style(ui);
            // mismos márgenes que las páginas del panel
            let margin = egui::Margin { left: 12, right: 22, top: 12, bottom: 12 };
            ScrollArea::vertical().id_salt(*tab).auto_shrink(false).show(ui, |ui| egui::Frame::new().inner_margin(margin).show(ui, |ui| self.section(ui, tab)));
        });
        help(ui.ctx());
    }

    /// La guía: se puede leer de corrido, con Siguiente, o ir directo a un tema.
    fn guide(&mut self, ui: &mut Ui) -> bool {
        let (mut done, last) = (false, TOPICS.len() - 1);
        egui::Panel::left("temas").resizable(false).exact_size(170.).frame(egui::Frame::new().inner_margin(egui::Margin { right: 10, ..Default::default() })).show(ui, |ui| {
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                for (n, (name, _)) in TOPICS.iter().enumerate() {
                    if ui.add(egui::Button::selectable(self.topic == n, *name).min_size(egui::vec2(0., 28.))).clicked() {
                        self.topic = n;
                    }
                }
            });
        });
        page_style(ui);
        egui::Panel::bottom("pasos").show_separator_line(false).frame(egui::Frame::new().inner_margin(egui::Margin { left: 22, right: 22, top: 10, bottom: 4 })).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(DIM, format!("{} de {}", self.topic + 1, last + 1));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let next = if self.topic < last { "Siguiente" } else { "Listo" };
                    if ui.add(egui::Button::new(bold(next).color(Color32::WHITE)).fill(ACCENT)).clicked() {
                        done = self.topic == last;
                        self.topic = if done { 0 } else { self.topic + 1 };
                    }
                    if self.topic > 0 && action(ui, "Anterior").clicked() {
                        self.topic -= 1;
                    }
                });
            });
        });
        let mut go = None;
        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(egui::Margin { left: 10, ..Default::default() })).show(ui, |ui| {
            let margin = egui::Margin { left: 12, right: 22, top: 12, bottom: 0 };
            ScrollArea::vertical().id_salt(self.topic).auto_shrink(false).show(ui, |ui| egui::Frame::new().inner_margin(margin).show(ui, |ui| {
                for c in TOPICS[self.topic].1 {
                    card(ui, c.title, "", |ui| {
                        for (n, t) in c.steps.iter().enumerate() {
                            ui.horizontal_top(|ui| {
                                ui.add_sized([14., 18.], egui::Label::new(bold(&(n + 1).to_string()).color(ACCENT)));
                                ui.vertical(|ui| ui.label(*t));
                            });
                        }
                        if let Some((text, to)) = c.go
                            && action(ui, text).clicked()
                        {
                            go = Some(to);
                        }
                    });
                }
            }));
        });
        match go {
            Some(page) if page.starts_with('/') => {
                self.open_page(page);
                return true;
            }
            Some(section) => self.open_section(section),
            None => {}
        }
        done
    }

    fn section(&mut self, ui: &mut Ui, tab: &str) {
        let busy = self.sh.outputs.lock().any();
        let s = &mut self.p.settings;
        match tab {
            "Transmisión" => {
                if busy {
                    notice(ui, "Los cambios valen desde la próxima transmisión.");
                }
                card(ui, "Destino", "A dónde sale lo que transmitís.", |ui| {
                    ui.radio_value(&mut s.stream.via_kit, true, "Mis plataformas (varias a la vez y con delay)");
                    ui.radio_value(&mut s.stream.via_kit, false, "Un servidor directo (sin delay)");
                    if !s.stream.via_kit {
                        ui.columns(2, |c| {
                            field(&mut c[0], "Servidor", |ui| text_box(ui, &mut s.stream.url, ui.available_width(), |t| t.hint_text("rtmp://…")));
                            field(&mut c[1], "Clave", |ui| text_box(ui, &mut s.stream.key, ui.available_width(), |t| t.password(true)));
                        });
                    }
                });
                card(ui, "Calidad", "Más bitrate se ve mejor y pide más subida. El de cada plataforma se cambia en Bitrate.", |ui| {
                    let h264 = [Encoder::Auto, Encoder::NvH264, Encoder::X264, Encoder::QsvH264, Encoder::AmfH264];
                    field(ui, "Codificador", |ui| combo_in(ui, "codificador", &mut s.stream.encoder, &h264, Encoder::label));
                    ui.columns(2, |c| {
                        number(&mut c[0], "Bitrate de video", &mut s.stream.kbps, 500..=50000, " kbps");
                        number(&mut c[1], "Bitrate de audio", &mut s.stream.audio_kbps, 64..=320, " kbps");
                    });
                });
                card(ui, "Lienzo vertical", "Un segundo video para TikTok, Shorts o Instagram, que sale a la vez que el de siempre y con el mismo sonido: el de la escena horizontal. Cada escena tiene su versión: se acomoda en Estudio, con el botón Vertical.", |ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.checkbox(&mut s.vertical.on, "Usar el lienzo vertical");
                        if s.vertical.on {
                            ui.columns(2, |c| {
                                field(&mut c[0], "Tamaño", |ui| {
                                    let v = &mut s.vertical;
                                    egui::ComboBox::from_id_salt("vertical").selected_text(format!("{} × {}", v.width, v.height)).show_ui(ui, |ui| {
                                        for (w, h) in [(1080, 1920), (720, 1280)] {
                                            if ui.selectable_label((v.width, v.height) == (w, h), format!("{w} × {h}")).clicked() {
                                                (v.width, v.height) = (w, h);
                                            }
                                        }
                                    })
                                });
                                number(&mut c[1], "Bitrate de video", &mut s.vertical.kbps, 500..=50000, " kbps");
                            });
                            ui.colored_label(DIM, "Sale a las plataformas que marques como Vertical en Plataformas, con el mismo delay. Suma otra subida además de la horizontal.");
                            if !s.stream.via_kit {
                                ui.colored_label(crate::ui::YELLOW, "Transmitiendo directo a un servidor, el vertical no sale: elegí «Mis plataformas».");
                            }
                        }
                    });
                });
                card(ui, "Audio", "Qué pista del mezclador se escucha. La del VOD sirve para que la música suene en vivo pero no quede grabada en Twitch.", |ui| {
                    ui.columns(2, |c| {
                        number(&mut c[0], "Pista en vivo", &mut s.stream.track, 1..=6, "");
                        c[1].add_enabled_ui(s.stream.vod, |ui| number(ui, "Pista del VOD de Twitch", &mut s.stream.vod_track, 1..=6, ""));
                    });
                    ui.checkbox(&mut s.stream.vod, "Mandar aparte la pista del VOD");
                });
            }
            "Grabación" => {
                card(ui, "Archivo", "Dónde queda cada grabación y con qué pistas de audio.", |ui| {
                    field(ui, "Carpeta", |ui| {
                        ui.horizontal(|ui| {
                            let mut dir = s.record.dir.display().to_string();
                            if path_box(ui, "carpeta", &mut dir, Picker::Folder, ui.available_width() - 100.) {
                                s.record.dir = PathBuf::from(dir);
                            }
                        })
                    });
                    ui.columns(2, |c| {
                        field(&mut c[0], "Formato", |ui| combo_in(ui, "formato", &mut s.record.container, Container::ALL, Container::label));
                        field(&mut c[1], "Pistas", |ui| ui.horizontal(|ui| tracks(ui, &mut s.record.tracks)));
                    });
                });
                card(ui, "Calidad", "Un número de calidad más bajo se ve mejor y pesa más.", |ui| {
                    field(ui, "Codificador", |ui| combo_in(ui, "codificador", &mut s.record.encoder, Encoder::ALL, Encoder::label));
                    ui.columns(2, |c| {
                        field(&mut c[0], "Calidad", |ui| {
                            ui.spacing_mut().slider_width = ui.available_width() - 70.;
                            ui.add(Slider::new(&mut s.record.quality, 12..=34))
                        });
                        number(&mut c[1], "Bitrate de audio", &mut s.record.audio_kbps, 64..=320, " kbps");
                    });
                });
                card(ui, "Los últimos segundos", "La app los va recordando y, cuando pasa algo bueno, los guardás en un video. Se prende en Controles.", |ui| {
                    number(ui, "Cuánto recuerda", &mut s.replay_seconds, 5..=600, " s");
                });
            }
            "Video" => {
                if busy {
                    notice(ui, "Para cambiar esto, primero cortá la transmisión, la grabación y «Recordar los últimos segundos».");
                }
                ui.add_enabled_ui(!busy, |ui| {
                    card(ui, "Resolución", "El lienzo es donde armás las escenas. La salida es lo que se transmite y se graba.", |ui| {
                        ui.columns(2, |c| {
                            field(&mut c[0], "Lienzo", |ui| size_box(ui, "Lienzo", &mut s.width, &mut s.height));
                            field(&mut c[1], "Salida", |ui| size_box(ui, "Salida", &mut s.out_width, &mut s.out_height));
                        });
                        (s.out_width, s.out_height) = (s.out_width & !1, s.out_height & !1); // NV12 pide medidas pares
                    });
                    card(ui, "Imagen", "El filtro se usa cuando la salida es más chica que el lienzo.", |ui| {
                        ui.columns(2, |c| {
                            field(&mut c[0], "Cuadros por segundo", |ui| {
                                egui::ComboBox::from_id_salt("fps").selected_text(s.fps.to_string()).show_ui(ui, |ui| {
                                    for f in [24, 25, 30, 48, 50, 60, 120, 144] {
                                        ui.selectable_value(&mut s.fps, f, f.to_string());
                                    }
                                })
                            });
                            field(&mut c[1], "Filtro para achicar", |ui| combo_in(ui, "filtro", &mut s.scaling, Scaling::ALL, Scaling::label));
                        });
                    });
                });
            }
            "Atajos" => self.hotkey_list(ui),
            _ => {
                card(ui, "Escenas de OBS", "Trae tus escenas, fuentes, filtros y audio. Las que ya tenés acá se quedan, y en OBS no se cambia nada.", |ui| {
                    if action(ui, "Traer escenas de OBS…").clicked() {
                        self.dialog = Some(Dialog::Obs(crate::obs::collections(), None));
                    }
                });
                card(ui, "Esta ventana", "Sirve si transmitís la pantalla entera. Tampoco se va a ver al compartir pantalla en Discord ni desde un control remoto.", |ui| {
                    ui.checkbox(&mut s.hide_window, "Ocultar Rust Live de las capturas de pantalla");
                });
                card(ui, "Plataformas, delay, bot y chat", "Apagado queda solo el estudio, transmitiendo directo a un servidor. Estos cambios valen al volver a abrir Rust Live.", |ui| {
                    ui.checkbox(&mut s.kit.enabled, "Prendido");
                    field(ui, "Carpeta de datos (vacía: una propia)", |ui| ui.horizontal(|ui| path_box(ui, "datos", &mut s.kit.data, Picker::Folder, ui.available_width() - 100.)));
                    ui.add_space(4.);
                    ui.colored_label(DIM, "¿Ya tenías todo armado en otra carpeta? Copiá sus cuentas, plataformas, pantallas y videos: elegí la que tiene adentro config.json.");
                    if action(ui, "Traer datos de otra carpeta…").clicked() {
                        let sh = self.sh.clone();
                        std::thread::spawn(move || {
                            let Some(dir) = rfd::FileDialog::new().set_title("Carpeta con los datos").pick_folder() else { return };
                            let r = kit::call("nucleo", "POST", "/nucleo/importar", &serde_json::json!({ "carpeta": dir }));
                            sh.send(match r {
                                Ok(_) => crate::Cmd::Info("Datos traídos. Si el programa de donde vienen sigue abierto, cerralo: con la misma cuenta de Kick en los dos, uno desconecta al otro.".into()),
                                Err(e) => crate::Cmd::Error(format!("No se pudieron traer los datos: {e}")),
                            });
                        });
                    }
                });
                card(ui, "Control desde otras apps", "Para un Stream Deck u otra app hecha para OBS (obs-websocket): pegá esta dirección y la contraseña.", |ui| {
                    let (port, password) = obsws::config();
                    ui.horizontal(|ui| {
                        ui.label(format!("ws://127.0.0.1:{port}"));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if action(ui, "Copiar contraseña").clicked() {
                                ui.ctx().copy_text(password);
                            }
                        });
                    });
                });
            }
        }
    }

    fn hotkey_list(&mut self, ui: &mut Ui) {
        use Action::*;
        let main: Vec<(Action, String)> = [
            (ToggleStream, "Transmitir / cortar"),
            (ToggleRecord, "Grabar / parar"),
            (TogglePause, "Pausar la grabación"),
            (ToggleReplay, "Recordar los últimos segundos: prender / apagar"),
            (SaveReplay, "Guardar los últimos segundos"),
            (Screenshot, "Guardar una captura"),
            (Delay, "Activar el delay"),
            (Live, "Volver al vivo"),
            (ToggleStudio, "Modo estudio"),
            (Transition, "Transición (modo estudio)"),
            (TogglePreview, "Vista previa siempre en vivo: prender / apagar"),
        ]
        .map(|(a, t)| (a, t.to_string()))
        .into();
        let scenes = self.p.scenes.iter().map(|s| (Scene(s.id), s.name.clone())).collect();
        let mute = self.p.sources.iter().filter(|s| s.kind.has_audio()).map(|s| (ToggleMute(s.id), s.name.clone())).collect();
        let mut items = vec![];
        for s in &self.p.scenes {
            for i in &s.items {
                let name = self.p.source(i.source).map_or("", |s| &s.name);
                items.push((ToggleItem(s.id, i.id), format!("{name} en {}", s.name)));
            }
        }
        let groups = [
            ("Transmisión y grabación", "Andan aunque estés en otro programa. Escape quita el atajo.", main),
            ("Ir a una escena", "", scenes),
            ("Silenciar", "", mute),
            ("Mostrar u ocultar", "", items),
        ];
        for (title, about, list) in groups.into_iter().filter(|g: &(_, _, Vec<_>)| !g.2.is_empty()) {
            card(ui, title, about, |ui| for (n, (a, t)) in list.into_iter().enumerate() {
                if n > 0 {
                    ui.separator();
                }
                let key = self.p.settings.hotkeys.iter().find(|h| h.action == a);
                let waiting = matches!(&self.capture, Some((Capture::Hotkey(x), _)) if *x == a);
                let text = match key {
                    _ if waiting => "Apretá las teclas…".into(),
                    Some(h) => h.keys.iter().map(|k| win::key_name(*k)).collect::<Vec<_>>().join(" + "),
                    None => "Asignar".into(),
                };
                ui.horizontal(|ui| {
                    ui.label(t);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(bold(&text)).fill(if waiting { ACCENT } else { BACK }).min_size(egui::vec2(110., 0.))).clicked() {
                            self.capture = Some((Capture::Hotkey(a), vec![]));
                        }
                    });
                });
            });
        }
    }
}

// -------------------------------------------------------------------- ajustes: las mismas tarjetas y campos que las páginas del panel

const CARD: Color32 = Color32::from_rgb(0x17, 0x17, 0x1e);
const BACK: Color32 = crate::ui::CARD;
const EDGE: Color32 = Color32::from_rgb(0x25, 0x26, 0x30);

fn page_style(ui: &mut Ui) {
    let s = ui.style_mut();
    s.spacing.item_spacing = egui::vec2(12., 8.);
    s.spacing.button_padding = egui::vec2(12., 6.);
    s.spacing.interact_size.y = 36.;
    s.spacing.icon_width = 18.;
    for t in [egui::TextStyle::Body, egui::TextStyle::Button] {
        s.text_styles.insert(t, egui::FontId::proportional(14.));
    }
    let field = Color32::from_rgb(0x1e, 0x1f, 0x28);
    s.visuals.extreme_bg_color = field;
    s.visuals.widgets.noninteractive.bg_stroke.color = EDGE;
    let w = &mut s.visuals.widgets;
    for (w, edge) in [(&mut w.inactive, Color32::from_rgb(0x31, 0x33, 0x3f)), (&mut w.open, ACCENT), (&mut w.hovered, Color32::from_rgb(0x4a, 0x4e, 0x5c))] {
        (w.bg_fill, w.weak_bg_fill, w.bg_stroke) = (field, field, egui::Stroke::new(1., edge));
        w.corner_radius = 10.into();
    }
    w.active.corner_radius = 10.into();
}

fn card(ui: &mut Ui, title: &str, about: &str, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(CARD).stroke(egui::Stroke::new(1., EDGE)).corner_radius(16).inner_margin(16).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(bold(&title.to_uppercase()));
        if !about.is_empty() {
            ui.colored_label(DIM, about);
        }
        add(ui);
    });
    ui.add_space(8.);
}

fn notice(ui: &mut Ui, text: &str) {
    ui.colored_label(crate::ui::YELLOW, text);
    ui.add_space(4.);
}

/// El nombre arriba y el campo abajo, a todo el ancho que tenga.
fn field<R>(ui: &mut Ui, name: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.vertical(|ui| {
        ui.label(bold(name));
        ui.spacing_mut().combo_width = ui.available_width();
        add(ui)
    })
    .inner
}

/// Un renglón de texto tan alto como los demás campos.
fn text_box(ui: &mut Ui, v: &mut String, width: f32, how: impl FnOnce(egui::TextEdit) -> egui::TextEdit) -> egui::Response {
    let margin = egui::vec2(ui.spacing().button_padding.x, 2.);
    ui.add_sized([width, ui.spacing().interact_size.y], how(egui::TextEdit::singleline(v).margin(margin).vertical_align(egui::Align::Center)))
}

fn number<N: egui::emath::Numeric>(ui: &mut Ui, name: &str, v: &mut N, range: std::ops::RangeInclusive<N>, suffix: &str) {
    field(ui, name, |ui| ui.add_sized([130., 36.], DragValue::new(v).range(range).suffix(suffix)));
}

fn action(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(bold(text)).fill(BACK))
}

fn help_id() -> egui::Id {
    egui::Id::new("ayuda de ajustes")
}

/// Lo que abre el signo de pregunta en las secciones que no son páginas.
fn help(ctx: &egui::Context) {
    let Some(tab) = ctx.data(|d| d.get_temp::<&'static str>(help_id())) else { return };
    let steps: &[&str] = match tab {
        "Transmisión" => &[
            "Elegí si salís a tus plataformas (las de Plataformas, con delay) o directo a un solo servidor.",
            "Con Automático se usa la placa de video si puede. El procesador (x264) conviene solo si no tenés otra.",
            "El bitrate de video tiene que entrar cómodo en tu subida: en Bitrate está la prueba.",
            "La pista en vivo es la que escucha tu audiencia. Qué suena en cada pista se elige en el mezclador, en Audio avanzado.",
        ],
        "Grabación" => &[
            "Elegí la carpeta y el formato. Con mkv, si la PC se apaga de golpe, la grabación se salva.",
            "Marcá las pistas que querés tener separadas para editar.",
            "La calidad va de 12 (la mejor, pesa mucho) a 34. Cerca de 20 anda bien para casi todo.",
            "Para guardar algo que ya pasó, prendé «Recordar los últimos segundos» en Controles: después, un botón o un atajo lo guarda en un video.",
        ],
        "Video" => &[
            "El lienzo es el tamaño de tus escenas. Lo común es 1920 × 1080, o 1080 × 1920 si es vertical.",
            "La salida puede ser más chica para gastar menos subida, por ejemplo 1280 × 720.",
            "A 60 cuadros el juego se ve más fluido; a 30 la imagen se ve más limpia con poco bitrate.",
            "Mientras transmitís, grabás o recordás los últimos segundos, no se puede cambiar.",
        ],
        "Atajos" => &[
            "Tocá el botón de una acción y apretá las teclas juntas, por ejemplo Ctrl + Shift + F9.",
            "Para quitar un atajo, tocá el botón y apretá Escape.",
            "Andan aunque estés en el juego o en otro programa.",
        ],
        _ => &[
            "Traé tus escenas de OBS sin tocar nada allá.",
            "Si solo querés el estudio, apagá plataformas, delay, bot y chat.",
            "Para manejar Rust Live con una app hecha para OBS, usá la dirección y la contraseña de abajo.",
        ],
    };
    let frame = egui::Frame::window(&ctx.global_style()).corner_radius(16).inner_margin(20);
    let shown = egui::Modal::new(help_id()).frame(frame).show(ctx, |ui| {
        page_style(ui);
        ui.set_width(520.);
        ui.label(bold(&format!("Cómo se usa: {tab}")).size(18.));
        ui.add_space(4.);
        for (n, t) in steps.iter().enumerate() {
            ui.colored_label(DIM, format!("{}.  {t}", n + 1));
        }
        ui.colored_label(DIM, "Lo que cambies acá se guarda solo, y se deshace con Ctrl+Z.");
        ui.add_space(4.);
        action(ui, "Entendido").clicked()
    });
    if shown.inner || shown.should_close() {
        ctx.data_mut(|d| d.remove::<&'static str>(help_id()));
    }
}

// -------------------------------------------------------------------- piezas

fn form(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    Grid::new(id).num_columns(2).spacing([16., 8.]).min_col_width(130.).show(ui, add);
}

fn combo_in<T: Copy + PartialEq>(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, v: &mut T, all: &[T], label: fn(T) -> &'static str) {
    egui::ComboBox::from_id_salt(id).selected_text(label(*v)).width(ui.spacing().combo_width.max(180.)).show_ui(ui, |ui| {
        for o in all {
            ui.selectable_value(v, *o, label(*o));
        }
    });
}
fn combo<T: Copy + PartialEq>(ui: &mut Ui, name: &str, v: &mut T, all: &[T], label: fn(T) -> &'static str) {
    ui.label(name);
    combo_in(ui, name, v, all, label);
    ui.end_row();
}

fn slider(ui: &mut Ui, name: &str, v: &mut f32, (min, max): (f32, f32), suffix: &str) {
    ui.label(name);
    ui.spacing_mut().slider_width = 220.;
    ui.add(Slider::new(v, min..=max).suffix(suffix).max_decimals(if max - min > 20. { 1 } else { 3 }));
    ui.end_row();
}

fn drag<N: egui::emath::Numeric>(ui: &mut Ui, name: &str, v: &mut N, range: std::ops::RangeInclusive<N>, suffix: &str) {
    ui.label(name);
    ui.add(DragValue::new(v).range(range).suffix(suffix));
    ui.end_row();
}

fn check(ui: &mut Ui, name: &str, v: &mut bool) {
    ui.label("");
    ui.checkbox(v, name);
    ui.end_row();
}

fn color3(ui: &mut Ui, name: &str, v: &mut [u8; 3]) {
    ui.label(name);
    ui.color_edit_button_srgb(v);
    ui.end_row();
}
fn color4(ui: &mut Ui, name: &str, v: &mut [u8; 4]) {
    ui.label(name);
    ui.color_edit_button_srgba_unmultiplied(v);
    ui.end_row();
}

/// Un texto que recién vale al salir del campo o con Enter: letra por letra reabriría la página cada vez.
fn lazy_text(ui: &mut Ui, name: &str, v: &mut String, lines: usize) {
    ui.label(name);
    let id = ui.id().with(name);
    let mut t = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| v.clone());
    let edit = if lines > 1 { egui::TextEdit::multiline(&mut t).desired_rows(lines).code_editor() } else { egui::TextEdit::singleline(&mut t) };
    let r = ui.add(edit.desired_width(f32::INFINITY));
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, t));
    } else {
        ui.data_mut(|d| d.remove::<String>(id));
        if r.lost_focus() {
            *v = t;
        }
    }
    ui.end_row();
}

fn names(list: &[String]) -> Vec<(String, String)> {
    list.iter().map(|n| (n.clone(), n.clone())).collect()
}

/// Elegir de una lista de (valor, texto). `empty` es lo que se muestra con el valor vacío.
fn pick(ui: &mut Ui, name: &str, v: &mut String, options: &[(String, String)], empty: &str) {
    ui.label(name);
    let shown = options.iter().find(|o| o.0 == *v).map_or(if v.is_empty() { empty } else { v.as_str() }, |o| &o.1).to_string();
    egui::ComboBox::from_id_salt(name).selected_text(shown).width(280.).truncate().show_ui(ui, |ui| {
        ui.selectable_value(v, String::new(), empty);
        for (value, text) in options {
            ui.selectable_value(v, value.clone(), text);
        }
    });
    ui.end_row();
}

fn tracks(ui: &mut Ui, bits: &mut u8) {
    for t in 0..6 {
        let mut on = *bits >> t & 1 != 0;
        if ui.toggle_value(&mut on, (t + 1).to_string()).changed() {
            *bits ^= 1 << t;
        }
    }
}

#[derive(Clone, Copy)]
enum Picker {
    Folder,
    File(&'static str, &'static [&'static str]),
}

/// La fuente que corresponde a un archivo soltado en la ventana.
pub fn kind_of(path: &std::path::Path) -> Option<Kind> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    let is = |p: &Picker| matches!(p, Picker::File(_, all) if all.contains(&ext.as_str()));
    let file = path.display().to_string();
    let mut k = Kind::all().into_iter().find(|k| if is(&IMAGES) { matches!(k, Kind::Image { .. }) } else { is(&MEDIA) && matches!(k, Kind::Media { .. }) })?;
    if let Kind::Image { path } | Kind::Media { path, .. } = &mut k {
        *path = file;
    }
    Some(k)
}

const IMAGES: Picker = Picker::File("Imágenes", &["png", "jpg", "jpeg", "bmp", "webp", "gif"]);
const MEDIA: Picker =
    Picker::File("Video y audio", &["mp4", "mkv", "mov", "webm", "avi", "flv", "ts", "m4v", "gif", "mp3", "wav", "ogg", "flac", "m4a", "aac", "opus"]);

/// Un campo de ruta con su botón. El explorador se abre en otro hilo: la transmisión y los atajos siguen andando.
fn path_box(ui: &mut Ui, id: &str, v: &mut String, what: Picker, width: f32) -> bool {
    type Slot = Arc<Mutex<Option<String>>>;
    let id = ui.id().with(id);
    let slot = ui.data_mut(|d| d.get_temp_mut_or_default::<Slot>(id).clone());
    let picked = slot.lock().take();
    let mut changed = picked.is_some();
    if let Some(p) = picked {
        *v = p;
    }
    changed |= text_box(ui, v, width, |t| t).changed();
    if ui.button("Elegir…").clicked() {
        std::thread::spawn(move || {
            let d = rfd::FileDialog::new();
            let p = match what {
                Picker::Folder => d.pick_folder(),
                Picker::File(name, ext) => d.add_filter(name, ext).add_filter("Todo", &["*"]).pick_file(),
            };
            *slot.lock() = p.map(|p| p.to_string_lossy().into_owned());
        });
    }
    changed
}
fn path_row(ui: &mut Ui, name: &str, v: &mut String, what: Picker) {
    ui.label(name);
    ui.horizontal(|ui| path_box(ui, name, v, what, 250.));
    ui.end_row();
}

fn resolution(ui: &mut Ui, name: &str, w: &mut u32, h: &mut u32) {
    ui.label(name);
    size_box(ui, name, w, h);
    ui.end_row();
}

fn size_box(ui: &mut Ui, name: &str, w: &mut u32, h: &mut u32) {
    ui.horizontal(|ui| {
        ui.add(DragValue::new(w).range(64..=7680));
        ui.label("×");
        ui.add(DragValue::new(h).range(64..=4320));
        egui::ComboBox::from_id_salt(name).selected_text("Comunes").width(100.).show_ui(ui, |ui| {
            for (a, b) in [(3840, 2160), (2560, 1440), (1920, 1080), (1600, 900), (1280, 720), (1080, 1920), (2560, 1080), (3440, 1440)] {
                if ui.selectable_label((*w, *h) == (a, b), format!("{a} × {b}")).clicked() {
                    (*w, *h) = (a, b);
                }
            }
        });
    });
}

// -------------------------------------------------------------------- formularios

fn window_row(ui: &mut Ui, name: &str, title: &mut String, exe: &mut String, l: &Lists) {
    ui.label(name);
    let shown = if exe.is_empty() { "Elegí una ventana".into() } else { format!("{title} — {exe}") };
    egui::ComboBox::from_id_salt("ventana").selected_text(shown).width(280.).truncate().show_ui(ui, |ui| {
        for w in &l.windows {
            if ui.selectable_label(w.title == *title && w.exe == *exe, format!("{} — {}", w.title, w.exe)).clicked() {
                (*title, *exe) = (w.title.clone(), w.exe.clone());
            }
        }
    });
    ui.end_row();
}

fn kind_form(ui: &mut Ui, k: &mut Kind, l: &Lists, shared: &Arc<Mutex<Lists>>) {
    match k {
        Kind::Display { monitor, cursor } => {
            pick(ui, "Pantalla", monitor, &l.screens, "La principal");
            check(ui, "Mostrar el cursor", cursor);
        }
        Kind::Window { title, exe, cursor, client } => {
            window_row(ui, "Ventana", title, exe, l);
            check(ui, "Mostrar el cursor", cursor);
            check(ui, "Solo el contenido, sin bordes", client);
        }
        Kind::Game { title, exe } => {
            window_row(ui, "Juego", title, exe, l);
            ui.label("");
            ui.vertical(|ui| {
                ui.set_max_width(420.);
                ui.label("Sirve para juegos en pantalla completa que la captura de ventana no toma. Mete en el juego la captura de OBS, que tiene que estar instalado.");
                ui.colored_label(crate::ui::YELLOW, "En juegos con anticheat (Valorant, CS2, Fortnite…) usá «Captura de ventana o juego»: pueden bloquearla o tomarla como trampa.");
            });
            ui.end_row();
        }
        Kind::Camera { device, width, height, fps, deinterlace } => {
            let before = device.clone();
            pick(ui, "Cámara", device, &names(&l.cameras), "Elegí una cámara");
            if *device != before {
                (*width, *height, *fps) = (0, 0, 0);
            }
            if !device.is_empty() && l.modes.0 != *device {
                shared.lock().modes = (device.clone(), vec![]);
                let (d, shared) = (device.clone(), shared.clone());
                std::thread::spawn(move || {
                    let m = video::camera_modes(&d);
                    let mut l = shared.lock();
                    if l.modes.0 == d {
                        l.modes.1 = m;
                    }
                });
            }
            ui.label("Resolución");
            let text = |w, h, f| if w == 0 { "Automática (hasta 1080p)".to_string() } else { format!("{w} × {h} a {f} fps") };
            egui::ComboBox::from_id_salt("modo").selected_text(text(*width, *height, *fps)).show_ui(ui, |ui| {
                for (w, h, f) in [(0, 0, 0)].iter().chain(&l.modes.1).copied() {
                    if ui.selectable_label((*width, *height, *fps) == (w, h, f), text(w, h, f)).clicked() {
                        (*width, *height, *fps) = (w, h, f);
                    }
                }
            });
            ui.end_row();
            check(ui, "Desentrelazar", deinterlace);
        }
        Kind::Media { path, looped, restart, deinterlace, hw, speed } => {
            path_row(ui, "Archivo o URL", path, MEDIA);
            check(ui, "Repetir", looped);
            check(ui, "Empezar de nuevo cuando la escena sale al aire", restart);
            check(ui, "Decodificar con la placa de video", hw);
            check(ui, "Desentrelazar", deinterlace);
            slider(ui, "Velocidad", speed, (0.25, 2.), "×");
        }
        Kind::Image { path } => path_row(ui, "Imagen", path, IMAGES),
        Kind::Slideshow { paths, seconds, random } => {
            ui.label("Imágenes");
            ui.vertical(|ui| {
                let (mut remove, mut moved) = (None, None);
                for (i, p) in paths.iter().enumerate() {
                    let r = ui.horizontal(|ui| {
                        if icon_button(ui, '\u{E74D}', "Quitar").clicked() {
                            remove = Some(i);
                        }
                        ui.add(egui::Label::new(p.rsplit(['\\', '/']).next().unwrap_or(p)).truncate());
                    });
                    reorder(ui, &r.response.interact(egui::Sense::drag()), "imagenes", i, &mut moved);
                }
                shift(paths, moved);
                if let Some(i) = remove {
                    paths.remove(i);
                }
                let mut new = String::new();
                ui.horizontal(|ui| {
                    if path_box(ui, "nueva", &mut new, IMAGES, 250.) && !new.is_empty() {
                        paths.push(new);
                    }
                });
            });
            ui.end_row();
            slider(ui, "Segundos cada una", seconds, (0.5, 120.), "");
            check(ui, "Al azar", random);
        }
        Kind::Color { color, w, h } => {
            color4(ui, "Color", color);
            drag(ui, "Ancho", w, 1..=8192, "");
            drag(ui, "Alto", h, 1..=8192, "");
        }
        Kind::Text(t) => {
            ui.label("Texto");
            ui.add_enabled(t.file.is_empty(), egui::TextEdit::multiline(&mut t.text).desired_rows(3).desired_width(f32::INFINITY));
            ui.end_row();
            path_row(ui, "O leerlo de un archivo", &mut t.file, Picker::File("Texto", &["txt"]));
            pick(ui, "Letra", &mut t.font, &names(&l.fonts), "Segoe UI");
            drag(ui, "Tamaño", &mut t.size, 4. ..=800., "");
            ui.label("");
            ui.horizontal(|ui| {
                ui.checkbox(&mut t.bold, "Negrita");
                ui.checkbox(&mut t.italic, "Cursiva");
            });
            ui.end_row();
            color4(ui, "Color", &mut t.color);
            color4(ui, "Fondo", &mut t.background);
            drag(ui, "Contorno", &mut t.outline, 0. ..=40., " px");
            color4(ui, "Color del contorno", &mut t.outline_color);
            combo(ui, "Alineación", &mut t.align, Align::ALL, Align::label);
            drag(ui, "Ancho máximo (0: sin cortar)", &mut t.wrap, 0. ..=8192., " px");
        }
        Kind::Browser { url, w, h, css, reload, mute } => {
            lazy_text(ui, "URL", url, 1);
            drag(ui, "Ancho", w, 1..=8192, "");
            drag(ui, "Alto", h, 1..=8192, "");
            lazy_text(ui, "CSS propio", css, 3);
            check(ui, "Recargar cuando la escena sale al aire", reload);
            check(ui, "Sin sonido", mute);
            ui.label("");
            ui.colored_label(DIM, "El sonido de la página sale por tus parlantes: entra por «Audio del escritorio».");
            ui.end_row();
        }
        Kind::AudioInput { device } => pick(ui, "Dispositivo", device, &names(&l.inputs), "Predeterminado"),
        Kind::AudioOutput { device } => pick(ui, "Dispositivo", device, &names(&l.outputs), "Predeterminado"),
        Kind::AppAudio { exe } => {
            let mut list: Vec<(String, String)> = l.windows.iter().map(|w| (w.exe.clone(), format!("{} — {}", w.exe, w.title))).collect();
            list.sort();
            list.dedup_by(|a, b| a.0 == b.0);
            pick(ui, "Aplicación", exe, &list, "Elegí una aplicación");
        }
        Kind::Scene { .. } => {
            ui.label("Es otra escena: se edita desde la lista de escenas.");
        }
    }
}

fn transform_form(ui: &mut Ui, it: &mut Item) {
    let pair = |ui: &mut Ui, name: &str, a: &mut f32, b: &mut f32, speed: f32| {
        ui.label(name);
        ui.horizontal(|ui| {
            ui.add(DragValue::new(a).speed(speed).max_decimals(3));
            ui.add(DragValue::new(b).speed(speed).max_decimals(3));
        });
        ui.end_row();
    };
    pair(ui, "Posición (x, y)", &mut it.x, &mut it.y, 1.);
    if it.bounds == Bounds::None {
        pair(ui, "Escala (ancho, alto)", &mut it.sx, &mut it.sy, 0.005);
        for v in [&mut it.sx, &mut it.sy] {
            if v.abs() < 0.001 {
                *v = 0.001;
            }
        }
    }
    slider(ui, "Rotación", &mut it.rot, (0., 360.), "°");
    combo(ui, "Límites", &mut it.bounds, Bounds::ALL, Bounds::label);
    if it.bounds != Bounds::None {
        if it.bw < 1. || it.bh < 1. {
            (it.bw, it.bh) = (640., 360.);
        }
        pair(ui, "Tamaño de los límites", &mut it.bw, &mut it.bh, 1.);
    }
    for (i, name) in ["Recortar izquierda", "Recortar arriba", "Recortar derecha", "Recortar abajo"].iter().enumerate() {
        drag(ui, name, &mut it.crop[i], 0. ..=16384., " px");
    }
    combo(ui, "Mezcla", &mut it.blend, Blend::ALL, Blend::label);
    combo(ui, "Filtro de escala", &mut it.scaling, Scaling::ALL, Scaling::label);
}

fn transition_form(ui: &mut Ui, t: &mut Transition) {
    form(ui, "transicion", |ui| {
        ui.label("Tipo");
        egui::ComboBox::from_id_salt("tipo").selected_text(t.kind.label()).show_ui(ui, |ui| {
            for k in TransitionKind::all() {
                let same = k.label() == t.kind.label();
                if ui.selectable_label(same, k.label()).clicked() && !same {
                    t.kind = k;
                }
            }
        });
        ui.end_row();
        if !matches!(t.kind, TransitionKind::Cut | TransitionKind::Stinger { .. }) {
            drag(ui, "Duración", &mut t.ms, 50..=20000, " ms");
        }
        match &mut t.kind {
            TransitionKind::Cut | TransitionKind::Fade => {}
            TransitionKind::Swipe { dir, swipe_in } => {
                combo(ui, "Dirección", dir, Direction::ALL, Direction::label);
                check(ui, "Entra la escena nueva en vez de salir la vieja", swipe_in);
            }
            TransitionKind::Slide { dir } => combo(ui, "Dirección", dir, Direction::ALL, Direction::label),
            TransitionKind::FadeColor { color, peak } => {
                color3(ui, "Color", color);
                slider(ui, "Punto del color", peak, (0., 1.), "");
            }
            TransitionKind::LumaWipe { wipe, image, invert, softness } => {
                combo(ui, "Forma", wipe, Wipe::ALL, Wipe::label);
                path_row(ui, "O una imagen propia", image, IMAGES);
                check(ui, "Invertir", invert);
                slider(ui, "Suavidad", softness, (0., 1.), "");
            }
            TransitionKind::Stinger { path, point_ms, matte, invert_matte } => {
                path_row(ui, "Video", path, MEDIA);
                drag(ui, "Cambiar de escena a los", point_ms, 0..=30000, " ms");
                combo(ui, "Pista mate", matte, Matte::ALL, Matte::label);
                if *matte != Matte::Off {
                    check(ui, "Invertir el mate", invert_matte);
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn filter_list<T: Clone>(
    ui: &mut Ui, title: &'static str, list: &mut Vec<Filter<T>>, all: Vec<T>, label: fn(&T) -> &'static str, next_id: &mut Id, sel: &mut Id,
    params: impl FnOnce(&mut Ui, &mut Filter<T>),
) {
    ui.horizontal(|ui| {
        ui.strong(title);
        ui.menu_button("Agregar", |ui| {
            for fx in &all {
                if ui.button(label(fx)).clicked() {
                    *sel = *next_id;
                    *next_id += 1;
                    list.push(Filter { id: *sel, name: label(fx).into(), enabled: true, fx: fx.clone() });
                }
            }
        });
    });
    if list.is_empty() {
        ui.colored_label(DIM, "Sin filtros.");
    }
    let (mut remove, mut swap, mut moved) = (None, None, None);
    let n = list.len();
    for (i, f) in list.iter_mut().enumerate() {
        let r = ui.horizontal(|ui| {
            ui.checkbox(&mut f.enabled, "").on_hover_text("Prender o apagar");
            if ui.selectable_label(f.id == *sel, &f.name).clicked() {
                *sel = f.id;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, '\u{E74D}', "Borrar").clicked() {
                    remove = Some(i);
                }
                if i + 1 < n && icon_button(ui, '\u{E70D}', "Aplicar después").clicked() {
                    swap = Some((i, i + 1));
                }
                if i > 0 && icon_button(ui, '\u{E70E}', "Aplicar antes").clicked() {
                    swap = Some((i, i - 1));
                }
            });
        });
        reorder(ui, &r.response.interact(egui::Sense::drag()), title, i, &mut moved);
    }
    shift(list, moved);
    if let Some((a, b)) = swap {
        list.swap(a, b);
    }
    if let Some(i) = remove {
        list.remove(i);
    }
    if let Some(f) = list.iter_mut().find(|f| f.id == *sel) {
        ui.add_space(6.);
        ui.push_id(f.id, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(ACCENT, label(&f.fx));
                ui.add(egui::TextEdit::singleline(&mut f.name).desired_width(180.)).on_hover_text("Nombre");
                if ui.button("Restablecer").clicked()
                    && let Some(d) = all.iter().find(|d| label(d) == label(&f.fx))
                {
                    f.fx = d.clone();
                }
            });
            form(ui, "parametros", |ui| params(ui, f));
        });
    }
    ui.separator();
}

fn video_fx(ui: &mut Ui, fx: &mut VideoFx) {
    use VideoFx::*;
    let key_color = |ui: &mut Ui, key: &mut KeyColor, color: &mut [u8; 3]| {
        combo(ui, "Color clave", key, KeyColor::ALL, KeyColor::label);
        match key {
            KeyColor::Green => *color = [0, 255, 0],
            KeyColor::Blue => *color = [0, 0, 255],
            KeyColor::Magenta => *color = [255, 0, 255],
            KeyColor::Red => *color = [255, 0, 0],
            KeyColor::Custom => color3(ui, "Color", color),
        }
    };
    let key_extras = |ui: &mut Ui, opacity: &mut f32, contrast: &mut f32, brightness: &mut f32, gamma: &mut f32| {
        slider(ui, "Opacidad", opacity, (0., 1.), "");
        slider(ui, "Contraste", contrast, (-4., 4.), "");
        slider(ui, "Brillo", brightness, (-1., 1.), "");
        slider(ui, "Gamma", gamma, (-1., 1.), "");
    };
    match fx {
        ColorCorrection { gamma, contrast, brightness, saturation, hue, opacity, mul, add } => {
            slider(ui, "Gamma", gamma, (-3., 3.), "");
            slider(ui, "Contraste", contrast, (-4., 4.), "");
            slider(ui, "Brillo", brightness, (-1., 1.), "");
            slider(ui, "Saturación", saturation, (-1., 5.), "");
            slider(ui, "Cambio de matiz", hue, (-180., 180.), "°");
            slider(ui, "Opacidad", opacity, (0., 1.), "");
            color3(ui, "Multiplicar color", mul);
            color3(ui, "Sumar color", add);
        }
        Lut { path, amount } => {
            path_row(ui, "Archivo LUT", path, Picker::File("LUT", &["cube", "png"]));
            slider(ui, "Cantidad", amount, (0., 1.), "");
        }
        Mask { kind, path, color, opacity, stretch } => {
            combo(ui, "Tipo", kind, MaskType::ALL, MaskType::label);
            path_row(ui, "Imagen", path, IMAGES);
            color3(ui, "Color", color);
            slider(ui, "Opacidad", opacity, (0., 1.), "");
            check(ui, "Estirar la imagen", stretch);
        }
        Crop { relative, l, t, r, b } => {
            check(ui, "Relativo a los bordes", relative);
            let names = if *relative { ["Izquierda", "Arriba", "Derecha", "Abajo"] } else { ["X", "Y", "Ancho", "Alto"] };
            for (n, v) in names.into_iter().zip([l, t, r, b]) {
                drag(ui, n, v, -8192..=8192, " px");
            }
        }
        Scroll { x, y, looped, w, h } => {
            slider(ui, "Velocidad horizontal", x, (-500., 500.), " px/s");
            slider(ui, "Velocidad vertical", y, (-500., 500.), " px/s");
            check(ui, "En bucle", looped);
            drag(ui, "Ancho (0: el de la fuente)", w, 0..=8192, " px");
            drag(ui, "Alto (0: el de la fuente)", h, 0..=8192, " px");
        }
        ChromaKey { key, color, similarity, smoothness, spill, opacity, contrast, brightness, gamma } => {
            key_color(ui, key, color);
            slider(ui, "Similitud", similarity, (1., 1000.), "");
            slider(ui, "Suavidad", smoothness, (1., 1000.), "");
            slider(ui, "Reducir el reflejo del color", spill, (1., 1000.), "");
            key_extras(ui, opacity, contrast, brightness, gamma);
        }
        ColorKey { key, color, similarity, smoothness, opacity, contrast, brightness, gamma } => {
            key_color(ui, key, color);
            slider(ui, "Similitud", similarity, (1., 1000.), "");
            slider(ui, "Suavidad", smoothness, (1., 1000.), "");
            key_extras(ui, opacity, contrast, brightness, gamma);
        }
        LumaKey { max, max_smooth, min, min_smooth } => {
            slider(ui, "Luma máxima", max, (0., 1.), "");
            slider(ui, "Suavidad de la máxima", max_smooth, (0., 1.), "");
            slider(ui, "Luma mínima", min, (0., 1.), "");
            slider(ui, "Suavidad de la mínima", min_smooth, (0., 1.), "");
        }
        Sharpen { amount } => slider(ui, "Nitidez", amount, (0., 1.), ""),
        Blur(b) => {
            slider(ui, "Intensidad", &mut b.radius, (0., 100.), " px");
            combo(ui, "Forma", &mut b.shape, BlurShape::ALL, BlurShape::label);
            if b.shape != BlurShape::All {
                check(ui, "Desenfocar adentro, para tapar algo", &mut b.invert);
                slider(ui, "Tamaño", &mut b.size, (0., 150.), " %");
                slider(ui, "Borde suave", &mut b.soft, (0., 100.), " %");
                if b.shape != BlurShape::Rows {
                    slider(ui, "Posición horizontal", &mut b.x, (0., 100.), " %");
                }
                if b.shape != BlurShape::Columns {
                    slider(ui, "Posición vertical", &mut b.y, (0., 100.), " %");
                }
            }
        }
        Scale { w, h, scaling, undistort } => {
            resolution(ui, "Resolución", w, h);
            combo(ui, "Filtro de escala", scaling, Scaling::ALL, Scaling::label);
            check(ui, "No deformar el centro (ultraancho)", undistort);
        }
        RenderDelay { ms } | VideoDelay { ms } => {
            ui.label("Retraso");
            ui.add(Slider::new(ms, 0..=crate::filters::MAX_DELAY_MS).suffix(" ms"));
            ui.end_row();
        }
        HdrTonemap { kind, sdr_white, hdr_max } => {
            combo(ui, "Método", kind, Tonemap::ALL, Tonemap::label);
            slider(ui, "Blanco SDR", sdr_white, (80., 480.), " nits");
            slider(ui, "Máximo HDR", hdr_max, (400., 10000.), " nits");
        }
    }
}

/// Devuelve si pidió abrir la ventana del VST.
fn audio_fx(ui: &mut Ui, fx: &mut AudioFx, others: &[(Id, String)]) -> bool {
    use AudioFx::*;
    let times = |ui: &mut Ui, attack: &mut f32, release: &mut f32, gain: &mut f32| {
        slider(ui, "Ataque", attack, (1., 500.), " ms");
        slider(ui, "Liberación", release, (1., 1000.), " ms");
        slider(ui, "Ganancia de salida", gain, (-32., 32.), " dB");
    };
    match fx {
        Gain { db } => slider(ui, "Ganancia", db, (-30., 30.), " dB"),
        NoiseSuppress | Invert => {
            ui.colored_label(DIM, "No tiene nada para ajustar.");
        }
        NoiseGate { open, close, attack, hold, release } => {
            slider(ui, "Umbral de cierre", close, (-96., 0.), " dB");
            slider(ui, "Umbral de apertura", open, (-96., 0.), " dB");
            slider(ui, "Ataque", attack, (0., 10000.), " ms");
            slider(ui, "Espera", hold, (0., 10000.), " ms");
            slider(ui, "Liberación", release, (0., 10000.), " ms");
        }
        Compressor { ratio, threshold, attack, release, gain, sidechain } => {
            slider(ui, "Proporción", ratio, (1., 32.), ":1");
            slider(ui, "Umbral", threshold, (-60., 0.), " dB");
            times(ui, attack, release, gain);
            ui.label("Bajar cuando suena");
            let name = |id: Id| others.iter().find(|o| o.0 == id).map_or("Ninguna (la propia)", |o| &o.1);
            egui::ComboBox::from_id_salt("sidechain").selected_text(name(*sidechain)).show_ui(ui, |ui| {
                ui.selectable_value(sidechain, 0, "Ninguna (la propia)");
                for (id, n) in others {
                    ui.selectable_value(sidechain, *id, n);
                }
            });
            ui.end_row();
        }
        Limiter { threshold, release } => {
            slider(ui, "Umbral", threshold, (-60., 0.), " dB");
            slider(ui, "Liberación", release, (1., 1000.), " ms");
        }
        Expander { ratio, threshold, attack, release, gain, detector } => {
            slider(ui, "Proporción", ratio, (1., 20.), ":1");
            slider(ui, "Umbral", threshold, (-60., 0.), " dB");
            times(ui, attack, release, gain);
            combo(ui, "Detección", detector, Detector::ALL, Detector::label);
        }
        Upward { ratio, threshold, attack, release, gain, detector, knee } => {
            slider(ui, "Proporción", ratio, (0., 1.), "");
            slider(ui, "Umbral", threshold, (-60., 0.), " dB");
            times(ui, attack, release, gain);
            slider(ui, "Curva suave", knee, (0., 20.), " dB");
            combo(ui, "Detección", detector, Detector::ALL, Detector::label);
        }
        Eq3 { low, mid, high } => {
            slider(ui, "Agudos", high, (-20., 20.), " dB");
            slider(ui, "Medios", mid, (-20., 20.), " dB");
            slider(ui, "Graves", low, (-20., 20.), " dB");
        }
        Vst { path, state } => {
            let before = path.clone();
            path_row(ui, "Plugin", path, Picker::File("VST 2 de 64 bits", &["dll"]));
            if *path != before {
                state.clear(); // lo guardado era de otro plugin
            }
            ui.label("");
            let open = ui.add_enabled(!path.is_empty(), egui::Button::new("Abrir su ventana")).clicked();
            ui.end_row();
            return open;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guide_only_opens_things_that_exist() {
        for (_, to) in TOPICS.iter().flat_map(|t| t.1).filter_map(|c| c.go) {
            assert!(["/chat", "/pantallas"].contains(&to) || SECTIONS.iter().any(|s| s.0 == to), "{to}");
        }
    }


    #[test]
    fn dropped_files_become_sources() {
        let kind = |p: &str| kind_of(std::path::Path::new(p));
        assert!(matches!(kind("C:\\a\\Logo.PNG"), Some(Kind::Image { path }) if path == "C:\\a\\Logo.PNG"));
        assert!(matches!(kind("intro.webm"), Some(Kind::Media { path, .. }) if path == "intro.webm"));
        assert!(kind("notas.txt").is_none() && kind("carpeta").is_none());
    }
}
