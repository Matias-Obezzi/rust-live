//! Todo lo que se guarda: escenas, fuentes, filtros y ajustes. La interfaz lo edita y el motor lee una copia.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type Id = u64;

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Project {
    pub scenes: Vec<Scene>,
    /// Cómo se acomoda cada escena en el lienzo vertical. Van aparte: no son escenas a las que se pueda ir.
    pub verticals: Vec<Scene>,
    pub sources: Vec<Source>,
    /// Fuentes de audio que suenan en todas las escenas (escritorio, micrófono).
    pub globals: Vec<Id>,
    pub program: Id,
    pub preview: Id,
    pub studio: bool,
    /// Se está editando el lienzo vertical.
    pub upright: bool,
    pub transition: Transition,
    pub next_id: Id,
    pub settings: Settings,
}

impl Default for Project {
    fn default() -> Self {
        let mut p = Project {
            scenes: vec![Scene { id: 1, name: "Escena".into(), ..Default::default() }],
            verticals: vec![],
            sources: vec![],
            globals: vec![2, 3],
            program: 1,
            preview: 1,
            studio: false,
            upright: false,
            transition: Transition::default(),
            next_id: 4,
            settings: Settings::default(),
        };
        p.sources.push(Source::new(2, "Audio del escritorio", Kind::AudioOutput { device: String::new() }));
        p.sources.push(Source::new(3, "Micrófono", Kind::AudioInput { device: String::new() }));
        p
    }
}

impl Project {
    pub fn new_id(&mut self) -> Id {
        self.next_id += 1;
        self.next_id - 1
    }
    pub fn scene(&self, id: Id) -> Option<&Scene> {
        self.all_scenes().find(|s| s.id == id)
    }
    pub fn scene_mut(&mut self, id: Id) -> Option<&mut Scene> {
        self.scenes.iter_mut().chain(&mut self.verticals).find(|s| s.id == id)
    }
    /// También las verticales.
    pub fn all_scenes(&self) -> impl Iterator<Item = &Scene> {
        self.scenes.iter().chain(&self.verticals)
    }
    pub fn source(&self, id: Id) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }
    pub fn source_mut(&mut self, id: Id) -> Option<&mut Source> {
        self.sources.iter_mut().find(|s| s.id == id)
    }
    /// La escena elegida: con modo estudio, la de la izquierda.
    pub fn chosen(&self) -> Id {
        if self.studio { self.preview } else { self.program }
    }
    /// Lo que se edita de ella: su versión horizontal o la vertical.
    pub fn editing(&self) -> Id {
        self.layout(self.chosen())
    }
    /// La versión que se edita de esa escena.
    pub fn layout(&self, scene: Id) -> Id {
        if self.tall() { self.vertical(scene).unwrap_or(scene) } else { scene }
    }
    pub fn tall(&self) -> bool {
        self.upright && self.settings.vertical.on
    }
    pub fn vertical(&self, scene: Id) -> Option<Id> {
        let id = self.scenes.iter().find(|s| s.id == scene)?.vertical;
        self.verticals.iter().any(|v| v.id == id).then_some(id)
    }
    /// El tamaño del lienzo de esa escena.
    pub fn canvas(&self, scene: Id) -> (u32, u32) {
        let s = &self.settings;
        if self.verticals.iter().any(|v| v.id == scene) { (s.vertical.width, s.vertical.height) } else { (s.width, s.height) }
    }
    /// Con el lienzo vertical prendido, todas las escenas tienen su versión: arranca con la horizontal entera, a lo ancho.
    pub fn stand_up(&mut self) {
        if !self.settings.vertical.on {
            return;
        }
        for i in 0..self.scenes.len() {
            let (scene, name) = (self.scenes[i].id, self.scenes[i].name.clone());
            if self.vertical(scene).is_some() {
                continue;
            }
            let kind = Kind::Scene { scene };
            let source = self.sources.iter().find(|s| s.kind == kind).map(|s| s.id).unwrap_or_else(|| {
                let (id, name) = (self.new_id(), self.free_name(&format!("{name} (escena)")));
                self.sources.push(Source::new(id, &name, kind));
                id
            });
            let ((w, h), v) = ((self.settings.width as f32, self.settings.height as f32), self.settings.vertical.clone());
            let k = v.width as f32 / w;
            let it = Item { id: self.new_id(), source, sx: k, sy: k, y: ((v.height as f32 - h * k) / 2.).round(), ..Default::default() };
            let id = self.new_id();
            self.scenes[i].vertical = id;
            self.verticals.push(Scene { id, name, items: vec![it], ..Default::default() });
        }
        let used: Vec<Id> = self.scenes.iter().map(|s| s.vertical).collect();
        self.verticals.retain(|v| used.contains(&v.id));
    }
    /// Fuentes que se ven en una escena, también las de escenas anidadas.
    pub fn visible_sources(&self, scene: Id) -> Vec<Id> {
        let (mut out, mut scenes, mut i) = (vec![], vec![scene], 0);
        while i < scenes.len() {
            for it in self.scene(scenes[i]).iter().flat_map(|s| &s.items).filter(|it| it.visible) {
                if let Some(Kind::Scene { scene }) = self.source(it.source).map(|s| &s.kind)
                    && !scenes.contains(scene)
                {
                    scenes.push(*scene);
                }
                if !out.contains(&it.source) {
                    out.push(it.source);
                }
            }
            i += 1;
        }
        out
    }
    /// Si poner `inner` adentro de `outer` haría un ciclo.
    pub fn would_loop(&self, outer: Id, inner: Id) -> bool {
        outer == inner
            || self.scene(inner).iter().flat_map(|s| &s.items).any(|it| match self.source(it.source).map(|s| &s.kind) {
                Some(Kind::Scene { scene }) => self.would_loop(outer, *scene),
                _ => false,
            })
    }
    /// Borra las fuentes que ya no usa ninguna escena.
    pub fn collect_unused(&mut self) {
        let used: Vec<Id> =
            self.all_scenes().flat_map(|s| s.items.iter().map(|i| i.source)).chain(self.globals.iter().copied()).collect();
        self.sources.retain(|s| used.contains(&s.id));
    }
    pub fn remove_scene(&mut self, id: Id) {
        if self.scenes.len() < 2 {
            return;
        }
        let own = self.vertical(id);
        self.scenes.retain(|s| s.id != id);
        self.verticals.retain(|v| Some(v.id) != own);
        let nested: Vec<Id> = self.sources.iter().filter(|s| s.kind == Kind::Scene { scene: id }).map(|s| s.id).collect();
        for s in self.scenes.iter_mut().chain(&mut self.verticals) {
            s.items.retain(|i| !nested.contains(&i.source));
        }
        self.collect_unused();
        let first = self.scenes[0].id;
        for cur in [&mut self.program, &mut self.preview] {
            if *cur == id {
                *cur = first;
            }
        }
    }
    /// Un nombre que no esté usado: "Texto", "Texto 2"...
    pub fn free_name(&self, base: &str) -> String {
        let taken = |n: &str| self.sources.iter().any(|s| s.name == n) || self.scenes.iter().any(|s| s.name == n);
        (1..).map(|n| if n == 1 { base.to_string() } else { format!("{base} {n}") }).find(|n| !taken(n)).unwrap()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug, Default)]
#[serde(default)]
pub struct Scene {
    pub id: Id,
    pub name: String,
    /// La primera es la de más arriba.
    pub items: Vec<Item>,
    pub fx: Vec<VideoFilter>,
    /// Transición propia al entrar a esta escena.
    pub transition: Option<Transition>,
    /// Su versión en `Project::verticals`. 0: todavía no tiene.
    pub vertical: Id,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Item {
    pub id: Id,
    pub source: Id,
    pub visible: bool,
    pub locked: bool,
    pub x: f32,
    pub y: f32,
    pub sx: f32,
    pub sy: f32,
    pub rot: f32,
    /// izquierda, arriba, derecha, abajo, en píxeles de la fuente
    pub crop: [f32; 4],
    pub blend: Blend,
    pub scaling: Scaling,
    pub bounds: Bounds,
    pub bw: f32,
    pub bh: f32,
    /// Recién agregada: cuando se sepa su tamaño, se achica para que entre en el lienzo.
    pub autofit: bool,
    /// Traída de OBS: (x, y) es este punto de la fuente (0 a 1), hasta que se sepa su tamaño y pase a ser la esquina.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<[f32; 2]>,
}

impl Default for Item {
    fn default() -> Self {
        Item {
            id: 0,
            source: 0,
            visible: true,
            locked: false,
            x: 0.,
            y: 0.,
            sx: 1.,
            sy: 1.,
            rot: 0.,
            crop: [0.; 4],
            blend: Blend::Normal,
            scaling: Scaling::Bilinear,
            bounds: Bounds::None,
            bw: 0.,
            bh: 0.,
            autofit: false,
            anchor: None,
        }
    }
}

/// Dónde cae un ítem en el lienzo: centro, medio tamaño (negativo = espejado) y la parte de la fuente que se ve.
#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub cx: f32,
    pub cy: f32,
    pub hw: f32,
    pub hh: f32,
    pub rot: f32,
    pub uv: [f32; 4],
}

impl Placed {
    /// Esquinas: arriba izq., arriba der., abajo izq., abajo der.
    pub fn corners(&self) -> [[f32; 2]; 4] {
        let (s, c) = self.rot.to_radians().sin_cos();
        [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)].map(|(x, y)| {
            let (x, y) = (x * self.hw, y * self.hh);
            [self.cx + x * c - y * s, self.cy + x * s + y * c]
        })
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let (s, c) = (-self.rot.to_radians()).sin_cos();
        let (dx, dy) = (x - self.cx, y - self.cy);
        (dx * c - dy * s).abs() <= self.hw.abs() && (dx * s + dy * c).abs() <= self.hh.abs()
    }
}

impl Item {
    pub fn place(&self, (w, h): (f32, f32)) -> Placed {
        let [l, t, r, b] = self.crop;
        let (cw, ch) = ((w - l - r).max(1.), (h - t - b).max(1.));
        let mut uv = [l / w, t / h, (w - r) / w, (h - b) / h];
        let (fx, fy) = (self.sx.signum(), self.sy.signum());
        let (bw, bh) = (self.bw.max(1.), self.bh.max(1.));
        // con límites, (x, y, bw, bh) es la caja y el contenido va centrado adentro
        let (dw, dh, boxw, boxh) = match self.bounds {
            Bounds::None => (cw * self.sx.abs(), ch * self.sy.abs(), cw * self.sx.abs(), ch * self.sy.abs()),
            Bounds::Stretch => (bw, bh, bw, bh),
            Bounds::Inner => {
                let k = (bw / cw).min(bh / ch);
                (cw * k, ch * k, bw, bh)
            }
            Bounds::Outer => {
                let k = (bw / cw).max(bh / ch);
                let (ex, ey) = ((cw - bw / k) / 2. / w, (ch - bh / k) / 2. / h);
                uv = [uv[0] + ex, uv[1] + ey, uv[2] - ex, uv[3] - ey];
                (bw, bh, bw, bh)
            }
        };
        Placed { cx: self.x + boxw / 2., cy: self.y + boxh / 2., hw: dw / 2. * fx, hh: dh / 2. * fy, rot: self.rot, uv }
    }
}

/// Un enum de opciones con su nombre para mostrar. La primera es la de fábrica.
macro_rules! options {
    ($name:ident, $first:ident = $fl:literal $(, $v:ident = $label:literal)* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug, Default)]
        pub enum $name { #[default] $first $(, $v)* }
        impl $name {
            pub const ALL: &'static [$name] = &[$name::$first $(, $name::$v)*];
            pub fn label(self) -> &'static str { match self { $name::$first => $fl $(, $name::$v => $label)* } }
        }
    };
}

options!(Blend, Normal = "Normal", Additive = "Aditivo", Subtract = "Restar", Screen = "Pantalla", Multiply = "Multiplicar", Lighten = "Aclarar", Darken = "Oscurecer");
options!(Scaling, Bilinear = "Bilineal", Point = "Punto", Bicubic = "Bicúbico", Lanczos = "Lanczos", Area = "Área");
options!(Bounds, None = "Sin límites", Inner = "Entrar en los límites", Outer = "Cubrir los límites", Stretch = "Estirar a los límites");
options!(Monitor, Off = "Sin monitoreo", Only = "Solo monitoreo (no sale)", Both = "Monitoreo y salida");
options!(BlurShape, All = "Toda la imagen", Circle = "Círculo", Oval = "Óvalo (viñeta)", Rect = "Rectángulo", Rows = "Franja horizontal", Columns = "Franja vertical");
options!(Align, Left = "Izquierda", Center = "Centro", Right = "Derecha");
options!(Direction, Left = "Izquierda", Right = "Derecha", Up = "Arriba", Down = "Abajo");
options!(
    Encoder, Auto = "Automático (placa de video si hay)", NvH264 = "NVIDIA NVENC H.264", NvHevc = "NVIDIA NVENC HEVC", NvAv1 = "NVIDIA NVENC AV1",
    X264 = "x264 (procesador)", QsvH264 = "Intel QuickSync H.264", AmfH264 = "AMD AMF H.264",
);
options!(Container, Mkv = "mkv", Mp4 = "mp4", Mov = "mov", Flv = "flv");
options!(MaskType, AlphaColor = "Máscara alfa (color)", AlphaAlpha = "Máscara alfa (canal alfa)", Multiply = "Mezcla (multiplicar)", Add = "Mezcla (sumar)", Subtract = "Mezcla (restar)");
options!(KeyColor, Green = "Verde", Blue = "Azul", Magenta = "Magenta", Red = "Rojo", Custom = "A elección");
options!(Detector, Rms = "RMS", Peak = "Pico");
options!(Tonemap, Reinhard = "Reinhard", MaxRgb = "maxRGB");
options!(Matte, Off = "Sin pista mate", Horizontal = "Mate a la derecha del video", Vertical = "Mate abajo del video");
options!(
    Wipe, LinearH = "Lineal horizontal", LinearV = "Lineal vertical", DiagTL = "Diagonal desde arriba izquierda", DiagTR = "Diagonal desde arriba derecha",
    Clock = "Reloj", Circle = "Círculo", Square = "Cuadrado", BarndoorH = "Puertas horizontal", BarndoorV = "Puertas vertical",
    BoxTL = "Caja arriba izquierda", BoxTR = "Caja arriba derecha", BoxBL = "Caja abajo izquierda", BoxBR = "Caja abajo derecha",
    Blinds = "Persiana", Stripes = "Rayas", Checker = "Tablero", Circles = "Círculos", Squares = "Cuadrados", ZigzagH = "Zigzag horizontal",
    ZigzagV = "Zigzag vertical", Sine = "Seno", Spiral = "Espiral", Fan = "Ventilador", Burst = "Ráfaga", Curtain = "Cortina", Cloud = "Nube",
    Watercolor = "Acuarela",
);

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub enum Kind {
    Display { monitor: String, cursor: bool },
    /// `title` y `exe` para encontrarla de nuevo si se cierra y vuelve.
    Window { title: String, exe: String, cursor: bool, client: bool },
    /// Con el gancho de OBS metido en el juego.
    Game { title: String, exe: String },
    Camera { device: String, width: u32, height: u32, fps: u32, deinterlace: bool },
    Media { path: String, looped: bool, restart: bool, deinterlace: bool, hw: bool, speed: f32 },
    Image { path: String },
    Slideshow { paths: Vec<String>, seconds: f32, random: bool },
    Color { color: [u8; 4], w: u32, h: u32 },
    Text(TextCfg),
    Browser { url: String, w: u32, h: u32, css: String, reload: bool, mute: bool },
    AudioInput { device: String },
    AudioOutput { device: String },
    AppAudio { exe: String },
    Scene { scene: Id },
}

impl Kind {
    /// Las que se pueden agregar, con sus valores de fábrica. Las escenas anidadas van aparte.
    pub fn all() -> Vec<Kind> {
        let css = "body { background-color: transparent; overflow: hidden; }";
        vec![
            Kind::Display { monitor: String::new(), cursor: true },
            Kind::Window { title: String::new(), exe: String::new(), cursor: true, client: true },
            Kind::Game { title: String::new(), exe: String::new() },
            Kind::Camera { device: String::new(), width: 0, height: 0, fps: 0, deinterlace: false },
            Kind::Browser { url: "https://".into(), w: 1920, h: 1080, css: css.into(), reload: false, mute: false },
            Kind::Image { path: String::new() },
            Kind::Slideshow { paths: vec![], seconds: 5., random: false },
            Kind::Media { path: String::new(), looped: false, restart: true, deinterlace: false, hw: false, speed: 1. },
            Kind::Text(TextCfg::default()),
            Kind::Color { color: [30, 30, 46, 255], w: 1920, h: 1080 },
            Kind::AudioInput { device: String::new() },
            Kind::AudioOutput { device: String::new() },
            Kind::AppAudio { exe: String::new() },
        ]
    }
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Display { .. } => "Captura de pantalla",
            Kind::Window { .. } => "Captura de ventana o juego",
            Kind::Game { .. } => "Captura de juego (con OBS)",
            Kind::Camera { .. } => "Cámara o capturadora",
            Kind::Media { .. } => "Video, audio o URL",
            Kind::Image { .. } => "Imagen",
            Kind::Slideshow { .. } => "Carrusel de imágenes",
            Kind::Color { .. } => "Color",
            Kind::Text(_) => "Texto",
            Kind::Browser { .. } => "Navegador",
            Kind::AudioInput { .. } => "Entrada de audio",
            Kind::AudioOutput { .. } => "Salida de audio (escritorio)",
            Kind::AppAudio { .. } => "Audio de una aplicación",
            Kind::Scene { .. } => "Escena",
        }
    }
    pub fn has_audio(&self) -> bool {
        matches!(self, Kind::Media { .. }) || !self.has_video()
    }
    pub fn has_video(&self) -> bool {
        !matches!(self, Kind::AudioInput { .. } | Kind::AudioOutput { .. } | Kind::AppAudio { .. })
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct TextCfg {
    pub text: String,
    /// Si está, el texto sale de este archivo y se actualiza cuando cambia.
    pub file: String,
    pub font: String,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: [u8; 4],
    pub background: [u8; 4],
    pub outline: f32,
    pub outline_color: [u8; 4],
    pub align: Align,
    /// Ancho en píxeles; 0: sin cortar renglones
    pub wrap: f32,
}

impl Default for TextCfg {
    fn default() -> Self {
        TextCfg {
            text: "Texto".into(),
            file: String::new(),
            font: "Segoe UI".into(),
            size: 96.,
            bold: true,
            italic: false,
            color: [255; 4],
            background: [0; 4],
            outline: 0.,
            outline_color: [0, 0, 0, 255],
            align: Align::Left,
            wrap: 0.,
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub struct Source {
    pub id: Id,
    pub name: String,
    pub kind: Kind,
    #[serde(default)]
    pub fx: Vec<VideoFilter>,
    #[serde(default)]
    pub afx: Vec<AudioFilter>,
    #[serde(default)]
    pub audio: AudioCfg,
}

impl Source {
    pub fn new(id: Id, name: &str, kind: Kind) -> Source {
        Source { id, name: name.into(), kind, fx: vec![], afx: vec![], audio: AudioCfg::default() }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct AudioCfg {
    pub db: f32,
    pub muted: bool,
    pub mono: bool,
    /// -1 izquierda, 1 derecha
    pub balance: f32,
    pub offset_ms: i32,
    pub monitor: Monitor,
    /// bit 0 = pista 1
    pub tracks: u8,
    /// Tecla para hablar (0: no usa). Solo suena mientras está apretada.
    pub push_to_talk: u16,
}

impl Default for AudioCfg {
    fn default() -> Self {
        AudioCfg { db: 0., muted: false, mono: false, balance: 0., offset_ms: 0, monitor: Monitor::Off, tracks: 0x3F, push_to_talk: 0 }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub struct Filter<T> {
    pub id: Id,
    pub name: String,
    pub enabled: bool,
    pub fx: T,
}
pub type VideoFilter = Filter<VideoFx>;
pub type AudioFilter = Filter<AudioFx>;

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub enum VideoFx {
    ColorCorrection { gamma: f32, contrast: f32, brightness: f32, saturation: f32, hue: f32, opacity: f32, mul: [u8; 3], add: [u8; 3] },
    Lut { path: String, amount: f32 },
    Mask { kind: MaskType, path: String, color: [u8; 3], opacity: f32, stretch: bool },
    Crop { relative: bool, l: i32, t: i32, r: i32, b: i32 },
    Scroll { x: f32, y: f32, looped: bool, w: u32, h: u32 },
    ChromaKey { key: KeyColor, color: [u8; 3], similarity: f32, smoothness: f32, spill: f32, opacity: f32, contrast: f32, brightness: f32, gamma: f32 },
    ColorKey { key: KeyColor, color: [u8; 3], similarity: f32, smoothness: f32, opacity: f32, contrast: f32, brightness: f32, gamma: f32 },
    LumaKey { max: f32, max_smooth: f32, min: f32, min_smooth: f32 },
    Sharpen { amount: f32 },
    Blur(Blur),
    Scale { w: u32, h: u32, scaling: Scaling, undistort: bool },
    RenderDelay { ms: u32 },
    VideoDelay { ms: u32 },
    HdrTonemap { kind: Tonemap, sdr_white: f32, hdr_max: f32 },
}

/// Con forma, lo de adentro queda nítido y lo de afuera se desenfoca (`invert`: al revés).
#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Blur {
    pub radius: f32,
    pub shape: BlurShape,
    pub invert: bool,
    /// En % de la imagen: con 100 toca los bordes.
    pub size: f32,
    /// Cuánto tarda en pasar de nítido a desenfocado, en %.
    pub soft: f32,
    /// El centro, en % de la imagen.
    pub x: f32,
    pub y: f32,
}

impl Default for Blur {
    fn default() -> Self {
        Blur { radius: 12., shape: BlurShape::All, invert: false, size: 60., soft: 40., x: 50., y: 50. }
    }
}

impl VideoFx {
    /// Cambia solo, aunque la imagen que le llega sea siempre la misma.
    pub fn moves(&self) -> bool {
        matches!(self, VideoFx::Scroll { .. } | VideoFx::RenderDelay { .. } | VideoFx::VideoDelay { .. })
    }
    pub fn all() -> Vec<VideoFx> {
        use VideoFx::*;
        let key = KeyColor::Green;
        let color = [0, 255, 0];
        vec![
            Lut { path: String::new(), amount: 1. },
            ChromaKey { key, color, similarity: 400., smoothness: 80., spill: 100., opacity: 1., contrast: 0., brightness: 0., gamma: 0. },
            ColorKey { key, color, similarity: 80., smoothness: 50., opacity: 1., contrast: 0., brightness: 0., gamma: 0. },
            LumaKey { max: 1., max_smooth: 0., min: 0., min_smooth: 0. },
            ColorCorrection { gamma: 0., contrast: 0., brightness: 0., saturation: 0., hue: 0., opacity: 1., mul: [255; 3], add: [0; 3] },
            Scroll { x: 100., y: 0., looped: true, w: 0, h: 0 },
            Sharpen { amount: 0.08 },
            Blur(self::Blur::default()),
            Scale { w: 1920, h: 1080, scaling: Scaling::Bicubic, undistort: false },
            Mask { kind: MaskType::AlphaColor, path: String::new(), color: [255; 3], opacity: 1., stretch: true },
            HdrTonemap { kind: Tonemap::Reinhard, sdr_white: 300., hdr_max: 4000. },
            Crop { relative: true, l: 0, t: 0, r: 0, b: 0 },
            RenderDelay { ms: 0 },
            VideoDelay { ms: 0 },
        ]
    }
    pub fn label(&self) -> &'static str {
        use VideoFx::*;
        match self {
            ColorCorrection { .. } => "Corrección de color",
            Lut { .. } => "Aplicar LUT",
            Mask { .. } => "Imagen máscara/mezcla",
            Crop { .. } => "Recortar/Acolchar",
            Scroll { .. } => "Desplazamiento",
            ChromaKey { .. } => "Fondo croma",
            ColorKey { .. } => "Filtro de color",
            LumaKey { .. } => "Clave luma",
            Sharpen { .. } => "Filtro de enfoque",
            Blur(_) => "Desenfoque",
            Scale { .. } => "Escala/Relación de aspecto",
            RenderDelay { .. } => "Retardo de procesamiento",
            VideoDelay { .. } => "Retardo de video",
            HdrTonemap { .. } => "Mapeo de tonos HDR",
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub enum AudioFx {
    Gain { db: f32 },
    NoiseSuppress,
    NoiseGate { open: f32, close: f32, attack: f32, hold: f32, release: f32 },
    Compressor { ratio: f32, threshold: f32, attack: f32, release: f32, gain: f32, sidechain: Id },
    Limiter { threshold: f32, release: f32 },
    Expander { ratio: f32, threshold: f32, attack: f32, release: f32, gain: f32, detector: Detector },
    Upward { ratio: f32, threshold: f32, attack: f32, release: f32, gain: f32, detector: Detector, knee: f32 },
    Eq3 { low: f32, mid: f32, high: f32 },
    Invert,
    Vst { path: String, state: String },
}

impl AudioFx {
    pub fn all() -> Vec<AudioFx> {
        use AudioFx::*;
        vec![
            NoiseSuppress,
            NoiseGate { open: -26., close: -32., attack: 25., hold: 200., release: 150. },
            Gain { db: 0. },
            Compressor { ratio: 10., threshold: -18., attack: 6., release: 60., gain: 0., sidechain: 0 },
            Limiter { threshold: -6., release: 60. },
            Expander { ratio: 2., threshold: -40., attack: 10., release: 50., gain: 0., detector: Detector::Rms },
            Upward { ratio: 0.5, threshold: -20., attack: 10., release: 50., gain: 0., detector: Detector::Rms, knee: 10. },
            Eq3 { low: 0., mid: 0., high: 0. },
            Invert,
            Vst { path: String::new(), state: String::new() },
        ]
    }
    pub fn label(&self) -> &'static str {
        use AudioFx::*;
        match self {
            Gain { .. } => "Ganancia",
            NoiseSuppress => "Eliminación de ruido (RNNoise)",
            NoiseGate { .. } => "Puerta anti-ruidos",
            Compressor { .. } => "Compresor",
            Limiter { .. } => "Limitador",
            Expander { .. } => "Expansor",
            Upward { .. } => "Compresor ascendente",
            Eq3 { .. } => "Ecualizador de 3 bandas",
            Invert => "Invertir polaridad",
            Vst { .. } => "Plugin VST 2.x",
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub struct Transition {
    pub kind: TransitionKind,
    pub ms: u32,
}

impl Default for Transition {
    fn default() -> Self {
        Transition { kind: TransitionKind::Fade, ms: 300 }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub enum TransitionKind {
    Cut,
    Fade,
    Swipe { dir: Direction, swipe_in: bool },
    Slide { dir: Direction },
    FadeColor { color: [u8; 3], peak: f32 },
    LumaWipe { wipe: Wipe, image: String, invert: bool, softness: f32 },
    Stinger { path: String, point_ms: u32, matte: Matte, invert_matte: bool },
}

impl TransitionKind {
    pub fn all() -> Vec<TransitionKind> {
        use TransitionKind::*;
        vec![
            Cut,
            Fade,
            Swipe { dir: Direction::Left, swipe_in: false },
            Slide { dir: Direction::Left },
            FadeColor { color: [0; 3], peak: 0.5 },
            LumaWipe { wipe: Wipe::LinearH, image: String::new(), invert: false, softness: 0.03 },
            Stinger { path: String::new(), point_ms: 500, matte: Matte::Off, invert_matte: false },
        ]
    }
    pub fn label(&self) -> &'static str {
        use TransitionKind::*;
        match self {
            Cut => "Corte",
            Fade => "Desvanecimiento",
            Swipe { .. } => "Deslizar",
            Slide { .. } => "Diapositiva",
            FadeColor { .. } => "Desvanecer a color",
            LumaWipe { .. } => "Barrido luma",
            Stinger { .. } => "Stinger (video)",
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub out_width: u32,
    pub out_height: u32,
    pub fps: u32,
    pub scaling: Scaling,
    pub vertical: VerticalCfg,
    pub stream: StreamCfg,
    pub record: RecordCfg,
    pub kit: KitCfg,
    /// Vacío: el dispositivo predeterminado.
    pub monitor_device: String,
    pub hotkeys: Vec<Hotkey>,
    pub replay_seconds: u32,
    /// Sin el foco, la ventana deja quieta la imagen del programa: la placa queda para el juego.
    pub pause_preview: bool,
    /// La ventana no sale en ninguna captura de pantalla: ni en las de acá ni en las de otros programas.
    pub hide_window: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            width: 1920,
            height: 1080,
            out_width: 1920,
            out_height: 1080,
            fps: 60,
            scaling: Scaling::Bicubic,
            vertical: VerticalCfg::default(),
            stream: StreamCfg::default(),
            record: RecordCfg::default(),
            kit: KitCfg::default(),
            monitor_device: String::new(),
            // del delay: Ctrl+Shift+F9 y F10
            hotkeys: vec![Hotkey { action: Action::Delay, keys: vec![0x11, 0x10, 0x78] }, Hotkey { action: Action::Live, keys: vec![0x11, 0x10, 0x79] }],
            replay_seconds: 30,
            pause_preview: true,
            hide_window: false,
        }
    }
}

impl Settings {
    /// Los de la salida vertical: es otra transmisión, con el mismo sonido.
    pub fn upright(&self) -> Settings {
        let mut s = self.clone();
        (s.out_width, s.out_height, s.stream.kbps, s.stream.vod) = (s.vertical.width, s.vertical.height, s.vertical.kbps, false);
        s
    }
}

/// El segundo lienzo, para TikTok, Shorts o Instagram: sale a la vez que el horizontal, a los destinos marcados como verticales.
#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct VerticalCfg {
    pub on: bool,
    pub width: u32,
    pub height: u32,
    pub kbps: u32,
}

impl Default for VerticalCfg {
    fn default() -> Self {
        VerticalCfg { on: false, width: 1080, height: 1920, kbps: 6000 }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct StreamCfg {
    /// Por el núcleo (delay y multistream), o directo a `url`.
    pub via_kit: bool,
    pub url: String,
    pub key: String,
    pub encoder: Encoder,
    pub kbps: u32,
    pub audio_kbps: u32,
    /// Pista 1 a 6
    pub track: u8,
    pub vod: bool,
    pub vod_track: u8,
}

impl Default for StreamCfg {
    fn default() -> Self {
        StreamCfg {
            via_kit: true,
            url: String::new(),
            key: String::new(),
            encoder: Encoder::Auto,
            kbps: 6000,
            audio_kbps: 160,
            track: 1,
            vod: false,
            vod_track: 2,
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct RecordCfg {
    pub dir: PathBuf,
    pub container: Container,
    pub encoder: Encoder,
    /// Calidad constante: más bajo es mejor (y más pesado).
    pub quality: u32,
    pub audio_kbps: u32,
    pub tracks: u8,
}

impl Default for RecordCfg {
    fn default() -> Self {
        let dir = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Videos");
        RecordCfg { dir, container: Container::Mkv, encoder: Encoder::Auto, quality: 20, audio_kbps: 192, tracks: 1 }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct KitCfg {
    pub enabled: bool,
    /// Otra carpeta de datos, para usar sus cuentas. Vacío: una propia.
    pub data: String,
}

impl Default for KitCfg {
    fn default() -> Self {
        KitCfg { enabled: true, data: String::new() }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub struct Hotkey {
    pub action: Action,
    /// Códigos de tecla virtual, todas apretadas a la vez.
    pub keys: Vec<u16>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Debug)]
pub enum Action {
    Scene(Id),
    ToggleMute(Id),
    /// escena, ítem
    ToggleItem(Id, Id),
    Transition,
    ToggleStudio,
    /// Vista previa siempre en vivo, o en pausa al usar otra ventana.
    TogglePreview,
    ToggleStream,
    ToggleRecord,
    TogglePause,
    ToggleReplay,
    SaveReplay,
    Screenshot,
    Delay,
    Live,
}

/// Carpeta con todo lo del usuario.
pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("RUST_OBS_DATOS")
        .map(PathBuf::from)
        // las pruebas escriben cuentas y destinos inventados: nunca sobre los de verdad
        .unwrap_or_else(|| if cfg!(test) { std::env::temp_dir() } else { PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()) }.join(".rust-obs"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn load() -> Project {
    let path = data_dir().join("proyecto.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return Project::default() };
    match serde_json::from_str::<Project>(&text) {
        Ok(p) if !p.scenes.is_empty() => p,
        _ => {
            // no se pisa: queda la copia para rescatarla
            let _ = std::fs::copy(&path, path.with_extension("roto.json"));
            Project::default()
        }
    }
}

pub fn save(p: &Project) -> std::io::Result<()> {
    let path = data_dir().join("proyecto.json");
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(p)?)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_loads_everything() {
        let mut p = Project::default();
        for (i, k) in Kind::all().into_iter().enumerate() {
            let mut s = Source::new(100 + i as u64, "x", k);
            s.fx = VideoFx::all().into_iter().map(|fx| Filter { id: 1, name: String::new(), enabled: true, fx }).collect();
            s.afx = AudioFx::all().into_iter().map(|fx| Filter { id: 1, name: String::new(), enabled: true, fx }).collect();
            p.sources.push(s);
        }
        let back: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert!(back == p);
    }

    #[test]
    fn places_items() {
        let it = Item { x: 10., y: 20., sx: 0.5, sy: 0.5, crop: [100., 0., 100., 0.], ..Default::default() };
        let p = it.place((400., 200.));
        assert_eq!((p.cx, p.cy, p.hw, p.hh), (60., 70., 50., 50.));
        assert_eq!(p.uv, [0.25, 0., 0.75, 1.]);
        assert!(p.contains(60., 70.) && !p.contains(5., 70.));
        let fit = Item { bounds: Bounds::Inner, bw: 100., bh: 100., ..Default::default() }.place((200., 100.));
        assert_eq!((fit.hw, fit.hh, fit.cy), (50., 25., 50.));
    }

    #[test]
    fn every_scene_has_its_vertical() {
        let mut p = Project::default();
        p.stand_up();
        assert!(p.verticals.is_empty() && p.editing() == 1);
        (p.settings.vertical.on, p.upright) = (true, true);
        p.scenes.push(Scene { id: 50, name: "B".into(), ..Default::default() });
        p.stand_up();
        let v = p.vertical(1).unwrap();
        assert!(p.editing() == v && p.canvas(v) == (1080, 1920) && p.canvas(1) == (1920, 1080));
        let size = (1920., 1080.);
        let at = p.scene(v).unwrap().items[0].place(size);
        assert_eq!((at.cx, at.cy.round(), at.hw), (540., 960., 540.));
        assert!(p.visible_sources(v).len() == 1 && !p.would_loop(v, 1));
        let before = p.clone();
        p.stand_up();
        assert!(p == before);
        p.remove_scene(1);
        p.stand_up();
        assert!(p.verticals.len() == 1 && p.vertical(50).is_some() && !p.sources.iter().any(|s| s.kind == Kind::Scene { scene: 1 }));
    }

    #[test]
    fn nested_scenes_never_loop() {
        let mut p = Project::default();
        p.scenes.push(Scene { id: 50, name: "B".into(), ..Default::default() });
        p.sources.push(Source::new(51, "A adentro", Kind::Scene { scene: 1 }));
        p.scenes[1].items.push(Item { source: 51, ..Default::default() });
        assert!(p.would_loop(1, 50) && p.would_loop(1, 1) && !p.would_loop(50, 1));
        p.remove_scene(1);
        assert!(p.scenes[0].items.is_empty() && p.program == 50);
    }
}
