//! El ícono al lado del reloj mientras se transmite: con la ventana cerrada el vivo sigue, y el color dice cómo está el delay.
//! Va en su propio hilo: el menú abierto frena al que lo muestra, y el de la ventana tiene atajos y reconexiones que atender.
use crate::model::Action;
use crate::{Cmd, Shared, win};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

const CALL: u32 = WM_APP + 1;

thread_local! {
    /// Último clic en el ícono, para atenderlo afuera del aviso de Windows.
    static CLICK: Cell<u32> = const { Cell::new(0) };
}

unsafe extern "system" fn heard(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if m == CALL && matches!(lp.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP | NIN_BALLOONUSERCLICK) {
        CLICK.set(lp.0 as u32);
    }
    unsafe { DefSubclassProc(h, m, wp, lp) }
}

fn fill<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0; N];
    out.iter_mut().zip(text.encode_utf16().take(N - 1)).for_each(|(o, c)| *o = c);
    out
}

/// Trae la ventana de vuelta, esté escondida o minimizada.
fn open(main: HWND) {
    unsafe {
        let _ = ShowWindow(main, if IsIconic(main).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(main);
    }
}

fn menu(h: HWND, items: &[(usize, &str)]) -> usize {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return 0 };
        for (id, text) in items {
            let _ = AppendMenuW(m, if *id == 0 { MF_SEPARATOR } else { MF_STRING }, *id, PCWSTR(win::wide(text).as_ptr()));
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = SetForegroundWindow(h); // sin esto el menú no se cierra al hacer clic afuera
        let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, None, h, None);
        let _ = DestroyMenu(m);
        picked.0 as usize
    }
}

pub fn run(sh: &Arc<Shared>) {
    let h = win::plain_window("", 16, 16, false);
    unsafe {
        let _ = SetWindowSubclass(h, Some(heard), 0, 0);
    }
    let icons = [1, 2, 3].map(|n| unsafe {
        let exe = GetModuleHandleW(None).unwrap_or_default().into();
        let name = PCWSTR(n as *const u16); // el número con el que está en assets/icono.res
        let (w, hh) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        LoadImageW(Some(exe), name, IMAGE_ICON, w, hh, LR_DEFAULTCOLOR).map(|i| HICON(i.0)).unwrap_or_default()
    });
    let mut data = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 1, uCallbackMessage: CALL, ..Default::default() };
    let (mut seen, mut told) = (None, false);
    loop {
        win::pump();
        let main = HWND(sh.window.load(Relaxed) as _);
        let hidden = !main.is_invalid() && sh.shown.load(Relaxed) && !win::is_visible(main);
        let live = sh.on_air.load(Relaxed);
        if sh.quit.load(Relaxed) || !(live || hidden) {
            if seen.take().is_some() {
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
                sh.tray.store(false, Relaxed);
            }
            if sh.quit.load(Relaxed) {
                return;
            }
        } else {
            let delay = sh.kit.lock().delay();
            let state = if live { "Transmitiendo" } else { "Sin transmitir" };
            let now = match &delay {
                Some((n, text)) => (*n, format!("Rust Live · {state}\n{text}")),
                None => (1, format!("Rust Live · {state}")),
            };
            // se prueba siempre: si el Explorador se reinició, el ícono ya no está y hay que ponerlo de nuevo
            data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
            (data.hIcon, data.szTip) = (icons[now.0 - 1], fill(&now.1));
            let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() || Shell_NotifyIconW(NIM_ADD, &data).as_bool() };
            sh.tray.store(ok, Relaxed);
            seen = Some(now);
            if hidden && live && !told {
                told = true;
                data.uFlags = NIF_INFO;
                (data.szInfoTitle, data.szInfo) = (fill("Seguís transmitiendo"), fill("Rust Live quedó al lado del reloj. Hacé clic en el ícono para abrirlo."));
                let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
            }
            match CLICK.take() {
                0 => {}
                WM_RBUTTONUP => {
                    let delayed = delay.as_ref().map(|d| d.0 != 2);
                    let mut items = vec![(1, "Abrir Rust Live")];
                    if live {
                        items.extend(delayed.map(|on| (2, if on { "Volver al vivo" } else { "Activar delay" })));
                        items.extend([(0, ""), (3, "Cortar la transmisión")]);
                    }
                    items.extend([(0, ""), (4, "Salir…")]);
                    match menu(h, &items) {
                        1 => open(main),
                        2 => sh.send(Cmd::Do(if delayed == Some(true) { Action::Live } else { Action::Delay })),
                        3 if sh.on_air.load(Relaxed) => sh.send(Cmd::Do(Action::ToggleStream)), // con el menú abierto pudo haberse cortado
                        4 => {
                            open(main);
                            sh.send(Cmd::Quit);
                        }
                        _ => {}
                    }
                }
                _ => open(main),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Los bordes de la ventana, que no tiene los de Windows: de ahí se agranda y se achica.
unsafe extern "system" fn edges(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        if m == WM_NCHITTEST && !IsZoomed(h).as_bool() {
            let mut r = Default::default();
            let _ = GetWindowRect(h, &mut r);
            let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            let k = windows::Win32::UI::HiDpi::GetDpiForWindow(h) as i32;
            if let Some(hit) = edge([x - r.left, y - r.top], [r.right - r.left, r.bottom - r.top], 6 * k / 96) {
                return LRESULT(hit as isize);
            }
        }
        let out = DefSubclassProc(h, m, wp, lp);
        if m == WM_NCCALCSIZE && wp.0 != 0 && IsZoomed(h).as_bool() {
            // una barra de tareas que se oculta sola no asoma si la ventana tapa todo: se le deja una franja
            let r = &mut (*(lp.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
            let mut bar = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
            if SHAppBarMessage(ABM_GETSTATE, &mut bar) & ABS_AUTOHIDE as usize != 0 && SHAppBarMessage(ABM_GETTASKBARPOS, &mut bar) != 0 {
                match bar.uEdge {
                    ABE_LEFT => r.left += 2,
                    ABE_TOP => r.top += 2,
                    ABE_RIGHT => r.right -= 2,
                    _ => r.bottom -= 2,
                }
            }
        }
        out
    }
}

fn edge([x, y]: [i32; 2], [w, h]: [i32; 2], b: i32) -> Option<u32> {
    let side = |v: i32, all: i32| if v < b { 0 } else if v >= all - b { 2 } else { 1 };
    let all = [[HTTOPLEFT, HTTOP, HTTOPRIGHT], [HTLEFT, 0, HTRIGHT], [HTBOTTOMLEFT, HTBOTTOM, HTBOTTOMRIGHT]];
    Some(all[side(y, h)][side(x, w)]).filter(|e| *e != 0)
}

pub fn resizable(h: HWND) {
    let _ = unsafe { SetWindowSubclass(h, Some(edges), 1, 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_resize_and_the_middle_does_not() {
        let at = |x, y| edge([x, y], [1000, 600], 6);
        assert_eq!([at(0, 0), at(500, 5), at(999, 300), at(994, 599)], [Some(HTTOPLEFT), Some(HTTOP), Some(HTRIGHT), Some(HTBOTTOMRIGHT)]);
        assert_eq!([at(500, 300), at(6, 6), at(993, 593)], [None; 3]);
    }
}
