//! El motor: a cada cuadro trae las fuentes, aplica filtros, arma las escenas, hace la transición y manda a las salidas.
use crate::audio::STINGER;
use crate::browser::Page;
use crate::capture::{self, Capture};
use crate::game::{Game, Hook};
use crate::filters::{FxState, load_image};
use crate::gpu::{FULL, Gpu, Nv12, RGBA, Srv, Tex, region};
use crate::model::*;
use crate::output::Frame;
use crate::text::Painter;
use crate::video::Video;
use crate::{Shared, nvenc, safe, win};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, Result};

/// Una cámara que no se ve en ninguna escena se apaga después de esto: ocultarla y volver a mostrarla no la reinicia.
/// Las páginas web, igual: cada una son unos 100 MB.
const CAMERA_REST: Duration = Duration::from_secs(30);

/// Una ventana o pantalla que no se ve se deja de capturar después de esto. Windows muestra más lento un juego mientras alguien lo
/// captura, aunque nadie mire la captura.
const CAPTURE_REST: Duration = Duration::from_secs(2);

enum Imp {
    None,
    Capture(Box<Capture>),
    /// La ventana del juego, el gancho entrando en otro hilo, y la captura. Si no se pudo, espera a que el juego se abra de nuevo.
    Game(isize, Option<Receiver<std::result::Result<Hook, String>>>, Option<Game>),
    /// La que se muestra, y la próxima abriéndose en otro hilo.
    Video(Option<Video>, Option<Receiver<std::result::Result<Video, String>>>),
    Browser(Page, Option<Box<Capture>>),
    Still,
    Slides { order: Vec<usize>, at: usize, next: Instant },
    Text { shown: String, modified: Option<SystemTime> },
}

/// Una fuente andando.
struct Live {
    kind: Kind,
    imp: Imp,
    raw: Option<Tex>,
    /// Lo mismo, ya con los filtros.
    out: Option<Tex>,
    fx: HashMap<Id, FxState>,
    tone: Option<Tex>,
    visible: bool,
    /// Se la ve al aire o en la vista previa.
    used: bool,
    /// Tiene que estar lista aunque no se la vea: en vivo, el cambio de escena no espera a que cargue una página.
    ready: bool,
    /// Llegó imagen nueva desde que se le pasaron los filtros.
    fresh: bool,
    /// La última vez que se la vio.
    last_used: Instant,
    retry: Instant,
    /// No hace falta la imagen del juego: ni se lo engancha.
    rest: bool,
    /// Se lo soltó por eso.
    resting: bool,
    /// Veces seguidas que se cayó.
    falls: u32,
}

impl Live {
    fn new(kind: Kind) -> Live {
        Live { kind, imp: Imp::None, raw: None, out: None, fx: HashMap::new(), tone: None, visible: false, used: false, ready: false, fresh: true, last_used: Instant::now(), retry: Instant::now(), rest: false, resting: false, falls: 0 }
    }

    fn open(&mut self, gpu: &Gpu) {
        self.retry = Instant::now() + Duration::from_secs(1);
        let fail = |e: &dyn std::fmt::Display| crate::log_once(&e.to_string());
        match &self.kind {
            Kind::Display { monitor, cursor } if self.used => {
                let screens = win::screens();
                let Some(s) = screens.iter().find(|s| s.id == *monitor).or(screens.first()) else { return };
                match capture::screen_item(s.handle).and_then(|i| Capture::new(gpu, i, *cursor, Some(s.handle), None)) {
                    Ok(c) => self.imp = Imp::Capture(Box::new(c)),
                    Err(e) => fail(&format!("Captura de pantalla: {e}")),
                }
            }
            Kind::Window { title, exe, cursor, client } if self.used => {
                let Some(h) = win::find_window(title, exe) else { return };
                match capture::window_item(h).and_then(|i| Capture::new(gpu, i, *cursor, None, Some((h, *client)))) {
                    Ok(c) => self.imp = Imp::Capture(Box::new(c)),
                    Err(e) => fail(&format!("Captura de ventana: {e}")),
                }
            }
            // recién cuando se la ve: no se entra a un juego por una fuente olvidada en otra escena
            Kind::Game { title, exe } if self.used && !safe::mode() => {
                let Some(h) = win::find_window(title, exe) else { return };
                let h = h.0 as isize;
                // recién abierto todavía no se sabía de qué ventana es: si ya se está jugando, tampoco se entra
                self.resting = self.rest || !self.ready && win::in_front(h);
                self.imp = Imp::Game(h, (!self.resting).then(|| spawn(move || Hook::attach(h))), None);
            }
            Kind::Camera { device, width, height, fps, deinterlace } if !device.is_empty() => {
                let (d, mode, di) = (device.clone(), (*width, *height, *fps), *deinterlace);
                self.imp = Imp::Video(None, Some(spawn(move || Video::camera(&d, mode, di))));
            }
            Kind::Media { path, looped, deinterlace, hw, speed, .. } if !path.is_empty() => {
                let (p, l, d, h, s) = (path.clone(), *looped, *deinterlace, *hw, *speed);
                self.imp = Imp::Video(None, Some(spawn(move || Video::file(&p, l, d, h, s))));
            }
            Kind::Image { path } if path.to_lowercase().ends_with(".gif") => {
                let p = path.clone();
                self.imp = Imp::Video(None, Some(spawn(move || Video::file(&p, true, false, false, 1.))));
            }
            Kind::Image { path } if !path.is_empty() => {
                match load_image(gpu, path) {
                    Ok(t) => self.raw = Some(t),
                    Err(e) => fail(&e),
                }
                self.imp = Imp::Still;
            }
            Kind::Slideshow { paths, random, .. } if !paths.is_empty() => {
                let mut order: Vec<usize> = (0..paths.len()).collect();
                if *random {
                    let mut seed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as usize);
                    for i in (1..order.len()).rev() {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        order.swap(i, (seed >> 33) % (i + 1));
                    }
                }
                self.imp = Imp::Slides { at: order.len() - 1, order, next: Instant::now() };
            }
            Kind::Color { color: [r, g, b, a], w, h } => {
                let a1 = *a as f32 / 255.;
                if let Ok(t) = gpu.texture(*w, *h, RGBA, None) {
                    gpu.clear(&t, [*r as f32 / 255. * a1, *g as f32 / 255. * a1, *b as f32 / 255. * a1, a1]);
                    self.raw = Some(t);
                }
                self.imp = Imp::Still;
            }
            Kind::Text(_) => self.imp = Imp::Text { shown: "\0".into(), modified: None },
            Kind::Browser { .. } if (self.used || self.ready) && !safe::mode() => self.imp = Imp::Browser(Page::open(&self.kind), None),
            _ => {}
        }
    }

    /// Al volver a verse: los videos empiezan de nuevo y las páginas se recargan, si así se pidió.
    fn activate(&mut self) {
        match (&self.kind, &mut self.imp) {
            (Kind::Media { restart: true, .. }, Imp::Video(v, next)) if v.is_some() && next.is_none() => self.restart(),
            (Kind::Browser { reload: true, .. }, Imp::Browser(p, _)) => p.reload(),
            _ => {}
        }
    }

    fn restart(&mut self) {
        match &self.imp {
            Imp::Browser(p, _) => p.reload(),
            _ => (self.imp, self.raw, self.retry) = (Imp::None, None, Instant::now()),
        }
    }

    /// Toma nota de cómo le fue en este cuadro. Devuelve si se cayó: queda como nueva, y espera antes de abrirse.
    fn settle(&mut self, name: &str, r: Option<Result<()>>) -> bool {
        match r {
            Some(Ok(())) if self.falls > 0 && self.retry.elapsed() > Duration::from_secs(60) => self.falls = 0,
            Some(Ok(())) => {}
            Some(Err(e)) => crate::log_once(&format!("{name}: {e}")),
            None => {
                let wait = Duration::from_secs(1 << self.falls.min(6));
                crate::log(&format!("La fuente «{name}» se cayó: se abre de nuevo en {} s.", wait.as_secs()));
                *self = Live { falls: self.falls + 1, visible: self.visible, retry: Instant::now() + wait, ..Live::new(self.kind.clone()) };
                return true;
            }
        }
        false
    }

    fn tick(&mut self, gpu: &Gpu, painter: &Painter, id: Id, sh: &Shared) -> Result<()> {
        if matches!(self.imp, Imp::None) && Instant::now() >= self.retry {
            self.open(gpu);
        }
        if self.used {
            self.last_used = Instant::now();
        }
        match &mut self.imp {
            Imp::Capture(_) if self.last_used.elapsed() > CAPTURE_REST => (self.imp, self.raw, self.out, self.retry) = (Imp::None, None, None, Instant::now()),
            Imp::Capture(c) => {
                let white = c.white;
                c.pace(sh.project().settings.fps);
                self.fresh |= c.poll(gpu)?;
                self.raw = c.tex.clone();
                let open = c.still_open();
                self.fresh |= c.white != white;
                if !open {
                    (self.imp, self.raw) = (Imp::None, None); // se busca de nuevo hasta que vuelva
                }
            }
            Imp::Game(window, opening, game) => {
                let error = |e| sh.send(crate::Cmd::Error(e));
                if let Some(Ok(r)) = opening.as_ref().map(|o| o.try_recv()) {
                    *opening = None;
                    match r {
                        Ok(h) => *game = Some(Game::new(h, *window)),
                        Err(e) => error(e), // no se arregla insistiendo, y con un anticheat es peor
                    }
                }
                // mientras no hace falta se lo suelta del todo: puede quererlo otro programa. Queda la última imagen
                if self.rest {
                    (self.resting, *game) = (true, None);
                } else if std::mem::take(&mut self.resting) && opening.is_none() {
                    let h = *window;
                    *opening = Some(spawn(move || Hook::attach(h)));
                }
                if let Some(g) = game {
                    match g.poll(gpu) {
                        Ok(new) => self.fresh |= new,
                        Err(e) => error(e),
                    }
                    self.raw = g.tex.clone().or(self.raw.take()); // la de antes, hasta que llegue otra
                }
                if !win::is_open(*window) || game.as_ref().is_some_and(|g| !g.still_open()) {
                    (self.imp, self.raw) = (Imp::None, None);
                }
            }
            Imp::Video(current, next) => {
                if let Some(Ok(r)) = next.as_ref().map(|n| n.try_recv()) {
                    *next = None;
                    match r {
                        Ok(v) => {
                            sh.feeds.lock().insert(id, v.feed.clone());
                            *current = Some(v);
                        }
                        Err(e) => crate::log_once(&e),
                    }
                }
                let Some(v) = current else {
                    // no abrió (la cámara ocupada, la URL caída): se prueba de nuevo
                    if next.is_none() && Instant::now() >= self.retry + Duration::from_secs(4) {
                        self.imp = Imp::None;
                    }
                    return Ok(());
                };
                self.fresh |= v.poll(gpu)?;
                self.raw = v.tex.clone();
                if v.finished() {
                    // una cámara desenchufada vuelve sola; un video que terminó deja de verse
                    if matches!(self.kind, Kind::Camera { .. }) || matches!(&self.kind, Kind::Media { looped: true, .. }) {
                        (self.imp, self.retry) = (Imp::None, Instant::now() + Duration::from_secs(2));
                    }
                    self.raw = None;
                }
            }
            Imp::Browser(..) if !self.ready && self.last_used.elapsed() > CAMERA_REST => (self.imp, self.raw, self.out, self.retry) = (Imp::None, None, None, Instant::now()),
            Imp::Browser(page, cap) => {
                // también llega otro si el navegador se cayó y hubo que abrir la página de nuevo
                let item = page.item.lock().take();
                if let Some(item) = item {
                    page.shown = true;
                    *cap = Some(Box::new(Capture::new(gpu, item, false, None, None)?));
                }
                if let Some(c) = cap {
                    c.pace(sh.project().settings.fps);
                    self.fresh |= c.poll(gpu)?;
                    self.raw = c.tex.clone();
                }
            }
            Imp::Slides { order, at, next } => {
                let Kind::Slideshow { paths, seconds, .. } = &self.kind else { return Ok(()) };
                if Instant::now() >= *next {
                    *at = (*at + 1) % order.len();
                    *next = Instant::now() + Duration::from_secs_f32(seconds.max(0.2));
                    match load_image(gpu, &paths[order[*at]]) {
                        Ok(t) => self.raw = Some(t),
                        Err(e) => crate::log_once(&e),
                    }
                }
            }
            Imp::Text { shown, modified } => {
                let Kind::Text(t) = &self.kind else { return Ok(()) };
                if t.file.is_empty() {
                    if *shown != t.text {
                        shown.clone_from(&t.text);
                        self.raw = Some(painter.draw(gpu, t, shown)?);
                    }
                } else {
                    let now = std::fs::metadata(&t.file).and_then(|m| m.modified()).ok();
                    if now != *modified || shown == "\0" {
                        *modified = now;
                        let bytes = std::fs::read(&t.file).unwrap_or_default();
                        *shown = String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').to_string();
                        self.raw = Some(painter.draw(gpu, t, shown)?);
                    }
                }
            }
            Imp::Still | Imp::None => {}
        }
        Ok(())
    }

    /// Pasa la imagen por los filtros de la fuente.
    fn filter(&mut self, gpu: &Gpu, s: &Source, dt: f32, fps: u32) -> Result<()> {
        let Some(raw) = self.raw.clone() else {
            self.out = None;
            return Ok(());
        };
        let white = match &self.imp {
            Imp::Capture(c) => c.white,
            Imp::Game(h, _, Some(g)) if g.hdr => Some(win::screen_of(windows::Win32::Foundation::HWND(*h as _)).and_then(win::hdr_white).unwrap_or(240.)),
            _ => None,
        };
        let raw = if let Some(w) = white { self.tonemap(gpu, &raw, &s.fx, w)? } else { raw };
        self.out = Some(chain(gpu, &s.fx, &mut self.fx, raw, dt, fps)?);
        Ok(())
    }

    /// De HDR a color común. Sin el filtro, lo que no es HDR queda idéntico y solo se baja lo que brilla más que el blanco.
    fn tonemap(&mut self, gpu: &Gpu, raw: &Tex, fx: &[VideoFilter], white: f32) -> Result<Tex> {
        let chosen = fx.iter().filter(|f| f.enabled).find_map(|f| match f.fx {
            VideoFx::HdrTonemap { kind, sdr_white, hdr_max } => Some([kind as u32 as f32, sdr_white, hdr_max, 0.]),
            _ => None,
        });
        if self.tone.as_ref().is_none_or(|t| (t.w, t.h) != (raw.w, raw.h)) {
            self.tone = Some(gpu.texture(raw.w, raw.h, RGBA, None)?);
        }
        let t = self.tone.clone().unwrap();
        gpu.draw(&t, "ps_tonemap", &[Some(raw.srv.clone())], &[chosen.unwrap_or([2., white, 0., 0.])], &FULL, None);
        Ok(t)
    }
}

fn chain(gpu: &Gpu, fx: &[VideoFilter], states: &mut HashMap<Id, FxState>, mut tex: Tex, dt: f32, fps: u32) -> Result<Tex> {
    states.retain(|id, _| fx.iter().any(|f| f.id == *id && f.enabled));
    for f in fx.iter().filter(|f| f.enabled) {
        tex = states.entry(f.id).or_default().apply(gpu, &f.fx, &tex, dt, fps)?;
    }
    Ok(tex)
}

fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (tx, rx) = channel();
    std::thread::spawn(move || tx.send(f()));
    rx
}

#[derive(Default)]
struct Canvas {
    target: Option<Tex>,
    out: Option<Tex>,
    fx: HashMap<Id, FxState>,
    frame: u64,
}

struct Change {
    from: Id,
    how: Transition,
    start: Instant,
    stinger: Option<StingerState>,
    wipe: Option<Srv>,
}

struct StingerState {
    opening: Option<Receiver<std::result::Result<Video, String>>>,
    video: Option<Video>,
    /// Desde el primer cuadro del video.
    since: Option<Instant>,
}

/// Un cuadro en camino a las salidas: se lee un par de cuadros después, cuando la placa ya terminó.
struct Slot {
    y: ID3D11Texture2D,
    uv: ID3D11Texture2D,
    times: u32,
}

#[derive(Default)]
struct Encode {
    /// Cuadros ya entregados, para usar de nuevo su memoria.
    spare: Vec<Arc<Vec<u8>>>,
    size: (u32, u32),
    scaled: Option<Tex>,
    planes: Option<(Tex, Tex)>,
    slots: Vec<Slot>,
    next: usize,
    /// Cuadros que se quedan en la placa. Se usan de nuevo cuando ningún codificador los tiene.
    pool: Vec<Arc<Nv12>>,
}

pub struct Engine {
    pub gpu: Gpu,
    painter: Painter,
    live: HashMap<Id, Live>,
    /// Cada cámara una sola vez, aunque la usen varias fuentes, y cuándo se vio por última vez en alguna escena.
    /// shortcut: solo se comparte si coinciden también la resolución y los cuadros; si hace falta, comparar solo el dispositivo.
    cameras: Vec<(Live, Instant)>,
    scenes: HashMap<Id, Canvas>,
    frame: u64,
    /// Los cuadros por segundo de ahora: sin salidas son menos que los del proyecto.
    fps: u32,
    /// Nadie mira y no sale nada: no se dibuja, y se sueltan las ventanas, las pantallas y, al rato, las cámaras.
    asleep: bool,
    /// Hay algo saliendo.
    out: bool,
    /// El proyecto es el mismo del cuadro anterior.
    same: bool,
    /// Cambió algo desde `last`.
    dirty: bool,
    /// Lo último que se dibujó: si no cambió nada, sirve de nuevo.
    last: Option<(Tex, Option<Tex>)>,
    /// Se dibujó algo que todavía no pasó a la ventana.
    unseen: bool,
    current: Id,
    change: Option<Change>,
    mixed: Option<Tex>,
    /// La del programa y la del lienzo vertical.
    encode: [Encode; 2],
    /// El lienzo vertical: lo que sale, y lo que se está editando.
    tall: Option<Tex>,
    tall_view: Option<Tex>,
    tall_mixed: Option<Tex>,
    views: [Option<Tex>; 3],
}

impl Engine {
    pub fn new() -> Result<Engine> {
        let gpu = Gpu::new()?;
        nvenc::HERE.store(gpu.nvidia(), Relaxed);
        Ok(Engine {
            gpu,
            painter: Painter::default(),
            live: HashMap::new(),
            cameras: vec![],
            scenes: HashMap::new(),
            frame: 0,
            fps: 60,
            asleep: false,
            out: false,
            same: false,
            dirty: true,
            last: None,
            unseen: true,
            current: 0,
            change: None,
            mixed: None,
            encode: Default::default(),
            tall: None,
            tall_view: None,
            tall_mixed: None,
            views: [None, None, None],
        })
    }

    /// Dibuja un cuadro. Devuelve el programa y, con modo estudio, la vista previa.
    pub fn render(&mut self, sh: &Shared, p: &Project, dt: f32) -> Result<(Tex, Option<Tex>)> {
        self.frame += 1;
        let restart: Vec<Id> = sh.restart.lock().drain(..).collect();
        self.live.retain(|id, l| {
            let same = p.source(*id).is_some_and(|s| s.kind == l.kind);
            if !same {
                sh.feeds.lock().remove(id);
            }
            same
        });
        self.scenes.retain(|id, _| p.scene(*id).is_some());

        if self.current != p.program {
            if sh.cut.swap(false, Relaxed) || self.asleep {
                (self.current, self.change) = (p.program, None);
            } else {
                self.start_change(p);
            }
        }
        // el vertical se dibuja solo si sale o si alguien lo edita
        let tall = p.settings.vertical.on && (p.upright || sh.outputs.lock().vertical.is_some());
        let sources = |scene: Id| -> Vec<Id> {
            let up = p.vertical(scene).filter(|_| tall);
            p.visible_sources(scene).into_iter().chain(up.into_iter().flat_map(|v| p.visible_sources(v))).collect()
        };
        let mut used = sources(p.program);
        let on_air = used.len();
        if p.studio {
            used.extend(sources(p.preview));
        }
        if let Some(c) = &self.change {
            used.extend(sources(c.from));
        }
        self.cameras(sh, p);
        for s in p.sources.iter().filter(|s| s.kind.has_video() && !matches!(s.kind, Kind::Scene { .. })) {
            let l = self.live.entry(s.id).or_insert_with(|| Live::new(s.kind.clone()));
            let is_camera = matches!(s.kind, Kind::Camera { .. });
            let camera = self.cameras.iter_mut().map(|c| &mut c.0).find(|c| is_camera && c.kind == s.kind);
            let shared = camera.as_ref().and_then(|c| c.raw.clone());
            let news = camera.as_ref().is_some_and(|c| c.fresh);
            let before = l.raw.clone();
            if restart.contains(&s.id) {
                camera.unwrap_or(&mut *l).restart();
            }
            let visible = used[..on_air].contains(&s.id);
            if visible && !l.visible {
                l.activate();
            }
            l.visible = visible;
            l.used = used.contains(&s.id) && !(self.asleep && matches!(s.kind, Kind::Window { .. } | Kind::Display { .. }));
            l.ready = self.out;
            // antes de estar lista, la orden se perdería
            if let Imp::Browser(page, Some(_)) = &mut l.imp {
                page.show(!self.asleep);
            }
            // sin nada saliendo, mientras se juega no se le pide ni un cuadro al juego
            l.rest = !self.out && (self.asleep || !l.used || matches!(l.imp, Imp::Game(window, ..) if win::in_front(window)));
            // cada fuente por separado: si una falla, las demás se siguen viendo
            let r = safe::catch(|| {
                if is_camera { (l.raw, l.fresh) = (shared, l.fresh || news) } else { l.tick(&self.gpu, &self.painter, s.id, sh)? }
                l.fresh |= l.raw.as_ref().map(|t| t.tex.as_raw()) != before.as_ref().map(|t| t.tex.as_raw());
                if l.used && !self.asleep && (l.fresh || !self.same || s.fx.iter().any(|f| f.enabled && f.fx.moves())) {
                    self.dirty = true;
                    l.filter(&self.gpu, s, dt, self.fps)?;
                    l.fresh = false;
                }
                Ok(())
            });
            if l.settle(&s.name, r) {
                self.dirty = true;
                sh.feeds.lock().remove(&s.id);
            }
        }

        for (l, _) in &mut self.cameras {
            l.fresh = false; // ya la tienen las que la usan
        }
        self.dirty |= !self.same || self.change.is_some() || p.scenes.iter().flat_map(|s| &s.fx).any(|f| f.enabled && f.fx.moves());
        self.dirty |= tall && self.tall.is_none();
        let (program, preview) = match &self.last {
            Some(last) if self.asleep || !self.dirty => last.clone(),
            _ => {
                let to = self.scene(p, p.program, dt)?;
                let up = match p.vertical(p.program).filter(|_| tall) {
                    Some(v) => Some(self.scene(p, v, dt)?),
                    None => None,
                };
                let (program, up) = self.transition(sh, p, to, up, dt)?;
                self.tall_view = match p.vertical(p.preview).filter(|_| p.tall() && p.studio) {
                    Some(v) => Some(self.scene(p, v, dt)?),
                    None => up.clone(),
                };
                self.tall = up;
                let preview = if p.studio { Some(self.scene(p, p.preview, dt)?) } else { None };
                (self.dirty, self.unseen) = (false, true);
                self.last = Some((program.clone(), preview.clone()));
                (program, preview)
            }
        };

        let mut sizes = sh.sizes.lock();
        sizes.retain(|id, _| p.source(*id).is_some()); // lo que está en pausa sigue ocupando su lugar
        sizes.extend(self.live.iter().filter_map(|(id, l)| Some((*id, l.out.as_ref().or(l.raw.as_ref())?.size()))));
        for s in &p.sources {
            if matches!(s.kind, Kind::Scene { .. }) {
                sizes.insert(s.id, (p.settings.width as f32, p.settings.height as f32));
            }
        }
        Ok((program, preview))
    }

    /// Abre las cámaras visibles en alguna escena, aunque no esté al aire: tardan, y el cambio de escena las espera listas.
    fn cameras(&mut self, sh: &Shared, p: &Project) {
        let shown: Vec<Id> = if self.asleep { vec![] } else { p.all_scenes().flat_map(|s| p.visible_sources(s.id)).collect() };
        for s in p.sources.iter().filter(|s| matches!(s.kind, Kind::Camera { .. }) && shown.contains(&s.id)) {
            match self.cameras.iter_mut().find(|(l, _)| l.kind == s.kind) {
                Some((_, seen)) => *seen = Instant::now(),
                None => self.cameras.push((Live::new(s.kind.clone()), Instant::now())),
            }
        }
        // si le cambiaron la resolución, la anterior se cierra ya: ocupa el dispositivo
        self.cameras.retain(|(l, seen)| seen.elapsed() < CAMERA_REST && p.sources.iter().any(|s| s.kind == l.kind));
        for (l, _) in &mut self.cameras {
            let Kind::Camera { device, .. } = l.kind.clone() else { continue };
            // el 0 no es de ninguna fuente: las cámaras no traen audio
            let r = safe::catch(|| l.tick(&self.gpu, &self.painter, 0, sh));
            l.settle(&device, r);
        }
    }

    fn scene(&mut self, p: &Project, id: Id, dt: f32) -> Result<Tex> {
        let (w, h) = p.canvas(id);
        let mut canvas = self.scenes.remove(&id).unwrap_or_default();
        if canvas.target.as_ref().is_none_or(|t| (t.w, t.h) != (w, h)) {
            canvas.target = Some(self.gpu.texture(w, h, RGBA, None)?);
            canvas.out = None;
        }
        let target = canvas.target.clone().unwrap();
        // la misma escena puede hacer falta dos veces por cuadro: se dibuja una
        if canvas.frame != self.frame || canvas.out.is_none() {
            canvas.frame = self.frame;
            let empty = Scene::default();
            let scene = p.scene(id).unwrap_or(&empty);
            let mut layers = vec![];
            for it in scene.items.iter().rev().filter(|i| i.visible) {
                let tex = match p.source(it.source).map(|s| &s.kind) {
                    // would_loop impide los ciclos al agregar; si igual hubiera uno, la escena que falta sale vacía
                    Some(Kind::Scene { scene }) if *scene != id && p.scene(*scene).is_some() => Some(self.scene(p, *scene, dt)?),
                    _ => self.live.get(&it.source).and_then(|l| l.out.clone()),
                };
                layers.extend(tex.map(|t| (it, t)));
            }
            self.gpu.clear(&target, [0.; 4]);
            for (it, tex) in layers {
                let pl = it.place(tex.size());
                let uv = region(pl.uv);
                let mut quad = [[0f32; 4]; 4];
                for (q, (c, u)) in quad.iter_mut().zip(pl.corners().iter().zip(uv)) {
                    *q = [c[0] / w as f32 * 2. - 1., 1. - c[1] / h as f32 * 2., u[2], u[3]];
                }
                self.gpu.draw(&target, "ps_scale", &[Some(tex.srv)], &[[it.scaling as u32 as f32, 0., 0., 0.]], &quad, Some(it.blend));
            }
            canvas.out = Some(chain(&self.gpu, &scene.fx, &mut canvas.fx, target, dt, self.fps)?);
        }
        let out = canvas.out.clone().unwrap();
        self.scenes.insert(id, canvas);
        Ok(out)
    }

    fn start_change(&mut self, p: &Project) {
        let from = std::mem::replace(&mut self.current, p.program);
        self.change = None;
        let how = p.scene(p.program).and_then(|s| s.transition.clone()).unwrap_or_else(|| p.transition.clone());
        if p.scene(from).is_none() || how.kind == TransitionKind::Cut {
            return;
        }
        let stinger = match &how.kind {
            TransitionKind::Stinger { path, .. } if !path.is_empty() => {
                let path = path.clone();
                Some(StingerState { opening: Some(spawn(move || Video::file(&path, false, false, false, 1.))), video: None, since: None })
            }
            TransitionKind::Stinger { .. } => return, // sin video elegido: corte
            _ => None,
        };
        let wipe = match &how.kind {
            TransitionKind::LumaWipe { image, .. } if !image.is_empty() => load_image(&self.gpu, image).ok().map(|t| t.srv),
            _ => None,
        };
        self.change = Some(Change { from, how, start: Instant::now(), stinger, wipe });
    }

    /// `up`: lo mismo en el lienzo vertical, que cambia a la vez.
    fn transition(&mut self, sh: &Shared, p: &Project, to: Tex, up: Option<Tex>, dt: f32) -> Result<(Tex, Option<Tex>)> {
        let Some(mut c) = self.change.take() else { return Ok((to, up)) };
        let t = c.start.elapsed().as_secs_f32() * 1000. / c.how.ms.max(1) as f32;
        let done = match &mut c.stinger {
            None => t >= 1.,
            Some(s) => {
                if let Some(Ok(r)) = s.opening.as_ref().map(|o| o.try_recv()) {
                    s.opening = None;
                    s.video = r.inspect_err(|e| crate::log_once(e)).ok();
                    if let Some(v) = &s.video {
                        sh.feeds.lock().insert(STINGER, v.feed.clone());
                    }
                }
                if let Some(v) = &mut s.video
                    && v.poll(&self.gpu)?
                {
                    s.since.get_or_insert_with(Instant::now);
                }
                s.opening.is_none() && s.video.as_ref().is_none_or(|v| v.finished())
            }
        };
        if done {
            sh.feeds.lock().remove(&STINGER);
            return Ok((to, up));
        }
        let from = self.scene(p, c.from, dt)?;
        if self.mixed.as_ref().is_none_or(|m| (m.w, m.h) != (to.w, to.h)) {
            self.mixed = Some(self.gpu.texture(to.w, to.h, RGBA, None)?);
        }
        let out = self.mixed.clone().unwrap();
        let mut inputs = [Some(from.srv), Some(to.srv), None];
        let dir = |d: &Direction| match d {
            Direction::Left => [-1., 0.],
            Direction::Right => [1., 0.],
            Direction::Up => [0., -1.],
            Direction::Down => [0., 1.],
        };
        let smooth = t * t * (3. - 2. * t); // arranca y frena suave
        let (ps, mut p0, p1) = match &c.how.kind {
            TransitionKind::Cut | TransitionKind::Fade => ("ps_fade", [t, 0., 0., 0.], [0.; 4]),
            TransitionKind::Swipe { dir: d, swipe_in } => ("ps_swipe", [smooth, dir(d)[0], dir(d)[1], *swipe_in as u32 as f32], [0.; 4]),
            TransitionKind::Slide { dir: d } => ("ps_slide", [smooth, dir(d)[0], dir(d)[1], 0.], [0.; 4]),
            TransitionKind::FadeColor { color: [r, g, b], peak } => {
                ("ps_fadecolor", [t, peak.clamp(0.01, 0.99), 0., 0.], [*r as f32 / 255., *g as f32 / 255., *b as f32 / 255., 1.])
            }
            TransitionKind::LumaWipe { wipe, invert, softness, .. } => {
                let kind = if c.wipe.is_some() { -1. } else { *wipe as u32 as f32 };
                inputs[2] = c.wipe.clone();
                ("ps_wipe", [t, *softness, kind, *invert as u32 as f32], [0.; 4])
            }
            TransitionKind::Stinger { point_ms, matte, invert_matte, .. } => {
                let s = c.stinger.as_ref().unwrap();
                inputs[2] = s.video.as_ref().and_then(|v| v.tex.as_ref()).map(|t| t.srv.clone());
                let passed = s.since.is_some_and(|s| s.elapsed() >= Duration::from_millis(*point_ms as u64));
                ("ps_stinger", [passed as u32 as f32, *matte as u32 as f32, *invert_matte as u32 as f32, inputs[2].is_some() as u32 as f32], [0.; 4])
            }
        };
        self.gpu.draw(&out, ps, &inputs, &[p0, p1], &FULL, None);
        let up = match (up, p.vertical(c.from)) {
            (Some(to), Some(from)) => {
                let from = self.scene(p, from, dt)?;
                if self.tall_mixed.as_ref().is_none_or(|m| (m.w, m.h) != (to.w, to.h)) {
                    self.tall_mixed = Some(self.gpu.texture(to.w, to.h, RGBA, None)?);
                }
                let out = self.tall_mixed.clone().unwrap();
                (inputs[0], inputs[1]) = (Some(from.srv), Some(to.srv));
                if c.stinger.is_some() {
                    // shortcut: el video del stinger es horizontal y se vería aplastado: acá se corta en su punto. Si hace falta, un video vertical aparte
                    (inputs[2], p0[3]) = (None, 0.);
                }
                self.gpu.draw(&out, ps, &inputs, &[p0, p1], &FULL, None);
                Some(out)
            }
            (up, _) => up,
        };
        self.change = Some(c);
        Ok((out, up))
    }

    /// Pasa el programa a NV12 y lo entrega a las salidas: en la placa, el de ahora; por memoria, el de hace tres vueltas.
    fn send(&mut self, sh: &Shared, s: &Settings, program: &Tex, times: u32, up: bool) -> Result<()> {
        let (on_gpu, in_memory) = sh.outputs.lock().wants(up);
        if !on_gpu && !in_memory {
            self.encode[up as usize] = Encode::default();
            return Ok(());
        }
        let g = &self.gpu;
        let (w, h) = (s.out_width, s.out_height);
        let e = &mut self.encode[up as usize];
        if e.size != (w, h) {
            *e = Encode { size: (w, h), ..Default::default() };
            if (program.w, program.h) != (w, h) {
                e.scaled = Some(g.texture(w, h, RGBA, None)?);
            }
        }
        let src = match &e.scaled {
            Some(t) => {
                g.draw(t, "ps_scale", &[Some(program.srv.clone())], &[[s.scaling as u32 as f32, 0., 0., 0.]], &FULL, None);
                t
            }
            None => program,
        };
        if on_gpu {
            let i = match e.pool.iter().position(|t| Arc::strong_count(t) == 1) {
                Some(i) => i,
                None => {
                    e.pool.push(Arc::new(g.nv12(w, h)?));
                    e.pool.len() - 1
                }
            };
            let (t, inputs) = (e.pool[i].clone(), [Some(src.srv.clone())]);
            g.draw_to(&t.planes[0], [0., 0., w as f32, h as f32], "ps_y", &inputs, &[], &FULL, None);
            g.draw_to(&t.planes[1], [0., 0., (w / 2) as f32, (h / 2) as f32], "ps_uv", &inputs, &[], &FULL, None);
            sh.outputs.lock().video(&Frame::Gpu(t), times, up);
        }
        if !in_memory {
            (e.planes, e.next) = (None, 0);
            e.slots.clear();
            return Ok(());
        }
        if e.planes.is_none() {
            e.planes = Some((g.texture(w, h, DXGI_FORMAT_R8_UNORM, None)?, g.texture(w / 2, h / 2, DXGI_FORMAT_R8G8_UNORM, None)?));
        }
        let (y, uv) = e.planes.as_ref().unwrap();
        g.draw(y, "ps_y", &[Some(src.srv.clone())], &[], &FULL, None);
        g.draw(uv, "ps_uv", &[Some(src.srv.clone())], &[], &FULL, None);
        let full = e.slots.len() == 3;
        if full {
            let slot = &e.slots[e.next];
            let free = e.spare.iter().position(|f| Arc::strong_count(f) == 1);
            let mut f = free.map_or_else(Default::default, |i| e.spare.swap_remove(i));
            let px = Arc::make_mut(&mut f);
            px.clear();
            px.reserve_exact((w * h * 3 / 2) as usize);
            g.read(&slot.y, w as usize, h as usize, px)?;
            g.read(&slot.uv, w as usize, h as usize / 2, px)?;
            sh.outputs.lock().video(&Frame::Memory(f.clone()), slot.times, up);
            if e.spare.len() < 4 {
                e.spare.push(f);
            }
        } else {
            let slot = Slot { y: g.staging(w, h, DXGI_FORMAT_R8_UNORM)?, uv: g.staging(w / 2, h / 2, DXGI_FORMAT_R8G8_UNORM)?, times };
            e.slots.push(slot);
            e.next = e.slots.len() - 1;
        }
        let slot = &mut e.slots[e.next];
        slot.times = times;
        unsafe {
            g.ctx.CopyResource(&slot.y, &y.tex);
            g.ctx.CopyResource(&slot.uv, &uv.tex);
        }
        e.next = (e.next + 1) % 3;
        Ok(())
    }

    /// Copia lo que se ve a las texturas que lee la interfaz.
    fn publish(&mut self, sh: &Shared, program: &Tex, preview: Option<&Tex>) -> Result<()> {
        let tall = self.tall_view.clone();
        for (i, t) in [Some(program), preview, tall.as_ref()].into_iter().enumerate() {
            let Some(t) = t else { continue };
            if self.views[i].as_ref().is_none_or(|v| (v.w, v.h) != (t.w, t.h)) {
                let (v, handle) = self.gpu.shared(t.w, t.h)?;
                self.views[i] = Some(v);
                sh.views.lock()[i] = handle;
            }
            self.gpu.draw(self.views[i].as_ref().unwrap(), "ps_copy", &[Some(t.srv.clone())], &[], &FULL, None);
        }
        unsafe { self.gpu.ctx.Flush() };
        Ok(())
    }

    /// Si ya llegó la imagen de todo lo que se ve.
    fn ready(&self) -> bool {
        self.live.values().all(|l| !l.used || l.raw.is_some())
    }

    pub fn screenshot(&self, t: &Tex, path: PathBuf) -> Result<()> {
        let mut px = self.gpu.download(t)?;
        px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        let (w, h) = (t.w, t.h);
        std::thread::spawn(move || {
            let _ = path.parent().map(std::fs::create_dir_all);
            // con otro nombre hasta que esté entera: hay quien la espera para leerla
            let part = path.with_extension("parte");
            let format = image::ImageFormat::from_path(&path).unwrap_or(image::ImageFormat::Png);
            let saved = image::save_buffer_with_format(&part, &px, w, h, image::ExtendedColorType::Rgba8, format).map_err(|e| e.to_string());
            if let Err(e) = saved.and_then(|_| std::fs::rename(&part, &path).map_err(|e| e.to_string())) {
                crate::log(&format!("Captura: {e}"));
            }
        });
        Ok(())
    }
}

/// Sin salidas ni proyector no hace falta más para ver cómo queda.
const CALM: u32 = 30;

/// Y si encima nadie mira, alcanza con seguirles el paso a las fuentes.
const ASLEEP: u32 = 10;
/// Lo que espera una captura de imagen a que vuelvan las fuentes.
const WAKE: Duration = Duration::from_secs(3);

/// Cuánto se pasa antes que el juego después de perder cuadros.
const RUSH: Duration = Duration::from_secs(60);

/// Si en un segundo se perdió más del 2 % de los cuadros.
fn struggles(lost: u64, fps: u32) -> bool {
    lost * 50 > fps as u64
}

/// Reparte parejo los cuadros que se muestran en la ventana entre los del programa.
fn shows(n: u64, fps: u32) -> bool {
    n % fps as u64 * CALM as u64 % (fps as u64) < CALM as u64
}

pub fn run(sh: &Arc<Shared>) {
    let _ = wasapi::initialize_mta(); // la captura de Windows necesita COM en este hilo
    sh.feeds.lock().clear();
    let mut engine = loop {
        match Engine::new() {
            Ok(e) => break e,
            Err(e) => sh.send(crate::Cmd::Error(format!("La placa de video no anda con Direct3D 11: {e}. Se prueba de nuevo."))),
        }
        std::thread::sleep(Duration::from_secs(5));
        if sh.quit.load(Relaxed) {
            return;
        }
    };
    let (mut fps, mut urgent, mut woke) = (0, false, Instant::now());
    // desde cuándo se pierden cuadros al aire, los perdidos hasta ahora y si por eso se pasa primero
    let (mut rush, mut lost, mut bad, mut boosted) = (None::<Instant>, 0u64, 0u32, false);
    let (mut start, mut done) = (Instant::now(), 0u64);
    let mut last = Instant::now();
    let (mut busy, mut frames, mut since) = (Duration::ZERO, 0u32, Instant::now());
    let mut drawn = sh.project();
    while !sh.quit.load(Relaxed) {
        let p = sh.project();
        engine.same = Arc::ptr_eq(&p, &drawn);
        drawn = p.clone();
        let full = sh.projecting.load(Relaxed);
        let out = full || sh.outputs.lock().any();
        if out != urgent {
            urgent = out;
            win::urgent_audio(out);
        }
        // el juego va primero mientras alcance para los dos: pasarle por delante le saca cuadros aunque sobre placa
        let boost = out && rush.is_some_and(|r| r.elapsed() < RUSH);
        if boost != boosted {
            boosted = boost;
            win::urgent_gpu(boost);
            win::urgent_process(boost);
            let _ = engine.gpu.dev.cast::<IDXGIDevice>().and_then(|d| unsafe { d.SetGPUThreadPriority(if boost { 7 } else { 0 }) });
        }
        let asleep = !out && sh.screenshot.lock().is_none() && sh.seen.lock().elapsed() > Duration::from_secs(2);
        if engine.asleep && !asleep {
            woke = Instant::now();
        }
        (engine.asleep, engine.out) = (asleep, out);
        let goal = if out { p.settings.fps } else { p.settings.fps.min(if asleep { ASLEEP } else { CALM }) }.max(1);
        if goal != fps {
            (fps, start, done) = (goal, Instant::now(), 0);
        }
        engine.fps = fps;
        // el cuadro que toca según el reloj: si el motor se atrasó, el próximo vale por los que faltaron
        let due = start + Duration::from_nanos(done * 1_000_000_000 / fps as u64);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let now_at = (start.elapsed().as_nanos() as u64 * fps as u64 / 1_000_000_000).max(done);
        let mut times = (now_at + 1 - done) as u32;
        done = now_at + 1;
        if times > fps * 2 {
            times = 1; // la PC volvió de suspender
        }
        let began = Instant::now();
        let dt = (began - last).as_secs_f32().min(0.2);
        last = began;

        let result = engine.render(sh, &p, dt).and_then(|(program, preview)| {
            let shot = if woke.elapsed() > WAKE || engine.ready() { sh.screenshot.lock().take() } else { None };
            engine.send(sh, &p.settings, &program, times, false)?;
            match engine.tall.clone() {
                Some(t) => engine.send(sh, &p.settings.upright(), &t, times, true)?,
                None => engine.encode[1] = Encode::default(),
            }
            if engine.unseen && (full || shows(now_at, fps) && sh.seen.lock().elapsed() < Duration::from_millis(500)) {
                engine.publish(sh, &program, preview.as_ref())?;
                engine.unseen = false;
            }
            shot.map_or(Ok(()), |path| engine.screenshot(&program, path))
        });
        if let Err(e) = result {
            crate::log_once(&format!("Motor: {e}"));
            // la placa se reinició (cambio de controlador, cuelgue de un juego): se arma todo de nuevo
            if unsafe { engine.gpu.dev.GetDeviceRemovedReason() }.is_err() {
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(e) = Engine::new() {
                    engine = e;
                    (urgent, boosted) = (false, false);
                    sh.feeds.lock().clear();
                }
            }
        }

        sh.beats[0].fetch_add(1, Relaxed);
        busy += began.elapsed();
        frames += 1;
        let skipped = sh.outputs.lock().skipped();
        let mut st = sh.stats.lock();
        st.lagged += times as u64 - 1;
        if since.elapsed() >= Duration::from_secs(1) {
            let total = st.lagged + skipped;
            bad = if out && struggles(total.saturating_sub(lost), fps) { bad + 1 } else { 0 };
            // un tirón suelto, como al empezar a grabar o al cambiar de escena, no cuenta
            if bad > 1 {
                rush = Some(Instant::now());
            }
            lost = total;
            st.fps = frames as f32 / since.elapsed().as_secs_f32();
            st.render_ms = busy.as_secs_f32() * 1000. / frames as f32;
            (busy, frames, since) = (Duration::ZERO, 0, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(id: Id, c: [u8; 4], w: u32, h: u32) -> Source {
        Source::new(id, "c", Kind::Color { color: c, w, h })
    }
    fn project() -> Project {
        let mut p = Project { globals: vec![], sources: vec![], ..Default::default() };
        (p.settings.width, p.settings.height) = (160, 90);
        p.sources = vec![color(10, [255, 0, 0, 255], 160, 90), color(11, [0, 0, 255, 255], 160, 90), color(12, [0, 255, 0, 128], 40, 40)];
        p.scenes = vec![
            Scene { id: 1, name: "A".into(), items: vec![Item { id: 1, source: 10, ..Default::default() }], ..Default::default() },
            Scene { id: 2, name: "B".into(), items: vec![Item { id: 2, source: 11, ..Default::default() }], ..Default::default() },
        ];
        p
    }
    fn pixel(e: &Engine, t: &Tex, x: usize, y: usize) -> [u8; 4] {
        e.gpu.download(t).unwrap()[(y * t.w as usize + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn vertical_follows_the_program() {
        let (sh, _rx) = Shared::new(project());
        let mut e = Engine::new().unwrap();
        let mut p = project();
        e.render(&sh, &p, 0.016).unwrap();
        assert!(e.tall.is_none()); // apagado no se dibuja
        (p.settings.vertical, p.upright, p.next_id) = (VerticalCfg { on: true, width: 90, height: 160, kbps: 500 }, true, 100);
        p.transition.ms = 60_000;
        p.stand_up();
        // en la de A, además, algo que la horizontal no tiene
        let v = p.vertical(1).unwrap();
        p.scene_mut(v).unwrap().items.push(Item { id: 90, source: 11, ..Default::default() });
        let (t, _) = e.render(&sh, &p, 0.016).unwrap();
        let up = e.tall.clone().unwrap();
        assert_eq!(((t.w, t.h), (up.w, up.h)), ((160, 90), (90, 160)));
        assert_eq!((pixel(&e, &t, 80, 45), pixel(&e, &up, 45, 80), pixel(&e, &up, 45, 20)), ([255, 0, 0, 255], [255, 0, 0, 255], [0, 0, 255, 255]));
        // cambia de escena a la par, con la misma transición
        p.program = 2;
        e.render(&sh, &p, 0.016).unwrap();
        e.change.as_mut().unwrap().start = Instant::now() - Duration::from_secs(30);
        let (t, _) = e.render(&sh, &p, 0.016).unwrap();
        let up = e.tall.clone().unwrap();
        for c in [pixel(&e, &t, 80, 45), pixel(&e, &up, 45, 80)] {
            assert!(c[0].abs_diff(127) < 4 && c[2].abs_diff(127) < 4, "{c:?}");
        }
    }

    #[test]
    fn stacks_blends_and_nests() {
        let (sh, _rx) = Shared::new(project());
        let mut e = Engine::new().unwrap();
        let mut p = project();
        p.scenes[0].items.insert(0, Item { id: 5, source: 12, x: 10., y: 10., ..Default::default() });
        let (t, _) = e.render(&sh, &p, 0.016).unwrap();
        assert_eq!(pixel(&e, &t, 30, 30), [127, 128, 0, 255]);
        assert_eq!(pixel(&e, &t, 100, 30), [255, 0, 0, 255]);
        p.scenes[0].items[0].blend = Blend::Additive;
        let (t, _) = e.render(&sh, &p, 0.016).unwrap();
        assert_eq!(pixel(&e, &t, 30, 30), [255, 128, 0, 255]);
        // la escena B chiquita adentro de A
        p.sources.push(Source::new(20, "B", Kind::Scene { scene: 2 }));
        p.scenes[0].items.insert(0, Item { id: 6, source: 20, x: 100., y: 0., sx: 0.25, sy: 0.25, ..Default::default() });
        let (t, _) = e.render(&sh, &p, 0.016).unwrap();
        assert_eq!(pixel(&e, &t, 110, 10), [0, 0, 255, 255]);
    }

    #[test]
    fn camera_colors_are_right() {
        let g = Gpu::new().unwrap();
        // blanco, negro, rojo y verde en BT.601 limitado, de a dos puntos
        let px = [235, 128, 235, 128, 16, 128, 16, 128, 81, 90, 81, 240, 145, 54, 145, 34];
        let src = g.texture(1, 4, RGBA, Some((&px, 4))).unwrap();
        let out = g.texture(2, 4, RGBA, None).unwrap();
        g.draw(&out, "ps_yuyv", &[Some(src.srv.clone())], &[], &FULL, None);
        let got = g.download(&out).unwrap();
        for (row, want) in [[255, 255, 255], [0, 0, 0], [255, 0, 0], [0, 255, 0]].into_iter().enumerate() {
            for p in got[row * 8..][..8].chunks_exact(4) {
                assert!(p.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2), "{p:?}, esperaba {want:?}");
            }
        }
    }

    #[test]
    fn goes_first_only_when_it_loses_frames() {
        assert!(!struggles(0, 60) && !struggles(1, 60) && struggles(2, 60) && struggles(1, 30));
    }

    #[test]
    fn the_window_gets_thirty_even_frames() {
        for (fps, want) in [(10, 10), (24, 24), (30, 30), (50, 30), (60, 30), (144, 30)] {
            assert_eq!((0..fps as u64).filter(|n| shows(*n, fps)).count(), want, "{fps}");
        }
        assert!((0..60).all(|n| shows(n, 60) == (n % 2 == 0)));
    }

    #[test]
    fn a_camera_opens_once_and_rests_when_hidden() {
        let (sh, _rx) = Shared::new(project());
        let (mut e, mut p) = (Engine::new().unwrap(), project());
        // sin dispositivo no abre nada: la imagen se la pone la prueba
        let cam = |fps| Kind::Camera { device: String::new(), width: 0, height: 0, fps, deinterlace: false };
        p.sources.extend([Source::new(20, "una", cam(0)), Source::new(21, "otra", cam(0))]);
        p.scenes[0].items = vec![Item { id: 5, source: 20, visible: false, ..Default::default() }];
        p.scenes[1].items = vec![Item { id: 6, source: 21, visible: false, ..Default::default() }];
        e.render(&sh, &p, 0.016).unwrap();
        assert!(e.cameras.is_empty(), "nadie la ve");

        (p.scenes[0].items[0].visible, p.scenes[1].items[0].visible) = (true, true);
        e.render(&sh, &p, 0.016).unwrap();
        assert_eq!(e.cameras.len(), 1);
        let red = e.gpu.texture(160, 90, RGBA, None).unwrap();
        e.gpu.clear(&red, [1., 0., 0., 1.]);
        e.cameras[0].0.raw = Some(red);
        for program in [1, 2] {
            (p.program, e.current) = (program, program);
            let (t, _) = e.render(&sh, &p, 0.016).unwrap();
            assert_eq!(pixel(&e, &t, 80, 45), [255, 0, 0, 255], "escena {program}");
        }

        (p.scenes[0].items[0].visible, p.scenes[1].items[0].visible) = (false, false);
        e.render(&sh, &p, 0.016).unwrap();
        assert_eq!(e.cameras.len(), 1, "recién oculta sigue lista");
        e.cameras[0].1 = Instant::now().checked_sub(CAMERA_REST).unwrap();
        e.render(&sh, &p, 0.016).unwrap();
        assert!(e.cameras.is_empty());

        p.scenes[0].items[0].visible = true;
        e.render(&sh, &p, 0.016).unwrap();
        p.sources.iter_mut().filter(|s| s.id >= 20).for_each(|s| s.kind = cam(30));
        e.render(&sh, &p, 0.016).unwrap();
        assert!(e.cameras.len() == 1 && e.cameras[0].0.kind == cam(30), "la de antes suelta el dispositivo");
    }

    #[test]
    fn nothing_is_drawn_when_nothing_changes() {
        let (sh, _rx) = Shared::new(project());
        let (mut e, mut p) = (Engine::new().unwrap(), project());
        let draws = |e: &mut Engine, p: &Project| {
            e.unseen = false;
            let (t, _) = e.render(&sh, p, 0.016).unwrap();
            (e.unseen, pixel(e, &t, 80, 45))
        };
        let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        assert_eq!(draws(&mut e, &p), (true, red));
        e.same = true;
        assert_eq!(draws(&mut e, &p), (false, red));
        e.live.get_mut(&10).unwrap().fresh = true;
        assert_eq!(draws(&mut e, &p), (true, red), "llegó un cuadro");
        assert_eq!(draws(&mut e, &p), (false, red));

        // lo que cambia mientras nadie mira se dibuja al volver
        p.program = 2;
        (e.same, e.asleep) = (false, true);
        assert_eq!(draws(&mut e, &p), (false, red));
        (e.same, e.asleep) = (true, false);
        assert_eq!(draws(&mut e, &p), (true, blue));

        let fx = VideoFx::Scroll { x: 100., y: 0., looped: true, w: 0, h: 0 };
        p.sources[1].fx.push(VideoFilter { id: 90, name: String::new(), enabled: true, fx });
        assert!(draws(&mut e, &p).0 && draws(&mut e, &p).0, "se mueve sola");
    }

    #[test]
    fn a_page_is_open_only_while_it_can_be_needed() {
        let mut l = Live::new(Kind::Browser { url: "about:blank".into(), w: 10, h: 10, css: String::new(), reload: false, mute: true });
        let (sh, _rx) = Shared::new(project());
        let (g, painter) = (Gpu::new().unwrap(), Painter::default());
        let on = |l: &mut Live| {
            l.retry = Instant::now();
            l.tick(&g, &painter, 1, &sh).unwrap();
            matches!(l.imp, Imp::Browser(..))
        };
        assert!(!on(&mut l), "está en otra escena");
        l.ready = true;
        assert!(on(&mut l), "en vivo tiene que estar lista");
        l.ready = false;
        assert!(on(&mut l), "recién oculta sigue abierta");
        l.last_used = Instant::now().checked_sub(CAMERA_REST * 2).unwrap();
        l.tick(&g, &painter, 1, &sh).unwrap();
        assert!(matches!(l.imp, Imp::None));
    }

    #[test]
    fn a_capture_rests_when_nobody_sees_it() {
        let (sh, _rx) = Shared::new(project());
        let (mut e, mut p) = (Engine::new().unwrap(), project());
        let screen = Kind::Display { monitor: String::new(), cursor: false };
        p.sources.push(Source::new(20, "pantalla", screen));
        p.scenes[1].items.push(Item { id: 5, source: 20, ..Default::default() });
        let on = |e: &Engine| matches!(e.live[&20].imp, Imp::Capture(_));
        e.render(&sh, &p, 0.016).unwrap();
        assert!(!on(&e), "está en otra escena");

        (p.program, e.current) = (2, 2);
        e.live.get_mut(&20).unwrap().retry = Instant::now();
        e.render(&sh, &p, 0.016).unwrap();
        if !on(&e) {
            return; // sin pantalla no hay qué capturar
        }
        e.asleep = true;
        e.render(&sh, &p, 0.016).unwrap();
        assert!(on(&e), "recién oculta sigue lista");
        e.live.get_mut(&20).unwrap().last_used = Instant::now().checked_sub(CAPTURE_REST * 2).unwrap();
        e.render(&sh, &p, 0.016).unwrap();
        assert!(!on(&e));
        e.asleep = false;
        e.render(&sh, &p, 0.016).unwrap();
        assert!(on(&e), "vuelve al toque");
    }

    #[test]
    fn every_transition_goes_from_one_scene_to_the_other() {
        let mut kinds = TransitionKind::all();
        kinds.retain(|k| !matches!(k, TransitionKind::Stinger { .. }));
        kinds.extend(Wipe::ALL.iter().map(|w| TransitionKind::LumaWipe { wipe: *w, image: String::new(), invert: false, softness: 0.03 }));
        kinds.extend(Direction::ALL.iter().map(|d| TransitionKind::Slide { dir: *d }));
        kinds.extend(Direction::ALL.iter().map(|d| TransitionKind::Swipe { dir: *d, swipe_in: true }));
        let mut e = Engine::new().unwrap();
        for k in kinds {
            let mut p = project();
            p.transition = Transition { kind: k.clone(), ms: 1000 };
            let (sh, _rx) = Shared::new(p.clone());
            (e.current, e.change) = (0, None);
            e.render(&sh, &p, 0.016).unwrap();
            p.program = 2;
            let mut blue_at = |ms: u64| {
                if let Some(c) = &mut e.change {
                    c.start = Instant::now() - Duration::from_millis(ms);
                }
                let (t, _) = e.render(&sh, &p, 0.016).unwrap();
                let px = e.gpu.download(&t).unwrap();
                px.chunks_exact(4).map(|p| p[2] as f32 / 255.).sum::<f32>() / (160. * 90.)
            };
            let (first, middle, last) = (blue_at(0), blue_at(500), blue_at(1001));
            if k == TransitionKind::Cut {
                assert_eq!(first, 1.);
            } else {
                assert!(first < 0.06, "{k:?} arranca con {first}");
                assert!(matches!(k, TransitionKind::FadeColor { .. }) || (0.2..0.8).contains(&middle), "{k:?} va por {middle}");
            }
            assert_eq!(last, 1., "{k:?}");
        }
    }

    #[test]
    fn draws_text() {
        let mut p = project();
        p.sources.push(Source::new(30, "t", Kind::Text(TextCfg { text: "████".into(), size: 60., ..Default::default() })));
        p.scenes[1].items.insert(0, Item { id: 9, source: 30, ..Default::default() });
        p.program = 2;
        let (sh, _rx) = Shared::new(p.clone());
        let mut e = Engine::new().unwrap();
        let (t, _) = e.render(&sh, &p, 0.016).unwrap();
        assert_eq!(pixel(&e, &t, 40, 45), [255; 4]);
    }
}
