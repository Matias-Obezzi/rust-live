//! Lo suelto de Windows: ventanas, monitores, procesos y teclas.
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, PWSTR, w};

pub const NO_WINDOW: u32 = 0x0800_0000;
pub const ABOVE_NORMAL: u32 = 0x8000;
/// Para arrancar algo que no se cierre junto con este proceso.
pub const BREAKAWAY: u32 = 0x0100_0000;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

unsafe extern "system" fn plain_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if m == WM_CLOSE {
            let _ = ShowWindow(h, SW_HIDE); // la destruye quien la creó
            return LRESULT(0);
        }
        DefWindowProcW(h, m, wp, lp)
    }
}

/// Una ventana común, para el editor de un VST o como dueña escondida de un navegador.
pub fn plain_window(title: &str, w: i32, h: i32, visible: bool) -> HWND {
    static CLASS: OnceLock<()> = OnceLock::new();
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default().into();
        CLASS.get_or_init(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(plain_proc),
                hInstance: instance,
                lpszClassName: w!("RustObsPlain"),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&class);
        });
        let title = wide(title);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | if visible { WS_VISIBLE } else { WINDOW_STYLE(0) };
        CreateWindowExW(WS_EX_TOOLWINDOW, w!("RustObsPlain"), PCWSTR(title.as_ptr()), style, CW_USEDEFAULT, CW_USEDEFAULT, w, h, None, None, Some(instance), None)
            .unwrap_or_default()
    }
}

pub fn resize_client(h: HWND, w: i32, hh: i32) {
    unsafe {
        let mut r = RECT { left: 0, top: 0, right: w.max(64), bottom: hh.max(64) };
        let _ = AdjustWindowRectEx(&mut r, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, false, WS_EX_TOOLWINDOW);
        let _ = SetWindowPos(h, None, 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER);
    }
}

pub fn is_open(h: isize) -> bool {
    unsafe { IsWindow(Some(HWND(h as _))).as_bool() }
}

pub fn is_visible(h: HWND) -> bool {
    unsafe { IsWindowVisible(h).as_bool() }
}

/// Saca una ventana propia de todas las capturas de pantalla, o la vuelve a mostrar.
pub fn hide_from_capture(h: HWND, hide: bool) -> windows::core::Result<()> {
    unsafe { SetWindowDisplayAffinity(h, if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }) }
}

/// Si se está usando esa ventana, un panel web de adentro o un diálogo suyo.
pub fn in_use(h: HWND) -> bool {
    unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) == h }
}

/// Si otra ventana la tapa entera, como un juego a pantalla completa. Las transparentes (la de Discord, la de la placa) no tapan.
pub fn covered(h: HWND) -> bool {
    unsafe {
        let mut r = RECT::default();
        // maximizada, la ventana se pasa unos puntos de la pantalla: esto da lo que se ve
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut r).cast(), size_of::<RECT>() as u32).is_err() {
            return false;
        }
        let mut above = h;
        // el orden puede cambiar mientras se recorre: con un tope no hay vuelta infinita
        for _ in 0..1000 {
            let Ok(next) = GetWindow(above, GW_HWNDPREV) else { return false };
            above = next;
            let clear = (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP).0 as i32;
            if !IsWindowVisible(above).as_bool() || IsIconic(above).as_bool() || GetWindowLongW(above, GWL_EXSTYLE) & clear != 0 {
                continue;
            }
            let (mut o, mut cloaked) = (RECT::default(), 0u32);
            let _ = DwmGetWindowAttribute(above, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
            if cloaked == 0 && GetWindowRect(above, &mut o).is_ok() && o.left <= r.left && o.top <= r.top && o.right >= r.right && o.bottom >= r.bottom {
                return true;
            }
        }
        false
    }
}

pub fn pump() {
    unsafe {
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

#[derive(Clone)]
pub struct Window {
    pub hwnd: isize,
    pub title: String,
    pub exe: String,
}

/// Ventanas que se pueden capturar, de adelante para atrás.
pub fn windows() -> Vec<Window> {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<Window>) };
        unsafe {
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if !IsWindowVisible(h).as_bool() || cloaked != 0 || ex & WS_EX_TOOLWINDOW.0 != 0 {
                return true.into();
            }
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() {
                return true.into(); // pedirle el título a una ventana propia espera a su hilo: si está colgada, cuelga a este
            }
            let mut t = [0u16; 512];
            let n = GetWindowTextW(h, &mut t) as usize;
            if n > 0 {
                out.push(Window { hwnd: h.0 as isize, title: String::from_utf16_lossy(&t[..n]), exe: exe_of(pid) });
            }
        }
        true.into()
    }
    let mut out: Vec<Window> = vec![];
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut out as isize)) };
    out
}

/// La ventana elegida, aunque haya cambiado de título: primero igual, si no, otra del mismo programa.
pub fn find_window(title: &str, exe: &str) -> Option<HWND> {
    if exe.is_empty() {
        return None;
    }
    let mut list = windows();
    list.retain(|w| w.exe.eq_ignore_ascii_case(exe));
    list.iter().find(|w| w.title == title).or(list.first()).map(|w| HWND(w.hwnd as _))
}

/// Dónde está el .exe de un proceso.
pub fn path_of(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut buf, mut n) = ([0u16; 1024], 1024);
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        ok.then(|| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

/// Nombre del .exe de un proceso.
pub fn exe_of(pid: u32) -> String {
    path_of(pid).unwrap_or_default().rsplit('\\').next().unwrap_or("").to_string()
}

/// El proceso de arriba de todo de un programa (los navegadores abren muchos con el mismo nombre). Preguntan varios hilos a la vez y
/// recorrer todos los procesos cuesta: se hace una sola vez por segundo para todos.
pub fn root_pid(exe: &str) -> Option<u32> {
    static KNOWN: Mutex<Option<(Instant, Vec<(String, u32, u32)>)>> = Mutex::new(None);
    let mut known = KNOWN.lock();
    if known.as_ref().is_none_or(|k| k.0.elapsed() > Duration::from_secs(1)) {
        *known = Some((Instant::now(), processes()?));
    }
    let procs: HashMap<u32, u32> = known.as_ref()?.1.iter().filter(|p| p.0.eq_ignore_ascii_case(exe)).map(|p| (p.1, p.2)).collect();
    procs.iter().find(|(_, parent)| !procs.contains_key(parent)).map(|(pid, _)| *pid)
}

/// Nombre, número y padre de cada proceso.
fn processes() -> Option<Vec<(String, u32, u32)>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut out = vec![];
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            out.push((text(&e.szExeFile), e.th32ProcessID, e.th32ParentProcessID));
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        Some(out)
    }
}

/// Parte de la ventana que es contenido, sin bordes ni barra de título: izquierda, arriba, ancho y alto en la captura.
pub fn client_area(h: HWND) -> Option<[i32; 4]> {
    unsafe {
        let (mut frame, mut client, mut p) = (RECT::default(), RECT::default(), POINT::default());
        DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut frame).cast(), size_of::<RECT>() as u32).ok()?;
        GetClientRect(h, &mut client).ok()?;
        if !ClientToScreen(h, &mut p).as_bool() || client.right == 0 {
            return None;
        }
        Some([(p.x - frame.left).max(0), (p.y - frame.top).max(0), client.right, client.bottom])
    }
}

#[derive(Clone)]
pub struct Screen {
    pub handle: isize,
    pub id: String,
    pub rect: RECT,
    pub primary: bool,
}

impl Screen {
    pub fn label(&self) -> String {
        let (w, h) = (self.rect.right - self.rect.left, self.rect.bottom - self.rect.top);
        format!("{} · {w}×{h}{}", self.id.trim_start_matches("\\\\.\\"), if self.primary { " (principal)" } else { "" })
    }
}

pub fn screens() -> Vec<Screen> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut i = MONITORINFOEXW::default();
        i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        unsafe {
            if GetMonitorInfoW(m, (&raw mut i).cast()).as_bool() {
                let n = i.szDevice.iter().position(|c| *c == 0).unwrap_or(32);
                let id = String::from_utf16_lossy(&i.szDevice[..n]);
                let primary = i.monitorInfo.dwFlags & 1 != 0;
                (*(out.0 as *mut Vec<Screen>)).push(Screen { handle: m.0 as isize, id, rect: i.monitorInfo.rcMonitor, primary });
            }
        }
        true.into()
    }
    let mut out: Vec<Screen> = vec![];
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut out as isize)) };
    out.sort_by_key(|s| !s.primary);
    out
}

/// Si la ventana de adelante es de ese mismo programa.
pub fn in_front(window: isize) -> bool {
    let pid = |h| {
        let mut p = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        p
    };
    let front = pid(unsafe { GetForegroundWindow() });
    front != 0 && front == pid(HWND(window as _))
}

static URGENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Con algo saliendo, los hilos que traen el audio no pueden esperar a nadie.
pub fn urgent_audio(on: bool) {
    URGENT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// El programa entero antes que los comunes, o uno más.
pub fn urgent_process(on: bool) {
    let _ = unsafe { SetPriorityClass(GetCurrentProcess(), if on { ABOVE_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS }) };
}

/// Le da a este hilo el turno que le toca ahora.
pub fn urgent_if_needed() {
    thread_local!(static NOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    let on = URGENT.load(std::sync::atomic::Ordering::Relaxed);
    if NOW.replace(on) != on {
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), if on { THREAD_PRIORITY_TIME_CRITICAL } else { THREAD_PRIORITY_NORMAL }) };
    }
}

/// Este hilo pasa antes que todo: el audio no puede esperar a que un juego suelte el procesador.
pub fn urgent_thread() {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
}

/// Le pide a Windows turno en la placa de video antes que el juego, como OBS, o lo devuelve. Sin permiso de administrador puede
/// decir que no.
pub fn urgent_gpu(on: bool) {
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn D3DKMTSetProcessSchedulingPriorityClass(process: HANDLE, class: i32) -> i32;
    }
    const NORMAL: i32 = 2;
    const ABOVE: i32 = 3;
    const HIGH: i32 = 4;
    if !on {
        unsafe { D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), NORMAL) };
        return;
    }
    let got = [HIGH, ABOVE].into_iter().find(|c| unsafe { D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), *c) } >= 0);
    crate::log_once(match got {
        Some(HIGH) => "Prioridad en la placa de video: alta.",
        Some(_) => "Prioridad en la placa de video: más que lo normal.",
        None => "Prioridad en la placa de video: la común. Abierto como administrador, Windows da más.",
    });
}

/// En qué pantalla está una ventana. `None` si está minimizada: ahí Windows la ubica en cualquier lado.
pub fn screen_of(h: HWND) -> Option<isize> {
    unsafe { (!IsIconic(h).as_bool()).then(|| MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST).0 as isize) }
}

/// Los nits del blanco común en esa pantalla si está en HDR, o `None`. Se pregunta cada 2 s: se puede prender en cualquier momento.
pub fn hdr_white(screen: isize) -> Option<f32> {
    static KNOWN: Mutex<Option<(Instant, HashMap<String, f32>)>> = Mutex::new(None);
    let mut i = MONITORINFOEXW::default();
    i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    unsafe { GetMonitorInfoW(HMONITOR(screen as _), (&raw mut i).cast()) }.ok().ok()?;
    let mut known = KNOWN.lock();
    if known.as_ref().is_none_or(|k| k.0.elapsed() > Duration::from_secs(2)) {
        *known = Some((Instant::now(), hdr_screens()));
    }
    known.as_ref()?.1.get(&text(&i.szDevice)).copied()
}

fn text(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

/// Las pantallas en HDR, por su nombre, y los nits de su blanco.
fn hdr_screens() -> HashMap<String, f32> {
    let header = |kind, size, adapter, id| DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: kind, size: size as u32, adapterId: adapter, id };
    unsafe {
        let (mut np, mut nm) = (0, 0);
        let _ = GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm);
        let (mut paths, mut modes) = (vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize], vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize]);
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return HashMap::new();
        }
        let one = |p: &DISPLAYCONFIG_PATH_INFO| {
            let t = (p.targetInfo.adapterId, p.targetInfo.id);
            let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
            color.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, size_of_val(&color), t.0, t.1);
            let on = DisplayConfigGetDeviceInfo(&mut color.header) == 0 && color.Anonymous.value & 2 != 0;
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            name.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, size_of_val(&name), p.sourceInfo.adapterId, p.sourceInfo.id);
            if !on || DisplayConfigGetDeviceInfo(&mut name.header) != 0 {
                return None;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            white.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, size_of_val(&white), t.0, t.1);
            let level = if DisplayConfigGetDeviceInfo(&mut white.header) == 0 { white.SDRWhiteLevel } else { 1000 }; // 1000: 80 nits
            Some((text(&name.viewGdiDeviceName), level.max(1000) as f32 * 0.08))
        };
        paths.iter().take(np as usize).filter_map(one).collect()
    }
}

/// Cada pantalla por su código de Windows, el que guardan otros programas.
pub fn screen_codes() -> std::collections::HashMap<String, String> {
    let code = |id: &str| {
        let mut d = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        let ok = unsafe { EnumDisplayDevicesW(PCWSTR(wide(id).as_ptr()), 0, &mut d, 1) }.as_bool(); // 1: el código y no la descripción
        let n = d.DeviceID.iter().position(|c| *c == 0)?;
        ok.then(|| String::from_utf16_lossy(&d.DeviceID[..n]).to_lowercase())
    };
    screens().into_iter().filter_map(|s| Some((code(&s.id)?, s.id))).collect()
}

pub fn key_down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

/// Teclas apretadas ahora, sin los botones del mouse ni las variantes izquierda y derecha de Ctrl, Shift y Alt.
pub fn keys_down() -> Vec<u16> {
    (8..255).filter(|k| !(0xA0..=0xA5).contains(k) && key_down(*k)).collect()
}

pub fn key_name(vk: u16) -> String {
    match vk {
        0x10 => "Shift".into(),
        0x11 => "Ctrl".into(),
        0x12 => "Alt".into(),
        0x5B | 0x5C => "Win".into(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        _ => unsafe {
            let extended = matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x6F);
            let scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) << 16 | if extended { 1 << 24 } else { 0 };
            let mut buf = [0u16; 64];
            match GetKeyNameTextW(scan as i32, &mut buf) {
                0 => format!("Tecla {vk}"),
                n => String::from_utf16_lossy(&buf[..n as usize]),
            }
        },
    }
}

fn instance_name() -> Vec<u16> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    crate::model::data_dir().hash(&mut h);
    wide(&format!("Local\\rust-obs-{:x}", h.finish()))
}

/// Si ya hay una abierta con los mismos datos, la trae adelante y devuelve falso.
pub fn only_instance() -> bool {
    let name = instance_name();
    unsafe {
        let _open = CreateMutexW(None, false, PCWSTR(name.as_ptr())); // queda abierto mientras viva el proceso
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true;
        }
        if let Ok(w) = FindWindowW(None, w!("Rust Live")) {
            let _ = ShowWindow(w, SW_RESTORE);
            let _ = SetForegroundWindow(w);
        }
        false
    }
}

pub fn guardian_alive() -> bool {
    let name = instance_name();
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())).map(|h| CloseHandle(h)).is_ok() }
}

/// Termina ya, sin pasar por nada que pueda estar trabado.
pub fn exit_now(code: i32) -> ! {
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), code as u32);
    }
    std::process::abort()
}

pub fn ask_retry(text: &str) -> bool {
    let text = wide(text);
    unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Rust Live"), MB_RETRYCANCEL | MB_ICONERROR | MB_SETFOREGROUND) == IDRETRY }
}

/// Otro proceso, lo haya arrancado este o no.
pub struct Process {
    handle: isize,
    pub pid: u32,
}

impl Process {
    pub fn open(pid: u32) -> Option<Process> {
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        Some(Process { handle: h.0 as isize, pid })
    }
    /// Solo si sigue abierto y es de este mismo programa: el número se puede haber reusado.
    pub fn mine(pid: u32) -> Option<Process> {
        let p = Process::open(pid).filter(|p| p.exit_code().is_none())?;
        exe_of(pid).eq_ignore_ascii_case(&exe_of(std::process::id())).then_some(p)
    }
    pub fn wait(&self, limit: std::time::Duration) -> bool {
        unsafe { WaitForSingleObject(HANDLE(self.handle as _), limit.as_millis() as u32) == WAIT_OBJECT_0 }
    }
    /// `None` mientras sigue abierto.
    pub fn exit_code(&self) -> Option<u32> {
        let mut code = 0;
        self.wait(std::time::Duration::ZERO).then(|| {
            let _ = unsafe { GetExitCodeProcess(HANDLE(self.handle as _), &mut code) };
            code
        })
    }
    pub fn kill(&self) {
        let _ = unsafe { TerminateProcess(HANDLE(self.handle as _), 1) };
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(HANDLE(self.handle as _)) };
    }
}

/// Puertos TCP en los que alguien escucha. Se pregunta a Windows: conectarse para probar le cortaría la espera a un ffmpeg.
fn listening() -> Vec<u16> {
    use windows::Win32::NetworkManagement::IpHelper::*;
    unsafe {
        let mut size = 0;
        GetExtendedTcpTable(None, &mut size, false, 2, TCP_TABLE_OWNER_PID_LISTENER, 0);
        let mut buf = vec![0u32; size as usize / 4 + 512];
        size = buf.len() as u32 * 4;
        if GetExtendedTcpTable(Some(buf.as_mut_ptr().cast()), &mut size, false, 2, TCP_TABLE_OWNER_PID_LISTENER, 0) != 0 {
            return vec![];
        }
        let rows = size_of::<MIB_TCPROW_OWNER_PID>() / 4; // la tabla es la cantidad y las filas, todo en u32
        buf[1..].chunks(rows).take(buf[0] as usize).map(|r| u16::from_be(r[2] as u16)).collect()
    }
}

/// El primer puerto desde `first` donde no escucha nadie.
pub fn free_port(first: u16) -> u16 {
    let busy = listening();
    (first..first.saturating_add(200)).find(|p| !busy.contains(p) && std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()).unwrap_or(first)
}

/// Los procesos que arranca esta parte (ffmpeg, VST) se cierran con ella, aunque se caiga.
pub fn die_with_me() {
    unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else { return };
        let mut i = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        i.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let r = SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const i).cast(), size_of_val(&i) as u32)
            .and_then(|_| AssignProcessToJobObject(job, GetCurrentProcess()));
        if let Err(e) = r {
            crate::log(&format!("Los procesos auxiliares pueden quedar abiertos si la app se cae: {e}"));
        }
        // el handle queda abierto a propósito: se cierra solo cuando termina el proceso
    }
}

/// Porcentaje de toda la CPU que usó este proceso desde la llamada anterior, y su memoria en MB.
pub fn usage(last: &mut (u64, u64)) -> (f32, f32) {
    use windows::Win32::System::ProcessStatus::*;
    unsafe {
        let me = GetCurrentProcess();
        let [mut a, mut b, mut kernel, mut user] = [FILETIME::default(); 4];
        let _ = GetProcessTimes(me, &mut a, &mut b, &mut kernel, &mut user);
        let now = windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime();
        let n = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        let (busy, wall) = (n(kernel) + n(user), n(now));
        let cores = std::thread::available_parallelism().map_or(1, |c| c.get()) as f32;
        let cpu = if last.1 == 0 { 0. } else { (busy - last.0) as f32 / (wall - last.1).max(1) as f32 / cores * 100. };
        *last = (busy, wall);
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        let _ = GetProcessMemoryInfo(me, &mut m, size_of_val(&m) as u32);
        (cpu, m.WorkingSetSize as f32 / 1048576.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_ports_in_use() {
        let l = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let p = l.local_addr().unwrap().port();
        assert!(listening().contains(&p) && free_port(p) != p);
        assert!(Process::mine(std::process::id()).is_some());
    }
}
