//! Plugins VST 2.x. Cada uno vive en su propio hilo con ventana, como esperan los plugins; el mezclador solo procesa.
#![allow(deprecated)] // el crate vst está archivado, pero es el único host de VST 2 en Rust
use crate::dsp::{FRAMES, RATE};
use crate::win;
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use vst::host::{Host, HostBuffer, PluginInstance, PluginLoader};
use vst::plugin::Plugin;
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow};

struct App;
impl Host for App {}

struct Loaded {
    plugin: PluginInstance,
    buffer: HostBuffer<f32>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
}
// SAFETY: el plugin se usa siempre con el Mutex tomado, salvo su ventana, que queda en el hilo que lo creó.
unsafe impl Send for Loaded {}

pub struct Vst {
    plugin: Arc<Mutex<Option<Loaded>>>,
    open: Sender<()>,
    /// Estado para guardar en el proyecto: llega al cerrar la ventana del plugin.
    pub saved: Receiver<String>,
}

impl Vst {
    pub fn load(path: &str, state: &str) -> Vst {
        let (open, orders) = channel();
        let (save, saved) = channel();
        let plugin = Arc::new(Mutex::new(None));
        let (p, slot, state) = (path.to_string(), plugin.clone(), state.to_string());
        std::thread::spawn(move || match create(&p, &state) {
            Ok(l) => {
                *slot.lock() = Some(l);
                window_loop(&slot, orders, save);
                // se descarga en el mismo hilo que lo creó
                let last = slot.lock().take();
                drop(last);
            }
            Err(e) => crate::log(&format!("VST {p}: {e}")),
        });
        Vst { plugin, open, saved }
    }

    pub fn open_editor(&self) {
        let _ = self.open.send(());
    }

    pub fn process(&mut self, buf: &mut [f32]) {
        // si el plugin está ocupado (cargando un preset), pasa el audio tal cual en vez de frenar la mezcla
        let Some(mut guard) = self.plugin.try_lock() else { return };
        let Some(l) = guard.as_mut() else { return };
        for (c, ch) in l.input.iter_mut().enumerate().take(2) {
            ch.iter_mut().zip(buf.iter().skip(c).step_by(2)).for_each(|(d, s)| *d = *s);
        }
        l.plugin.process(&mut l.buffer.bind(&l.input, &mut l.output));
        let outs = l.output.len();
        for c in 0..2 {
            let ch = &l.output[c.min(outs - 1)];
            buf.iter_mut().skip(c).step_by(2).zip(ch).for_each(|(d, s)| *d = if s.is_finite() { *s } else { 0. });
        }
    }
}

fn create(path: &str, state: &str) -> Result<Loaded, String> {
    let mut loader = PluginLoader::load(Path::new(path), Arc::new(std::sync::Mutex::new(App))).map_err(|e| e.to_string())?;
    let mut plugin = loader.instance().map_err(|e| e.to_string())?;
    let info = plugin.get_info();
    if info.outputs < 1 {
        return Err("no tiene salida de audio".into());
    }
    plugin.init();
    plugin.set_sample_rate(RATE);
    plugin.set_block_size(FRAMES as i64);
    let params = plugin.get_parameter_object();
    match state.split_once(':') {
        Some(("c", b)) => params.load_bank_data(&B64.decode(b).unwrap_or_default()),
        Some(("p", b)) => {
            let floats = B64.decode(b).unwrap_or_default();
            for (i, v) in floats.chunks_exact(4).enumerate().take(info.parameters as usize) {
                params.set_parameter(i as i32, f32::from_le_bytes(v.try_into().unwrap()));
            }
        }
        _ => {}
    }
    plugin.resume();
    Ok(Loaded {
        plugin,
        buffer: HostBuffer::from_info(&info),
        input: vec![vec![0.; FRAMES]; info.inputs as usize],
        output: vec![vec![0.; FRAMES]; info.outputs as usize],
    })
}

fn state_of(l: &mut Loaded) -> String {
    let (info, params) = (l.plugin.get_info(), l.plugin.get_parameter_object());
    if info.preset_chunks {
        format!("c:{}", B64.encode(params.get_bank_data()))
    } else {
        let bytes: Vec<u8> = (0..info.parameters).flat_map(|i| params.get_parameter(i).to_le_bytes()).collect();
        format!("p:{}", B64.encode(bytes))
    }
}

fn window_loop(slot: &Mutex<Option<Loaded>>, orders: Receiver<()>, save: Sender<String>) {
    let mut open = None;
    loop {
        match orders.recv_timeout(Duration::from_millis(15)) {
            Ok(()) if open.is_none() => {
                let mut guard = slot.lock();
                let l = guard.as_mut().unwrap();
                let title = l.plugin.get_info().name;
                match l.plugin.get_editor() {
                    Some(mut ed) => {
                        let hwnd = win::plain_window(&title, 640, 480, true);
                        ed.open(hwnd.0);
                        let (w, h) = ed.size(); // algunos recién saben su tamaño una vez abiertos
                        win::resize_client(hwnd, w, h);
                        open = Some((hwnd, ed));
                    }
                    None => crate::log(&format!("VST {title}: no tiene ventana")),
                }
            }
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if let Some((hwnd, mut ed)) = open {
                    ed.close();
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                return;
            }
        }
        win::pump();
        if let Some((hwnd, ed)) = &mut open {
            ed.idle();
            // la X solo la esconde: así el plugin cierra su parte antes de que se destruya la ventana
            if !unsafe { IsWindow(Some(*hwnd)) }.as_bool() || !win::is_visible(*hwnd) {
                ed.close();
                let _ = unsafe { DestroyWindow(*hwnd) };
                open = None;
                if let Some(l) = slot.lock().as_mut() {
                    let _ = save.send(state_of(l));
                }
            }
        }
    }
}
