//! Captura de audio (WASAPI), mezclador de 6 pistas y monitoreo.
use crate::dsp::{BLOCK, Limiter, State, db};
use crate::model::{Id, Kind, Monitor, Transition, TransitionKind};
use crate::{Cmd, Shared, safe, win};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wasapi::*;

type WasapiRes<T> = std::result::Result<T, WasapiError>;

pub const TRACKS: usize = 6;
/// El audio del stinger no es de ninguna fuente: usa esta clave en `Shared::feeds`.
pub const STINGER: Id = Id::MAX;
const CUSHION: usize = 48 * 30 * 2; // 30 ms: lo que se guarda para absorber los saltos de cada dispositivo
const SLACK: usize = 48 * 80 * 2;

/// Cola entre quien produce audio (un dispositivo, ffmpeg) y quien lo consume a su propio ritmo.
#[derive(Default)]
pub struct Feed(Mutex<FeedState>);

#[derive(Default)]
struct FeedState {
    q: VecDeque<f32>,
    ready: bool,
    delay: usize,
    /// Lo mínimo que quedó en la cola en el último segundo, y cuánto se sacó desde que se mide.
    least: usize,
    pulled: usize,
    /// Cuadros de menos (o de más) que se toman por bloque: el reloj de un dispositivo nunca va igual que el de la PC.
    stretch: isize,
}

impl Feed {
    pub fn push(&self, samples: &[f32]) {
        let mut s = self.0.lock();
        s.q.extend(samples);
        let max = s.delay + 96000 * 2;
        if s.q.len() > max {
            let extra = (s.q.len() - max) & !1;
            s.q.drain(..extra);
        }
    }
    /// Llena `out`; si falta audio, completa con silencio y vuelve a juntar colchón antes de seguir. Para que no falte ni sobre,
    /// estira o achica cada bloque un cuadro (0,2 %, no se oye) según cómo venga la cola.
    pub fn pull(&self, out: &mut [f32], delay_ms: u32) {
        let mut s = self.0.lock();
        let delay = delay_ms as usize * 96;
        if delay != s.delay {
            (s.delay, s.ready) = (delay, false);
        }
        let want = delay + CUSHION;
        if !s.ready && s.q.len() >= want + out.len() {
            (s.ready, s.least, s.pulled, s.stretch) = (true, usize::MAX, 0, 0);
        }
        if s.ready && s.q.len() > want + out.len() + SLACK {
            let extra = (s.q.len() - want - out.len()) & !1;
            s.q.drain(..extra);
        }
        let frames = out.len() / 2;
        let from = frames.saturating_add_signed(-s.stretch);
        if s.ready && s.stretch != 0 && frames > 1 && s.q.len() >= (from + 1) * 2 {
            for (i, d) in out.iter_mut().enumerate() {
                let at = (i / 2) as f32 * from as f32 / frames as f32;
                let (a, b) = (s.q[at as usize * 2 + i % 2], s.q[at as usize * 2 + 2 + i % 2]);
                *d = a + (b - a) * at.fract();
            }
            s.q.drain(..from * 2);
        } else {
            let n = if s.ready { out.len().min(s.q.len()) } else { 0 };
            out.iter_mut().zip(s.q.drain(..n)).for_each(|(d, v)| *d = v);
            out[n..].fill(0.);
            if n < out.len() {
                s.ready = false;
            }
        }
        (s.least, s.pulled) = (s.least.min(s.q.len()), s.pulled + out.len());
        if s.pulled >= 96000 {
            s.stretch = if s.least < delay + CUSHION / 2 { 1 } else if s.least > delay + CUSHION * 3 / 2 { -1 } else { 0 };
            (s.least, s.pulled) = (usize::MAX, 0);
        }
    }
}

fn format() -> WaveFormat {
    WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None)
}

/// Nombres de los dispositivos de entrada o de salida.
pub fn devices(dir: Direction) -> Vec<String> {
    let list = || -> WasapiRes<Vec<String>> {
        let all = DeviceEnumerator::new()?.get_device_collection(dir)?;
        (0..all.get_nbr_devices()?).map(|i| all.get_device_at_index(i)?.get_friendlyname()).collect()
    };
    list().unwrap_or_default()
}

/// El nombre de cada dispositivo por su código de Windows.
pub fn codes() -> std::collections::HashMap<String, String> {
    let list = |dir| -> WasapiRes<Vec<(String, String)>> {
        let all = DeviceEnumerator::new()?.get_device_collection(dir)?;
        (0..all.get_nbr_devices()?).map(|i| all.get_device_at_index(i).and_then(|d| Ok((d.get_id()?, d.get_friendlyname()?)))).collect()
    };
    [Direction::Capture, Direction::Render].into_iter().flat_map(|d| list(d).unwrap_or_default()).collect()
}

fn device(name: &str, dir: Direction) -> WasapiRes<Device> {
    let e = DeviceEnumerator::new()?;
    if name.is_empty() { e.get_default_device(dir) } else { e.get_device_collection(dir)?.get_device_with_name(name) }
}

fn capture_once(kind: &Kind, feed: &Feed, stop: &AtomicBool) -> WasapiRes<()> {
    let mut default_id = None;
    let (mut client, dir) = match kind {
        Kind::AppAudio { exe } => {
            let Some(pid) = win::root_pid(exe) else { return Err(WasapiError::DeviceNotFound(exe.clone())) };
            (AudioClient::new_application_loopback_client(pid, true)?, Direction::Render)
        }
        Kind::AudioInput { device: d } | Kind::AudioOutput { device: d } => {
            let dir = if matches!(kind, Kind::AudioInput { .. }) { Direction::Capture } else { Direction::Render };
            let dev = device(d, dir)?;
            if d.is_empty() {
                default_id = Some(dev.get_id()?);
            }
            (dev.get_iaudioclient()?, dir)
        }
        _ => return Ok(()),
    };
    // por sondeo: en bucle (loopback) Windows no siempre avisa con eventos
    let mode = StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 2_000_000 };
    client.initialize_client(&format(), Direction::Capture, mode, None)?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;
    let (mut bytes, mut samples, mut checked) = (VecDeque::new(), vec![], Instant::now());
    while !stop.load(Relaxed) {
        win::urgent_if_needed();
        while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            let info = capture.read_from_device_to_deque(&mut bytes)?;
            samples.clear();
            let raw = bytes.make_contiguous();
            samples.extend(raw.chunks_exact(4).map(|b| if info.flags.silent { 0. } else { f32::from_le_bytes(b.try_into().unwrap()) }));
            bytes.clear();
            feed.push(&samples);
        }
        std::thread::sleep(Duration::from_millis(5));
        if checked.elapsed() > Duration::from_secs(1) {
            checked = Instant::now();
            // cambió el predeterminado de Windows, o la aplicación se cerró: se vuelve a abrir
            if default_id.is_some() && device("", dir).and_then(|d| d.get_id()).ok() != default_id {
                break;
            }
            if let Kind::AppAudio { exe } = kind
                && win::root_pid(exe).is_none()
            {
                break;
            }
        }
    }
    client.stop_stream()
}

/// Un hilo que captura un dispositivo y lo vuelve a abrir si se desconecta.
struct Capture {
    kind: Kind,
    feed: Arc<Feed>,
    stop: Arc<AtomicBool>,
}

impl Capture {
    fn start(kind: Kind) -> Capture {
        let (feed, stop) = (Arc::new(Feed::default()), Arc::new(AtomicBool::new(false)));
        let (k, f, s) = (kind.clone(), feed.clone(), stop.clone());
        std::thread::spawn(move || {
            let _ = initialize_mta();
            let mut last = String::new();
            while !s.load(Relaxed) {
                if let Some(Err(e)) = safe::catch(|| capture_once(&k, &f, &s)) {
                    let e = e.to_string();
                    if e != last {
                        crate::log(&format!("{}: {e}", k.label()));
                        last = e;
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        Capture { kind, feed, stop }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

/// Reproduce el monitoreo en los auriculares.
struct Speaker {
    device: String,
    feed: Arc<Feed>,
    stop: Arc<AtomicBool>,
}

impl Speaker {
    fn start(name: &str) -> Speaker {
        let (feed, stop) = (Arc::new(Feed::default()), Arc::new(AtomicBool::new(false)));
        let (n, f, s) = (name.to_string(), feed.clone(), stop.clone());
        std::thread::spawn(move || {
            let _ = initialize_mta();
            win::urgent_thread();
            let play = || -> WasapiRes<()> {
                let mut client = device(&n, Direction::Render)?.get_iaudioclient()?;
                let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 200_000 };
                client.initialize_client(&format(), Direction::Render, mode, None)?;
                let event = client.set_get_eventhandle()?;
                let render = client.get_audiorenderclient()?;
                client.start_stream()?;
                let mut buf = vec![];
                while !s.load(Relaxed) {
                    let frames = client.get_available_space_in_frames()? as usize;
                    buf.resize(frames * 2, 0.);
                    f.pull(&mut buf, 0);
                    let bytes: Vec<u8> = buf.iter().flat_map(|v| v.to_le_bytes()).collect();
                    if frames > 0 {
                        render.write_to_device(&bytes, None)?;
                    }
                    event.wait_for_event(1000)?;
                }
                client.stop_stream()
            };
            while !s.load(Relaxed) {
                if let Some(Err(e)) = safe::catch(play) {
                    crate::log(&format!("Monitoreo: {e}"));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        Speaker { device: name.into(), feed, stop }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

#[derive(Default)]
struct Strip {
    fx: HashMap<Id, State>,
    /// Lo último que salió de los filtros, para la cadena lateral de otro compresor.
    out: Vec<f32>,
    active: f32,
    gain: f32,
}

pub type Mix = [[f32; BLOCK]; TRACKS];

#[derive(Default)]
pub struct Mixer {
    captures: HashMap<Id, Capture>,
    strips: HashMap<Id, Strip>,
    speaker: Option<Speaker>,
    stinger: Vec<f32>,
    limiters: [Limiter; TRACKS],
}

impl Mixer {
    /// Mezcla 10 ms.
    pub fn tick(&mut self, sh: &Shared) -> Mix {
        let p = sh.project();
        let audible = p.visible_sources(p.program);
        let fade_ms = match &p.scene(p.program).and_then(|s| s.transition.as_ref()).unwrap_or(&p.transition) {
            Transition { kind: TransitionKind::Cut, .. } => 10,
            t => t.ms.max(10),
        };
        let step = 10. / fade_ms as f32;
        let mut mix: Mix = [[0.; BLOCK]; TRACKS];
        let mut monitor = vec![0f32; BLOCK];
        let mut monitoring = false;

        self.captures.retain(|id, c| p.source(*id).is_some_and(|s| s.kind == c.kind));
        self.strips.retain(|id, _| p.source(*id).is_some());

        for s in p.sources.iter().filter(|s| s.kind.has_audio()) {
            let feed = if s.kind.has_video() {
                sh.feeds.lock().get(&s.id).cloned()
            } else {
                Some(self.captures.entry(s.id).or_insert_with(|| Capture::start(s.kind.clone())).feed.clone())
            };
            let mut strip = self.strips.remove(&s.id).unwrap_or_default();
            let mut buf = vec![0f32; BLOCK];
            if let Some(f) = feed {
                f.pull(&mut buf, s.audio.offset_ms.max(0) as u32);
            }
            strip.fx.retain(|id, _| s.afx.iter().any(|f| f.id == *id));
            for f in s.afx.iter().filter(|f| f.enabled) {
                let st = strip.fx.entry(f.id).or_default();
                st.process(&f.fx, &mut buf, |id| self.strips.get(&id).map(|s| &s.out[..]).filter(|o| o.len() == BLOCK));
                if let Some(v) = &st.vst {
                    if sh.open_vst.lock().take_if(|o| *o == (s.id, f.id)).is_some() {
                        v.open_editor();
                    }
                    if let Ok(state) = v.saved.try_recv() {
                        sh.send(Cmd::VstState { source: s.id, filter: f.id, state });
                    }
                }
            }
            strip.out.clone_from(&buf);

            if s.audio.mono {
                for f in buf.chunks_exact_mut(2) {
                    f.fill((f[0] + f[1]) / 2.);
                }
            }
            let on = p.globals.contains(&s.id) || audible.contains(&s.id);
            let open = !s.audio.muted && (s.audio.push_to_talk == 0 || win::key_down(s.audio.push_to_talk));
            let goal = if open { db(s.audio.db) } else { 0. };
            let bal = [(1. - s.audio.balance).min(1.), (1. + s.audio.balance).min(1.)];
            let active = if on { (strip.active + step).min(1.) } else { (strip.active - step).max(0.) };
            let (from, to) = (strip.gain, goal * active);
            let mut peaks = [0f32; 2];
            for (i, f) in buf.chunks_exact_mut(2).enumerate() {
                let g = from + (to - from) * (i + 1) as f32 / (BLOCK / 2) as f32; // sin chasquidos al mutear
                for c in 0..2 {
                    f[c] *= g * bal[c];
                    peaks[c] = peaks[c].max(f[c].abs());
                }
            }
            (strip.active, strip.gain) = (active, to);
            self.strips.insert(s.id, strip);

            if on {
                let mut m = sh.meters.lock();
                let e = m.entry(s.id).or_default();
                *e = [e[0].max(peaks[0]), e[1].max(peaks[1])];
            }
            if s.audio.monitor != Monitor::Off {
                monitoring = true;
                add(&mut monitor, &buf);
            }
            if s.audio.monitor != Monitor::Only {
                for (_, track) in mix.iter_mut().enumerate().filter(|(t, _)| s.audio.tracks >> t & 1 != 0) {
                    add(track, &buf);
                }
            }
        }

        if let Some(f) = sh.feeds.lock().get(&STINGER) {
            self.stinger.resize(BLOCK, 0.);
            f.pull(&mut self.stinger, 0);
            mix.iter_mut().for_each(|t| add(t, &self.stinger));
        }
        self.limiters.iter_mut().zip(&mut mix).for_each(|(l, t)| l.process(t));

        if !monitoring {
            self.speaker = None;
        } else {
            let dev = &p.settings.monitor_device;
            if self.speaker.as_ref().is_none_or(|s| s.device != *dev) {
                self.speaker = Some(Speaker::start(dev));
            }
            self.speaker.as_ref().unwrap().feed.push(&monitor);
        }
        mix
    }
}

fn add(to: &mut [f32], from: &[f32]) {
    to.iter_mut().zip(from).for_each(|(d, s)| *d += s);
}

pub fn run(sh: &Arc<Shared>) {
    let _ = initialize_mta();
    win::urgent_thread();
    let mut mixer = Mixer::default();
    let mut next = Instant::now();
    while !sh.quit.load(Relaxed) {
        let mix = mixer.tick(sh);
        sh.beats[1].fetch_add(1, Relaxed);
        sh.outputs.lock().audio(&mix);
        next += Duration::from_millis(10);
        match next.checked_duration_since(Instant::now()) {
            Some(d) => std::thread::sleep(d),
            // la PC volvió de suspender: no tiene sentido mezclar de golpe lo que no pasó
            None if next.elapsed() > Duration::from_secs(2) => next = Instant::now(),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_keeps_order_and_delay() {
        let f = Feed::default();
        let mut out = [9f32; 960];
        f.pull(&mut out, 0);
        assert_eq!(out, [0.; 960]); // vacío: silencio
        let ramp: Vec<f32> = (0..9600).map(|v| v as f32).collect();
        f.push(&ramp);
        f.pull(&mut out, 0);
        assert_eq!((out[0], out[959]), (0., 959.));
        f.pull(&mut out, 200); // con 200 ms de retraso todavía no alcanza lo que hay
        assert_eq!(out, [0.; 960]);
        for _ in 0..20 {
            f.push(&ramp[..960]);
        }
        f.pull(&mut out, 200);
        assert_eq!(out[0], 960.);
    }

    /// Media hora de un dispositivo un poco más lento o más rápido que la PC: ni silencios ni saltos.
    #[test]
    fn a_device_with_another_clock_never_cuts() {
        for ppm in [-1000., -100., 0., 100., 1000.] {
            let (f, mut out) = (Feed::default(), [0f32; BLOCK]);
            let (mut sent, mut due, mut last) = (0u32, 0f64, None);
            for _ in 0..180_000 {
                due += 1. + ppm / 1e6;
                while due >= 1. {
                    due -= 1.;
                    let block: Vec<f32> = (0..BLOCK).map(|i| ((sent + i as u32 / 2) % 48000) as f32 + 1.).collect();
                    f.push(&block);
                    sent += BLOCK as u32 / 2;
                }
                f.pull(&mut out, 0);
                for s in out.chunks_exact(2) {
                    if let Some(l) = last {
                        let step: f32 = s[0] - l;
                        // la rampa vuelve a empezar cada segundo: ahí el paso es para atrás
                        assert!(s[0] > 0. && (step < 0. || (0.9..1.1).contains(&step)), "{ppm} ppm: de {l} a {}", s[0]);
                    }
                    last = (s[0] > 0.).then_some(s[0]).or(last);
                }
            }
            assert!(f.0.lock().q.len() < CUSHION * 2, "{ppm} ppm: se junta retraso");
        }
    }
}
