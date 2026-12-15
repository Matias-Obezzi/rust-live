//! Plugins VST 2.x, cada uno en su propio proceso: si un plugin se cuelga o se cae, el audio sigue sin ese efecto y el
//! plugin vuelve a abrirse solo. Se hablan por la entrada y la salida del proceso; adentro está `vst2.rs`.
use crate::{safe, vst2, win};
use parking_lot::Mutex;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};

// Lo que va y viene: un byte de tipo, el largo (u32) y el contenido.
const STATE: u8 = 0;
const AUDIO: u8 = 1;
const EDITOR: u8 = 2;
/// Lo que se espera por cada bloque de 10 ms; si no llega, sale el audio sin el efecto.
const PATIENCE: Duration = Duration::from_millis(8);

type Message = (u8, Vec<u8>);

fn write(w: &mut impl Write, (kind, data): &Message) -> std::io::Result<()> {
    w.write_all(&[&[*kind][..], &(data.len() as u32).to_le_bytes(), data].concat())?;
    w.flush()
}

fn read(r: &mut impl Read) -> std::io::Result<Message> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let n = u32::from_le_bytes(head[1..].try_into().unwrap()) as usize;
    if n > 256 << 20 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; n];
    r.read_exact(&mut data)?;
    Ok((head[0], data))
}

fn floats(b: &[u8]) -> impl Iterator<Item = f32> + '_ {
    b.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()))
}

/// El proceso del plugin, andando.
struct Link {
    out: SyncSender<Message>,
    done: Receiver<Vec<u8>>,
    /// Bloques mandados que todavía no volvieron, y desde cuándo.
    owed: u32,
    since: Instant,
    pid: u32,
}

pub struct Vst {
    pub path: String,
    link: Arc<Mutex<Option<Link>>>,
    gone: Arc<AtomicBool>,
    /// Estado para guardar en el proyecto: llega al cerrar la ventana del plugin.
    pub saved: Receiver<String>,
}

impl Vst {
    pub fn load(path: &str, state: &str) -> Vst {
        let (link, gone) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let (save, saved) = channel();
        let (l, g, p, mut state) = (link.clone(), gone.clone(), path.to_string(), state.to_string());
        std::thread::spawn(move || {
            let mut wait = Duration::ZERO;
            while !g.load(Relaxed) {
                let start = Instant::now();
                let r = serve(&p, &mut state, &l, &save);
                *l.lock() = None;
                if g.load(Relaxed) {
                    return;
                }
                wait = safe::next_wait(start.elapsed(), wait);
                let why = r.err().map_or("se cerró solo".into(), |e| e.to_string());
                crate::log(&format!("VST {p}: {why}. El audio sigue sin ese efecto; vuelve en {} s.", wait.as_secs()));
                std::thread::sleep(wait);
            }
        });
        Vst { path: path.into(), link, gone, saved }
    }

    pub fn open_editor(&self) {
        use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        if let Some(l) = self.link.lock().as_ref() {
            let _ = unsafe { AllowSetForegroundWindow(l.pid) };
            let _ = l.out.try_send((EDITOR, vec![]));
        }
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        let Some(mut guard) = self.link.try_lock() else { return };
        let Some(l) = guard.as_mut() else { return };
        // lo que llegó tarde ya no sirve; mientras deba bloques no se le manda más
        while l.owed > 0 && l.done.try_recv().is_ok() {
            l.owed -= 1;
        }
        if l.owed > 0 {
            if l.since.elapsed() > Duration::from_secs(5)
                && let Some(p) = win::Process::open(l.pid)
            {
                p.kill(); // colgado: se abre de nuevo
            }
            return;
        }
        let bytes = buf.iter().flat_map(|v| v.to_le_bytes()).collect();
        if l.out.try_send((AUDIO, bytes)).is_err() {
            return;
        }
        (l.owed, l.since) = (1, Instant::now());
        if let Ok(b) = l.done.recv_timeout(PATIENCE) {
            l.owed = 0;
            buf.iter_mut().zip(floats(&b)).for_each(|(d, s)| *d = s);
        }
    }
}

impl Drop for Vst {
    fn drop(&mut self) {
        self.gone.store(true, Relaxed);
        *self.link.lock() = None; // se le cierra la entrada y el proceso termina
    }
}

/// Abre el proceso y atiende lo que contesta, hasta que se cierre.
fn serve(path: &str, state: &mut String, link: &Mutex<Option<Link>>, save: &Sender<String>) -> std::io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--vst", path])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(win::NO_WINDOW)
        .spawn()?;
    let (mut pipe, mut from) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let (out, orders) = sync_channel::<Message>(4);
    let (tx, done) = channel();
    let _ = out.send((STATE, state.clone().into_bytes()));
    // un hilo aparte: si el plugin no lee, el que se traba es este y no la mezcla
    std::thread::spawn(move || while orders.recv().is_ok_and(|m| write(&mut pipe, &m).is_ok()) {});
    *link.lock() = Some(Link { out, done, owed: 0, since: Instant::now(), pid: child.id() });
    while let Ok((kind, data)) = read(&mut from) {
        if kind == AUDIO {
            let _ = tx.send(data);
        } else {
            *state = String::from_utf8_lossy(&data).into_owned();
            let _ = save.send(state.clone());
        }
    }
    let _ = child.kill();
    child.wait().map(|_| ())
}

/// El proceso `--vst <plugin>`.
pub fn main(path: &str) {
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use windows::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE, SetStdHandle};
    // la salida es solo nuestra: si el plugin escribe con printf, que no se mezcle
    let h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.unwrap_or_default();
    let _ = unsafe { SetStdHandle(STD_OUTPUT_HANDLE, Default::default()) };
    let mut out = unsafe { std::fs::File::from_raw_handle(h.0 as RawHandle) };
    let mut from = std::io::stdin().lock();
    let Ok((STATE, state)) = read(&mut from) else { return };
    let mut v = vst2::Vst::load(path, &String::from_utf8_lossy(&state));
    while let Ok((kind, data)) = read(&mut from) {
        if kind == EDITOR {
            v.open_editor();
            continue;
        }
        let mut buf: Vec<f32> = floats(&data).collect();
        v.process(&mut buf);
        let r = write(&mut out, &(AUDIO, buf.iter().flat_map(|v| v.to_le_bytes()).collect()));
        let saved = v.saved.try_iter().last().map_or(Ok(()), |s| write(&mut out, &(STATE, s.into_bytes())));
        if r.and(saved).is_err() {
            break;
        }
    }
    win::exit_now(0);
}
