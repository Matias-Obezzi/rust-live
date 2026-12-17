//! Captura de juegos con el gancho de OBS: su DLL, firmada por ellos y usada desde donde OBS está instalado, entra al juego y
//! comparte cada cuadro como textura. Los nombres y las estructuras son los de `graphics-hook-info.h` de OBS.
use crate::gpu::{Gpu, HDR, RGBA, Tex, region};
use crate::win::{self, wide};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

/// Programas que no son juegos: OBS tampoco entra en ellos.
const NEVER: &[&str] = &[
    "explorer", "steam", "battle.net", "galaxyclient", "skype", "uplay", "origin", "devenv", "taskmgr", "chrome", "discord", "firefox", "systemsettings",
    "applicationframehost", "cmd", "shellexperiencehost", "winstore.app", "searchui", "lockapp", "windowsinternal.composableshell.experiences.textinput.inputapp",
    "msedge", "rust-obs", "obs64",
];

/// `hook_info`: lo que se escribe para el gancho y lo que él contesta.
#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    major: u32,
    minor: u32,
    /// 0 memoria, 1 textura.
    kind: u32,
    window: u32,
    format: u32,
    size: [u32; 2],
    _base: [u32; 2],
    _pitch: u32,
    map_id: u32,
    _map_size: u32,
    flip: u8,
    /// Nanosegundos entre cuadros.
    interval: u64,
    _scale: u8,
    _memory: u8,
    _overlays: u8,
    srgb_alias: u8,
    /// d3d8, d3d9 (5), dxgi (3), ddraw (8), dxgi2, d3d12.
    offsets: [u32; 19],
    _reserved: [u32; 126],
}
const _: () = assert!(size_of::<Info>() == 648 && std::mem::offset_of!(Info, interval) == 56 && std::mem::offset_of!(Info, offsets) == 68);

type Res<T> = std::result::Result<T, String>;

fn owned(h: windows::core::Result<HANDLE>) -> Option<OwnedHandle> {
    h.ok().map(|h| unsafe { OwnedHandle::from_raw_handle(h.0) })
}
fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}
fn signaled(h: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(raw(h), 0) == WAIT_OBJECT_0 }
}
fn event(name: &str, pid: u32) -> Option<OwnedHandle> {
    let name = wide(&format!("CaptureHook_{name}{pid}"));
    owned(unsafe { OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) })
}

/// Corre `f` sobre la memoria compartida con el juego, si ya existe y tiene lugar para un `T`.
fn shared<T, R>(name: &str, f: impl FnOnce(*mut T) -> R) -> Option<R> {
    let name = wide(name);
    unsafe {
        let map = owned(OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, PCWSTR(name.as_ptr())))?;
        let view = MapViewOfFile(raw(&map), FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size_of::<T>());
        if view.Value.is_null() {
            return None;
        }
        let r = f(view.Value.cast());
        let _ = UnmapViewOfFile(view);
        Some(r)
    }
}

/// La carpeta de OBS con el gancho y sus ayudantes.
fn folder() -> Option<PathBuf> {
    let mut buf = [0u16; 512];
    let mut n = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\OBS Studio"), None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut n)) };
    let root = if r.is_ok() { String::from_utf16_lossy(&buf[..n as usize / 2]).trim_end_matches('\0').into() } else { r"C:\Program Files\obs-studio".to_string() };
    ["data/obs-plugins/win-capture", "core/win-capture/data"].iter().map(|d| PathBuf::from(&root).join(d)).find(|d| d.join("graphics-hook64.dll").exists())
}

/// Dónde está cada función de DirectX en este Windows, según el programita de OBS que las busca.
fn offsets(text: &str) -> [u32; 19] {
    let mut out = [0; 19];
    let mut section = "";
    for l in text.lines().map(str::trim) {
        if l.starts_with('[') {
            section = l;
        } else if let Some((key, v)) = l.split_once("=0x") {
            let at = match (section, key) {
                ("[d3d8]", "present") => 0,
                ("[d3d9]", "present") => 1,
                ("[d3d9]", "present_ex") => 2,
                ("[d3d9]", "present_swap") => 3,
                ("[d3d9]", "d3d9_clsoff") => 4,
                ("[d3d9]", "is_d3d9ex_clsoff") => 5,
                ("[dxgi]", "present") => 6,
                ("[dxgi]", "resize") => 7,
                ("[dxgi]", "present1") => 8,
                ("[dxgi]", "release") => 17,
                _ => continue,
            };
            out[at] = u32::from_str_radix(v, 16).unwrap_or(0);
        }
    }
    out
}

/// Si alguna captura (la de OBS, la de Valoranchi, la nuestra) tiene enganchado ese juego.
fn taken(pid: u32) -> bool {
    let name = wide(&format!("CaptureHook_KeepAlive{pid}"));
    owned(unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) }).is_some()
}

/// El gancho ya adentro del juego. Lo que comparte lo puede leer cualquiera: si lo puso otro programa, se usa el suyo.
pub struct Hook {
    pid: u32,
    process: OwnedHandle,
    /// Nada: es de otro, y solo se mira.
    mine: Option<Mine>,
}

struct Mine {
    stop: OwnedHandle,
    restart: OwnedHandle,
    /// Mientras exista, el juego sigue mandando cuadros.
    alive: Option<OwnedHandle>,
}

impl Hook {
    /// Mete el gancho en el juego de esa ventana, o se suma al que ya esté. Tarda unos segundos: va en otro hilo.
    pub fn attach(window: isize) -> Res<Hook> {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(HWND(window as _), Some(&mut pid)) };
        let exe = win::exe_of(pid);
        let stem = exe.to_lowercase();
        if thread == 0 || pid == std::process::id() || NEVER.contains(&stem.trim_end_matches(".exe")) {
            return Err(format!("{exe} no es un juego: usá «Captura de ventana o juego»."));
        }
        let dir = folder().ok_or("Para la captura de juego tiene que estar instalado OBS Studio. Sin OBS, usá «Captura de ventana o juego».")?;
        let process = owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) })
            .ok_or_else(|| format!("{exe} no deja que lo capturen. Probá con «Captura de ventana o juego»."))?;
        let mut x86 = BOOL(0);
        let _ = unsafe { IsWow64Process(raw(&process), &mut x86) };
        let bits = if x86.as_bool() { 32 } else { 64 };

        let name = wide(&format!("CaptureHook_KeepAlive{pid}"));
        let (alive, taken) = unsafe {
            let m = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
            let taken = GetLastError() == ERROR_ALREADY_EXISTS;
            (owned(m), taken)
        };
        if taken {
            return Ok(Hook { pid, process, mine: None });
        }

        let run = |tool: &str| {
            let mut c = Command::new(dir.join(format!("{tool}{bits}.exe")));
            c.creation_flags(win::NO_WINDOW).stdin(Stdio::null()).stderr(Stdio::null());
            c
        };
        let found = run("get-graphics-offsets").output().map_err(|e| format!("No arrancó el ayudante de OBS para capturar juegos: {e}"))?;
        let found = offsets(&String::from_utf8_lossy(&found.stdout));

        if let (Some(restart), Some(stop)) = (event("Restart", pid), event("Stop", pid)) {
            // quedó adentro de una captura anterior: parar y arrancar sirve esté andando o no
            unsafe { SetEvent(raw(&stop)).and(SetEvent(raw(&restart))) }.map_err(|e| e.to_string())?;
        } else {
            std::thread::sleep(Duration::from_secs(3)); // recién abierto todavía está cargando sus cosas
            let blocked = || format!("No se pudo entrar a {exe}: puede ser su anticheat. Usá «Captura de ventana o juego».");
            let mut helper = run("inject-helper")
                .arg(dir.join(format!("graphics-hook{bits}.dll")))
                .args(["1", &thread.to_string()]) // 1: por un gancho de ventanas, el modo de fábrica de OBS
                .stdout(Stdio::null())
                .spawn()
                .map_err(|e| format!("No arrancó el ayudante de OBS para capturar juegos: {e}"))?;
            let limit = Instant::now() + Duration::from_secs(8);
            while event("Initialize", pid).is_none() {
                match helper.try_wait() {
                    Ok(Some(s)) if s.code() == Some(ERROR_ACCESS_DENIED.0 as i32) => {
                        return Err(format!("{exe} corre como administrador: abrí Rust Live como administrador o usá «Captura de ventana o juego»."));
                    }
                    Ok(Some(s)) if !s.success() => return Err(blocked()),
                    _ if Instant::now() > limit => return Err(blocked()),
                    _ => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        }

        let opened = || Some((event("Initialize", pid)?, event("Stop", pid)?, event("Restart", pid)?));
        let (init, stop, restart) = opened().ok_or_else(|| format!("{exe} se cerró mientras se lo enganchaba."))?;
        shared(&format!("CaptureHook_HookInfo{pid}"), |i: *mut Info| unsafe {
            (&raw mut (*i).offsets).write(found);
            (&raw mut (*i).srgb_alias).write(1);
            // shortcut: hasta 120 cuadros por segundo, alcanza para transmitir a 60; subirlo si el estudio va más rápido
            (&raw mut (*i).interval).write(1_000_000_000 / 120);
        })
        .ok_or_else(|| format!("{exe} se cerró mientras se lo enganchaba."))?;
        unsafe { SetEvent(raw(&init)) }.map_err(|e| e.to_string())?;
        Ok(Hook { pid, process, mine: Some(Mine { stop, restart, alive }) })
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        if let Some(m) = &mut self.mine {
            m.alive = None;
            // si mientras tanto se sumó otro, el gancho le queda a él
            if !taken(self.pid) {
                let _ = unsafe { SetEvent(raw(&m.stop)) };
            }
        }
    }
}

pub struct Game {
    hook: Hook,
    window: isize,
    since: Instant,
    /// La del juego, su copia tal cual y si viene patas para arriba.
    from: Option<(ID3D11Texture2D, Tex, bool)>,
    pub hdr: bool,
    pub tex: Option<Tex>,
    /// Para avisar una sola vez que no llega nada.
    warned: bool,
    /// De qué captura del juego es `from`: cada vez que arranca una, cambia el número.
    opened: Option<(u32, u64)>,
    checked: Instant,
    /// El dueño del gancho se fue: hay que poner el nuestro.
    orphan: bool,
}

impl Game {
    pub fn new(hook: Hook, window: isize) -> Game {
        Game { hook, window, since: Instant::now(), from: None, hdr: false, tex: None, warned: false, opened: None, checked: Instant::now(), orphan: false }
    }

    pub fn still_open(&self) -> bool {
        win::is_open(self.window) && !signaled(&self.hook.process) && !self.orphan
    }

    /// Trae el último cuadro. Devuelve si hay imagen nueva; el error es para mostrar.
    pub fn poll(&mut self, gpu: &Gpu) -> Res<bool> {
        // el aviso de «listo» le llega a uno solo: en vez de esperarlo se mira el número, así no se lo sacamos a otro programa
        if self.info().is_some_and(|i| Some((i.map_id, self.texture(&i).map_or(0, |t| t.0))) != self.opened) {
            self.open(gpu)?;
        }
        if self.checked.elapsed() > Duration::from_secs(1) {
            self.checked = Instant::now();
            match &self.hook.mine {
                None => self.orphan = !taken(self.hook.pid),
                // otro que también la usaba se fue y la cortó
                Some(m) if self.from.is_some() && self.info().is_some_and(|i| self.texture(&i).is_none()) => {
                    let _ = unsafe { SetEvent(raw(&m.restart)) };
                }
                _ => {}
            }
        }
        let Some((src, copy, flip)) = &self.from else {
            if !self.warned && self.since.elapsed() > Duration::from_secs(15) {
                self.warned = true;
                return Err("El juego todavía no mandó ninguna imagen. Si ya está andando, usá «Captura de ventana o juego».".into());
            }
            return Ok(false);
        };
        unsafe { gpu.ctx.CopyResource(&copy.tex, src) };
        let quad = region(if *flip { [0., 1., 1., 0.] } else { [0., 0., 1., 1.] });
        // muchos juegos dejan cualquier cosa en el canal alfa
        gpu.draw(self.tex.as_ref().unwrap(), "ps_opaque", &[Some(copy.srv.clone())], &[], &quad, None);
        Ok(true) // el gancho no avisa si el cuadro es otro
    }

    fn info(&self) -> Option<Info> {
        shared(&format!("CaptureHook_HookInfo{}", self.hook.pid), |i: *mut Info| unsafe { i.read_volatile() })
    }

    /// La imagen que comparte el juego ahora: de qué ventana es y cómo se abre.
    fn texture(&self, i: &Info) -> Option<(u64, u32)> {
        let top = unsafe { GetAncestor(HWND(self.window as _), GA_ROOT) }.0 as u64;
        [top, i.window as u64].iter().find_map(|w| Some((*w, shared(&format!("CaptureHook_Texture_{w}_{}", i.map_id), |h: *mut u32| unsafe { h.read_volatile() })?)))
    }

    fn open(&mut self, gpu: &Gpu) -> Res<()> {
        let Some(i) = self.info() else { return Ok(()) };
        let Some((window, handle)) = self.texture(&i) else { return Ok(()) }; // todavía no arrancó
        self.opened = Some((i.map_id, window)); // si no se puede, se dice una sola vez
        if i.major != 1 {
            return Err("La versión de OBS instalada cambió su captura de juego y esta app todavía no la entiende. Usá «Captura de ventana o juego».".into());
        }
        // shortcut: solo textura compartida; agregar la copia por memoria si aparece un juego que la necesite
        if i.kind != 1 {
            return Err("Este juego no puede compartir su imagen por la placa de video. Usá «Captura de ventana o juego».".into());
        }
        let fail = |e| format!("No se pudo abrir la imagen del juego ({e}). Tiene que correr en la misma placa de video que Rust Live.");
        let mut src: Option<ID3D11Texture2D> = None;
        unsafe { gpu.dev.OpenSharedResource(HANDLE(handle as usize as _), &mut src) }.map_err(fail)?;
        let src = src.ok_or("El juego no compartió su imagen.")?;
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut d) };
        // el formato compartido viene sin tipo: el de verdad lo dice el gancho
        let format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(i.format as i32);
        let copy = gpu.texture(d.Width, d.Height, format, None).map_err(fail)?;
        self.hdr = format == HDR;
        self.tex = Some(gpu.texture(d.Width, d.Height, if self.hdr { HDR } else { RGBA }, None).map_err(fail)?);
        self.from = Some((src, copy, i.flip != 0));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_offsets() {
        let o = offsets("[d3d8]\r\npresent=0x0\r\n[d3d9]\r\npresent=0x61c40\r\npresent_ex=0x1c6f0\r\n[dxgi]\r\npresent=0x81f0\r\npresent1=0x86d0\r\nresize=0x37700\r\nrelease=0x39d00\r\n");
        assert_eq!((o[0], o[1], o[2]), (0, 0x61c40, 0x1c6f0));
        assert_eq!((o[6], o[7], o[8], o[17]), (0x81f0, 0x37700, 0x86d0, 0x39d00));
    }

    /// Con OBS y ffplay instalados: `cargo test captures_a_game -- --ignored --nocapture`.
    #[test]
    #[ignore = "abre ventanas y necesita OBS instalado"]
    fn captures_a_game() {
        let gpu = Gpu::new().unwrap();
        let drivers = std::env::var("RUST_OBS_DRIVERS").unwrap_or("direct3d11,direct3d12".into());
        let title = format!("juego de prueba {}", std::process::id());
        for driver in drivers.split(',') {
            let mut player = Command::new("ffplay")
                .env("SDL_RENDER_DRIVER", driver)
                .args(["-loglevel", "error", "-noborder", "-left", "20", "-top", "20", "-window_title", &title, "-f", "lavfi"])
                .args(["-i", "color=red:s=320x240:r=60,drawbox=y=120:h=120:c=blue:t=fill"])
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let seen = std::panic::catch_unwind(|| {
                let limit = Instant::now() + Duration::from_secs(10);
                let window = loop {
                    if let Some(w) = win::windows().into_iter().find(|w| w.title == title) {
                        break w.hwnd;
                    }
                    assert!(Instant::now() < limit, "ffplay no abrió");
                    std::thread::sleep(Duration::from_millis(50));
                };
                let red_and_blue = |g: &mut Game| {
                    let limit = Instant::now() + Duration::from_secs(8);
                    let mut seen = None;
                    while Instant::now() < limit {
                        g.poll(&gpu).unwrap();
                        if let Some(t) = &g.tex {
                            let px = gpu.download(t).unwrap();
                            let at = |y: usize| <[u8; 4]>::try_from(&px[(y * t.w as usize + 160) * 4..][..4]).unwrap();
                            seen = Some((t.w, t.h, at(40), at(200)));
                            if matches!(seen, Some((320, 240, [250..=255, 0..5, 0..5, 255], [0..5, 0..5, 250..=255, 255]))) {
                                return;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(16));
                    }
                    panic!("{seen:?}");
                };
                let game = || Game::new(Hook::attach(window).unwrap(), window);
                // la segunda vez el gancho ya está adentro
                for _ in 0..2 {
                    let (mut first, mut guest) = (game(), game());
                    assert!(first.hook.mine.is_some() && guest.hook.mine.is_none());
                    red_and_blue(&mut first);
                    red_and_blue(&mut guest);
                    let map = first.opened;
                    guest.poll(&gpu).unwrap();
                    assert_eq!(guest.opened, map, "la misma captura para los dos");
                    // se va el que mira: el otro sigue
                    drop(guest);
                    std::thread::sleep(Duration::from_millis(300));
                    assert!(first.info().and_then(|i| first.texture(&i)).is_some());
                    // otro que también la usaba se va y la corta: arranca de nuevo
                    unsafe { SetEvent(raw(&first.hook.mine.as_ref().unwrap().stop)) }.unwrap();
                    let limit = Instant::now() + Duration::from_secs(8);
                    while first.opened == map {
                        assert!(Instant::now() < limit, "no volvió");
                        first.poll(&gpu).unwrap();
                        std::thread::sleep(Duration::from_millis(16));
                    }
                    // se va el dueño: el que mira se entera, y al engancharse es el nuevo dueño
                    let mut guest = game();
                    red_and_blue(&mut guest);
                    drop(first);
                    std::thread::sleep(Duration::from_millis(1100));
                    guest.poll(&gpu).unwrap();
                    assert!(!guest.still_open());
                }
            });
            let _ = player.kill();
            let _ = player.wait();
            println!("{driver}: {seen:?}");
            assert!(seen.is_ok(), "{driver}");
        }
    }
}
