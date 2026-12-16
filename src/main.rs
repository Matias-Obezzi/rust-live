//! Rust Live: estudio de streaming para Windows.
#![windows_subsystem = "windows"]

mod agent;
mod obs;
mod audio;
mod browser;
mod capture;
mod dialogs;
mod dsp;
mod edit;
mod engine;
mod filters;
mod game;
mod gpu;
mod guardian;
mod guide;
mod kit;
mod model;
mod nvenc;
mod obsws;
mod output;
mod panes;
mod platforms;
mod safe;
mod text;
mod tray;
mod ui;
mod video;
mod vst;
mod vst2;
mod win;

use model::{Action, Id, Project};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64};
use std::sync::mpsc::{Receiver, Sender, channel};
use parking_lot::{Mutex, RwLock};
use std::sync::Arc;

/// Pedidos a la interfaz, que es la única que cambia el proyecto.
pub enum Cmd {
    Do(Action),
    Preview(Id),
    Volume(Id, f32),
    VstState { source: Id, filter: Id, state: String },
    Error(String),
    Info(String),
    /// Salir, preguntando antes si hay algo andando.
    Quit,
    /// Una colección de OBS ya leída, con los dispositivos de esta PC.
    Import(Box<(serde_json::Value, obs::Devices)>),
    /// Lo que pide un agente por el MCP: solo la interfaz sabe qué está andando.
    Agent(serde_json::Value, std::sync::mpsc::SyncSender<kit::Res<serde_json::Value>>),
    /// Avisa cuando todo lo mandado antes ya está aplicado.
    Done(std::sync::mpsc::SyncSender<()>),
}

#[derive(Clone, Default)]
pub struct Stats {
    pub fps: f32,
    pub render_ms: f32,
    /// Cuadros que el motor no llegó a dibujar a tiempo.
    pub lagged: u64,
    pub cpu: f32,
    pub memory: f32,
}

/// Lo que comparten los hilos.
pub struct Shared {
    project: RwLock<Arc<Project>>,
    pub feeds: Mutex<HashMap<Id, Arc<audio::Feed>>>,
    pub meters: Mutex<HashMap<Id, [f32; 2]>>,
    pub sizes: Mutex<HashMap<Id, (f32, f32)>>,
    pub outputs: Mutex<output::Outputs>,
    /// Texturas del programa y de la vista previa, para abrir desde la interfaz.
    pub views: Mutex<[isize; 2]>,
    pub stats: Mutex<Stats>,
    pub kit: Mutex<platforms::Kit>,
    pub restart: Mutex<Vec<Id>>,
    pub screenshot: Mutex<Option<PathBuf>>,
    /// Última vez que la interfaz mostró el programa: si nadie lo mira, no se le manda.
    pub seen: Mutex<std::time::Instant>,
    /// Hay un proyector abierto: el programa va con todos sus cuadros.
    pub projecting: AtomicBool,
    /// Fuente y filtro cuya ventana de VST hay que abrir.
    pub open_vst: Mutex<Option<(Id, Id)>>,
    /// El próximo cambio de escena va sin transición.
    pub cut: AtomicBool,
    pub quit: AtomicBool,
    /// Se quiere estar transmitiendo, aunque justo se esté reconectando.
    pub on_air: AtomicBool,
    /// Vueltas del motor y del audio, y la ventana: con eso se ve si algo se colgó.
    pub beats: [AtomicU64; 2],
    pub window: AtomicIsize,
    /// La ventana ya se mostró por primera vez.
    pub shown: AtomicBool,
    /// Hay ícono al lado del reloj: se puede esconder la ventana.
    pub tray: AtomicBool,
    cmds: Sender<Cmd>,
}

impl Shared {
    pub fn new(p: Project) -> (Arc<Shared>, Receiver<Cmd>) {
        let (cmds, rx) = channel();
        let sh = Shared {
            project: RwLock::new(Arc::new(p)),
            feeds: Mutex::default(),
            meters: Mutex::default(),
            sizes: Mutex::default(),
            outputs: Mutex::default(),
            views: Mutex::default(),
            stats: Mutex::default(),
            kit: Mutex::default(),
            restart: Mutex::default(),
            screenshot: Mutex::default(),
            seen: Mutex::new(std::time::Instant::now()),
            projecting: AtomicBool::new(false),
            open_vst: Mutex::default(),
            cut: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            on_air: AtomicBool::new(false),
            beats: Default::default(),
            window: AtomicIsize::new(0),
            shown: AtomicBool::new(false),
            tray: AtomicBool::new(false),
            cmds,
        };
        (Arc::new(sh), rx)
    }
    pub fn project(&self) -> Arc<Project> {
        self.project.read().clone()
    }
    pub fn publish(&self, p: Arc<Project>) {
        *self.project.write() = p;
    }
    pub fn send(&self, c: Cmd) {
        let _ = self.cmds.send(c);
    }
}

pub fn log(text: &str) {
    use std::io::Write;
    static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
    let mut f = FILE.lock();
    if f.is_none() {
        // uno por proceso: el del estudio es rust-obs.log, los demás llevan su nombre
        let part = match std::env::args().nth(1).as_deref() {
            Some("--estudio") => String::new(),
            None | Some("--adoptar") => "-guardian".into(),
            Some(p) => p.replacen("--", "-", 1),
        };
        let path = model::data_dir().join(format!("rust-obs{part}.log"));
        let _ = std::fs::rename(&path, path.with_extension("anterior.log"));
        *f = std::fs::File::create(path).ok();
    }
    let line = format!("{} {text}", output::stamp());
    let _ = writeln!(std::io::stderr(), "{line}");
    if let Some(f) = f.as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

/// Para lo que se reintenta a cada rato: no repite el mismo mensaje.
pub fn log_once(text: &str) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(vec![]);
    let mut seen = SEEN.lock();
    if !seen.iter().any(|s| s == text) {
        seen.push(text.into());
        log(text);
    }
}

fn main() {
    std::panic::set_hook(Box::new(|i| log(&format!("Error interno: {i}"))));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    let role = args.first().map_or("", String::as_str);
    if matches!(role, "" | "--adoptar") {
        return guardian::main(args.get(1).and_then(|p| p.parse().ok()));
    }
    win::die_with_me();
    match role {
        "--nucleo" => kit::core::main(has("--recuperado")),
        "--vst" => vst::main(args.get(1).map_or("", String::as_str)),
        "--panel" => kit::panel::main(),
        "--bot" => kit::bot::main(),
        "--estudio" => studio(),
        _ => log(&format!("Opción desconocida: {role}")),
    }
}

/// El proceso de la interfaz, el motor, el audio y las salidas.
fn studio() {
    use windows::Win32::System::Threading::{ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass};
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) }; // como OBS: con la PC a full no se traba lo que sale al aire
    unsafe { windows::Win32::Media::timeBeginPeriod(1) }; // esperas de 1 ms: sin esto son de 15
    let (sh, rx) = Shared::new(model::load());
    // antes que nada: si el estudio se cayó al aire, el núcleo no tiene que creer que se cortó a propósito
    sh.on_air.store(ui::before()["transmitiendo"] == true, std::sync::atomic::Ordering::Relaxed);
    std::thread::spawn(output::auto_encoder); // así al transmitir ya se sabe
    safe::keep("Guardián", guardian::watch);
    let s = sh.clone();
    safe::keep("Vigía", move || watchdog(&s));
    agent::serve(&sh);
    let each: [(&str, fn(&Arc<Shared>)); 5] = [("Ícono de la bandeja", tray::run), ("Motor de video", engine::run), ("Audio", audio::run), ("obs-websocket", obsws::run), ("Estado de las plataformas", platforms::run)];
    for (name, f) in each {
        let sh = sh.clone();
        safe::keep(name, move || f(&sh));
    }
    ui::run(sh, rx);
}

/// Algo colgado no se puede arreglar desde adentro: se anota y se cierra, y el guardián abre todo de nuevo como estaba.
fn watchdog(sh: &Shared) {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsHungAppWindow};
    let mut seen = [0u64; 2];
    let mut stuck = [0u32; 3]; // segundos contados acá: si la PC se suspende, no corren
    while !sh.quit.load(Relaxed) {
        std::thread::sleep(std::time::Duration::from_secs(1));
        for i in 0..2 {
            let now = sh.beats[i].load(Relaxed);
            stuck[i] = if now == seen[i] && now > 0 { stuck[i] + 1 } else { 0 };
            seen[i] = now;
        }
        let hung = unsafe { IsHungAppWindow(HWND(sh.window.load(Relaxed) as _)) }.as_bool();
        stuck[2] = if hung { stuck[2] + 1 } else { 0 };
        for ((name, limit), n) in [("El motor de video", 12), ("El audio", 12), ("La ventana", 25)].into_iter().zip(stuck) {
            if n >= limit {
                log(&format!("{name} no responde hace {n} s: se vuelve a abrir el estudio."));
                win::exit_now(101);
            }
        }
    }
}
