//! Páginas web con WebView2 (viene con Windows): las fuentes de navegador, capturadas con su transparencia, y los
//! paneles que van adentro de la ventana.
use crate::model::{Kind, data_dir};
use crate::{safe, win};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, CoreWebView2EnvironmentOptions, CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler, ProcessFailedEventHandler,
    WebMessageReceivedEventHandler, take_pwstr,
};
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::{Compositor, ContainerVisual};
use windows::Win32::Foundation::{COLORREF, E_POINTER, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::WinRT::{CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions};
use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, RGN_DIFF, SetWindowRgn};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER,
    RegisterClassW, SetWindowPos, ShowWindow, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};
use windows::core::{Error, HSTRING, Interface, PCWSTR, PWSTR, Result, w};
use windows_numerics::Vector2;

/// WebView2 se come los errores de lo que corre en sus avisos: se anotan antes de devolverlos.
fn told(r: Result<()>) -> Result<()> {
    r.inspect_err(|e| crate::log(&format!("Navegador: {e}. ¿Está instalado WebView2?")))
}

/// Arranca el entorno de WebView2; `ready` llega después, por la cola de mensajes del hilo que llama.
fn environment(folder: &str, args: &str, ready: impl FnOnce(ICoreWebView2Environment) + 'static) -> Result<()> {
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe { options.set_additional_browser_arguments(args.into()) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |r, env| {
        told(r)?;
        ready(env.ok_or_else(|| Error::from(E_POINTER))?);
        Ok(())
    }));
    unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &HSTRING::from(data_dir().join(folder).as_os_str()), &options, &done) }
}

type Slot = Arc<Mutex<Option<GraphicsCaptureItem>>>;

enum Order {
    Open(u64, Kind, Slot),
    Reload(u64),
    Show(u64, bool),
    Close(u64),
}

/// Una página que se dibuja sin ventana. `item` es lo que captura el motor, cuando está lista.
pub struct Page {
    id: u64,
    pub item: Slot,
    /// Las páginas nacen a la vista.
    pub shown: bool,
}

impl Page {
    pub fn open(kind: &Kind) -> Page {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let item = Slot::default();
        let _ = host().send(Order::Open(id, kind.clone(), item.clone()));
        Page { id, item, shown: true }
    }
    pub fn reload(&self) {
        let _ = host().send(Order::Reload(self.id));
    }
    /// Escondida sigue andando, pero no se dibuja.
    pub fn show(&mut self, on: bool) {
        if std::mem::replace(&mut self.shown, on) != on {
            let _ = host().send(Order::Show(self.id, on));
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = host().send(Order::Close(self.id));
    }
}

type Pages = Mutex<Vec<(u64, Kind, Slot)>>;

/// Un solo hilo, con su cola de mensajes, para todas las páginas. Si falla, otro las abre de nuevo.
fn host() -> &'static Sender<Order> {
    static HOST: OnceLock<Sender<Order>> = OnceLock::new();
    HOST.get_or_init(|| {
        let (tx, rx) = channel();
        let shared = Arc::new((Mutex::new(rx), Pages::default()));
        std::thread::spawn(move || {
            let mut wait = Duration::ZERO;
            loop {
                let (s, start) = (shared.clone(), Instant::now());
                let r = std::thread::spawn(move || run(&s.0.lock(), &s.1)).join(); // uno nuevo cada vez: las colas de Windows son por hilo
                wait = safe::next_wait(start.elapsed(), wait);
                if let Ok(Err(e)) = r {
                    crate::log(&format!("Navegador: {e}. ¿Está instalado WebView2? Se prueba de nuevo en {} s.", wait.as_secs()));
                }
                std::thread::sleep(wait);
            }
        });
        tx
    })
}

/// Avisa si se cae un proceso del navegador: `true` si fue el principal, que se lleva todas las páginas.
fn on_failure(web: &ICoreWebView2, f: impl Fn(bool) + 'static) -> Result<()> {
    let h = ProcessFailedEventHandler::create(Box::new(move |_, e| {
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        if let Some(e) = e {
            unsafe { e.ProcessFailedKind(&mut kind)? };
        }
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
            crate::log("Se cayó un proceso del navegador: se abre de nuevo.");
            f(kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED);
        }
        Ok(())
    }));
    unsafe { web.add_ProcessFailed(&h, &mut 0) }
}

struct Live {
    id: u64,
    window: HWND,
    controller: ICoreWebView2Controller,
    /// El visual tiene que vivir mientras se lo captura.
    _visual: ContainerVisual,
}

impl Drop for Live {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
            let _ = DestroyWindow(self.window);
        }
    }
}

fn run(orders: &Receiver<Order>, pages: &Pages) -> Result<()> {
    let options = DispatcherQueueOptions {
        dwSize: size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_STA,
    };
    unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).ok()? };
    let _queue: DispatcherQueueController = unsafe { CreateDispatcherQueueController(options)? };
    let compositor = Compositor::new()?;
    let env: Rc<RefCell<Option<ICoreWebView2Environment>>> = Rc::default();
    let e = env.clone();
    // nunca están a la vista: sin esto el navegador las frenaría por estar tapadas
    let args = "--disable-features=CalculateNativeWinOcclusion --disable-background-timer-throttling --disable-renderer-backgrounding \
                --disable-backgrounding-occluded-windows --autoplay-policy=no-user-gesture-required";
    environment("webview-fuentes", args, move |v| *e.borrow_mut() = Some(v))?;

    let live: Rc<RefCell<Vec<Live>>> = Rc::default();
    let (mut waiting, mut closed) = (pages.lock().clone(), vec![]);
    let failed = Failed::default();
    let start = Instant::now();
    loop {
        unsafe { MsgWaitForMultipleObjectsEx(None, 10, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        win::pump();
        for o in orders.try_iter() {
            match o {
                Order::Open(id, kind, slot) => {
                    pages.lock().push((id, kind.clone(), slot.clone()));
                    waiting.push((id, kind, slot));
                }
                Order::Reload(id) => {
                    if let Some(l) = live.borrow().iter().find(|l| l.id == id) {
                        let _ = unsafe { l.controller.CoreWebView2().and_then(|w| w.Reload()) };
                    }
                }
                Order::Show(id, on) => {
                    if let Some(l) = live.borrow().iter().find(|l| l.id == id) {
                        let _ = unsafe { l.controller.SetIsVisible(on) };
                    }
                }
                Order::Close(id) => {
                    pages.lock().retain(|w| w.0 != id);
                    waiting.retain(|w| w.0 != id);
                    closed.push(id); // puede estar todavía creándose
                }
            }
        }
        live.borrow_mut().retain(|l| !closed.contains(&l.id));
        for (id, all) in failed.take() {
            if all {
                return Err(Error::new(E_POINTER, "se cerró el navegador"));
            }
            if let Some(l) = live.borrow().iter().find(|l| l.id == id) {
                let _ = unsafe { l.controller.CoreWebView2().and_then(|w| w.Reload()) };
            }
        }
        if env.borrow().is_none() && start.elapsed() > Duration::from_secs(30) {
            return Err(Error::new(E_POINTER, "no arrancó"));
        }
        if let Some(env) = env.borrow().as_ref() {
            for (id, kind, slot) in waiting.drain(..) {
                if let Err(e) = open(env, &compositor, (id, kind, slot), live.clone(), failed.clone()) {
                    crate::log(&format!("Navegador: {e}"));
                }
            }
        }
    }
}

type Failed = Rc<RefCell<Vec<(u64, bool)>>>;

fn open(env: &ICoreWebView2Environment, compositor: &Compositor, (id, kind, slot): (u64, Kind, Slot), live: Rc<RefCell<Vec<Live>>>, failed: Failed) -> Result<()> {
    let window = win::plain_window("", 16, 16, false);
    let compositor = compositor.clone();
    let done = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(move |r, c| {
        told((|| {
            r?;
            let c = c.ok_or_else(|| Error::from(E_POINTER))?;
            let (controller, visual) = setup(&compositor, &c, &kind)?;
            on_failure(&unsafe { controller.CoreWebView2()? }, move |all| failed.borrow_mut().push((id, all)))?;
            *slot.lock() = Some(GraphicsCaptureItem::CreateFromVisual(&visual)?);
            live.borrow_mut().push(Live { id, window, controller, _visual: visual });
            Ok(())
        })())
    }));
    unsafe { env.cast::<ICoreWebView2Environment3>()?.CreateCoreWebView2CompositionController(window, &done) }
}

fn setup(compositor: &Compositor, c: &ICoreWebView2CompositionController, kind: &Kind) -> Result<(ICoreWebView2Controller, ContainerVisual)> {
    let Kind::Browser { url, w, h, css, mute, .. } = kind else { return Err(E_POINTER.into()) };
    let (w, h) = ((*w).clamp(1, 8192), (*h).clamp(1, 8192));
    let visual = compositor.CreateContainerVisual()?;
    visual.SetSize(Vector2 { X: w as f32, Y: h as f32 })?;
    let controller: ICoreWebView2Controller = c.cast()?;
    unsafe {
        c.SetRootVisualTarget(&visual)?;
        // un píxel de la página es uno de la fuente, sin importar la escala de Windows
        let c3: ICoreWebView2Controller3 = controller.cast()?;
        c3.SetShouldDetectMonitorScaleChanges(false)?;
        c3.SetRasterizationScale(1.)?;
        c3.SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS)?;
        c3.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 0, R: 0, G: 0, B: 0 })?;
        controller.SetBounds(RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 })?;
        controller.SetIsVisible(true)?;
        let web = controller.CoreWebView2()?;
        web.cast::<ICoreWebView2_8>()?.SetIsMuted(*mute)?;
        let script = format!(
            "addEventListener('DOMContentLoaded', () => {{ const s = document.createElement('style'); s.textContent = {}; document.head.append(s) }})",
            serde_json::Value::from(css.as_str())
        );
        let url = HSTRING::from(url.as_str());
        let w2 = web.clone();
        // recién cuando el CSS quedó puesto se abre la página
        let added = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |_, _| w2.Navigate(&url)));
        web.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script), &added)?;
    }
    Ok((controller, visual))
}

/// Paneles adentro de la ventana principal. Todo en el hilo de la interfaz.
#[derive(Default)]
pub struct Docks {
    env: Rc<RefCell<Option<ICoreWebView2Environment>>>,
    /// Lo que pidieron las páginas con postMessage.
    pub said: Rc<RefCell<Vec<String>>>,
    asked: bool,
    /// Se cayó un proceso del navegador: hay que armar los paneles de nuevo.
    broken: Rc<Cell<bool>>,
    times: u32,
}

/// Con el fondo de los paneles: el de las ventanas comunes es claro, y se llega a ver antes que la página.
fn dock_class() -> PCWSTR {
    static MADE: std::sync::Once = std::sync::Once::new();
    unsafe extern "system" fn plain(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, m, wp, lp) }
    }
    let name = w!("RustObsPanel");
    MADE.call_once(|| unsafe {
        let brush = CreateSolidBrush(COLORREF(0x15_10_10)); // azul, verde, rojo
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: name, hbrBackground: brush, ..Default::default() });
    });
    name
}

#[derive(Default)]
pub struct Dock {
    /// La `times` de `Docks` con la que se armó.
    made: u32,
    /// Se carga aunque todavía no se vea.
    pub eager: bool,
    controller: Rc<RefCell<Option<ICoreWebView2Controller>>>,
    asked: bool,
    url: String,
    shown: Option<[i32; 4]>,
    /// La primera página ya cargó. Antes no se muestra: se vería un pantallazo.
    ready: Rc<Cell<bool>>,
    visible: bool,
    /// La página va en una ventana propia, para poder recortarla.
    host: HWND,
    holes: Vec<[i32; 4]>,
}

impl Docks {
    /// Muestra la página en esa parte de la ventana (píxeles: izquierda, arriba, derecha, abajo), o la esconde. Windows la dibuja
    /// encima de todo lo nuestro: en `holes` se recorta, para que se vea y se pueda tocar lo que flota ahí.
    pub fn show(&mut self, dock: &mut Dock, parent: HWND, url: &str, place: Option<[i32; 4]>, holes: &[[i32; 4]], round: i32) {
        if self.broken.take() {
            (self.asked, self.times) = (false, self.times + 1);
            self.env.take();
        }
        if dock.made != self.times {
            if let Some(c) = dock.controller.take() {
                let _ = unsafe { c.Close() };
            }
            if !dock.host.is_invalid() {
                let _ = unsafe { DestroyWindow(dock.host) };
            }
            *dock = Dock { made: self.times, eager: dock.eager, ..Dock::default() };
        }
        if place.is_none() && !dock.asked && !dock.eager {
            return;
        }
        if !self.asked {
            self.asked = true;
            let e = self.env.clone();
            // las alertas del chat suenan sin tener que tocarlo antes, y también con el chat atrás de otra pestaña
            let args = "--autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-features=IntensiveWakeUpThrottling";
            if let Err(e) = environment("webview-paneles", args, move |v| *e.borrow_mut() = Some(v)) {
                crate::log(&format!("Paneles: {e}. ¿Está instalado WebView2?"));
            }
        }
        if let (false, Some(env)) = (dock.asked, self.env.borrow().as_ref()) {
            dock.asked = true;
            let style = WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
            match unsafe { CreateWindowExW(Default::default(), dock_class(), PCWSTR::null(), style, 0, 0, 1, 1, Some(parent), None, None, None) } {
                Ok(h) => dock.host = h,
                Err(e) => return crate::log(&format!("Paneles: {e}")),
            }
            let (slot, broken, said, ready) = (dock.controller.clone(), self.broken.clone(), self.said.clone(), dock.ready.clone());
            let done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |r, c| {
                r?;
                if let Some(c) = &c {
                    let web = unsafe { c.CoreWebView2()? };
                    on_failure(&web, move |_| broken.set(true))?;
                    let heard = WebMessageReceivedEventHandler::create(Box::new(move |_, e| {
                        let (Some(e), mut text) = (e, PWSTR::null()) else { return Ok(()) };
                        unsafe { e.TryGetWebMessageAsString(&mut text)? };
                        said.borrow_mut().push(take_pwstr(text));
                        Ok(())
                    }));
                    let loaded = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                        ready.set(true); // también si falló: que se vea por qué
                        Ok(())
                    }));
                    unsafe {
                        web.add_NavigationCompleted(&loaded, &mut 0)?;
                        web.add_WebMessageReceived(&heard, &mut 0)?;
                        // sin esto, cada página parpadea en blanco al abrir
                        c.cast::<ICoreWebView2Controller2>()?.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: 0x10, G: 0x10, B: 0x15 })?;
                    }
                }
                *slot.borrow_mut() = c;
                Ok(())
            }));
            let _ = unsafe { env.CreateCoreWebView2Controller(dock.host, &done) };
        }
        let c = dock.controller.borrow();
        let Some(c) = c.as_ref() else { return };
        unsafe {
            if place != dock.shown {
                dock.shown = place;
                if let Some([left, top, right, bottom]) = place {
                    let (w, h) = (right - left, bottom - top);
                    let _ = SetWindowPos(dock.host, None, left, top, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
                    let _ = c.SetBounds(RECT { left: 0, top: 0, right: w, bottom: h });
                }
            }
            let visible = place.is_some() && dock.ready.get();
            if visible != dock.visible {
                dock.visible = visible;
                let _ = c.SetIsVisible(visible);
                let _ = ShowWindow(dock.host, if visible { SW_SHOWNA } else { SW_HIDE });
            }
            if let Some([left, top, right, bottom]) = place {
                let holes: Vec<_> = holes
                    .iter()
                    .filter(|h| h[0] < right && h[2] > left && h[1] < bottom && h[3] > top)
                    .map(|h| [h[0] - left, h[1] - top, h[2] - left, h[3] - top])
                    .collect();
                if holes != dock.holes {
                    let all = (!holes.is_empty()).then(|| CreateRectRgn(0, 0, 1 << 15, 1 << 15)); // sobra: la ventana corta antes
                    for [l, t, r, b] in &holes {
                        let hole = CreateRoundRectRgn(*l, *t, *r + 1, *b + 1, round, round);
                        CombineRgn(all, all, Some(hole), RGN_DIFF);
                        let _ = DeleteObject(hole.into());
                    }
                    SetWindowRgn(dock.host, all, true);
                    dock.holes = holes;
                }
            }
            if dock.url != url {
                dock.url = url.into();
                let _ = c.CoreWebView2().and_then(|w| w.Navigate(&HSTRING::from(url)));
            }
        }
    }
}

impl Dock {
    /// Abre la ayuda de la página: el signo de pregunta está en la ventana.
    pub fn help(&self) {
        if let Some(c) = self.controller.borrow().as_ref() {
            let _ = unsafe { c.CoreWebView2().and_then(|w| w.ExecuteScript(&HSTRING::from("dispatchEvent(new Event('ayuda'))"), None)) };
        }
    }
    pub fn url(&self) -> &str {
        &self.url
    }
    /// Vuelve a cargar la página: por ejemplo, cuando el panel recién terminó de arrancar.
    pub fn reload(&mut self) {
        self.url.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capture::Capture, gpu::Gpu};

    #[test]
    fn captures_a_page_with_its_transparency() {
        let _ = wasapi::initialize_mta();
        let html = "data:text/html,<body style='margin:0'><div style='width:100px;height:100px;background:rgb(0 255 0/50%25)'>";
        let page = Page::open(&Kind::Browser { url: html.into(), w: 200, h: 100, css: String::new(), reload: false, mute: true });
        let gpu = Gpu::new().unwrap();
        let (mut cap, limit) = (None::<Capture>, Instant::now() + Duration::from_secs(20));
        let mut seen = vec![];
        while Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(50));
            if let Some(item) = page.item.lock().take() {
                cap = Some(Capture::new(&gpu, item, false, None, None).unwrap());
            }
            if let Some(c) = &mut cap {
                c.poll(&gpu).unwrap();
                if let Some(t) = &c.tex {
                    let px = gpu.download(t).unwrap();
                    let at = |x: usize| <[u8; 4]>::try_from(&px[(50 * t.w as usize + x) * 4..][..4]).unwrap();
                    seen = vec![at(50), at(150)];
                    if matches!(seen[0], [0, 127..=128, 0, 127..=128]) && seen[1] == [0; 4] {
                        return;
                    }
                }
            }
        }
        panic!("{} {seen:?}", cap.is_some());
    }
}
