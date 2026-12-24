//! La ventana: vista previa, escenas, fuentes, mezclador, plataformas y controles. Es la única que cambia el proyecto.
use crate::browser::{Dock, Docks};
use crate::dialogs::{Dialog, Lists, Target};
use crate::edit;
use crate::gpu::{FULL, Gpu, Srv};
use crate::model::*;
use crate::output::{self, Output};
use crate::panes::{Layout, Pane};
use crate::{Cmd, agent, Shared, dsp, kit, log, platforms, safe, tray, win};
use egui::{Align2, Color32, CursorIcon, DragAndDrop, FontFamily, FontId, Panel, Pos2, Rect, RichText, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Receiver;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_HIDE, ShowWindow, WM_CLOSE};
use windows::core::Interface;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::platform::windows::{CornerPreference, IconExtWindows, WindowAttributesExtWindows};
use winit::window::{Fullscreen, Icon, Window, WindowId};

pub const ACCENT: Color32 = Color32::from_rgb(0x8b, 0x5c, 0xf6);
const BACK: Color32 = Color32::from_rgb(0x08, 0x08, 0x0b);
/// También en browser.rs y en el index.css del panel (.ventanita).
pub const CARD: Color32 = Color32::from_rgb(0x10, 0x10, 0x15);
const FIELD: Color32 = Color32::from_rgb(0x1c, 0x1c, 0x24);
pub const DIM: Color32 = Color32::from_rgb(0x9a, 0x9a, 0xab);
pub const RED: Color32 = Color32::from_rgb(0xf0, 0x52, 0x52);
const GREEN: Color32 = Color32::from_rgb(0x34, 0xd3, 0x99);
pub const YELLOW: Color32 = Color32::from_rgb(0xfb, 0xbf, 0x24);

/// Íconos de "Segoe MDL2 Assets", que viene con Windows.
pub fn icon(c: char) -> RichText {
    RichText::new(c).family(FontFamily::Name("icons".into())).size(14.)
}
pub fn icon_button(ui: &mut Ui, c: char, help: &str) -> egui::Response {
    ui.add(egui::Button::new(icon(c)).min_size(vec2(26., 24.))).on_hover_text(help)
}
const BAR: f32 = 42.;

fn app_icon() -> Option<Icon> {
    Icon::from_resource(1, Some(winit::dpi::PhysicalSize::new(48, 48))).ok()
}

/// Un punto de estado. Se dibuja: el de la letra queda chico y más abajo que el texto.
fn dot(ui: &mut Ui, c: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(8., 8.), Sense::hover());
    ui.painter().circle_filled(r.center(), 4., c);
}

/// Cómo está algo: lo muestra la barra de arriba, y al tocarlo se abre su sección de Ajustes.
struct Chip {
    color: Color32,
    text: String,
    tip: String,
    section: &'static str,
}

/// `None` si no entra.
fn chip(ui: &mut Ui, c: &Chip) -> Option<egui::Response> {
    let text = ui.painter().layout_no_wrap(c.text.clone(), FontId::proportional(13.), c.color.lerp_to_gamma(Color32::WHITE, 0.35));
    let size = vec2(text.size().x + 32., 24.);
    if size.x > ui.available_width() {
        return None;
    }
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &c.text));
    let strong = if resp.hovered() || resp.has_focus() { 0.3 } else { 0.15 };
    ui.painter().rect_filled(r, 12, c.color.gamma_multiply(strong));
    ui.painter().circle_filled(pos2(r.left() + 13., r.center().y), 4., c.color);
    ui.painter().galley(pos2(r.left() + 22., r.center().y - text.size().y / 2.), text, Color32::WHITE);
    Some(resp.on_hover_text(&c.tip))
}

/// Minimizar, maximizar y cerrar: del alto de la barra y pegados al borde, como los de Windows.
fn bar_button(ui: &mut Ui, c: char, help: &str, over: Color32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(46., BAR), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, help));
    if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(r, 0, over);
    }
    ui.painter().text(r.center(), Align2::CENTER_CENTER, c, FontId::new(10., FontFamily::Name("icons".into())), Color32::from_gray(225));
    resp.on_hover_text(help).clicked()
}

/// El signo de pregunta que abre la ayuda de una página.
pub fn help_button() -> egui::Button<'static> {
    egui::Button::new(icon('\u{E897}')).frame(false)
}
pub fn bold(t: &str) -> RichText {
    RichText::new(t).family(FontFamily::Name("bold".into()))
}

/// Una ventana con su cadena de cuadros.
struct Screen {
    window: Arc<Window>,
    swap: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
}

impl Screen {
    fn new(gpu: &Gpu, window: Arc<Window>) -> windows::core::Result<Screen> {
        let d = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        unsafe {
            let factory: IDXGIFactory2 = gpu.dev.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
            let swap = factory.CreateSwapChainForHwnd(&gpu.dev, hwnd(&window), &d, None, None)?;
            let _ = factory.MakeWindowAssociation(hwnd(&window), DXGI_MWA_NO_ALT_ENTER);
            Ok(Screen { window, swap, rtv: None })
        }
    }
    fn target(&mut self, gpu: &Gpu) -> windows::core::Result<ID3D11RenderTargetView> {
        if self.rtv.is_none() {
            unsafe {
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                gpu.dev.CreateRenderTargetView(&back, None, Some(&mut self.rtv))?;
            }
        }
        Ok(self.rtv.clone().unwrap())
    }
    fn resized(&mut self) {
        self.rtv = None;
        if let Err(e) = unsafe { self.swap.ResizeBuffers(0, 0, 0, DXGI_FORMAT_UNKNOWN, Default::default()) } {
            log(&format!("Ventana: {e}"));
        }
    }
}

pub fn hwnd(w: &Window) -> HWND {
    match w.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => HWND(h.hwnd.get() as _),
        _ => HWND::default(),
    }
}

/// Lo que hace falta para dibujar; se rearma si la placa de video se reinicia.
struct Gfx {
    gpu: Gpu,
    main: Screen,
    projector: Option<Screen>,
    renderer: egui_directx11::Renderer,
    /// Programa y vista previa: handle, textura y su número en egui.
    views: [Option<(isize, Srv, egui::TextureId)>; 3],
}

impl Gfx {
    fn new(window: Arc<Window>) -> windows::core::Result<Gfx> {
        let gpu = Gpu::new()?;
        let main = Screen::new(&gpu, window)?;
        let renderer = egui_directx11::Renderer::new(&gpu.dev)?;
        Ok(Gfx { gpu, main, projector: None, renderer, views: [None, None, None] })
    }
    fn refresh_views(&mut self, handles: [isize; 3]) {
        for (v, h) in self.views.iter_mut().zip(handles) {
            if v.as_ref().map_or(0, |v| v.0) != h {
                if let Some((_, _, id)) = v.take() {
                    self.renderer.unregister_user_texture(id);
                }
                if let Some(srv) = (h != 0).then(|| self.gpu.open_shared(h).ok()).flatten() {
                    let id = self.renderer.register_user_texture(srv.clone());
                    *v = Some((h, srv, id));
                }
            }
        }
    }
}

enum Drag {
    Move { item: Item, start: Pos2 },
    Handle { item: Item, start: Pos2, side: (f32, f32) },
    Rotate { item: Item },
}

/// Qué se está por asignar a las teclas que apriete.
#[derive(Clone, Copy, PartialEq)]
pub enum Capture {
    Hotkey(Action),
    PushToTalk(Id),
}

#[derive(PartialEq)]
pub enum Tab {
    Studio,
    Screens,
}

pub struct App {
    pub sh: Arc<Shared>,
    rx: Receiver<Cmd>,
    gfx: Option<Gfx>,
    input: Option<egui_winit::State>,
    ctx: egui::Context,
    pub p: Project,

    /// Último estado confirmado, para deshacer.
    base: Arc<Project>,
    undo: Vec<Arc<Project>>,
    redo: Vec<Arc<Project>>,
    changed: Option<Instant>,

    pub tab: Tab,
    pub layout: Layout,
    saved_layout: Layout,
    docks: Docks,
    chat_dock: Dock,
    usage_dock: Dock,
    screens_dock: Dock,
    /// La página abierta adentro de una ventanita. Aparte de la de pantallas, para no perderle cambios sin guardar.
    pub page_dock: Dock,
    /// Dónde van los paneles web en este cuadro.
    chat_at: Option<Rect>,
    usage_at: Option<Rect>,
    screens_at: Option<Rect>,
    pub page_at: Option<Rect>,
    pub page_url: String,
    pub dialog_layer: Option<egui::LayerId>,
    logo: Option<egui::TextureHandle>,
    /// Por qué tema va la guía.
    pub topic: usize,
    /// Cuántos estados entraron en la barra de arriba: los demás van abajo.
    chips_up: usize,
    kit_was_ready: bool,

    pub selected: Id,
    drag: Option<Drag>,
    pub dialog: Option<Dialog>,
    pub lists: Arc<Mutex<Lists>>,
    toasts: Vec<(String, bool, Instant)>,
    levels: HashMap<Id, [f32; 2]>,
    project_on: Option<usize>,

    held: Vec<bool>,
    pub capture: Option<(Capture, Vec<u16>)>,
    /// Transmitiendo de verdad o esperando para reintentar.
    streaming: bool,
    retry: Option<(Instant, u32)>,
    /// Desde cuándo se puede volver a abrir la salida vertical, si se cayó.
    tall_at: Instant,
    /// Grabación y repetición: prendidas. Desde cuándo abrirlas de nuevo si se caen, y cuántas veces seguidas van.
    again: [Option<(Instant, u32)>; 2],
    /// Lo último que quedó anotado para recuperar.
    noted: Value,
    /// Cuándo falló el dibujo.
    falls: Vec<Instant>,
    polled: Instant,
    usage: (u64, u64),
    next_draw: Instant,
    /// Última vez que se tocó algo: recién ahí hace falta dibujar rápido.
    touched: Instant,
    /// La vista previa está quieta porque se está usando otra ventana.
    resting: bool,
    /// Si la ventana ya está fuera de las capturas.
    hidden: bool,
    focused: bool,
    leaving: bool,
}

pub fn run(sh: Arc<Shared>, rx: Receiver<Cmd>) {
    let p = (*sh.project()).clone();
    let now = Instant::now();
    let mut app = App {
        base: Arc::new(p.clone()),
        p,
        sh: sh.clone(),
        rx,
        gfx: None,
        input: None,
        ctx: egui::Context::default(),
        undo: vec![],
        redo: vec![],
        changed: None,
        tab: Tab::Studio,
        layout: Layout::load(),
        saved_layout: Layout::load(),
        docks: Docks::default(),
        chat_dock: Dock::default(),
        usage_dock: Dock::default(),
        screens_dock: Dock::default(),
        page_dock: Dock::default(),
        chat_at: None,
        usage_at: None,
        screens_at: None,
        page_at: None,
        page_url: String::new(),
        dialog_layer: None,
        logo: None,
        topic: 0,
        chips_up: 0,
        kit_was_ready: false,
        selected: 0,
        drag: None,
        dialog: (!data_dir().join("proyecto.json").exists()).then_some(Dialog::Guide), // la primera vez
        lists: Arc::default(),
        toasts: vec![],
        levels: HashMap::new(),
        project_on: None,
        held: vec![],
        capture: None,
        streaming: false,
        retry: None,
        tall_at: Instant::now(),
        again: [None; 2],
        noted: Value::Null,
        falls: vec![],
        polled: now,
        usage: (0, 0),
        next_draw: now,
            touched: now,
            resting: false,
            hidden: false,
        focused: true,
        leaving: false,
    };
    style(&app.ctx);
    app.recover();
    if let Err(e) = EventLoop::new().and_then(|l| l.run_app(&mut app)) {
        log(&format!("Ventana: {e}"));
    }
    if let Err(e) = save(&app.p) {
        log(&format!("No se pudo guardar el proyecto: {e}"));
    }
    app.keep_layout();
    sh.quit.store(true, Relaxed);
    let _ = std::fs::remove_file(notes());
    if app.streaming && app.p.settings.stream.via_kit {
        platforms::tell(&sh, false);
    }
    let closing = sh.outputs.lock().close_all();
    for h in closing {
        let _ = h.join();
    }
}

/// Lo que estaba andando, por si el estudio se cae.
fn notes() -> PathBuf {
    data_dir().join("recuperar.json")
}

fn style(ctx: &egui::Context) {
    let mut f = egui::FontDefinitions::default();
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts");
    let normal = f.families[&FontFamily::Proportional].clone();
    for (family, file) in [("ui", "segoeui.ttf"), ("bold", "seguisb.ttf"), ("icons", "segmdl2.ttf")] {
        let mut list = normal.clone(); // si falta la letra de Windows, la de egui
        if let Ok(b) = std::fs::read(dir.join(file)) {
            f.font_data.insert(family.into(), Arc::new(egui::FontData::from_owned(b)));
            list.insert(0, family.into());
        }
        let key = if family == "ui" { FontFamily::Proportional } else { FontFamily::Name(family.into()) };
        f.families.insert(key, list);
    }
    ctx.set_fonts(f);
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|s| {
        let v = &mut s.visuals;
        v.panel_fill = BACK;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1., Color32::from_gray(42));
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = Color32::from_rgb(0x16, 0x16, 0x1d);
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1., Color32::WHITE);
        v.slider_trailing_fill = true;
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke.color = Color32::from_gray(225);
        for (w, fill) in [(&mut w.inactive, FIELD), (&mut w.hovered, Color32::from_rgb(0x29, 0x29, 0x35)), (&mut w.active, ACCENT), (&mut w.open, FIELD)] {
            (w.bg_fill, w.weak_bg_fill) = (fill, fill);
            w.corner_radius = 6.into();
            w.fg_stroke.color = Color32::from_gray(235);
            w.expansion = 0.;
        }
        s.spacing.item_spacing = vec2(6., 6.);
        s.spacing.button_padding = vec2(8., 3.);
        s.spacing.interact_size.y = 24.;
        s.interaction.selectable_labels = false;
    });
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let attrs = Window::default_attributes().with_title("Rust Live").with_inner_size(winit::dpi::LogicalSize::new(1440., 860.));
        let attrs = attrs.with_active(!recovered()); // que no le saque el teclado al juego
        // la barra de título la dibuja la app, y no se muestra hasta tener algo dibujado: si no, abre en blanco
        let attrs = attrs.with_decorations(false).with_undecorated_shadow(true).with_corner_preference(CornerPreference::Round).with_visible(false);
        let attrs = attrs.with_window_icon(app_icon()).with_taskbar_icon(app_icon());
        let gfx = el.create_window(attrs).map_err(|e| e.to_string()).and_then(|w| Gfx::new(Arc::new(w)).map_err(|e| e.to_string()));
        match gfx {
            Ok(g) => {
                self.input = Some(egui_winit::State::new(self.ctx.clone(), egui::ViewportId::ROOT, &*g.main.window, None, None, None));
                self.sh.window.store(hwnd(&g.main.window).0 as isize, Relaxed);
                let window = g.main.window.clone();
                tray::resizable(hwnd(&window));
                self.gfx = Some(g);
                if safe::catch(|| self.draw()).is_none() {
                    self.fell();
                }
                window.set_visible(true);
                self.sh.shown.store(true, Relaxed);
            }
            Err(e) => {
                log(&format!("No se pudo abrir la ventana: {e}"));
                rfd::MessageDialog::new().set_title("Rust Live").set_description(format!("No se pudo abrir la ventana: {e}")).show();
                el.exit();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, e: WindowEvent) {
        let Some(g) = &mut self.gfx else { return };
        if g.main.window.id() != id {
            let close = match &e {
                WindowEvent::CloseRequested => true,
                WindowEvent::KeyboardInput { event, .. } => event.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape),
                WindowEvent::Resized(_) => {
                    g.projector.iter_mut().for_each(Screen::resized);
                    false
                }
                _ => false,
            };
            if close {
                g.projector = None;
            }
            return;
        }
        if matches!(e, WindowEvent::MouseInput { state: ElementState::Pressed, .. }) {
            let _ = unsafe { SetFocus(Some(hwnd(&g.main.window))) }; // el teclado puede haber quedado en un panel web
        }
        if let Some(s) = &mut self.input {
            let _ = s.on_window_event(&g.main.window, &e);
        }
        if matches!(e, WindowEvent::CursorMoved { .. } | WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } | WindowEvent::KeyboardInput { .. }) {
            self.touched = Instant::now();
        }
        match e {
            // transmitiendo, cerrar no corta: queda al lado del reloj
            WindowEvent::CloseRequested if self.streaming && self.sh.tray.load(Relaxed) => _ = unsafe { ShowWindow(hwnd(&g.main.window), SW_HIDE) },
            WindowEvent::CloseRequested if self.streaming => g.main.window.set_minimized(true),
            WindowEvent::CloseRequested => self.quit(),
            WindowEvent::Resized(s) if s.width > 0 => g.main.resized(),
            WindowEvent::Focused(f) => self.focused = f,
            WindowEvent::RedrawRequested => {
                if safe::catch(|| self.draw()).is_none() {
                    self.fell();
                }
                self.safe_projector(el);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if safe::catch(|| self.tick()).is_none() {
            self.fell();
        }
        if self.leaving {
            return el.exit();
        }
        let now = Instant::now();
        if now >= self.next_draw {
            let projecting = self.gfx.as_ref().is_some_and(|g| g.projector.is_some());
            self.sh.projecting.store(projecting, Relaxed);
            self.resting = self.p.settings.pause_preview && !projecting && self.gfx.as_ref().is_some_and(|g| !win::in_use(hwnd(&g.main.window)));
            let wait = if projecting || self.touched.elapsed() < Duration::from_secs(1) { 15 } else if self.resting { 66 } else { 33 };
            self.next_draw = now + Duration::from_millis(wait);
            if let Some(g) = &self.gfx
                && !g.main.window.is_minimized().unwrap_or(false)
                && win::is_visible(hwnd(&g.main.window))
                && !win::covered(hwnd(&g.main.window))
            {
                g.main.window.request_redraw();
            } else if let Some(g) = &self.gfx
                && g.projector.is_some()
            {
                self.safe_projector(el); // el proyector sigue aunque la ventana esté minimizada o escondida
            }
        }
        // también minimizada hay que atender atajos y pedidos
        el.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(10)));
    }
}

/// Se abrió porque el estudio anterior se cayó.
fn recovered() -> bool {
    std::env::args().any(|a| a == "--recuperado")
}

/// Lo que estaba andando cuando se cayó; nulo si esta vez se abrió normalmente.
pub fn before() -> Value {
    if recovered() { kit::read_json(&notes()).unwrap_or_default() } else { Value::Null }
}

impl App {
    /// Retoma lo que estaba andando antes de la caída.
    fn recover(&mut self) {
        if !recovered() {
            return;
        }
        let was = before();
        let now = Instant::now();
        if was["transmitiendo"] == true {
            (self.streaming, self.retry) = (true, Some((now + Duration::from_secs(1), 1)));
        }
        for (slot, k) in self.again.iter_mut().zip(["grabando", "repeticion"]) {
            *slot = (was[k] == true).then_some((now, 1));
        }
        self.sh.outputs.lock().paused = was["pausada"] == true;
        self.toast(
            if safe::mode() {
                "Rust Live se cerró varias veces seguidas: se abrió en modo seguro, sin plugins VST ni páginas web. Sacá lo último que agregaste y volvé a abrirlo."
            } else {
                "Rust Live se cerró solo y ya se recuperó. El detalle está en rust-obs.anterior.log."
            },
            true,
        );
    }

    /// Falló el dibujo: se arma la interfaz de nuevo. Si sigue fallando, se abre todo de nuevo.
    fn fell(&mut self) {
        self.falls.retain(|f| f.elapsed() < Duration::from_secs(10));
        self.falls.push(Instant::now());
        if self.falls.len() >= 5 {
            win::exit_now(101);
        }
        (self.dialog, self.drag, self.capture) = (None, None, None);
        if let Some(g) = self.gfx.take() {
            let window = g.main.window.clone();
            drop(g);
            self.rebuild(window);
        }
    }

    fn rebuild(&mut self, window: Arc<Window>) {
        self.gfx = None; // la cadena vieja tiene que soltar la ventana antes de hacer otra
        self.ctx = egui::Context::default();
        self.logo = None;
        style(&self.ctx);
        self.input = Some(egui_winit::State::new(self.ctx.clone(), egui::ViewportId::ROOT, &*window, None, None, None));
        match Gfx::new(window) {
            Ok(g) => self.gfx = Some(g),
            Err(e) => {
                log(&format!("No se pudo rearmar la ventana: {e}"));
                win::exit_now(101);
            }
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        if error {
            log(&text);
        }
        self.toasts.retain(|t| t.0 != text);
        self.toasts.push((text, error, Instant::now()));
    }

    /// Lo que corre siempre, se vea la ventana o no.
    fn tick(&mut self) {
        let (mut waiting, mut answers) = (vec![], vec![]);
        while let Ok(c) = self.rx.try_recv() {
            match c {
                Cmd::Do(a) => self.act(a),
                Cmd::Preview(id) => self.p.preview = id,
                Cmd::Volume(id, db) => {
                    if let Some(s) = self.p.source_mut(id) {
                        s.audio.db = db;
                    }
                }
                Cmd::VstState { source, filter, state: new } => {
                    let f = self.p.source_mut(source).and_then(|s| s.afx.iter_mut().find(|f| f.id == filter));
                    if let Some(AudioFx::Vst { state, .. }) = f.map(|f| &mut f.fx) {
                        *state = new;
                    }
                }
                Cmd::Error(e) => self.toast(e, true),
                Cmd::Info(e) => self.toast(e, false),
                Cmd::Quit => self.quit(),
                Cmd::Import(b) => {
                    let busy = self.streaming || self.sh.outputs.lock().any();
                    match crate::obs::import(&b.0, &self.p, &b.1, busy) {
                        Ok((p, notes)) => (self.p, self.selected, self.dialog) = (p, 0, Some(Dialog::Obs(vec![], Some(notes)))),
                        Err(e) => self.toast(e, true),
                    }
                }
                Cmd::Done(tx) => waiting.push(tx),
                Cmd::Agent(v, tx) => answers.push((self.agent(&v), tx)),
            }
        }
        self.hotkeys();
        if self.p.settings.vertical.on {
            self.p.stand_up();
            Arc::make_mut(&mut self.base).stand_up(); // no cuenta como un paso para deshacer
        }
        self.autofit();
        self.publish();
        let hide = self.p.settings.hide_window;
        if hide != self.hidden
            && let Some(g) = &self.gfx
        {
            self.hidden = hide;
            if let Err(e) = win::hide_from_capture(hwnd(&g.main.window), hide) {
                self.toast(format!("No se pudo ocultar la ventana de las capturas: {e}"), true);
            }
        }
        waiting.iter().for_each(|tx| _ = tx.try_send(()));
        answers.into_iter().for_each(|(r, tx)| _ = tx.try_send(r));
        if self.polled.elapsed() > Duration::from_millis(500) {
            self.polled = Instant::now();
            if !self.ctx.input(|i| i.pointer.any_down()) {
                self.keep_layout();
            }
            self.watch_outputs();
            let (cpu, memory) = win::usage(&mut self.usage);
            let mut s = self.sh.stats.lock();
            (s.cpu, s.memory) = (cpu, memory);
            drop(s);
            self.sh.on_air.store(self.streaming, Relaxed);
            let paused = self.sh.outputs.lock().paused;
            let now = json!({ "transmitiendo": self.streaming, "grabando": self.again[0].is_some(), "repeticion": self.again[1].is_some(), "pausada": paused });
            if now != self.noted && kit::write_json(&notes(), &now).is_ok() {
                self.noted = now;
            }
        }
    }

    fn keep_layout(&mut self) {
        if self.layout != self.saved_layout {
            self.saved_layout = self.layout.clone();
            if let Err(e) = self.layout.save() {
                self.toast(format!("No se pudo guardar el orden de los paneles: {e}"), true);
            }
        }
    }

    /// Pasa los cambios al motor y, cuando se quedan quietos, los guarda como un paso para deshacer.
    fn publish(&mut self) {
        if *self.sh.project() != self.p {
            self.sh.publish(Arc::new(self.p.clone()));
            self.changed = Some(Instant::now());
        }
        let quiet = self.changed.is_some_and(|c| c.elapsed() > Duration::from_millis(400));
        if quiet && !self.ctx.input(|i| i.pointer.any_down()) {
            self.changed = None;
            let same = Project { program: self.p.program, preview: self.p.preview, studio: self.p.studio, upright: self.p.upright, ..(*self.base).clone() };
            if same != self.p {
                self.undo.push(std::mem::replace(&mut self.base, Arc::new(self.p.clone())));
                self.redo.clear();
                if self.undo.len() > 200 {
                    self.undo.remove(0);
                }
            }
            if let Err(e) = save(&self.p) {
                self.toast(format!("No se pudo guardar el proyecto: {e}"), true);
            }
        }
    }

    fn step(&mut self, back: bool) {
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some(old) = from.pop() else { return };
        to.push(std::mem::replace(&mut self.base, old.clone()));
        let (program, preview, studio, upright) = (self.p.program, self.p.preview, self.p.studio, self.p.upright);
        self.p = (*old).clone();
        // deshacer no cambia lo que está al aire, salvo que esa escena ya no exista
        let keep = |p: &Project, id: Id| if p.scene(id).is_some() { id } else { p.scenes[0].id };
        (self.p.program, self.p.preview, self.p.studio, self.p.upright) = (keep(&self.p, program), keep(&self.p, preview), studio, upright);
    }

    /// Acomoda lo recién agregado cuando el motor ya sabe cuánto mide. No cuenta como otro paso para deshacer.
    fn autofit(&mut self) {
        if !self.p.all_scenes().any(|s| s.items.iter().any(|i| i.autofit || i.anchor.is_some())) {
            return;
        }
        let sizes = self.sh.sizes.lock();
        let (s, v) = (&self.p.settings, &self.p.settings.vertical);
        let (flat, tall) = ((s.width as f32, s.height as f32), (v.width as f32, v.height as f32));
        let each = self.p.scenes.iter_mut().map(|s| (s, flat)).chain(self.p.verticals.iter_mut().map(|s| (s, tall)));
        for (it, canvas) in each.flat_map(|(s, c)| s.items.iter_mut().map(move |i| (i, c))).filter(|(i, _)| i.autofit || i.anchor.is_some()) {
            let Some(&size) = sizes.get(&it.source) else { continue };
            if it.anchor.is_some() {
                edit::unanchor(it, size);
            } else if size.0 > canvas.0 || size.1 > canvas.1 {
                edit::fit(it, size, canvas, false);
            } else {
                edit::center(it, size, canvas);
            }
            it.autofit = false;
            let base = Arc::make_mut(&mut self.base);
            let old = base.scenes.iter_mut().chain(&mut base.verticals).flat_map(|s| &mut s.items).find(|o| o.id == it.id);
            if let Some(old) = old {
                *old = it.clone();
            }
        }
    }

    fn hotkeys(&mut self) {
        if let Some((what, keys)) = &mut self.capture {
            let now = win::keys_down();
            if !now.is_empty() {
                now.iter().for_each(|k| if !keys.contains(k) { keys.push(*k) });
            } else if !keys.is_empty() {
                let (what, keys) = (*what, std::mem::take(keys));
                self.capture = None;
                let clear = keys == [0x1B]; // Escape: sin atajo
                match what {
                    Capture::Hotkey(action) => {
                        self.p.settings.hotkeys.retain(|h| h.action != action);
                        if !clear {
                            self.p.settings.hotkeys.push(Hotkey { action, keys });
                        }
                    }
                    Capture::PushToTalk(id) => {
                        if let Some(s) = self.p.source_mut(id) {
                            s.audio.push_to_talk = if clear { 0 } else { *keys.last().unwrap() };
                        }
                    }
                }
            }
        }
        let typing = self.focused && self.ctx.egui_wants_keyboard_input();
        let now: Vec<bool> = self.p.settings.hotkeys.iter().map(|h| pressed(&h.keys, win::key_down)).collect();
        let due: Vec<Action> = (0..now.len())
            .filter(|i| now[*i] && !self.held.get(*i).copied().unwrap_or(true) && !typing && self.capture.is_none())
            .map(|i| self.p.settings.hotkeys[i].action)
            .collect();
        self.held = now;
        due.into_iter().for_each(|a| self.act(a));
    }

    pub fn act(&mut self, a: Action) {
        match a {
            Action::Scene(id) if self.p.scenes.iter().any(|s| s.id == id) => self.p.program = id,
            Action::Scene(_) => {}
            Action::ToggleMute(id) => {
                if let Some(s) = self.p.source_mut(id) {
                    s.audio.muted = !s.audio.muted;
                }
            }
            Action::ToggleItem(scene, item) => {
                if let Some(it) = self.p.scene_mut(scene).and_then(|s| s.items.iter_mut().find(|i| i.id == item)) {
                    it.visible = !it.visible;
                }
            }
            Action::Transition if self.p.studio => std::mem::swap(&mut self.p.program, &mut self.p.preview),
            Action::Transition => {}
            Action::ToggleStudio => {
                self.p.studio = !self.p.studio;
                self.p.preview = self.p.program;
            }
            Action::TogglePreview => self.p.settings.pause_preview = !self.p.settings.pause_preview,
            Action::ToggleStream if self.streaming => {
                (self.streaming, self.retry) = (false, None);
                self.sh.on_air.store(false, Relaxed);
                let mut o = self.sh.outputs.lock();
                let (s, tall) = (o.stream.take(), o.vertical.take());
                drop(o);
                let (sh, via_kit) = (self.sh.clone(), self.p.settings.stream.via_kit);
                std::thread::spawn(move || {
                    if via_kit {
                        platforms::tell(&sh, false); // primero el aviso: si no, el núcleo lo toma por una caída
                    }
                    let mut o = sh.outputs.lock();
                    o.close(s);
                    o.close(tall);
                });
            }
            Action::ToggleStream => {
                self.streaming = true;
                self.start_stream(0);
            }
            Action::ToggleRecord => {
                let on = self.again[0].is_none();
                self.again[0] = on.then_some((Instant::now(), 0));
                let mut o = self.sh.outputs.lock();
                o.paused = false;
                let old = o.record.take();
                let path = old.as_ref().map(|r| r.path.display().to_string());
                o.close(old);
                drop(o);
                if on {
                    self.start_file(0);
                } else if let Some(path) = path {
                    self.toast(format!("Grabación guardada en {path}"), false);
                }
            }
            Action::TogglePause => {
                let mut o = self.sh.outputs.lock();
                o.paused = o.record.is_some() && !o.paused;
            }
            Action::ToggleReplay => {
                let on = self.again[1].is_none();
                self.again[1] = on.then_some((Instant::now(), 0));
                let mut o = self.sh.outputs.lock();
                let old = o.replay.take();
                o.close(old);
                drop(o);
                if on {
                    self.start_file(1);
                }
            }
            Action::SaveReplay => {
                let Some(ring) = self.sh.outputs.lock().replay.as_ref().map(|r| r.path.clone()) else {
                    return self.toast("Primero prendé «Recordar los últimos segundos» en Controles.", true);
                };
                let (sh, seconds, dir) = (self.sh.clone(), self.p.settings.replay_seconds, self.p.settings.record.dir.clone());
                std::thread::spawn(move || {
                    sh.send(match output::save_replay(&ring, seconds, &dir) {
                        Ok(p) => {
                            let text = format!("Los últimos segundos quedaron en {}", p.display());
                            sh.outputs.lock().saved = Some(p);
                            Cmd::Info(text)
                        }
                        Err(e) => Cmd::Error(format!("No se pudieron guardar los últimos segundos: {e}")),
                    })
                });
            }
            Action::Screenshot => {
                let path = self.p.settings.record.dir.join(format!("Captura {}.png", output::stamp()));
                self.toast(format!("Captura guardada en {}", path.display()), false);
                *self.sh.screenshot.lock() = Some(path);
            }
            Action::Delay => self.kit("/api/delay", json!({})),
            Action::Live => self.kit("/api/live", json!({})),
        }
    }

    /// Un pedido de un agente de IA.
    fn agent(&mut self, v: &Value) -> kit::Res<Value> {
        let (recording, replaying) = (self.again[0].is_some(), self.again[1].is_some());
        let paused = self.sh.outputs.lock().paused;
        let order = kit::str_of(v, "accion");
        match kit::str_of(v, "pedido") {
            "estado" => {
                let scene = |id: Id| self.p.scene(id).map(|s| s.name.clone());
                return Ok(json!({
                    "transmitiendo": self.streaming, "reconectando": self.retry.is_some(), "grabando": recording, "grabacion_pausada": paused,
                    "repeticion": replaying, "escena_al_aire": scene(self.p.program), "modo_estudio": self.p.studio,
                    "escena_en_preparacion": self.p.studio.then(|| scene(self.p.preview)),
                }));
            }
            "cambiar" => {
                let busy = self.sh.outputs.lock().any();
                self.p = agent::edit(&self.p, &v["cambios"], busy)?;
                self.toast("Un agente cambió el estudio. Con Ctrl+Z se deshace.", false);
                let name = |id: &Id| self.p.source(*id).map(|s| s.name.clone());
                let scenes: Vec<_> = self.p.scenes.iter().map(|s| json!({ "id": s.id, "name": s.name, "items": s.items.iter().map(|i| name(&i.source)).collect::<Vec<_>>() })).collect();
                return Ok(json!({ "listo": true, "program": self.p.program, "scenes": scenes }));
            }
            _ => {}
        }
        let only = |ok: bool, why: &str| if ok { Ok(()) } else { Err(why.to_string()) };
        match order {
            "transmitir" => only(!self.streaming, "Ya está transmitiendo.").map(|_| self.act(Action::ToggleStream)),
            "cortar_transmision" => only(self.streaming, "No está transmitiendo.").map(|_| self.act(Action::ToggleStream)),
            "grabar" => only(!recording, "Ya está grabando.").map(|_| self.act(Action::ToggleRecord)),
            "cortar_grabacion" => only(recording, "No está grabando.").map(|_| self.act(Action::ToggleRecord)),
            "pausar_grabacion" => only(recording && !paused, "No hay una grabación en marcha.").map(|_| self.act(Action::TogglePause)),
            "seguir_grabacion" => only(paused, "La grabación no está pausada.").map(|_| self.act(Action::TogglePause)),
            "prender_repeticion" => only(!replaying, "La repetición ya está prendida.").map(|_| self.act(Action::ToggleReplay)),
            "apagar_repeticion" => only(replaying, "La repetición ya está apagada.").map(|_| self.act(Action::ToggleReplay)),
            "guardar_repeticion" => only(replaying, "La repetición está apagada.").map(|_| self.act(Action::SaveReplay)),
            "pasar_al_aire" => only(self.p.studio, "El modo estudio está apagado: para cambiar de escena, cambiá /program.").map(|_| self.act(Action::Transition)),
            "guardar_captura" => {
                self.act(Action::Screenshot);
                Ok(())
            }
            "activar_delay" => kit::call("nucleo", "POST", "/api/delay", &Value::Null).map(|_| ()),
            "volver_en_vivo" => kit::call("nucleo", "POST", "/api/live", &Value::Null).map(|_| ()),
            "deshacer" => only(!self.undo.is_empty(), "No hay nada para deshacer.").map(|_| self.step(true)),
            "rehacer" => only(!self.redo.is_empty(), "No hay nada para rehacer.").map(|_| self.step(false)),
            "reiniciar_fuente" => {
                let s = self.p.sources.iter().find(|s| v["fuente"] == s.name.as_str()).ok_or("No hay una fuente con ese nombre.")?;
                self.sh.restart.lock().push(s.id);
                Ok(())
            }
            _ => Err("No conozco esa acción.".into()),
        }
        .map(|_| json!({ "listo": true }))
    }

    /// Un pedido al núcleo, sin frenar la ventana.
    pub fn kit(&self, path: &'static str, body: Value) {
        let sh = self.sh.clone();
        std::thread::spawn(move || {
            if let Err(e) = kit::call("nucleo", "POST", path, &body) {
                sh.send(Cmd::Error(format!("Plataformas y delay: {e}")));
            }
        });
    }

    /// Abre la grabación (0) o la repetición (1). ffmpeg arranca sin tomar las salidas: si no, frena lo que ya se transmite.
    fn start_file(&mut self, i: usize) {
        let Some((_, tries)) = self.again[i] else { return };
        let r = if i == 0 { Output::record(&self.p.settings) } else { Output::replay(&self.p.settings) };
        match r {
            Ok(r) => {
                let mut o = self.sh.outputs.lock();
                *if i == 0 { &mut o.record } else { &mut o.replay } = Some(r);
                drop(o);
                self.again[i] = Some((Instant::now(), tries));
                if i == 0 {
                    self.toast("Grabando", false);
                }
            }
            Err(e) => self.file_fell(i, &e, Duration::ZERO),
        }
    }

    fn file_fell(&mut self, i: usize, why: &str, lasted: Duration) {
        let name = ["La grabación", "La memoria de los últimos segundos"][i];
        let tries = if lasted > Duration::from_secs(30) { 1 } else { self.again[i].map_or(1, |a| a.1 + 1) };
        if tries > 5 {
            self.again[i] = None;
            return self.toast(format!("{name} se cortó y no se pudo retomar: {why}"), true);
        }
        self.again[i] = Some((Instant::now() + Duration::from_secs(tries as u64 - 1), tries));
        self.toast(format!("{name} se cortó ({why}). Se retoma en un archivo nuevo."), true);
    }

    fn start_stream(&mut self, tries: u32) {
        let (port, ready) = {
            let k = self.sh.kit.lock();
            (k.rtmp_port, k.ready())
        };
        if self.p.settings.stream.via_kit && !ready {
            if tries == 0 {
                (self.streaming, self.retry) = (false, None);
                return self.toast("El envío a tus plataformas todavía no está listo. Esperá un momento, o transmití directo desde Ajustes → Transmisión.", true);
            }
            self.retry = Some((Instant::now() + Duration::from_secs(1), tries)); // está por volver
            return;
        }
        match Output::stream(&self.p.settings, port) {
            Ok(o) => {
                self.sh.outputs.lock().stream = Some(o);
                self.retry = Some((Instant::now(), tries));
            }
            Err(e) if tries == 0 => {
                (self.streaming, self.retry) = (false, None);
                self.toast(e, true);
            }
            Err(_) => self.retry = Some((Instant::now() + Duration::from_secs(10), tries + 1)),
        }
    }

    /// Lo que se cayó solo se vuelve a abrir: la transmisión se reintenta siempre, los archivos unas veces.
    fn watch_outputs(&mut self) {
        let mut dead = vec![];
        let mut guard = self.sh.outputs.lock();
        let o = &mut *guard;
        for (i, slot) in [&mut o.record, &mut o.replay, &mut o.stream, &mut o.vertical].into_iter().enumerate() {
            if slot.as_ref().is_some_and(|s| !s.alive()) {
                let s = slot.take().unwrap();
                let why = s.stats.lock().error.clone();
                dead.push((i, if why.is_empty() { "ffmpeg se cerró".into() } else { why }, s.started.elapsed()));
            }
        }
        drop(guard);
        for (i, why, lasted) in dead {
            if i < 2 {
                self.file_fell(i, &why, lasted);
                continue;
            }
            if i == 3 {
                self.tall_at = Instant::now() + Duration::from_secs(5);
                self.toast(format!("Se cortó la salida vertical: {why}. Se reintenta en 5 s."), true);
                continue;
            }
            // si venía bien se reintenta enseguida; si ni llega a conectar, cada vez más espaciado
            let tries = if lasted > Duration::from_secs(30) { 1 } else { self.retry.map_or(1, |r| r.1 + 1) };
            let wait = 2u64.pow(tries.min(5) - 1);
            self.retry = Some((Instant::now() + Duration::from_secs(wait), tries));
            self.toast(format!("Se cortó la transmisión: {why}. Se reintenta en {wait} s."), true);
        }
        let now = Instant::now();
        let idle = |o: &Option<Output>| o.is_none();
        let (record, replay, stream) = {
            let o = self.sh.outputs.lock();
            (idle(&o.record), idle(&o.replay), idle(&o.stream))
        };
        for (i, idle) in [record, replay].into_iter().enumerate() {
            if idle && self.again[i].is_some_and(|a| now >= a.0) {
                self.start_file(i);
            }
        }
        if let Some((at, tries)) = self.retry
            && self.streaming
            && stream
            && now >= at
        {
            self.start_stream(tries.max(1));
        }
        self.watch_vertical();
    }

    /// La salida vertical va con la transmisión, mientras haya un destino que la quiera.
    fn watch_vertical(&mut self) {
        let s = &self.p.settings;
        let to = if self.streaming && s.vertical.on && s.stream.via_kit { self.sh.kit.lock().vertical_port() } else { None };
        // si el núcleo justo no contesta no se sabe qué quiere: se deja como está
        let sure = !self.streaming || !self.sh.kit.lock().state.is_null();
        let running = self.sh.outputs.lock().vertical.is_some();
        if sure {
            let k = self.sh.kit.lock();
            let want = [false, true].map(|up| if s.stream.via_kit { k.qualities(up) } else { vec![] });
            drop(k);
            let mut o = self.sh.outputs.lock();
            want.into_iter().zip([false, true]).for_each(|(w, up)| o.qualities(up, w));
        }
        match to {
            Some(port) if !running && Instant::now() >= self.tall_at => match Output::stream(&s.upright(), port) {
                Ok(o) => self.sh.outputs.lock().vertical = Some(o),
                Err(e) => {
                    self.tall_at = Instant::now() + Duration::from_secs(10);
                    self.toast(format!("No se pudo abrir la salida vertical: {e}"), true);
                }
            },
            None if running && sure => {
                let mut o = self.sh.outputs.lock();
                let old = o.vertical.take();
                o.close(old);
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- dibujo

    fn draw(&mut self) {
        let views = *self.sh.views.lock();
        let (Some(g), Some(state)) = (&mut self.gfx, &mut self.input) else { return };
        g.refresh_views(views);
        if !self.resting {
            *self.sh.seen.lock() = Instant::now();
        }
        let window = g.main.window.clone();
        let input = state.take_egui_input(&window);
        (self.chat_at, self.usage_at, self.screens_at, self.page_at) = (None, None, None, None);
        let ctx = self.ctx.clone();
        let out = ctx.run_ui(input, |ui| self.frame(ui));
        let (render, platform, _) = egui_directx11::split_output(out);
        self.input.as_mut().unwrap().handle_platform_output(&window, platform);

        let g = self.gfx.as_mut().unwrap();
        let drawn = g.main.target(&g.gpu).and_then(|rtv| {
            let c = BACK.to_normalized_gamma_f32();
            unsafe { g.gpu.ctx.ClearRenderTargetView(&rtv, &c) };
            g.renderer.render(&g.gpu.ctx, &rtv, &ctx, render)?;
            // sin esperar al monitor: con un juego pesado esa espera trababa la ventana. El ritmo lo pone `next_draw`
            unsafe { g.main.swap.Present(0, DXGI_PRESENT(0)).ok() }
        });
        if let Err(e) = drawn {
            crate::log_once(&format!("Dibujo: {e}"));
            if unsafe { g.gpu.dev.GetDeviceRemovedReason() }.is_err() {
                std::thread::sleep(Duration::from_secs(1));
                self.rebuild(window.clone());
            }
        }
        self.place_docks(&window);
    }

    /// Los paneles web son ventanas hijas y tapan lo de abajo: si un menú o un diálogo los pisa, se esconden.
    fn place_docks(&mut self, window: &Window) {
        let kit = self.sh.kit.lock().clone();
        let ready = kit.panel_port > 0;
        if ready && !self.kit_was_ready {
            self.chat_dock.reload();
            self.usage_dock.reload();
            self.screens_dock.reload();
            self.page_dock.reload();
        }
        self.kit_was_ready = ready;
        let scale = window.scale_factor() as f32;
        let px = |r: Rect| [r.left(), r.top(), r.right(), r.bottom()].map(|v| (v * scale).round() as i32);
        let place = |r: Option<Rect>| r.filter(|_| ready).map(px);
        // ventanas, menús y avisos que pasan por encima
        let floating: Vec<_> = self.ctx.memory(|m| {
            let layers = m.areas().visible_layer_ids();
            layers.iter().filter(|l| l.order > egui::Order::Background).filter_map(|l| Some((*l, px(m.area_rect(l.id)?)))).collect()
        });
        let round = (12. * scale) as i32;
        let all: Vec<_> = floating.iter().map(|f| f.1).collect();
        let above: Vec<_> = floating.iter().filter(|f| Some(f.0) != self.dialog_layer).map(|f| f.1).collect();
        let (chat, usage, screens, page) = (place(self.chat_at), place(self.usage_at), place(self.screens_at), place(self.page_at));
        let h = hwnd(window);
        self.chat_dock.eager = ready && self.p.settings.kit.enabled && self.layout.shown(Pane::Chat);
        self.docks.show(&mut self.chat_dock, h, &kit.url("/chat"), chat, &all, round);
        self.docks.show(&mut self.usage_dock, h, &kit.url("/metricas#panel"), usage, &all, round);
        self.docks.show(&mut self.screens_dock, h, &kit.url("/pantallas"), screens, &all, round);
        let url = if page.is_some() { kit.url(&self.page_url) } else { self.page_dock.url().into() }; // cerrada: queda como estaba
        self.docks.show(&mut self.page_dock, h, &url, page, &above, round);
        for text in self.docks.said.take() {
            self.hear(&text);
        }
    }

    /// Si el proyector falla se cierra él, no el estudio.
    fn safe_projector(&mut self, el: &ActiveEventLoop) {
        if safe::catch(|| self.projector(el)).is_none() {
            self.gfx.iter_mut().for_each(|g| g.projector = None);
            self.toast("El proyector falló y se cerró. El detalle está en rust-obs.log.", true);
        }
    }

    /// El programa a pantalla completa en otro monitor.
    fn projector(&mut self, el: &ActiveEventLoop) {
        let Some(g) = &mut self.gfx else { return };
        if let Some(n) = self.project_on.take() {
            let at = el.available_monitors().nth(n);
            let attrs = Window::default_attributes().with_title("Proyector — Rust Live").with_window_icon(app_icon()).with_fullscreen(Some(Fullscreen::Borderless(at)));
            g.projector = el.create_window(attrs).ok().and_then(|w| Screen::new(&g.gpu, Arc::new(w)).ok());
        }
        let (Some(s), Some((_, srv, _))) = (&mut g.projector, &g.views[0]) else { return };
        let Ok(rtv) = s.target(&g.gpu) else { return };
        let size = s.window.inner_size();
        let (w, h) = (size.width as f32, size.height as f32);
        let aspect = self.p.settings.width as f32 / self.p.settings.height as f32;
        let (vw, vh) = if w / h > aspect { (h * aspect, h) } else { (w, w / aspect) };
        unsafe { g.gpu.ctx.ClearRenderTargetView(&rtv, &[0., 0., 0., 1.]) };
        g.gpu.draw_to(&rtv, [(w - vw) / 2., (h - vh) / 2., vw, vh], "ps_copy", &[Some(srv.clone())], &[[1.; 4]], &FULL, None);
        let _ = unsafe { s.swap.Present(0, DXGI_PRESENT(0)) };
    }

    fn frame(&mut self, ui: &mut Ui) {
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        let fresh = std::mem::take(&mut *self.sh.meters.lock());
        for l in self.levels.values_mut().flatten() {
            *l = (*l - 24. * dt).max(-90.); // baja como los medidores de OBS
        }
        for (id, peak) in fresh {
            let l = self.levels.entry(id).or_insert([-90.; 2]);
            (0..2).for_each(|c| l[c] = l[c].max(dsp::to_db(peak[c])));
        }

        let flat = egui::Frame::new().fill(BACK).inner_margin(8);
        let bar = egui::Frame::new().fill(BACK).inner_margin(egui::Margin { left: 12, ..Default::default() });
        Panel::top("arriba").show_separator_line(false).exact_size(BAR).frame(bar).show(ui, |ui| self.top_bar(ui));
        Panel::bottom("estado").show_separator_line(false).frame(flat.inner_margin(egui::Margin::symmetric(10, 4))).show(ui, |ui| self.status_bar(ui));
        let area = if self.tab == Tab::Screens {
            let r = ui.available_rect_before_wrap();
            self.kit_page(ui, r);
            self.screens_at = Some(r);
            r
        } else {
            self.dropped_files(ui);
            self.studio(ui)
        };
        self.dialogs(ui.ctx());
        self.show_toasts(ui.ctx(), area);
        self.shortcuts(ui.ctx());
    }

    /// Lo que se ve mientras la página no está lista.
    /// Una página pide abrir otra, o sumar una pantalla a la escena.
    fn hear(&mut self, text: &str) {
        if text.starts_with('/') {
            return self.open_page(text);
        }
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        let Some(url) = v["url"].as_str().filter(|u| u.starts_with("http://127.0.0.1:")) else { return };
        let (w, h) = if v["vertical"] == true { (1080, 1920) } else { (1920, 1080) };
        let (id, name) = (self.p.new_id(), self.p.free_name(v["nombre"].as_str().unwrap_or("Pantalla")));
        self.p.sources.push(Source::new(id, &name, Kind::Browser { url: url.into(), w, h, css: String::new(), reload: false, mute: false }));
        self.add_item(id);
        let scene = self.p.scene(self.p.chosen()).map_or("", |s| &s.name);
        self.toast(format!("«{name}» se agregó a la escena {scene}."), false);
    }

    pub fn kit_page(&self, ui: &mut Ui, r: Rect) {
        let k = self.sh.kit.lock();
        let text = match k.panel_port > 0 {
            true => "",
            _ if !self.p.settings.kit.enabled => "Esto está apagado. Se prende en Ajustes → General.",
            _ => "Arrancando…",
        };
        ui.painter().rect_filled(r, 8, CARD);
        ui.scope_builder(UiBuilder::new().max_rect(r.shrink(16.)), |ui| ui.colored_label(DIM, text));
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        let Some(window) = self.gfx.as_ref().map(|g| g.main.window.clone()) else { return };
        let maximized = window.is_maximized();
        // abajo de los botones: de acá se arrastra la ventana
        let r = ui.interact(ui.max_rect(), ui.id().with("barra"), Sense::click_and_drag());
        if r.double_clicked() {
            window.set_maximized(!maximized);
        } else if r.drag_started_by(egui::PointerButton::Primary) {
            let _ = window.drag_window();
        } else if let (true, Some(p)) = (r.secondary_clicked(), r.interact_pointer_pos()) {
            window.show_window_menu(winit::dpi::LogicalPosition::new(p.x, p.y));
        }
        ui.horizontal_centered(|ui| {
            let logo = self.logo.get_or_insert_with(|| {
                let im = image::load_from_memory(include_bytes!("../assets/app.png")).unwrap_or_default().into_rgba8();
                let im = egui::ColorImage::from_rgba_unmultiplied([im.width() as usize, im.height() as usize], &im);
                ui.ctx().load_texture("logo", im, egui::TextureOptions::LINEAR)
            });
            ui.image((logo.id(), vec2(20., 20.)));
            ui.label(bold("Rust Live").size(15.));
            ui.add_space(8.);
            ui.selectable_value(&mut self.tab, Tab::Studio, "Estudio");
            ui.selectable_value(&mut self.tab, Tab::Screens, "Pantallas").on_hover_text("Chat, alertas, marcos y metas para mostrar en tus escenas");
            if self.tab == Tab::Screens && ui.add(help_button()).on_hover_text("Cómo se usa").clicked() {
                self.screens_dock.help();
            }
            ui.add_space(8.);
            let (undo, redo) = (!self.undo.is_empty(), !self.redo.is_empty());
            if ui.add_enabled(undo, egui::Button::new(icon('\u{E7A7}'))).on_hover_text("Deshacer (Ctrl+Z)").clicked() {
                self.step(true);
            }
            if ui.add_enabled(redo, egui::Button::new(icon('\u{E7A6}'))).on_hover_text("Rehacer (Ctrl+Y)").clicked() {
                self.step(false);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let gap = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, 0.);
                if bar_button(ui, '\u{E8BB}', if self.streaming { "Cerrar (el vivo sigue, al lado del reloj)" } else { "Cerrar" }, RED) {
                    let _ = unsafe { PostMessageW(Some(hwnd(&window)), WM_CLOSE, Default::default(), Default::default()) };
                }
                let (c, t) = if maximized { ('\u{E923}', "Restaurar") } else { ('\u{E922}', "Maximizar") };
                if bar_button(ui, c, t, FIELD) {
                    window.set_maximized(!maximized);
                }
                if bar_button(ui, '\u{E921}', "Minimizar", FIELD) {
                    window.set_minimized(true);
                }
                ui.spacing_mut().item_spacing.x = gap;
                ui.add_space(8.);
                if ui.add(help_button()).on_hover_text("Cómo usar Rust Live (F1)").clicked() {
                    self.dialog = Some(Dialog::Guide);
                }
                if ui.button("Ajustes").clicked() {
                    self.open_page("/config");
                }
                let kit = self.p.settings.kit.enabled;
                ui.menu_button("Paneles", |ui| {
                    for p in [Pane::Scenes, Pane::Sources, Pane::Mixer, Pane::Platforms, Pane::Controls, Pane::Chat, Pane::Usage] {
                        if kit || !p.needs_kit() {
                            let mut on = self.layout.shown(p);
                            if ui.checkbox(&mut on, p.label()).changed() {
                                self.layout.show(p, on);
                            }
                        }
                    }
                    ui.separator();
                    if ui.button("Volver al orden original").clicked() {
                        self.layout = Layout::default();
                    }
                })
                .response
                .on_hover_text("Mostrar u ocultar paneles. Para moverlos, arrastralos de su título: en el medio de otro quedan en pestañas. Para el ancho, del borde.");
                if kit {
                    for p in [Pane::Usage, Pane::Chat] {
                        let mut on = self.layout.shown(p);
                        if ui.toggle_value(&mut on, p.label()).changed() {
                            self.layout.show(p, on);
                        }
                    }
                }
                let mut studio = self.p.studio;
                if ui.toggle_value(&mut studio, "Modo estudio").on_hover_text("Preparar una escena sin que salga al aire").clicked() {
                    self.act(Action::ToggleStudio);
                }
                // lo que queda en el medio
                let chips = self.chips();
                ui.allocate_ui_with_layout(ui.available_size(), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add_space(8.);
                    self.chips_up = self.show_chips(ui, &chips);
                });
            });
        });
    }

    /// Los dibuja en orden hasta que no entren más, y dice cuántos entraron.
    fn show_chips(&mut self, ui: &mut Ui, chips: &[Chip]) -> usize {
        for (n, c) in chips.iter().enumerate() {
            let Some(r) = chip(ui, c) else { return n };
            if r.clicked() {
                self.open_section(c.section);
            }
        }
        chips.len()
    }

    /// Todo lo que está andando, de lo más a lo menos importante.
    fn chips(&self) -> Vec<Chip> {
        let mut all = vec![];
        // lo que ya dice el panel Controles no se repite acá
        let controls = self.tab == Tab::Studio && self.layout.in_front(Pane::Controls, self.p.settings.kit.enabled);
        let mut add = |color, text: String, tip: &str, section| all.push(Chip { color, text, tip: tip.into(), section });
        let o = self.sh.outputs.lock();
        if let Some(st) = &o.stream {
            let x = st.stats.lock().clone();
            if !controls {
                add(RED, format!("Al aire {} · {} kbps", clock(st.time()), x.kbps), "Hace cuánto estás transmitiendo y cuánto se manda", "Consumo");
            }
            if x.skipped > 0 {
                add(YELLOW, format!("{} cuadros perdidos", x.skipped), "El codificador no llega: bajá la calidad o la resolución.", "Transmisión");
            }
        } else if controls {
        } else if self.streaming {
            add(YELLOW, "Reconectando…".into(), "Se cortó la transmisión: se reintenta sola", "Plataformas");
        } else {
            add(DIM, "Sin transmitir".into(), "Para salir al aire, tocá Transmitir en Controles", "Transmisión");
        }
        if let Some(r) = &o.record {
            let (c, what) = if o.paused { (YELLOW, "Grabación en pausa") } else { (RED, "Grabando") };
            add(c, format!("{what} {}", clock(r.time())), "Ver la grabación", "Grabación");
        }
        let replay = o.replay.is_some();
        drop(o);
        let k = self.sh.kit.lock();
        if let Some((n, text)) = k.delay().filter(|_| self.p.settings.kit.enabled) {
            if !controls {
                add([ACCENT, if self.streaming { GREEN } else { DIM }, YELLOW][n - 1], text, "Ver el delay", "Delay");
            }
            if let Some(lost) = k.state["red"]["perdida"].as_f64().filter(|_| k.state["sending"] == true) {
                let c = if lost < 0.1 { GREEN } else if lost < 0.3 { YELLOW } else { RED };
                let tip = "Lo que la PC tuvo que volver a mandar en los últimos 10 s. Con más de 0,3 % la subida no da abasto y las plataformas se atrasan.";
                add(c, format!("Pérdida {lost:.2} %").replace('.', ","), tip, "Consumo");
            }
            let (c, tip) = bot_health(&k.bot);
            add(c, "Bot".into(), &tip, "Bot");
        }
        if replay {
            add(GREEN, format!("Recordando {} s", self.p.settings.replay_seconds), "Guardá los últimos segundos con el botón de Controles o con un atajo", "Grabación");
        }
        all
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let s = self.sh.stats.lock().clone();
            let chips = self.chips();
            self.show_chips(ui, &chips[self.chips_up.min(chips.len())..]);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.colored_label(DIM, format!("CPU {:.1} % · {:.0} MB", s.cpu, s.memory));
                let low = s.fps > 0. && self.sh.outputs.lock().any() && s.fps < self.p.settings.fps as f32 * 0.95;
                ui.colored_label(if low { YELLOW } else { DIM }, format!("{:.0} fps · {:.1} ms · {} atrasados", s.fps, s.render_ms, s.lagged));
                let mut live = !self.p.settings.pause_preview;
                let tip = "Prendido: la vista previa se sigue moviendo aunque uses otra ventana.\nApagado: se pausa al salir de esta ventana y la placa queda para el juego. Lo que sale al aire sigue igual.";
                if ui.toggle_value(&mut live, "Vista previa siempre en vivo").on_hover_text(tip).changed() {
                    self.p.settings.pause_preview = !live;
                }
            });
        });
    }

    fn previews(&mut self, ui: &mut Ui) {
        let mut all = ui.available_rect_before_wrap();
        if self.p.settings.vertical.on {
            let bar = Rect::from_min_size(all.min, vec2(all.width(), 26.));
            all.min.y += 30.;
            ui.scope_builder(UiBuilder::new().max_rect(bar), |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(DIM, "Lienzo:");
                    for (up, name) in [(false, "Horizontal"), (true, "Vertical")] {
                        if ui.selectable_label(self.p.upright == up, name).clicked() && self.p.upright != up {
                            (self.p.upright, self.selected, self.drag) = (up, 0, None);
                        }
                    }
                })
            });
        }
        let tall = self.p.tall();
        if !self.p.studio {
            return self.preview(ui, all, if tall { 2 } else { 0 }, true);
        }
        let middle = 110.;
        let w = (all.width() - middle) / 2.;
        let left = Rect::from_min_size(all.min, vec2(w, all.height()));
        let right = Rect::from_min_size(pos2(all.right() - w, all.top()), vec2(w, all.height()));
        self.preview(ui, left, if tall { 2 } else { 1 }, true);
        self.preview(ui, right, 0, false);
        let mid = Rect::from_min_max(pos2(left.right(), all.center().y - 50.), pos2(right.left(), all.bottom())).shrink2(vec2(8., 0.));
        ui.scope_builder(UiBuilder::new().max_rect(mid), |ui| {
            ui.vertical_centered_justified(|ui| {
                if ui.add(egui::Button::new(RichText::new("Transición").color(Color32::WHITE)).fill(ACCENT)).clicked() {
                    self.act(Action::Transition);
                }
                if ui.button("Corte").on_hover_text("Pasar al aire sin transición").clicked() {
                    self.sh.cut.store(self.p.program != self.p.preview, Relaxed);
                    self.act(Action::Transition);
                }
            })
        });
    }

    fn preview(&mut self, ui: &mut Ui, area: Rect, view: usize, editable: bool) {
        let (cw, ch) = if view == 2 { self.p.canvas(self.p.editing()) } else { (self.p.settings.width, self.p.settings.height) };
        let (cw, ch) = (cw as f32, ch as f32);
        let title = if self.p.studio { 24. } else { 0. };
        if title > 0. {
            let (t, c) = if view > 0 { ("Vista previa", DIM) } else { ("Programa", RED) };
            let name = self.p.scene(if view > 0 { self.p.preview } else { self.p.program }).map_or("", |s| &s.name);
            ui.painter().text(area.center_top(), Align2::CENTER_TOP, format!("{t}: {name}"), FontId::proportional(13.), c);
        }
        let room = Rect::from_min_max(area.min + vec2(0., title), area.max);
        let k = (room.width() / cw).min(room.height() / ch).max(0.01);
        let r = Rect::from_center_size(room.center(), vec2(cw, ch) * k);
        ui.painter().rect_filled(r, 0, Color32::BLACK);
        let uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
        if let Some((_, _, id)) = self.gfx.as_ref().and_then(|g| g.views[view].as_ref()) {
            ui.painter().image(*id, r, uv, Color32::WHITE);
        }
        if self.resting {
            ui.painter().rect_filled(r, 0, Color32::from_black_alpha(150));
            ui.painter().text(r.center(), Align2::CENTER_CENTER, "Vista previa en pausa\nTocá la ventana para verla. Lo que sale al aire sigue igual.", FontId::proportional(15.), Color32::WHITE);
        }
        let resp = ui.interact(room, ui.id().with(("vista", view)), if editable { Sense::click_and_drag() } else { Sense::click() });
        if editable {
            self.edit_items(ui, &resp, r, k);
        }
        let mut on = None;
        resp.context_menu(|ui| {
            if editable && self.p.scene(self.p.editing()).is_some_and(|s| s.items.iter().any(|i| i.id == self.selected)) {
                self.item_menu(ui);
                ui.separator();
            }
            ui.menu_button("Proyectar el programa en…", |ui| {
                for s in win::screens() {
                    if ui.button(s.label()).clicked() {
                        on = Some((s.rect.left, s.rect.top));
                    }
                }
            });
            if ui.button("Guardar una captura").clicked() {
                self.act(Action::Screenshot);
            }
        });
        if let (Some(at), Some(g)) = (on, &self.gfx) {
            self.project_on = g.main.window.available_monitors().position(|m| (m.position().x, m.position().y) == at);
        }
    }

    fn edit_items(&mut self, ui: &Ui, resp: &egui::Response, r: Rect, k: f32) {
        let to_canvas = |p: Pos2| ((p - r.min) / k).to_pos2();
        let to_screen = |[x, y]: [f32; 2]| r.min + vec2(x, y) * k;
        let sizes = self.sh.sizes.lock().clone();
        let scene = self.p.editing();
        let (cw, ch) = self.p.canvas(scene);
        let canvas = (cw as f32, ch as f32);
        let Some(s) = self.p.scene_mut(scene) else { return };
        let mods = ui.input(|i| i.modifiers);
        let spin = |p: &Placed| to_screen(edit::to_canvas(p, 0., -p.hh)) + egui::Vec2::angled((p.rot - 90.).to_radians()) * 22.;

        let start = resp.drag_started_by(egui::PointerButton::Primary);
        if (start || resp.clicked() || resp.secondary_clicked())
            && let Some(at) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
        {
            let c = to_canvas(at);
            let mut grabbed = None;
            if let Some((it, size)) = s.items.iter().find(|i| i.id == self.selected && !i.locked).and_then(|i| Some((i, *sizes.get(&i.source)?))) {
                let p = edit::outline(it, size);
                if spin(&p).distance(at) < 10. {
                    grabbed = Some(Drag::Rotate { item: it.clone() });
                } else if let Some(side) = edit::HANDLES.iter().find(|(x, y)| to_screen(edit::to_canvas(&p, x * p.hw, y * p.hh)).distance(at) < 9.) {
                    grabbed = Some(Drag::Handle { item: it.clone(), start: c, side: *side });
                }
            }
            if grabbed.is_none() {
                let hit = s.items.iter().find(|i| i.visible && !i.locked && sizes.get(&i.source).is_some_and(|z| edit::outline(i, *z).contains(c.x, c.y)));
                self.selected = hit.map_or(0, |i| i.id);
                grabbed = hit.map(|i| Drag::Move { item: i.clone(), start: c });
            }
            if start {
                self.drag = grabbed;
            }
        }
        if let (Some(d), Some(at)) = (&self.drag, resp.interact_pointer_pos()) {
            let c = to_canvas(at);
            let (Drag::Move { item, .. } | Drag::Handle { item, .. } | Drag::Rotate { item }) = d;
            if let Some(&size) = sizes.get(&item.source) {
                let new = match d {
                    Drag::Move { item, start } => {
                        let mut it = Item { x: item.x + c.x - start.x, y: item.y + c.y - start.y, ..item.clone() };
                        if !mods.ctrl {
                            let near = |i: &&Item| i.visible && i.id != it.id;
                            let others: Vec<_> = s.items.iter().filter(near).filter_map(|i| Some(edit::extent(i, *sizes.get(&i.source)?))).collect();
                            let [dx, dy] = edit::snap(edit::extent(&it, size), canvas, &others, 8. / k);
                            (it.x, it.y) = (it.x + dx, it.y + dy);
                        }
                        (it.x, it.y) = (it.x.round(), it.y.round());
                        it
                    }
                    Drag::Handle { item, start, side } if mods.alt => edit::crop(item, size, *side, [c.x - start.x, c.y - start.y]),
                    Drag::Handle { item, start, side } => edit::resize(item, size, *side, [c.x - start.x, c.y - start.y], mods.shift),
                    Drag::Rotate { item } => edit::rotate(item, size, [c.x, c.y], mods.ctrl),
                };
                if let Some(i) = s.items.iter_mut().find(|i| i.id == new.id) {
                    *i = new;
                }
            }
        }
        if resp.drag_stopped() {
            self.drag = None;
        }

        // recuadro y manijas del elegido
        if let Some((it, size)) = s.items.iter().find(|i| i.id == self.selected && i.visible).and_then(|i| Some((i, *sizes.get(&i.source)?))) {
            let p = edit::outline(it, size);
            let paint = ui.painter().with_clip_rect(resp.rect);
            let [a, b, c, d] = p.corners().map(to_screen);
            let line = Stroke::new(1.5, if it.locked { DIM } else { ACCENT });
            paint.add(egui::Shape::closed_line(vec![a, b, d, c], line));
            if !it.locked {
                paint.line_segment([to_screen(edit::to_canvas(&p, 0., -p.hh)), spin(&p)], line);
                for at in edit::HANDLES.map(|(x, y)| to_screen(edit::to_canvas(&p, x * p.hw, y * p.hh))) {
                    paint.rect(Rect::from_center_size(at, vec2(8., 8.)), 2, Color32::WHITE, line, egui::StrokeKind::Middle);
                }
                paint.circle(spin(&p), 5., Color32::WHITE, line);
            }
        }
        if resp.hovered() && self.selected != 0 {
            let tip = "Arrastrá para mover. Esquinas: tamaño (Shift deforma). Alt: recorta. Ctrl: sin imán.";
            ui.painter().text(resp.rect.left_bottom() + vec2(6., -4.), Align2::LEFT_BOTTOM, tip, FontId::proportional(11.), DIM);
        }
    }

    /// Menú del ítem elegido, en la vista previa y en la lista.
    fn item_menu(&mut self, ui: &mut Ui) {
        let scene = self.p.editing();
        let (cw, ch) = self.p.canvas(scene);
        let canvas = (cw as f32, ch as f32);
        let Some(i) = self.p.scene(scene).and_then(|s| s.items.iter().position(|i| i.id == self.selected)) else { return };
        let source = self.p.scene(scene).unwrap().items[i].source;
        let size = self.sh.sizes.lock().get(&source).copied().unwrap_or((1., 1.));
        let mut open = None;
        if ui.button("Propiedades").clicked() {
            open = Some(Dialog::Source(source));
        }
        if ui.button("Filtros").clicked() {
            open = Some(Dialog::Filters(Target::Source(source), 0));
        }
        if ui.button("Renombrar").clicked() {
            open = Some(Dialog::Rename(Target::Source(source), self.p.source(source).map_or(String::new(), |s| s.name.clone())));
        }
        let next = self.p.next_id;
        let items = &mut self.p.scene_mut(scene).unwrap().items;
        ui.menu_button("Transformar", |ui| {
            let it = &mut items[i];
            if ui.button("Editar…").clicked() {
                open = Some(Dialog::Transform(scene, it.id));
            }
            if ui.button("Restablecer").clicked() {
                *it = Item { id: it.id, source, visible: it.visible, locked: it.locked, ..Default::default() };
            }
            ui.separator();
            if ui.button("Ajustar a la pantalla").clicked() {
                edit::fit(it, size, canvas, false);
            }
            if ui.button("Estirar a la pantalla").clicked() {
                edit::fit(it, size, canvas, true);
            }
            if ui.button("Centrar").clicked() {
                edit::center(it, size, canvas);
            }
            ui.separator();
            for (t, d) in [("Girar 90° a la derecha", 90.), ("Girar 90° a la izquierda", 270.), ("Girar 180°", 180.)] {
                if ui.button(t).clicked() {
                    it.rot = (it.rot + d).rem_euclid(360.);
                }
            }
            if ui.button("Espejar horizontal").clicked() {
                it.sx = -it.sx;
            }
            if ui.button("Espejar vertical").clicked() {
                it.sy = -it.sy;
            }
        });
        ui.menu_button("Modo de mezcla", |ui| {
            for b in Blend::ALL {
                ui.selectable_value(&mut items[i].blend, *b, b.label());
            }
        });
        ui.menu_button("Filtro de escala", |ui| {
            for b in Scaling::ALL {
                ui.selectable_value(&mut items[i].scaling, *b, b.label());
            }
        });
        ui.menu_button("Orden", |ui| {
            for (t, to) in [("Traer adelante de todo", 0), ("Subir", i.saturating_sub(1)), ("Bajar", i + 1), ("Mandar atrás de todo", usize::MAX)] {
                if ui.button(t).clicked() {
                    let it = items.remove(i);
                    items.insert(to.min(items.len()), it);
                }
            }
        });
        let i = items.iter().position(|it| it.id == self.selected).unwrap();
        ui.checkbox(&mut items[i].locked, "Bloquear");
        if ui.button("Duplicar").clicked() {
            let it = Item { id: next, x: items[i].x + 40., y: items[i].y + 40., ..items[i].clone() };
            items.insert(i, it);
            (self.p.next_id, self.selected) = (next + 1, next);
        }
        if ui.button(RichText::new("Quitar").color(RED)).clicked() {
            self.remove_selected();
        }
        if let Some(d) = open {
            self.open(d);
        }
    }

    fn remove_selected(&mut self) {
        let (scene, id) = (self.p.editing(), self.selected);
        if let Some(s) = self.p.scene_mut(scene) {
            s.items.retain(|i| i.id != id);
        }
        self.p.collect_unused();
        self.selected = 0;
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.capture.is_some() {
            return;
        }
        use egui::{Key, Modifiers};
        let key = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if key(Modifiers::CTRL | Modifiers::SHIFT, Key::Z) || key(Modifiers::CTRL, Key::Y) {
            self.step(false);
        }
        if key(Modifiers::CTRL, Key::Z) {
            self.step(true);
        }
        if key(Modifiers::NONE, Key::F1) {
            self.dialog = Some(Dialog::Guide);
        }
        if self.dialog.is_some() || self.tab != Tab::Studio {
            return;
        }
        if key(Modifiers::NONE, Key::Delete) {
            self.remove_selected();
        }
        let (scene, id) = (self.p.editing(), self.selected);
        let Some(it) = self.p.scene_mut(scene).and_then(|s| s.items.iter_mut().find(|i| i.id == id && !i.locked)) else { return };
        for (m, step) in [(Modifiers::SHIFT, 10.), (Modifiers::NONE, 1.)] {
            for (k, dx, dy) in [(Key::ArrowLeft, -1., 0.), (Key::ArrowRight, 1., 0.), (Key::ArrowUp, 0., -1.), (Key::ArrowDown, 0., 1.)] {
                if key(m, k) {
                    (it.x, it.y) = (it.x + dx * step, it.y + dy * step);
                }
            }
        }
    }

    fn show_toasts(&mut self, ctx: &egui::Context, area: Rect) {
        self.toasts.retain(|t| t.2.elapsed() < Duration::from_secs(if t.1 { 10 } else { 4 }));
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new("avisos".into()).order(egui::Order::Foreground).fixed_pos(pos2(area.right() - 16., area.top() + 16.)).pivot(Align2::RIGHT_TOP).show(ctx, |ui| {
            let mut close = None;
            for (i, (text, error, _)) in self.toasts.iter().enumerate() {
                let edge = if *error { RED } else { ACCENT };
                egui::Frame::new().fill(FIELD).stroke(Stroke::new(1., edge)).corner_radius(8).inner_margin(10).show(ui, |ui| {
                    ui.set_max_width(360.);
                    if ui.add(egui::Label::new(text).wrap().sense(Sense::click())).clicked() {
                        close = Some(i);
                    }
                });
            }
            if let Some(i) = close {
                self.toasts.remove(i);
            }
        });
    }

    // ---------------------------------------------------------------- paneles

    /// La vista previa y los paneles alrededor. Devuelve dónde quedó la vista previa.
    fn studio(&mut self, ui: &mut Ui) -> Rect {
        let all = ui.available_rect_before_wrap();
        let area = all.shrink2(vec2(8., 0.));
        let kit = self.p.settings.kit.enabled;
        for (bar, r) in self.layout.arrange(area, kit).bars {
            let resp = ui.interact(r, ui.id().with(bar), Sense::drag());
            if resp.hovered() || resp.dragged() {
                let flat = bar.flat(&self.layout);
                ui.ctx().set_cursor_icon(if flat { CursorIcon::ResizeVertical } else { CursorIcon::ResizeHorizontal });
                let line = if flat { vec2(r.width(), 2.) } else { vec2(2., r.height()) };
                ui.painter().rect_filled(Rect::from_center_size(r.center(), line), 1, ACCENT);
            }
            if let (true, Some(at)) = (resp.dragged(), resp.interact_pointer_pos()) {
                self.layout.pull(bar, at, area, kit);
            }
        }
        let placed = self.layout.arrange(area, kit);
        ui.scope_builder(UiBuilder::new().max_rect(placed.center), |ui| self.previews(ui));
        for crate::panes::Spot { front, tabs, rect } in &placed.spots {
            let (pane, mut r) = (*front, *rect);
            ui.painter().rect_filled(r, 10, CARD);
            if tabs.len() > 1 {
                let strip = r.with_min_y(r.bottom() - 28.);
                r.max.y = strip.top();
                let wide = (strip.width() / tabs.len() as f32).min(130.);
                for (i, &tab) in tabs.iter().enumerate() {
                    let t = Rect::from_min_size(strip.min + vec2(i as f32 * wide, 0.), vec2(wide, strip.height())).shrink2(vec2(3., 3.));
                    let resp = grab(ui.interact(t, ui.id().with(("pestaña", tab)), Sense::click_and_drag()), tab);
                    let fill = if tab == pane { ACCENT.gamma_multiply(0.45) } else if resp.hovered() { FIELD } else { Color32::TRANSPARENT };
                    ui.painter().rect_filled(t, 6, fill);
                    let text = egui::Label::new(RichText::new(tab.label()).color(if tab == pane { Color32::WHITE } else { DIM })).truncate();
                    ui.scope_builder(UiBuilder::new().max_rect(t.shrink2(vec2(4., 0.))).layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight)), |ui| ui.add(text));
                    if resp.clicked() {
                        self.layout.bring(tab);
                    }
                }
            }
            // estos no tienen título: se agarran de la tirita de arriba
            let bare = matches!(pane, Pane::Controls | Pane::Chat | Pane::Usage);
            let body = if bare { r.with_min_y(r.top() + 14.) } else { r.shrink(10.) };
            if bare {
                let strip = r.with_max_y(body.top());
                let resp = grab(ui.interact(strip, ui.id().with(("agarrar", pane)), Sense::drag()), pane);
                let color = if resp.hovered() { Color32::WHITE } else { DIM.gamma_multiply(0.6) };
                for x in [-8., 0., 8.] {
                    ui.painter().circle_filled(strip.center() + vec2(x, 1.), 1.5, color);
                }
            }
            ui.scope_builder(UiBuilder::new().id_salt(pane).max_rect(body), |ui| {
                ui.set_clip_rect(r.intersect(ui.clip_rect()));
                match pane {
                    Pane::Scenes => self.scenes(ui),
                    Pane::Sources => self.sources(ui),
                    Pane::Mixer => self.mixer(ui),
                    Pane::Platforms => self.platforms(ui),
                    Pane::Controls => _ = ui.scope_builder(UiBuilder::new().max_rect(Rect::from_min_max(body.min + vec2(10., 0.), body.max - vec2(10., 10.))), |ui| self.controls(ui)),
                    Pane::Chat | Pane::Usage => {
                        self.kit_page(ui, body);
                        *if pane == Pane::Chat { &mut self.chat_at } else { &mut self.usage_at } = Some(body);
                    }
                }
            });
        }
        ui.allocate_rect(all, Sense::hover());

        if let (Some(pane), Some(at)) = (DragAndDrop::payload::<Pane>(ui.ctx()), ui.input(|i| i.pointer.latest_pos())) {
            let target = self.layout.target(&placed, *pane, at);
            if let Some((_, r)) = target {
                // en una capa propia, para verse también encima de las páginas web
                egui::Area::new("lugar".into()).order(egui::Order::Foreground).interactable(false).constrain(false).fixed_pos(r.min).show(ui.ctx(), |ui| {
                    ui.allocate_exact_size(r.size(), Sense::hover());
                    ui.painter().rect(r, 10, ACCENT.gamma_multiply(0.35), Stroke::new(2., ACCENT), egui::StrokeKind::Inside);
                });
            }
            if let (true, Some((to, _))) = (ui.input(|i| i.pointer.any_released()), target) {
                self.layout.place(*pane, to);
            }
        }
        placed.center
    }

    /// Imágenes y videos soltados desde el Explorador: cada uno, una fuente en la escena.
    fn dropped_files(&mut self, ui: &Ui) {
        for path in ui.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect::<Vec<_>>()) {
            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let Some(kind) = crate::dialogs::kind_of(&path) else {
                self.toast(format!("«{file}» no es una imagen, un video ni un audio."), true);
                continue;
            };
            let (id, name) = (self.p.new_id(), self.p.free_name(&file));
            self.p.sources.push(Source::new(id, &name, kind));
            self.add_item(id);
        }
    }

    /// Suma a otra escena una fuente de la que se está editando, igual de ubicada.
    fn copy_item(&mut self, at: usize, to: Id) {
        let (from, to) = (self.p.editing(), self.p.layout(to));
        let Some(it) = self.p.scene(from).and_then(|s| s.items.get(at)).cloned() else { return };
        let inner = self.p.source(it.source).and_then(|s| if let Kind::Scene { scene } = s.kind { Some(scene) } else { None });
        if to == from || inner.is_some_and(|s| self.p.would_loop(to, s)) {
            return;
        }
        let id = self.p.new_id();
        let Some(s) = self.p.scene_mut(to) else { return };
        s.items.insert(0, Item { id, ..it.clone() });
        let text = format!("«{}» se sumó a la escena {}.", self.p.source(it.source).map_or("", |s| &s.name), self.p.scene(to).map_or("", |s| &s.name));
        self.toast(text, false);
    }

    fn scenes(&mut self, ui: &mut Ui) {
        head(ui, Pane::Scenes, |ui| {
            if icon_button(ui, '\u{E710}', "Agregar una escena").clicked() {
                let (id, name) = (self.p.new_id(), self.p.free_name("Escena"));
                self.p.scenes.push(Scene { id, name: name.clone(), ..Default::default() });
                if self.p.studio { self.p.preview = id } else { self.p.program = id }
                self.open(Dialog::Rename(Target::Scene(id), name));
            }
        });
        let editing = self.p.chosen();
        let (mut open, mut remove, mut swap, mut copy) = (None, None, None, None);
        let (mut moved, mut brought) = (None, None);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for i in 0..self.p.scenes.len() {
                let (id, name) = (self.p.scenes[i].id, self.p.scenes[i].name.clone());
                let live = self.p.studio && id == self.p.program;
                let text = RichText::new(&name);
                let r = row(ui, id == editing, |ui| {
                    if live {
                        dot(ui, RED);
                    }
                    ui.add(egui::Label::new(if live { text.color(RED) } else { text }).truncate());
                });
                if r.clicked() {
                    self.selected = 0;
                    if self.p.studio { self.p.preview = id } else { self.p.program = id }
                }
                if r.double_clicked() && self.p.studio {
                    self.act(Action::Transition);
                }
                reorder(ui, &r, SCENES, i, &mut moved);
                if let Some(at) = dragging(ui, SOURCES)
                    && under(ui, &r)
                    && id != editing
                {
                    ui.painter().rect_stroke(r.rect, 6, Stroke::new(1.5, ACCENT), egui::StrokeKind::Inside);
                    if ui.input(|i| i.pointer.any_released()) {
                        brought = Some((at, id));
                    }
                }
                r.context_menu(|ui| {
                    if ui.button("Renombrar").clicked() {
                        open = Some(Dialog::Rename(Target::Scene(id), name));
                    }
                    if ui.button("Filtros").clicked() {
                        open = Some(Dialog::Filters(Target::Scene(id), 0));
                    }
                    if ui.button("Transición propia…").clicked() {
                        open = Some(Dialog::Transition(Some(id)));
                    }
                    if ui.button("Duplicar").clicked() {
                        copy = Some(i);
                    }
                    if ui.add_enabled(i > 0, egui::Button::new("Subir")).clicked() {
                        swap = Some((i, i - 1));
                    }
                    if ui.add_enabled(i + 1 < self.p.scenes.len(), egui::Button::new("Bajar")).clicked() {
                        swap = Some((i, i + 1));
                    }
                    if ui.add_enabled(self.p.scenes.len() > 1, egui::Button::new(RichText::new("Borrar").color(RED))).clicked() {
                        remove = Some(id);
                    }
                });
            }
        });
        if let Some((at, to)) = brought {
            self.copy_item(at, to);
        }
        if let Some((a, b)) = swap {
            self.p.scenes.swap(a, b);
        }
        if let Some(i) = copy {
            let mut s = self.p.scenes[i].clone();
            (s.id, s.name) = (self.p.new_id(), self.p.free_name(&s.name));
            s.items.iter_mut().for_each(|it| it.id = self.p.new_id());
            if let Some(mut v) = self.p.vertical(self.p.scenes[i].id).and_then(|v| self.p.scene(v)).cloned() {
                (v.id, s.vertical) = (self.p.new_id(), self.p.next_id - 1);
                v.items.iter_mut().for_each(|it| it.id = self.p.new_id());
                let (old, new) = (Kind::Scene { scene: self.p.scenes[i].id }, Kind::Scene { scene: s.id });
                let own = self.p.sources.iter().find(|x| x.kind == old).map(|x| x.id);
                if v.items.iter().any(|it| Some(it.source) == own) {
                    // la escena entera que lleva adentro pasa a ser la copia
                    let (id, name) = (self.p.new_id(), self.p.free_name(&format!("{} (escena)", s.name)));
                    self.p.sources.push(Source::new(id, &name, new));
                    v.items.iter_mut().filter(|it| Some(it.source) == own).for_each(|it| it.source = id);
                }
                self.p.verticals.push(v);
            }
            self.p.scenes.insert(i + 1, s);
        }
        shift(&mut self.p.scenes, moved);
        if let Some(id) = remove {
            self.p.remove_scene(id);
        }
        if let Some(d) = open {
            self.open(d);
        }
    }

    /// Agrega una fuente nueva arriba de todo en la escena y abre sus propiedades.
    fn add_source(&mut self, kind: Kind) {
        let name = match &kind {
            Kind::Scene { scene } => self.p.scene(*scene).map_or(String::new(), |s| format!("{} (escena)", s.name)),
            k => k.label().to_string(),
        };
        let (id, name) = (self.p.new_id(), self.p.free_name(&name));
        let nested = matches!(kind, Kind::Scene { .. });
        self.p.sources.push(Source::new(id, &name, kind));
        self.add_item(id);
        if !nested {
            self.open(Dialog::Source(id));
        }
    }

    fn add_item(&mut self, source: Id) {
        let (id, scene) = (self.p.new_id(), self.p.editing());
        let autofit = self.p.source(source).is_some_and(|s| s.kind.has_video());
        if let Some(s) = self.p.scene_mut(scene) {
            s.items.insert(0, Item { id, source, autofit, ..Default::default() });
            self.selected = id;
        }
    }

    fn sources(&mut self, ui: &mut Ui) {
        let scene = self.p.editing();
        let here = self.p.scene(scene).and_then(|s| s.items.iter().position(|i| i.id == self.selected));
        head(ui, Pane::Sources, |ui| {
            let mut add = None;
            let mut reuse = None;
            ui.menu_button(icon('\u{E710}'), |ui| {
                for k in Kind::all() {
                    if ui.button(k.label()).clicked() {
                        add = Some(k);
                    }
                }
                ui.separator();
                ui.menu_button("Otra escena", |ui| {
                    for s in self.p.scenes.iter().filter(|s| !self.p.would_loop(scene, s.id)) {
                        if ui.button(&s.name).clicked() {
                            add = Some(Kind::Scene { scene: s.id });
                        }
                    }
                });
                ui.menu_button("Una que ya existe", |ui| {
                    let loops = |s: &Source| matches!(s.kind, Kind::Scene { scene: inner } if self.p.would_loop(scene, inner));
                    for s in self.p.sources.iter().filter(|s| !self.p.globals.contains(&s.id) && !loops(s)) {
                        if ui.button(&s.name).clicked() {
                            reuse = Some(s.id);
                        }
                    }
                });
            })
            .response
            .on_hover_text("Agregar una fuente");
            if let Some(k) = add {
                // si es otra vez la misma escena, se reusa la que hay
                match self.p.sources.iter().find(|s| matches!(k, Kind::Scene { .. }) && s.kind == k).map(|s| s.id) {
                    Some(id) => self.add_item(id),
                    None => self.add_source(k),
                }
            }
            if let Some(id) = reuse {
                self.add_item(id);
            }
            if let Some(i) = here {
                let n = self.p.scene(scene).unwrap().items.len();
                let source = self.p.scene(scene).unwrap().items[i].source;
                if icon_button(ui, '\u{E74D}', "Quitar (Supr)").clicked() {
                    self.remove_selected();
                } else if icon_button(ui, '\u{E713}', "Propiedades").clicked() {
                    self.open(Dialog::Source(source));
                } else if icon_button(ui, '\u{E71C}', "Filtros").clicked() {
                    self.open(Dialog::Filters(Target::Source(source), 0));
                } else if i > 0 && icon_button(ui, '\u{E70E}', "Subir").clicked() {
                    self.p.scene_mut(scene).unwrap().items.swap(i, i - 1);
                } else if i + 1 < n && icon_button(ui, '\u{E70D}', "Bajar").clicked() {
                    self.p.scene_mut(scene).unwrap().items.swap(i, i + 1);
                }
            }
        });
        let items = self.p.scene(scene).map_or(vec![], |s| s.items.iter().map(|i| (i.id, i.source, i.visible, i.locked)).collect());
        if items.is_empty() {
            ui.colored_label(DIM, "Esta escena está vacía. Agregá una pantalla, un juego o tu cámara con el +.");
            if self.p.scenes.len() == 1 && ui.button("Traer mis escenas de OBS…").clicked() {
                self.open(Dialog::Obs(crate::obs::collections(), None));
            }
        }
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let mut moved = None;
            for (at, (id, source, visible, locked)) in items.into_iter().enumerate() {
                let name = self.p.source(source).map_or(String::new(), |s| s.name.clone());
                let (mut eye, mut lock) = (false, false);
                let r = row(ui, id == self.selected, |ui| {
                    let quiet = |ui: &mut Ui, c, on: bool, help| {
                        ui.add(egui::Button::new(icon(c).color(if on { Color32::from_gray(220) } else { DIM })).frame(false)).on_hover_text(help).clicked()
                    };
                    eye = if visible { quiet(ui, '\u{E7B3}', true, "Ocultar") } else { quiet(ui, '\u{ED1A}', false, "Mostrar") };
                    lock = if locked { quiet(ui, '\u{E72E}', true, "Desbloquear") } else { quiet(ui, '\u{E785}', false, "Bloquear") };
                    let text = RichText::new(name);
                    ui.add(egui::Label::new(if visible { text } else { text.color(DIM) }).truncate());
                });
                if r.clicked() || r.secondary_clicked() {
                    self.selected = id;
                }
                if r.double_clicked() {
                    self.open(Dialog::Source(source));
                }
                if let Some(it) = self.p.scene_mut(scene).and_then(|s| s.items.iter_mut().find(|i| i.id == id)) {
                    it.visible ^= eye;
                    it.locked ^= lock;
                }
                reorder(ui, &r, SOURCES, at, &mut moved);
                r.context_menu(|ui| self.item_menu(ui));
            }
            if let Some(s) = self.p.scene_mut(scene) {
                shift(&mut s.items, moved);
            }
        });
    }

    fn mixer(&mut self, ui: &mut Ui) {
        head(ui, Pane::Mixer, |ui| {
            let mut add = None;
            ui.menu_button(icon('\u{E710}'), |ui| {
                for k in Kind::all().into_iter().filter(|k| !k.has_video()) {
                    if ui.button(k.label()).clicked() {
                        add = Some(k);
                    }
                }
            })
            .response
            .on_hover_text("Agregar audio que suena en todas las escenas");
            if let Some(k) = add {
                let (id, name) = (self.p.new_id(), self.p.free_name(k.label()));
                self.p.sources.push(Source::new(id, &name, k));
                self.p.globals.push(id);
                self.open(Dialog::Source(id));
            }
            if icon_button(ui, '\u{E713}', "Audio avanzado: pistas, monitoreo, retraso, balance").clicked() {
                self.open(Dialog::Audio);
            }
        });
        let mut shown = self.p.globals.clone();
        for id in self.p.visible_sources(self.p.program).into_iter().chain(self.p.visible_sources(self.p.editing())) {
            if !shown.contains(&id) {
                shown.push(id);
            }
        }
        let mut open = None;
        let mut remove = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for id in shown {
                let level = self.levels.get(&id).copied().unwrap_or([-90.; 2]);
                let global = self.p.globals.contains(&id);
                let Some(s) = self.p.source_mut(id).filter(|s| s.kind.has_audio()) else { continue };
                ui.horizontal(|ui| {
                    let (c, help) = if s.audio.muted { ('\u{E74F}', "Activar") } else { ('\u{E767}', "Silenciar") };
                    let b = egui::Button::new(icon(c).color(if s.audio.muted { RED } else { Color32::from_gray(230) })).frame(false);
                    if ui.add(b).on_hover_text(help).clicked() {
                        s.audio.muted = !s.audio.muted;
                    }
                    ui.add(egui::Label::new(&s.name).truncate());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button(icon('\u{E712}'), |ui| {
                            if ui.button("Propiedades").clicked() {
                                open = Some(Dialog::Source(id));
                            }
                            if ui.button("Filtros").clicked() {
                                open = Some(Dialog::Filters(Target::Source(id), 0));
                            }
                            if ui.button("Audio avanzado").clicked() {
                                open = Some(Dialog::Audio);
                            }
                            if ui.button("Renombrar").clicked() {
                                open = Some(Dialog::Rename(Target::Source(id), s.name.clone()));
                            }
                            if global && ui.button(RichText::new("Quitar").color(RED)).clicked() {
                                remove = Some(id);
                            }
                        });
                        let db = if s.audio.db <= -60. { "−∞ dB".into() } else { format!("{:.1} dB", s.audio.db) };
                        ui.colored_label(DIM, db);
                    });
                });
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 11.), Sense::hover());
                for (c, l) in level.iter().enumerate() {
                    meter(ui, Rect::from_min_size(r.min + vec2(0., c as f32 * 6.), vec2(r.width(), 4.)), *l, s.audio.muted);
                }
                let mut v = s.audio.db.max(-60.);
                ui.spacing_mut().slider_width = ui.available_width() - 8.;
                let slider = ui.add(egui::Slider::new(&mut v, -60. ..=12.).show_value(false)).on_hover_text("Volumen. Doble clic: 0 dB");
                if slider.double_clicked() {
                    s.audio.db = 0.;
                } else if slider.changed() {
                    s.audio.db = if v <= -60. { -100. } else { v };
                }
                ui.add_space(4.);
            }
        });
        if let Some(id) = remove {
            self.p.globals.retain(|g| *g != id);
            self.p.collect_unused();
        }
        if let Some(d) = open {
            self.open(d);
        }
    }

    fn platforms(&mut self, ui: &mut Ui) {
        head(ui, Pane::Platforms, |ui| {
            if icon_button(ui, '\u{E713}', "Cuentas y claves de cada plataforma").clicked() {
                self.open_page("/config");
            }
            if icon_button(ui, '\u{E70F}', "Título y categoría").clicked() {
                self.open_page("/canal");
            }
        });
        let k = self.sh.kit.lock().clone();
        if !k.ready() {
            ui.colored_label(DIM, "Arrancando…");
            return;
        }
        if k.state["ffmpeg"] == false {
            ui.colored_label(RED, "Falta instalar ffmpeg. En una terminal: winget install ffmpeg");
        }
        let empty = vec![];
        let list = k.state["destinations"].as_array().unwrap_or(&empty);
        if list.is_empty() {
            ui.colored_label(DIM, "Todavía no hay plataformas. Agregá Twitch, Kick o YouTube con el engranaje.");
        }
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for d in list {
                ui.horizontal(|ui| {
                    let mut on = d["enabled"].as_bool().unwrap_or(false);
                    if ui.checkbox(&mut on, "").changed() {
                        self.kit("/api/destinations/enable", json!({ "id": d["id"], "enabled": on }));
                    }
                    let (color, text) = match d["state"].as_str().unwrap_or("") {
                        "live" => (GREEN, format!("{} kbps", d["kbps"].as_f64().unwrap_or(0.) as u32)),
                        "error" => (RED, "error".into()),
                        _ => (DIM, String::new()),
                    };
                    dot(ui, color);
                    let name = d["name"].as_str().unwrap_or("");
                    ui.add(egui::Label::new(if d["vertical"] == true { format!("{name} · vertical") } else { name.into() }).truncate());
                    let r = ui.colored_label(color, text);
                    if let Some(e) = d["error"].as_str().filter(|e| !e.is_empty()) {
                        r.on_hover_text(e);
                    }
                });
            }
        });
    }

    fn controls(&mut self, ui: &mut Ui) {
        let (record, replay, paused, on_air) = {
            let o = self.sh.outputs.lock();
            (o.record.is_some(), o.replay.is_some(), o.paused, o.stream.as_ref().map(|s| clock(s.time())))
        };
        let kit = self.sh.kit.lock().clone();
        // texto, color, ayuda, si se puede tocar y qué hace (nada: elegir la transición)
        let mut all = vec![(if record { "Parar grabación" } else { "Grabar" }.to_string(), record.then_some(RED), "", true, Some(Action::ToggleRecord))];
        if record {
            all.push((if paused { "Seguir grabando" } else { "Pausar" }.into(), None, "", true, Some(Action::TogglePause)));
        }
        all.push((if replay { "Dejar de recordar".into() } else { format!("Recordar los últimos {} s", self.p.settings.replay_seconds) }, None, "Para guardar en un video algo que ya pasó, aunque no estés grabando", true, Some(Action::ToggleReplay)));
        if replay {
            all.push((format!("Guardar los últimos {} s", self.p.settings.replay_seconds), Some(ACCENT.gamma_multiply(0.6)), "", true, Some(Action::SaveReplay)));
        }
        if kit.ready() {
            let (text, a) = match kit.state["mode"].as_str() {
                Some("live") | None => ("Activar delay".to_string(), Action::Delay),
                Some("filler") => (format!("Cancelar el delay (faltan {:.0} s)", kit.state["filler_left"].as_f64().unwrap_or(0.)), Action::Live),
                _ => (format!("Volver al vivo (delay {:.0} s)", kit.state["delay"].as_f64().unwrap_or(0.)), Action::Live),
            };
            let busy = kit.state["busy"].as_str().is_some_and(|b| !b.is_empty());
            all.push((text, None, "Sin cortar la transmisión. Se configura en Ajustes → Delay.", !busy, Some(a)));
        }
        all.push((format!("Transición: {}", self.p.transition.kind.label()), None, "Cómo se pasa de una escena a otra, y cuánto tarda", true, None));

        let mut act = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let width = ui.available_width();
            let (text, fill) = match on_air {
                Some(t) => (format!("Cortar transmisión · {t}"), RED),
                None if self.streaming => ("Reconectando… (tocá para cortar)".into(), RED),
                None => ("Transmitir".into(), ACCENT),
            };
            if ui.add_sized([width, 36.], egui::Button::new(bold(&text).color(Color32::WHITE)).fill(fill)).clicked() {
                act = Some(Action::ToggleStream);
            }
            // de a dos si entran; el que queda solo ocupa todo el ancho
            for row in all.chunks(if width < 340. { 1 } else { 2 }) {
                ui.horizontal(|ui| {
                    let each = (width - ui.spacing().item_spacing.x * (row.len() - 1) as f32) / row.len() as f32;
                    for (text, fill, tip, on, does) in row {
                        let mut b = egui::Button::new(if fill.is_some() { bold(text).color(Color32::WHITE) } else { RichText::new(text) }).wrap();
                        if let Some(c) = fill {
                            b = b.fill(*c);
                        }
                        let mut r = ui.add_enabled_ui(*on, |ui| ui.add_sized([each, 30.], b)).inner;
                        if !tip.is_empty() {
                            r = r.on_hover_text(*tip);
                        }
                        if r.clicked() {
                            match does {
                                Some(a) => act = Some(*a),
                                None => self.open(Dialog::Transition(None)),
                            }
                        }
                    }
                });
            }
        });
        if let Some(a) = act {
            self.act(a);
        }
    }

    /// Sale, o pregunta antes si hay algo que se cortaría.
    fn quit(&mut self) {
        if self.sh.outputs.lock().any() || self.retry.is_some() || self.again.iter().any(Option::is_some) {
            self.dialog = Some(Dialog::Quit);
        } else {
            self.leave();
        }
    }

    pub fn leave(&mut self) {
        self.leaving = true;
    }
}

/// El bot en un color, y cómo está en cada plataforma. La que no tiene cuenta no cuenta como problema.
fn bot_health(b: &Value) -> (Color32, String) {
    if b.is_null() {
        return (YELLOW, "El bot no está corriendo: se abre solo en unos segundos".into());
    }
    let is = ["twitch", "kick"].map(|p| b[p].as_str().unwrap_or("sin conectar"));
    let mut used = is.iter().filter(|s| **s != "sin conectar").peekable();
    let c = if used.peek().is_none() { DIM } else if used.all(|s| *s == "conectado") { GREEN } else { YELLOW };
    (c, format!("Twitch: {} · Kick: {}", is[0], is[1]))
}

/// Todas apretadas, y ningún Ctrl, Shift, Alt o Win de más: así F9 y Ctrl+F9 son distintos.
fn pressed(keys: &[u16], down: impl Fn(u16) -> bool) -> bool {
    !keys.is_empty() && keys.iter().all(|k| down(*k)) && [0x10, 0x11, 0x12, 0x5B, 0x5C].iter().all(|m| keys.contains(m) || !down(*m))
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

const SCENES: &str = "escenas";
const SOURCES: &str = "fuentes";

/// Un renglón que se está arrastrando: de qué lista y cuál.
struct Row(&'static str, usize);

fn dragging(ui: &Ui, list: &str) -> Option<usize> {
    DragAndDrop::payload::<Row>(ui.ctx()).filter(|r| r.0 == list).map(|r| r.1)
}

/// El puntero está en ese renglón, contando la mitad del espacio hasta los vecinos.
fn under(ui: &Ui, r: &egui::Response) -> bool {
    let room = r.rect.expand2(vec2(0., ui.spacing().item_spacing.y / 2. + 0.5)).intersect(ui.clip_rect());
    ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| room.contains(p))
}

/// Deja arrastrar un renglón a otro lugar de su lista. En `moved` queda de dónde a dónde, para `shift`.
pub fn reorder(ui: &Ui, r: &egui::Response, list: &'static str, i: usize, moved: &mut Option<(usize, usize)>) {
    r.dnd_set_drag_payload(Row(list, i));
    if dragging(ui, list) == Some(i) {
        ui.painter().rect_stroke(r.rect, 6, Stroke::new(1., DIM), egui::StrokeKind::Inside);
    }
    let (Some(from), true) = (dragging(ui, list), under(ui, r)) else { return };
    let after = ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| p.y > r.rect.center().y);
    let gap = ui.spacing().item_spacing.y / 2.;
    let y = if after { r.rect.bottom() + gap } else { r.rect.top() - gap };
    ui.painter().hline(r.rect.x_range(), y, Stroke::new(2., ACCENT));
    if ui.input(|i| i.pointer.any_released()) {
        *moved = Some((from, i + after as usize));
    }
}

/// Lleva el elemento `from` adelante del que estaba en `to`.
pub fn shift<T>(list: &mut Vec<T>, moved: Option<(usize, usize)>) {
    let Some((from, to)) = moved.filter(|m| m.0 < list.len() && m.1 <= list.len()) else { return };
    let x = list.remove(from);
    list.insert(to - (from < to) as usize, x);
}

/// El título o la tirita de donde se agarra un panel.
fn grab(r: egui::Response, pane: Pane) -> egui::Response {
    r.dnd_set_drag_payload(pane);
    r.on_hover_cursor(CursorIcon::Grab)
}

fn head(ui: &mut Ui, pane: Pane, buttons: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        grab(ui.add(egui::Label::new(bold(pane.label())).sense(Sense::drag())), pane);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 3.;
            buttons(ui)
        });
    });
}

/// Un renglón de lista que se puede elegir.
fn row(ui: &mut Ui, selected: bool, add: impl FnOnce(&mut Ui)) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.), Sense::click_and_drag());
    let fill = if selected { ACCENT.gamma_multiply(0.45) } else if resp.hovered() { FIELD } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(r, 6, fill);
    ui.scope_builder(UiBuilder::new().max_rect(r.shrink2(vec2(8., 0.))).layout(egui::Layout::left_to_right(egui::Align::Center)), add);
    resp
}

fn meter(ui: &Ui, r: Rect, db: f32, muted: bool) {
    let x = |db: f32| r.left() + r.width() * ((db + 60.) / 60.).clamp(0., 1.);
    for (from, to, c) in [(-60., -20., GREEN), (-20., -9., YELLOW), (-9., 0., RED)] {
        let c = if muted { DIM } else { c };
        ui.painter().rect_filled(Rect::from_min_max(pos2(x(from), r.top()), pos2(x(to), r.bottom())), 0, c.gamma_multiply(0.18));
        if db > from {
            ui.painter().rect_filled(Rect::from_min_max(pos2(x(from), r.top()), pos2(x(db.min(to)), r.bottom())), 0, c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_land_where_the_line_shows() {
        let after = |from, to| {
            let mut v = vec!['a', 'b', 'c', 'd'];
            shift(&mut v, Some((from, to)));
            v.into_iter().collect::<String>()
        };
        assert_eq!([after(0, 2), after(3, 0), after(1, 4), after(1, 1), after(1, 2), after(9, 0)], ["bacd", "dabc", "acdb", "abcd", "abcd", "abcd"]);
    }

    #[test]
    fn the_bot_only_warns_about_the_accounts_in_use() {
        let of = |t, k| bot_health(&json!({ "twitch": t, "kick": k })).0;
        assert_eq!([of("conectado", "conectado"), of("conectado", "sin conectar")], [GREEN; 2]);
        assert_eq!([of("conectado", "reconectando"), of("vencida", "sin conectar"), bot_health(&Value::Null).0], [YELLOW; 3]);
        assert_eq!(of("sin conectar", "sin conectar"), DIM);
    }

    #[test]
    fn hotkeys_mind_the_modifiers() {
        let with = |down: &'static [u16]| move |k: u16| down.contains(&k);
        assert!(pressed(&[0x78], with(&[0x78])));
        assert!(!pressed(&[0x78], with(&[0x78, 0x11])) && !pressed(&[0x11, 0x78], with(&[0x78])));
        assert!(pressed(&[0x11, 0x78], with(&[0x78, 0x11, 0x41])) && !pressed(&[], with(&[])));
    }
}
