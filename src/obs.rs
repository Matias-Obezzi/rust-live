//! Trae las escenas de OBS Studio: lee una colección (basic/scenes/*.json) y la suma al proyecto. A OBS no se le toca nada.
use crate::kit::Res;
use crate::model::*;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Las colecciones de esta PC, la última usada primero: nombre y archivo.
pub fn collections() -> Vec<(String, PathBuf)> {
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("obs-studio/basic/scenes");
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path());
    let mut all: Vec<_> = files.filter(|f| f.extension().is_some_and(|e| e == "json")).collect();
    all.sort_by_key(|f| std::cmp::Reverse(f.metadata().and_then(|m| m.modified()).ok()));
    all.into_iter().filter_map(|f| Some((crate::kit::read_json(&f)?["name"].as_str()?.to_string(), f))).collect()
}

pub fn read(path: &Path) -> Res<Value> {
    let j = crate::kit::read_json(path).ok_or("No se pudo leer ese archivo.")?;
    if !j["sources"].is_array() {
        return Err("Ese archivo no es una colección de escenas de OBS.".into());
    }
    Ok(j)
}

/// Cómo se llama acá lo que OBS guarda con un código de Windows.
#[derive(Default)]
pub struct Devices {
    pub screens: HashMap<String, String>,
    pub sounds: HashMap<String, String>,
}

impl Devices {
    pub fn now() -> Devices {
        Devices { screens: crate::win::screen_codes(), sounds: crate::audio::codes() }
    }
}

fn num(v: &Value, key: &str, or: f32) -> f32 {
    v[key].as_f64().map_or(or, |n| n as f32)
}
fn yes(v: &Value, key: &str, or: bool) -> bool {
    v[key].as_bool().unwrap_or(or)
}
fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").into()
}
/// OBS guarda los colores como 0xAABBGGRR.
fn color(v: &Value, key: &str, or: u32) -> [u8; 4] {
    v[key].as_u64().map_or(or, |c| c as u32).to_le_bytes()
}
fn rgb(v: &Value, key: &str, or: u32) -> [u8; 3] {
    let [r, g, b, _] = color(v, key, or);
    [r, g, b]
}
fn rgba(v: &Value, key: &str, or: u32, opacity: &str, full: f32) -> [u8; 4] {
    let [r, g, b, _] = color(v, key, or);
    [r, g, b, (num(v, opacity, full).clamp(0., 100.) * 2.55).round() as u8]
}
/// OBS separa con dos puntos: los que son parte del nombre van como #3A.
fn part(s: &str, i: usize) -> String {
    s.split(':').nth(i).unwrap_or("").replace("#3A", ":").replace("#22", "#")
}
/// De "título:clase:programa.exe", el título y el programa.
fn window(v: &Value) -> (String, String) {
    let s = text(v, "window");
    (part(&s, 0), part(&s, 2))
}
fn size(v: &Value, key: &str) -> Option<(u32, u32)> {
    let (w, h) = v[key].as_str()?.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}
fn list<'a>(v: &'a Value, key: &str) -> impl DoubleEndedIterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

/// La tecla de OBS ("OBS_KEY_F5") y sus modificadores, como códigos de Windows.
fn keys(hotkeys: &Value, name: &str) -> Option<Vec<u16>> {
    let h = hotkeys[name].get(0)?;
    let key = h["key"].as_str()?.strip_prefix("OBS_KEY_")?;
    let after = |p: &str, from: u16| key.strip_prefix(p).and_then(|n| n.parse::<u16>().ok()).map(|n| from + n);
    let code = match key.as_bytes() {
        [c] if c.is_ascii_alphanumeric() => *c as u16,
        _ => after("F", 0x6F).or_else(|| after("NUM", 0x60))?,
    };
    let mods = [("control", 0x11), ("shift", 0x10), ("alt", 0x12)].into_iter().filter(|m| yes(h, m.0, false)).map(|m| m.1);
    Some(mods.chain([code]).collect())
}

struct Import<'a> {
    p: Project,
    /// Todo lo de la colección, por nombre y por uuid.
    by_key: HashMap<&'a str, &'a Value>,
    /// Lo ya traído, por el nombre que tiene en OBS.
    sources: HashMap<String, Id>,
    scenes: HashMap<String, Id>,
    /// El audio de cada programa: en OBS viene con la captura, acá es una fuente aparte.
    apps: HashMap<String, Id>,
    devices: &'a Devices,
    notes: Vec<String>,
}

/// El proyecto con las escenas sumadas, y lo que conviene revisar. `busy`: está saliendo algo, no se cambia el lienzo ni la escena.
pub fn import(j: &Value, old: &Project, devices: &Devices, busy: bool) -> Res<(Project, Vec<String>)> {
    let all: Vec<&Value> = list(j, "sources").chain(list(j, "groups")).collect();
    let mut im = Import {
        p: old.clone(),
        by_key: all.iter().flat_map(|s| [&s["name"], &s["uuid"]].into_iter().filter_map(|k| Some((k.as_str()?, *s)))).collect(),
        sources: HashMap::new(),
        scenes: HashMap::new(),
        apps: HashMap::new(),
        devices,
        notes: vec![],
    };
    // las del lienzo principal, en el orden en que se ven en OBS
    let mut names: Vec<&str> = list(j, "scene_order").filter_map(|s| s["name"].as_str()).collect();
    let others: Vec<&str> = all.iter().filter(|s| s["id"] == "scene").filter_map(|s| s["name"].as_str()).filter(|n| !names.contains(n)).collect();
    if names.is_empty() {
        names = others;
    } else if !others.is_empty() {
        im.notes.push(format!("No se trajeron las escenas de otro lienzo (por ejemplo, el vertical): {}.", others.join(", ")));
    }
    if names.is_empty() {
        return Err("Esa colección no tiene escenas.".into());
    }

    let canvas = (num(&j["resolution"], "x", 0.) as u32, num(&j["resolution"], "y", 0.) as u32);
    let s = &mut im.p.settings;
    if canvas.0 > 1 && canvas.1 > 1 && canvas != (s.width, s.height) {
        let (w, h) = canvas;
        if busy {
            return Err(format!("OBS usa un lienzo de {w} × {h}: para cambiarlo, primero cortá la transmisión, la grabación y «Recordar los últimos segundos»."));
        }
        (s.width, s.height, s.out_width, s.out_height) = (w, h, w & !1, h & !1);
        im.notes.push(format!("El lienzo pasó a {w} × {h}, como en OBS."));
    }

    // el escritorio y los micrófonos que suenan en todas las escenas: los de OBS en lugar de los de antes, o sonarían dos veces
    let each = ["DesktopAudioDevice1", "DesktopAudioDevice2", "AuxAudioDevice1", "AuxAudioDevice2", "AuxAudioDevice3", "AuxAudioDevice4"];
    im.p.globals = each.iter().filter_map(|k| im.source(j.get(*k)?)).collect();
    im.notes.push(match im.p.globals.len() {
        0 => "En OBS no había audio global: el escritorio y el micrófono suenan solo en las escenas que los tienen.".into(),
        _ => "El audio que suena en todas las escenas quedó como en OBS.".into(),
    });

    let first: Vec<Id> = names.iter().filter_map(|n| im.scene(im.by_key.get(n).copied()?)).collect();

    if let Some(t) = list(j, "transitions").find(|t| t["name"] == j["current_transition"]) {
        im.p.transition.kind = im.transition(t);
    }
    im.p.transition.ms = num(j, "transition_duration", im.p.transition.ms as f32).clamp(50., 20000.) as u32;

    if !busy {
        let now = im.scenes.get(j["current_program_scene"].as_str().unwrap_or("")).or(first.first());
        if let Some(id) = now {
            (im.p.program, im.p.preview) = (*id, *id);
        }
        // la escena vacía con la que arranca el programa ya no hace falta
        if let [s] = &old.scenes[..]
            && s.items.is_empty()
            && s.fx.is_empty()
        {
            im.p.remove_scene(s.id);
        }
    }
    im.p.collect_unused();
    Ok((im.p, im.notes))
}

impl Import<'_> {
    fn note(&mut self, name: &str, what: impl std::fmt::Display) {
        let n = format!("«{name}»: {what}");
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    /// Una escena o un grupo: los grupos quedan como una escena adentro de la otra.
    fn scene(&mut self, s: &Value) -> Option<Id> {
        let name = s["name"].as_str()?;
        if let Some(id) = self.scenes.get(name) {
            return Some(*id);
        }
        let (id, free) = (self.p.new_id(), self.p.free_name(name));
        self.scenes.insert(name.into(), id);
        self.p.scenes.push(Scene { id, name: free, ..Default::default() });
        let fx = self.video_filters(s);
        let mut items: Vec<Item> = vec![];
        // OBS las guarda de abajo para arriba. Las de un grupo están repetidas acá, por si se abre con un OBS viejo
        for i in list(&s["settings"], "items").rev().filter(|i| !yes(i, "group_item_backup", false)) {
            let by = |k: &str| self.by_key.get(i[k].as_str()?).copied();
            let Some(src) = by("source_uuid").or_else(|| by("name")) else { continue };
            if let Some(source) = self.source(src) {
                let item = self.item(i, src, source);
                items.push(item);
            }
            if yes(&src["settings"], "capture_audio", false)
                && let Some(source) = self.app_audio(src)
                && !items.iter().any(|i| i.source == source)
            {
                items.push(Item { id: self.p.new_id(), source, visible: yes(i, "visible", true), ..Default::default() });
            }
        }
        if s["private_settings"]["transition"].is_string() {
            self.note(name, "tenía una transición propia. Se elige con clic derecho en la escena.");
        }
        if let Some(keys) = keys(&s["hotkeys"], "OBSBasic.SelectScene") {
            self.p.settings.hotkeys.push(Hotkey { action: Action::Scene(id), keys });
        }
        let scene = self.p.scene_mut(id)?;
        (scene.items, scene.fx) = (items, fx);
        Some(id)
    }

    fn item(&mut self, i: &Value, src: &Value, source: Id) -> Item {
        let mut crop = ["crop_left", "crop_top", "crop_right", "crop_bottom"].map(|k| num(i, k, 0.).max(0.));
        if src["id"] == "group" {
            // un grupo mide lo que ocupan sus fuentes; la escena en que se convierte, todo el lienzo
            crop[2] += (self.p.settings.width as f32 - num(&src["settings"], "cx", 0.)).max(0.);
            crop[3] += (self.p.settings.height as f32 - num(&src["settings"], "cy", 0.)).max(0.);
        }
        let bounds = match i["bounds_type"].as_u64().unwrap_or(0) {
            0 => Bounds::None,
            1 => Bounds::Stretch,
            3 => Bounds::Outer,
            _ => Bounds::Inner,
        };
        // a qué punto de la fuente corresponde la posición: bits izquierda, derecha, arriba, abajo
        let align = i["align"].as_u64().unwrap_or(5);
        let side = |low: u64, high: u64| if align & low != 0 { 0. } else if align & high != 0 { 1. } else { 0.5 };
        let anchor = [side(1, 2), side(4, 8)];
        let (sx, sy) = (num(&i["scale"], "x", 1.), num(&i["scale"], "y", 1.));
        let rot = num(i, "rot", 0.).rem_euclid(360.);
        let easy = anchor == [0., 0.] && rot == 0. && (bounds != Bounds::None || (sx > 0. && sy > 0.));
        Item {
            id: self.p.new_id(),
            source,
            visible: yes(i, "visible", true),
            locked: yes(i, "locked", false),
            x: num(&i["pos"], "x", 0.),
            y: num(&i["pos"], "y", 0.),
            sx,
            sy,
            rot,
            crop,
            bounds,
            bw: num(&i["bounds"], "x", 0.),
            bh: num(&i["bounds"], "y", 0.),
            blend: match i["blend_type"].as_str().unwrap_or("") {
                "additive" => Blend::Additive,
                "subtract" => Blend::Subtract,
                "screen" => Blend::Screen,
                "multiply" => Blend::Multiply,
                "lighten" => Blend::Lighten,
                "darken" => Blend::Darken,
                _ => Blend::Normal,
            },
            scaling: scaling(&i["scale_filter"], Scaling::Bilinear),
            autofit: false,
            anchor: (!easy).then_some(anchor),
        }
    }

    fn source(&mut self, s: &Value) -> Option<Id> {
        let name = s["name"].as_str()?;
        if let Some(id) = self.sources.get(name) {
            return Some(*id);
        }
        let scene = s["id"] == "scene" || s["id"] == "group";
        let kind = if scene { Kind::Scene { scene: self.scene(s)? } } else { self.kind(name, s)? };
        let free = self.p.free_name(&if scene { format!("{name} (escena)") } else { name.into() });
        let id = self.p.new_id();
        self.sources.insert(name.into(), id); // antes que los filtros: un compresor puede nombrar a otra fuente
        if let Kind::AppAudio { exe } = &kind {
            self.apps.insert(exe.to_lowercase(), id);
        }
        let audio = self.audio(name, s);
        self.p.sources.push(Source { audio, ..Source::new(id, &free, kind) });
        // los de una escena ya están en ella
        let fx = if scene { vec![] } else { self.video_filters(s) };
        let afx = self.audio_filters(s);
        let new = self.p.source_mut(id)?;
        (new.fx, new.afx) = (fx, afx);
        Some(id)
    }

    fn app_audio(&mut self, s: &Value) -> Option<Id> {
        let exe = window(&s["settings"]).1;
        if exe.is_empty() {
            return None;
        }
        if let Some(id) = self.apps.get(&exe.to_lowercase()) {
            return Some(*id);
        }
        let name = s["name"].as_str()?;
        let (id, free) = (self.p.new_id(), self.p.free_name(&format!("{name} (audio)")));
        self.apps.insert(exe.to_lowercase(), id);
        let audio = self.audio(name, s);
        self.p.sources.push(Source { audio, ..Source::new(id, &free, Kind::AppAudio { exe }) });
        let afx = self.audio_filters(s);
        self.p.source_mut(id)?.afx = afx;
        Some(id)
    }

    fn kind(&mut self, name: &str, s: &Value) -> Option<Kind> {
        let v = &s["settings"];
        let deinterlace = s["deinterlace_mode"].as_u64().unwrap_or(0) > 0;
        let id = s["id"].as_str().unwrap_or("");
        Some(match id {
            "monitor_capture" => {
                let monitor = self.devices.screens.get(&text(v, "monitor_id").to_lowercase()).cloned().unwrap_or_default();
                if monitor.is_empty() {
                    self.note(name, "no se encontró esa pantalla, quedó la principal.");
                }
                Kind::Display { monitor, cursor: yes(v, "capture_cursor", true) }
            }
            "window_capture" | "game_capture" => {
                let game = id == "game_capture";
                let fixed = !game || v["capture_mode"] == "window";
                let (title, exe) = if fixed { window(v) } else { Default::default() };
                if exe.is_empty() {
                    self.note(name, "no tenía un programa fijo. Elegí la ventana o el juego en sus propiedades.");
                }
                let cursor = yes(v, if game { "capture_cursor" } else { "cursor" }, true);
                Kind::Window { title, exe, cursor, client: yes(v, "client_area", true) }
            }
            "dshow_input" => {
                let own = v["res_type"].as_u64() == Some(1);
                let (width, height) = size(v, "resolution").filter(|_| own).unwrap_or((0, 0));
                let every = v["frame_interval"].as_f64().filter(|f| own && *f > 0.);
                if yes(v, "use_custom_audio_device", false) {
                    self.note(name, "su audio va aparte. Agregalo como una entrada de audio.");
                }
                let device = part(&text(v, "video_device_id"), 0);
                Kind::Camera { device, width, height, fps: every.map_or(0, |f| (10_000_000. / f).round() as u32), deinterlace }
            }
            "ffmpeg_source" => Kind::Media {
                path: text(v, if yes(v, "is_local_file", true) { "local_file" } else { "input" }),
                looped: yes(v, "looping", false),
                restart: yes(v, "restart_on_activate", true),
                deinterlace,
                hw: yes(v, "hw_decode", false),
                speed: (num(v, "speed_percent", 100.) / 100.).clamp(0.1, 2.),
            },
            "vlc_source" => {
                if list(v, "playlist").count() > 1 {
                    self.note(name, "era una lista de VLC, quedó solo el primer video.");
                }
                let path = text(list(v, "playlist").next()?, "value");
                Kind::Media { path, looped: yes(v, "loop", true), restart: true, deinterlace, hw: false, speed: 1. }
            }
            "image_source" => Kind::Image { path: text(v, "file") },
            "slideshow" => Kind::Slideshow {
                paths: list(v, "files").flat_map(|f| images(Path::new(&text(f, "value")))).collect(),
                seconds: (num(v, "slide_time", 8000.) / 1000.).clamp(0.2, 3600.),
                random: yes(v, "randomize", false) || v["playback_mode"] == "random",
            },
            "color_source" => Kind::Color { color: color(v, "color", 0xFFD1_D1D1), w: num(v, "width", 1920.) as u32, h: num(v, "height", 1080.) as u32 },
            "text_gdiplus" | "text_ft2_source" => {
                self.note(name, "revisá el tamaño de la letra, se calcula aproximado.");
                let gdi = id == "text_gdiplus";
                let f = &v["font"];
                let flags = f["flags"].as_u64().unwrap_or(0);
                let file = if gdi { ("read_from_file", "file") } else { ("from_file", "text_file") };
                Kind::Text(TextCfg {
                    text: text(v, "text"),
                    file: if yes(v, file.0, false) { text(v, file.1) } else { String::new() },
                    font: f["face"].as_str().unwrap_or("Arial").into(),
                    // shortcut: OBS mide el renglón y acá la letra, se usa la relación de Arial. Si molesta, leerla de cada fuente
                    size: (num(f, "size", 36.) / if gdi { 1.15 } else { 1. }).clamp(4., 1000.),
                    bold: flags & 1 != 0,
                    italic: flags & 2 != 0,
                    color: if gdi { rgba(v, "color", 0xFF_FFFF, "opacity", 100.) } else { color(v, "color1", u32::MAX) },
                    background: rgba(v, "bk_color", 0, "bk_opacity", 0.),
                    outline: if yes(v, "outline", false) { num(v, "outline_size", 2.) } else { 0. },
                    outline_color: rgba(v, "outline_color", 0xFF_FFFF, "outline_opacity", 100.),
                    align: match v["align"].as_str() {
                        Some("center") => Align::Center,
                        Some("right") => Align::Right,
                        _ => Align::Left,
                    },
                    wrap: if yes(v, "extents", false) && yes(v, "extents_wrap", true) { num(v, "extents_cx", 100.) } else { num(v, "custom_width", 0.) },
                })
            }
            "browser_source" => {
                let local = yes(v, "is_local_file", false);
                let url = if local { format!("file:///{}", text(v, "local_file").replace('\\', "/")) } else { text(v, "url") };
                let css = v["css"].as_str().unwrap_or("body { background-color: rgba(0, 0, 0, 0); margin: 0px auto; overflow: hidden; }").into();
                let (w, h) = (num(v, "width", 800.) as u32, num(v, "height", 600.) as u32);
                Kind::Browser { url, w, h, css, reload: yes(v, "restart_when_active", false), mute: false }
            }
            "wasapi_input_capture" | "wasapi_output_capture" => {
                let code = v["device_id"].as_str().unwrap_or("default");
                let device = match self.devices.sounds.get(code) {
                    _ if code == "default" => String::new(),
                    Some(d) => d.clone(),
                    None => {
                        self.note(name, "ese dispositivo de audio no está conectado. Elegilo en sus propiedades.");
                        code.into() // vacío sería el predeterminado, y podría salir al aire otro micrófono
                    }
                };
                if id == "wasapi_input_capture" { Kind::AudioInput { device } } else { Kind::AudioOutput { device } }
            }
            "wasapi_process_output_capture" => Kind::AppAudio { exe: window(v).1 },
            _ => {
                self.note(name, format!("no se trajo, Rust Live no tiene ese tipo de fuente ({id})."));
                return None;
            }
        })
    }

    fn audio(&mut self, name: &str, s: &Value) -> AudioCfg {
        let hold = keys(&s["hotkeys"], "libobs.push-to-talk").filter(|k| k.len() == 1);
        let talk = yes(s, "push-to-talk", false);
        if talk && hold.is_none() {
            self.note(name, "tenía pulsar para hablar. Elegí la tecla en el audio avanzado.");
        }
        let offset = num(s, "sync", 0.) / 1e6;
        if offset < 0. {
            self.note(name, "tenía un desfase de audio negativo, quedó en 0.");
        }
        AudioCfg {
            db: crate::dsp::to_db(num(s, "volume", 1.)).clamp(-100., 26.),
            muted: yes(s, "muted", false),
            mono: s["flags"].as_u64().unwrap_or(0) & 2 != 0,
            balance: (num(s, "balance", 0.5) * 2. - 1.).clamp(-1., 1.),
            offset_ms: offset.clamp(0., 5000.) as i32,
            monitor: match s["monitoring_type"].as_u64() {
                Some(1) => Monitor::Only,
                Some(2) => Monitor::Both,
                _ => Monitor::Off,
            },
            tracks: (s["mixers"].as_u64().unwrap_or(0x3F) & 0x3F) as u8,
            push_to_talk: hold.filter(|_| talk).map_or(0, |k| k[0]),
        }
    }

    fn video_filters(&mut self, s: &Value) -> Vec<VideoFilter> {
        self.filters(s, Import::video_filter)
    }
    fn audio_filters(&mut self, s: &Value) -> Vec<AudioFilter> {
        self.filters(s, Import::audio_filter)
    }
    fn filters<T>(&mut self, s: &Value, one: fn(&mut Self, &str, &Value) -> Option<T>) -> Vec<Filter<T>> {
        let owner = s["name"].as_str().unwrap_or("");
        let mut all = vec![];
        for f in list(s, "filters") {
            if let Some(fx) = one(self, owner, f) {
                all.push(Filter { id: self.p.new_id(), name: text(f, "name"), enabled: yes(f, "enabled", true), fx });
            }
        }
        all
    }

    fn video_filter(&mut self, owner: &str, f: &Value) -> Option<VideoFx> {
        use VideoFx::*;
        let v = &f["settings"];
        let new = f["versioned_id"].as_str().is_some_and(|i| i.ends_with("_v2"));
        // los de la primera versión guardaban la opacidad de 0 a 100
        let opacity = if new { num(v, "opacity", 1.) } else { num(v, "opacity", 100.) / 100. };
        let key = match v["key_color_type"].as_str().unwrap_or("green") {
            "blue" => KeyColor::Blue,
            "magenta" => KeyColor::Magenta,
            "red" => KeyColor::Red,
            "custom" => KeyColor::Custom,
            _ => KeyColor::Green,
        };
        let int = |k: &str| num(v, k, 0.) as i32;
        let (contrast, brightness, gamma) = (num(v, "contrast", 0.), num(v, "brightness", 0.), num(v, "gamma", 0.));
        Some(match f["id"].as_str().unwrap_or("") {
            "color_filter" => ColorCorrection {
                gamma,
                contrast,
                brightness,
                saturation: num(v, "saturation", 0.),
                hue: num(v, "hue_shift", 0.),
                opacity,
                mul: rgb(v, if new { "color_multiply" } else { "color" }, 0xFF_FFFF),
                add: rgb(v, "color_add", 0),
            },
            "clut_filter" => Lut { path: text(v, "image_path"), amount: num(v, "clut_amount", 1.) },
            "mask_filter" => Mask {
                kind: match v["type"].as_str().unwrap_or("") {
                    "mask_alpha_filter.effect" => MaskType::AlphaAlpha,
                    "blend_mul_filter.effect" => MaskType::Multiply,
                    "blend_add_filter.effect" => MaskType::Add,
                    "blend_sub_filter.effect" => MaskType::Subtract,
                    _ => MaskType::AlphaColor,
                },
                path: text(v, "image_path"),
                color: rgb(v, "color", 0xFF_FFFF),
                opacity,
                stretch: yes(v, "stretch", false),
            },
            "crop_filter" => {
                let relative = yes(v, "relative", true);
                let (r, b) = if relative { ("right", "bottom") } else { ("cx", "cy") };
                Crop { relative, l: int("left"), t: int("top"), r: int(r), b: int(b) }
            }
            "scroll_filter" => Scroll {
                x: num(v, "speed_x", 0.),
                y: num(v, "speed_y", 0.),
                looped: yes(v, "loop", true),
                w: if yes(v, "limit_cx", false) { num(v, "cx", 100.) as u32 } else { 0 },
                h: if yes(v, "limit_cy", false) { num(v, "cy", 100.) as u32 } else { 0 },
            },
            "chroma_key_filter" => ChromaKey {
                key,
                color: rgb(v, "key_color", 0x00_FF00),
                similarity: num(v, "similarity", 400.),
                smoothness: num(v, "smoothness", 80.),
                spill: num(v, "spill", 100.),
                opacity,
                contrast,
                brightness,
                gamma,
            },
            "color_key_filter" => ColorKey {
                key,
                color: rgb(v, "key_color", 0x00_FF00),
                similarity: num(v, "similarity", 80.),
                smoothness: num(v, "smoothness", 50.),
                opacity,
                contrast,
                brightness,
                gamma,
            },
            "luma_key_filter" => LumaKey {
                max: num(v, "luma_max", 1.),
                max_smooth: num(v, "luma_max_smooth", 0.),
                min: num(v, "luma_min", 0.),
                min_smooth: num(v, "luma_min_smooth", 0.),
            },
            "sharpness_filter" => Sharpen { amount: num(v, "sharpness", 0.08) },
            "scale_filter" => {
                let Some((w, h)) = size(v, "resolution") else {
                    if v["resolution"].as_str().is_some_and(|r| r != "None") {
                        self.note(owner, "tenía un filtro de relación de aspecto, acá se elige la medida exacta.");
                    }
                    return None;
                };
                Scale { w, h, scaling: scaling(&v["sampling"], Scaling::Bicubic), undistort: yes(v, "undistort", false) }
            }
            "gpu_delay" => RenderDelay { ms: num(v, "delay_ms", 0.) as u32 },
            "async_delay_filter" => VideoDelay { ms: num(v, "delay_ms", 0.) as u32 },
            "hdr_tonemap_filter" => HdrTonemap {
                kind: if v["transform"].as_u64() == Some(1) { Tonemap::MaxRgb } else { Tonemap::Reinhard },
                sdr_white: num(v, "sdr_white_level_nits", 300.),
                hdr_max: num(v, "hdr_input_maximum_nits", 4000.),
            },
            id if AUDIO_FILTERS.contains(&id) => return None,
            id => {
                self.note(owner, format!("no se trajo el filtro «{}», es de un plugin de OBS ({id}).", text(f, "name")));
                return None;
            }
        })
    }

    fn audio_filter(&mut self, owner: &str, f: &Value) -> Option<AudioFx> {
        use AudioFx::*;
        let v = &f["settings"];
        let (attack, release, gain) = (|or| num(v, "attack_time", or), |or| num(v, "release_time", or), num(v, "output_gain", 0.));
        let detector = if v["detector"] == "peak" { Detector::Peak } else { Detector::Rms };
        Some(match f["id"].as_str().unwrap_or("") {
            "gain_filter" => Gain { db: num(v, "db", 0.) },
            "invert_polarity_filter" => Invert,
            "noise_suppress_filter" => NoiseSuppress,
            "nvidia_audiofx_filter" => {
                self.note(owner, "el filtro de ruido de NVIDIA quedó reemplazado por RNNoise.");
                NoiseSuppress
            }
            "noise_gate_filter" => NoiseGate {
                open: num(v, "open_threshold", -26.),
                close: num(v, "close_threshold", -32.),
                attack: attack(25.),
                hold: num(v, "hold_time", 200.),
                release: release(150.),
            },
            "compressor_filter" => {
                let other = self.by_key.get(v["sidechain_source"].as_str().unwrap_or("none")).copied();
                let sidechain = other.and_then(|s| self.source(s)).unwrap_or(0);
                Compressor { ratio: num(v, "ratio", 10.), threshold: num(v, "threshold", -18.), attack: attack(6.), release: release(60.), gain, sidechain }
            }
            "limiter_filter" => Limiter { threshold: num(v, "threshold", -6.), release: release(60.) },
            "expander_filter" => {
                let (ratio, slow) = if v["presets"] == "gate" { (10., 125.) } else { (2., 50.) };
                Expander { ratio: num(v, "ratio", ratio), threshold: num(v, "threshold", -40.), attack: attack(10.), release: release(slow), gain, detector }
            }
            "upward_compressor_filter" => Upward {
                ratio: num(v, "ratio", 0.5),
                threshold: num(v, "threshold", -20.),
                attack: attack(10.),
                release: release(50.),
                gain,
                detector,
                knee: num(v, "knee_width", 10.),
            },
            "basic_eq_filter" => Eq3 { low: num(v, "low", 0.), mid: num(v, "mid", 0.), high: num(v, "high", 0.) },
            "vst_filter" => {
                self.note(owner, "el plugin VST se trajo con su configuración de fábrica.");
                Vst { path: text(v, "plugin_path"), state: String::new() }
            }
            _ => return None, // los de video: los que no se conocen ya se anotaron ahí
        })
    }

    fn transition(&mut self, t: &Value) -> TransitionKind {
        use TransitionKind::*;
        let v = &t["settings"];
        let name = text(t, "name");
        let dir = match v["direction"].as_str().unwrap_or("left") {
            "right" => Direction::Right,
            "up" => Direction::Up,
            "down" => Direction::Down,
            _ => Direction::Left,
        };
        match t["id"].as_str().unwrap_or("") {
            "cut_transition" => Cut,
            "fade_transition" => Fade,
            "swipe_transition" => Swipe { dir, swipe_in: yes(v, "swipe_in", false) },
            "slide_transition" => Slide { dir },
            "fade_to_color_transition" => FadeColor { color: rgb(v, "color", 0), peak: num(v, "switch_point", 50.) / 100. },
            "obs_stinger_transition" => {
                if v["tp_type"].as_u64() == Some(1) || yes(v, "track_matte_enabled", false) {
                    self.note(&name, "revisá el punto de corte y la pista mate del stinger.");
                }
                Stinger { path: text(v, "path"), point_ms: num(v, "transition_point", 0.) as u32, matte: Matte::Off, invert_matte: false }
            }
            "wipe_transition" => {
                self.note(&name, "elegí de nuevo el dibujo del barrido.");
                LumaWipe { wipe: Wipe::LinearH, image: String::new(), invert: yes(v, "luma_invert", false), softness: num(v, "luma_softness", 0.03) }
            }
            id => {
                self.note(&name, format!("esa transición no está acá ({id}), quedó el desvanecimiento."));
                Fade
            }
        }
    }
}

const AUDIO_FILTERS: [&str; 11] = [
    "gain_filter", "invert_polarity_filter", "noise_suppress_filter", "nvidia_audiofx_filter", "noise_gate_filter", "compressor_filter",
    "limiter_filter", "expander_filter", "upward_compressor_filter", "basic_eq_filter", "vst_filter",
];

fn scaling(v: &Value, or: Scaling) -> Scaling {
    match v.as_str().unwrap_or("") {
        "point" => Scaling::Point,
        "bilinear" => Scaling::Bilinear,
        "bicubic" => Scaling::Bicubic,
        "lanczos" => Scaling::Lanczos,
        "area" => Scaling::Area,
        _ => or,
    }
}

/// Un carrusel puede nombrar carpetas enteras.
fn images(path: &Path) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(path) else { return vec![path.display().to_string()] };
    let ok = |p: &PathBuf| p.extension().is_some_and(|e| ["png", "jpg", "jpeg", "bmp", "gif", "webp"].contains(&&*e.to_string_lossy().to_lowercase()));
    let mut all: Vec<_> = dir.flatten().map(|f| f.path()).filter(ok).map(|p| p.display().to_string()).collect();
    all.sort();
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn collection() -> Value {
        let item = |name: &str, more: Value| {
            let mut i = json!({ "name": name, "visible": true, "align": 5, "pos": { "x": 10., "y": 20. }, "scale": { "x": 0.5, "y": 0.5 }, "rot": 0. });
            i.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            i
        };
        json!({
            "name": "Vivo", "resolution": { "x": 1280, "y": 720 }, "current_program_scene": "Charla", "current_transition": "Sello", "transition_duration": 450,
            "scene_order": [{ "name": "Juego" }, { "name": "Charla" }],
            "transitions": [{ "name": "Sello", "id": "obs_stinger_transition", "settings": { "path": "s.webm", "transition_point": 900 } }],
            "AuxAudioDevice1": { "name": "Mic", "id": "wasapi_input_capture", "settings": { "device_id": "{a}.{b}" }, "volume": 0.5, "balance": 1., "mixers": 3, "muted": true,
                "filters": [{ "name": "c", "id": "compressor_filter", "settings": { "threshold": -30., "sidechain_source": "Partida" } }, { "name": "n", "id": "nvidia_audiofx_filter", "settings": {} }] },
            "groups": [{ "name": "Marco", "uuid": "g", "id": "group", "settings": { "cx": 300, "cy": 200, "items": [item("Logo", json!({}))] } }],
            "sources": [
                { "name": "Juego", "id": "scene", "hotkeys": { "OBSBasic.SelectScene": [{ "key": "OBS_KEY_F5", "control": true }] }, "settings": { "items": [
                    item("Partida", json!({})), item("Logo", json!({ "group_item_backup": true })), item("Marco", json!({ "source_uuid": "g", "crop_left": 5 })), item("Teclas", json!({})),
                ] } },
                { "name": "Charla", "id": "scene", "settings": { "items": [
                    item("Cam", json!({ "align": 0, "scale": { "x": -1., "y": 1. }, "crop_top": 8 })), item("Juego", json!({ "bounds_type": 2, "bounds": { "x": 400., "y": 300. } })),
                ] } },
                { "name": "Vertical", "id": "scene", "settings": { "items": [item("Cam", json!({}))] } },
                { "name": "Partida", "id": "game_capture", "settings": { "capture_mode": "window", "window": "A#3A B:Clase:juego.exe", "capture_audio": true } },
                { "name": "Logo", "id": "image_source", "settings": { "file": "C:/l.png" } },
                { "name": "Teclas", "id": "input-overlay", "settings": {} },
                { "name": "Cam", "id": "dshow_input", "settings": { "video_device_id": "Mi cam:\\\\?\\usb", "res_type": 1, "resolution": "1280x720", "frame_interval": 333333 },
                  "filters": [{ "name": "m", "id": "chroma_key_filter", "versioned_id": "chroma_key_filter", "settings": { "opacity": 50 } }, { "name": "b", "id": "obs_composite_blur", "settings": {} }] },
            ],
        })
    }

    #[test]
    fn brings_scenes_sources_and_filters() {
        let devices = Devices { sounds: [("{a}.{b}".to_string(), "Micrófono (USB)".to_string())].into(), ..Default::default() };
        let (p, notes) = import(&collection(), &Project::default(), &devices, false).unwrap();
        let scene = |n: &str| p.scenes.iter().find(|s| s.name == n).unwrap();
        let source = |n: &str| p.sources.iter().find(|s| s.name == n).unwrap();
        let names = |n: &str| scene(n).items.iter().map(|i| p.source(i.source).unwrap().name.as_str()).collect::<Vec<_>>();

        // la escena vacía se va, la vertical no viene, y el grupo es una escena
        assert_eq!(p.scenes.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Juego", "Marco", "Charla"]);
        assert_eq!(names("Juego"), ["Marco (escena)", "Partida", "Partida (audio)"]); // la de arriba primero, sin repetir las del grupo
        assert_eq!((p.program, p.settings.width, p.settings.out_height), (scene("Charla").id, 1280, 720));
        assert_eq!(scene("Juego").items[0].crop, [5., 0., 1280. - 300., 720. - 200.]);
        assert_eq!(source("Partida").kind, Kind::Window { title: "A: B".into(), exe: "juego.exe".into(), cursor: true, client: true });
        assert_eq!(source("Cam").kind, Kind::Camera { device: "Mi cam".into(), width: 1280, height: 720, fps: 30, deinterlace: false });
        assert!(matches!(source("Cam").fx[..], [Filter { fx: VideoFx::ChromaKey { opacity: 0.5, .. }, .. }]));
        assert_eq!(p.transition, Transition { kind: TransitionKind::Stinger { path: "s.webm".into(), point_ms: 900, matte: Matte::Off, invert_matte: false }, ms: 450 });
        assert!(p.settings.hotkeys.contains(&Hotkey { action: Action::Scene(scene("Juego").id), keys: vec![0x11, 0x74] }));

        // el micrófono de OBS en lugar del de fábrica
        let mic = source("Mic");
        assert_eq!((p.globals.clone(), &mic.kind), (vec![mic.id], &Kind::AudioInput { device: "Micrófono (USB)".into() }));
        assert!((mic.audio.db + 6.02).abs() < 0.01 && mic.audio.muted && mic.audio.balance == 1. && mic.audio.tracks == 3);
        assert!(matches!(&mic.afx[0].fx, AudioFx::Compressor { sidechain, .. } if *sidechain == source("Partida").id) && mic.afx.len() == 2);

        // desde el centro y espejada: la esquina se sabe cuando se sabe el tamaño
        let mut cam = scene("Charla").items[1].clone();
        assert_eq!(cam.anchor, Some([0.5, 0.5]));
        crate::edit::unanchor(&mut cam, (1280., 720.));
        assert_eq!((cam.x, cam.y, cam.anchor), (10. - 640., 20. - 712. / 2., None));

        for part in ["Vertical", "Teclas", "obs_composite_blur", "NVIDIA", "1280 × 720"] {
            assert!(notes.iter().any(|n| n.contains(part)), "{part}: {notes:?}");
        }
    }

    #[test]
    fn keeps_what_was_there() {
        let (one, _) = import(&collection(), &Project::default(), &Devices::default(), false).unwrap();
        let (two, _) = import(&collection(), &one, &Devices::default(), true).unwrap();
        assert!(two.scenes.len() == 6 && two.program == one.program && two.scenes[..3] == one.scenes[..]);
        assert!(import(&collection(), &Project::default(), &Devices::default(), true).is_err()); // al aire no se cambia el lienzo
        assert!(import(&json!({ "sources": [] }), &one, &Devices::default(), false).is_err());
    }
}
