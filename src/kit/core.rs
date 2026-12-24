//! Núcleo de transmisión: el estudio (u OBS, por RTMP) → acá → Twitch, YouTube, Kick… todos con el mismo delay.
//! Reenvía sin recodificar a cada destino; si uno va a menos kbps, el estudio manda también esa calidad. Al activar el delay manda un video de relleno mientras guarda lo que llega, y
//! después sigue con lo guardado. Si el estudio se cae, sostiene las conexiones con un cartel hasta que vuelve.
use super::flv::{Part, Reader, Tag, Track};
use super::http::{Reply, Request, unquote};
use super::outputs::*;
use super::priority::{FLOOR, Link, Priority};
use super::{Res, config, dir, now, read_json, short_id, str_of, token, write_json};
use crate::output::{hide_key, tool};
use crate::{log, safe, win};
use parking_lot::{Condvar, Mutex};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// Cuánto se sostienen las conexiones esperando que vuelva el estudio.
const HOLD_MAX: f64 = 180.;

fn dests(cfg: &Value) -> &[Value] {
    cfg["destinations"].as_array().map_or(&[], Vec::as_slice)
}

fn is_vertical(d: &Value) -> bool {
    d["vertical"] == true
}

/// La misma config con las medidas del video vertical, si se usa.
fn upright(cfg: &Value) -> Option<Value> {
    let v = cfg["vertical"].as_object()?;
    let mut c = cfg.clone();
    v.iter().for_each(|(k, v)| c[k] = v.clone());
    Some(c)
}

fn floor(cfg: &Value) -> u32 {
    Some(num(&cfg["piso"])).filter(|f| *f > 0).unwrap_or(FLOOR)
}

fn enabled(d: &Value) -> bool {
    d["enabled"].as_bool().unwrap_or(true)
}

/// kbps por plataforma según la prueba de subida. La prueba mide UNA conexión: si no llegó al tope, lo que limita es esa
/// conexión y cada plataforma va por la suya, así que no se reparte; si llegó, se reparte la subida entre las activas.
fn advise(mbps: f64, top: bool, active: usize) -> u32 {
    let kbps = mbps * 750.; // tres cuartos de lo medido: margen para los picos
    let each = if top { kbps / active.max(1) as f64 } else { kbps };
    each.min(8000.) as u32 / 500 * 500
}

/// Segmentos TCP salidos y reenviados en toda la PC.
fn tcp_segments() -> Option<(u32, u32)> {
    use windows::Win32::NetworkManagement::IpHelper::*;
    let mut s = MIB_TCPSTATS_LH::default();
    (unsafe { GetTcpStatisticsEx(&mut s, 2) } == 0).then_some((s.dwOutSegs, s.dwRetransSegs))
}

// ------------------------------------------------------------------ máquina de estados

#[derive(Clone, Copy, PartialEq, Debug)]
enum Want {
    Delay,
    Live,
    Toggle,
}

struct In {
    at: f64,
    tag: Tag,
}

/// El estudio se cayó: mientras vuelve, se manda el cartel en loop.
struct Hold {
    since: f64,
    start: f64,
    at: usize,
}

#[derive(Default)]
struct State {
    buf: VecDeque<In>,
    /// Modo repetir: lo que ya salió en vivo, para volver atrás al activar el delay.
    hist: VecDeque<In>,
    live: Headers,
    want: Option<Want>,
    filling: bool,
    delay: f64,
    filler: Vec<Tag>,
    filler_headers: Vec<Tag>,
    next_filler: Option<Vec<Tag>>,
    fi: usize,
    t0: f64,
    rewind: bool,
    seconds: f64,
    connected: bool,
    /// El estudio quiere estar al aire: si se corta la entrada es porque se cayó.
    on_air: bool,
    sign: Vec<Tag>,
    hold: Option<Hold>,
    /// La vertical: si no hay con qué tapar el delay se queda quieta. Mostrar el vivo delataría lo que la otra atrasa.
    never_live: bool,
}

impl State {
    fn live_headers(&self) -> impl Iterator<Item = Tag> + '_ {
        std::iter::once(Tag::mark(Part::Resync)).chain(self.live.iter().map(|h| h.1.clone()))
    }

    fn start_filler(&mut self, now: f64, out: &mut Vec<Tag>) {
        if let Some(f) = self.next_filler.take().filter(|f| !f.is_empty()) {
            // sin sus medidas: durante el stream valen las del estudio
            let (h, f) = f.into_iter().filter(|t| t.part != Part::Skip && t.typ != 18).partition(|t| t.part == Part::Header);
            (self.filler_headers, self.filler) = (h, f);
        }
        (self.filling, self.fi, self.t0) = (true, 0, now);
        out.push(Tag::mark(Part::Resync));
        out.extend(self.filler_headers.iter().cloned());
    }

    fn has_filler(&self) -> bool {
        !self.filler.is_empty() || self.next_filler.as_ref().is_some_and(|f| !f.is_empty())
    }

    fn turn_on(&mut self, now: f64, out: &mut Vec<Tag>) {
        if self.filling || self.delay > 0. {
            return log("El delay ya está activo.");
        }
        if !self.connected {
            return log("Nadie está transmitiendo: el delay no se activa."); // el relleno saldría solo a las plataformas
        }
        if !self.rewind && self.has_filler() {
            self.start_filler(now, out);
            return log(&format!("Delay activando: se muestra el video ({} s).", self.seconds));
        }
        // vuelve al cuadro clave más nuevo que tenga al menos esos segundos (o al más viejo que haya)
        let keys: Vec<usize> = (0..self.hist.len()).filter(|i| self.hist[*i].tag.part == Part::Key).collect();
        if keys.is_empty() && self.never_live {
            self.delay = self.seconds;
            out.extend(self.live_headers());
            return log("La salida vertical espera quieta el delay.");
        }
        let Some(&i) = keys.iter().rev().find(|i| self.hist[**i].at <= now - self.seconds).or(keys.first()) else {
            return log("Todavía no hay nada guardado para repetir.");
        };
        let mut again: VecDeque<In> = self.hist.drain(..).skip(i).collect();
        again.append(&mut self.buf);
        self.buf = again;
        self.delay = now - self.buf[0].at;
        out.extend(self.live_headers());
        log(&format!("En diferido al instante: {:.1} s (se repite lo último).", self.delay));
    }

    fn turn_off(&mut self, now: f64, out: &mut Vec<Tag>) {
        if !self.filling && self.delay == 0. {
            return;
        }
        (self.filling, self.delay) = (false, 0.);
        self.buf.clear();
        self.hist.clear();
        match &mut self.hold {
            Some(h) => (h.start, h.at) = (now, usize::MAX), // sigue el cartel, desde el principio
            None => out.extend(self.live_headers()),
        }
        log("En vivo, sin delay.");
    }

    /// Lo que tiene que salir ahora.
    fn step(&mut self, now: f64) -> Vec<Tag> {
        let mut out = vec![];
        match self.want.take() {
            Some(Want::Delay) => self.turn_on(now, &mut out),
            Some(Want::Toggle) if !self.filling && self.delay == 0. => self.turn_on(now, &mut out),
            Some(_) => self.turn_off(now, &mut out),
            None => {}
        }
        if self.filling {
            self.fill(now, &mut out);
        }
        if !self.filling {
            self.play(now, &mut out);
        }
        out
    }

    fn fill(&mut self, now: f64, out: &mut Vec<Tag>) {
        let late = (now - self.t0) * 1000.;
        while self.fi < self.filler.len() && (self.filler[self.fi].ts - self.filler[0].ts) as f64 <= late {
            out.push(self.filler[self.fi].clone());
            self.fi += 1;
        }
        if self.fi < self.filler.len() {
            return;
        }
        // si se cortó la entrada durante el video, se entrega el corte en vez de repetir el video
        while self.buf.front().is_some_and(|t| !matches!(t.tag.part, Part::Key | Part::Cut)) {
            self.buf.pop_front();
        }
        let Some(t) = self.buf.front() else {
            return self.start_filler(now, out); // no llegó nada mientras tanto: se repite
        };
        let key = t.tag.part == Part::Key;
        (self.filling, self.delay) = (false, now - t.at);
        if key {
            out.extend(self.live_headers());
            log(&format!("En diferido: {:.1} s de atraso.", self.delay));
        }
    }

    fn play(&mut self, now: f64, out: &mut Vec<Tag>) {
        while self.buf.front().is_some_and(|t| t.at + self.delay <= now) {
            let t = self.buf.pop_front().unwrap();
            if t.tag.part == Part::Cut {
                self.hist.clear(); // lo anterior no se puede repetir en la conexión nueva
                if self.hold.is_some() {
                    continue;
                }
                if self.on_air && !self.sign.is_empty() {
                    log("Se cortó la entrada sin aviso: se sostienen las plataformas con «Ya volvemos».");
                    self.hold = Some(Hold { since: now, start: now, at: usize::MAX });
                } else {
                    out.push(Tag::mark(Part::End));
                }
                continue;
            }
            if self.hold.is_some() {
                if t.tag.part != Part::Key {
                    continue;
                }
                log(&format!("Volvió la entrada tras {:.1} s.", now - self.hold.take().unwrap().since));
                out.extend(self.live_headers());
            }
            out.push(t.tag.clone());
            if self.rewind && self.delay == 0. {
                self.hist.push_back(t);
            }
        }
        // 10 s de más: alcanza para tener un cuadro clave de hace n s aunque lleguen cada 10
        while self.hist.front().is_some_and(|t| t.at < now - self.seconds - 10.) {
            self.hist.pop_front();
        }
        let Some(h) = &mut self.hold else { return };
        if !self.on_air || now - h.since > HOLD_MAX {
            log("La entrada no volvió: se cierran las plataformas.");
            self.hold = None;
            return out.push(Tag::mark(Part::End));
        }
        if h.at >= self.sign.len() {
            (h.at, h.start) = (0, now);
            out.push(Tag::mark(Part::Resync));
        }
        while let Some(t) = self.sign.get(h.at).filter(|t| (t.ts - self.sign[0].ts) as f64 <= (now - h.start) * 1000.) {
            if t.part != Part::Skip && t.typ != 18 {
                out.push(t.clone());
            }
            h.at += 1;
        }
    }
}

/// Salida hacia los destinos: tiempos de corrido, pase lo que pase con la entrada.
#[derive(Default)]
struct Emitter {
    headers: Headers,
    synced: bool,
    offset: i64,
    last_out: i64,
    last_pts: i64,
    /// Último tiempo por pista: la del VOD no empuja los tiempos del audio principal.
    last: HashMap<Track, i64>,
    wall: Option<Instant>,
}

impl Emitter {
    /// El tiempo con el que sale el tag; `None` si no sale.
    fn time(&mut self, t: &Tag) -> Option<i64> {
        if !self.synced {
            // cada tramo nuevo arranca en cuadro clave, con tiempos continuos
            if t.part != Part::Key {
                return None;
            }
            let gap = self.wall.map_or(33, |w| (w.elapsed().as_millis() as i64).max(33));
            // last_pts: los B-frames del tramo anterior se muestran después de su dts
            self.offset = (self.last_out + gap).max(self.last_pts + 33) - t.ts;
            self.synced = true;
        }
        let last = self.last.entry(t.track()).or_insert(0);
        let ts = (t.ts + self.offset).max(*last);
        *last = ts;
        self.last_out = self.last_out.max(ts);
        if t.typ == 9 && t.data.len() > 4 {
            let shift = i32::from_be_bytes([t.data[2], t.data[3], t.data[4], 0]) >> 8;
            self.last_pts = self.last_pts.max(ts + shift as i64);
        }
        self.wall = Some(Instant::now());
        Some(ts)
    }
}

// ------------------------------------------------------------------ el puente entero

type Outs = Arc<Vec<(String, Arc<Output>)>>;

#[derive(Default)]
pub struct Core {
    /// La misma para los dos.
    cfg: Arc<Mutex<Value>>,
    /// El otro puente, el del video vertical: igual a este, con su entrada y sus destinos. Lo tiene solo el principal.
    tall: OnceLock<Arc<Core>>,
    /// Y en el vertical, el principal.
    main: OnceLock<Weak<Core>>,
    st: Mutex<State>,
    cv: Condvar,
    emitter: Mutex<Emitter>,
    outs: Mutex<Outs>,
    /// Lo llaman el panel y la prioridad: dos a la vez armarían dos ffmpeg con la misma clave.
    syncing: Mutex<()>,
    prio: Mutex<Priority>,
    received: AtomicU64,
    in_kbps: AtomicU32,
    loss: Mutex<Option<f64>>,
    history: Mutex<VecDeque<Value>>,
    jumps: Mutex<VecDeque<(u64, String)>>,
    test: Mutex<Value>,
    busy: Mutex<String>,
    lengths: Mutex<HashMap<(String, Duration), Option<f64>>>,
    previews: [Preview; 2],
    /// Solo si transmite otro programa: el ffmpeg que habla RTMP con él.
    ingest: Mutex<Option<Arc<Proc>>>,
    /// kbps del video principal, si el estudio puede mandar también otras calidades. 0: no puede.
    top: AtomicU32,
    port: AtomicU32,
    /// Estaba con delay cuando se cayó este proceso: se vuelve a activar apenas hay señal.
    delay_again: AtomicBool,
}

impl Core {
    fn new(cfg: Value) -> Arc<Core> {
        let c = Core { test: Mutex::new(json!({ "estado": "" })), cfg: Arc::new(Mutex::new(cfg)), ..Default::default() };
        c.tune();
        c.sync();
        Arc::new(c)
    }

    /// Le suma el puente del video vertical.
    fn stand_up(self: &Arc<Core>) -> Arc<Core> {
        let t = Arc::new(Core { cfg: self.cfg.clone(), main: Arc::downgrade(self).into(), ..Default::default() });
        t.st.lock().never_live = true;
        t.tune();
        t.sync();
        let _ = self.tall.set(t.clone());
        t
    }

    /// El puente que manda a ese destino.
    fn of(&self, d: &Value) -> &Core {
        self.tall.get().filter(|_| is_vertical(d)).map_or(self, |t| t)
    }

    fn sync_all(&self) {
        self.sync();
        self.tall.get().inspect(|t| t.sync());
    }

    /// El atraso que tiene, o que va a tener apenas termine el video de espera.
    fn behind(&self) -> f64 {
        let s = self.st.lock();
        if s.filling || self.delay_again.load(SeqCst) { s.seconds } else { s.delay }
    }

    /// Pasa a la máquina de estados lo que usa de la config.
    fn tune(&self) {
        let cfg = self.cfg.lock().clone();
        let mut s = self.st.lock();
        (s.rewind, s.seconds) = (str_of(&cfg, "filler_mode") == "rewind", cfg["delay_seconds"].as_f64().unwrap_or(15.));
    }

    fn request(&self, w: Want) {
        let mut s = self.st.lock();
        // los dos tienen que hacer lo mismo, aunque uno estuviera distinto
        let w = match w {
            Want::Toggle if s.filling || s.delay > 0. => Want::Live,
            Want::Toggle => Want::Delay,
            w => w,
        };
        s.want = Some(w);
        drop(s);
        self.cv.notify_one();
        self.tall.get().inspect(|t| t.request(w));
    }

    fn save(&self) -> Res<()> {
        let cfg = self.cfg.lock().clone();
        write_json(&dir().join("config.json"), &cfg)
    }

    fn outs(&self) -> Outs {
        self.outs.lock().clone()
    }

    fn sending(&self) -> bool {
        self.outs().iter().any(|(_, o)| o.running()) || self.tall.get().is_some_and(|t| t.sending())
    }

    /// Arranca o para destinos según la config; se puede llamar con el stream andando.
    fn sync(&self) {
        let _turn = self.syncing.lock();
        let cfg = self.cfg.lock().clone();
        let cut = self.prio.lock().cut.clone();
        let old = self.outs();
        let mut list = vec![];
        for d in dests(&cfg).iter().filter(|d| enabled(d) && is_vertical(d) == self.main.get().is_some()) {
            let (id, url) = (str_of(d, "id").to_string(), dest_url(d));
            let mut kbps = cut.get(&id).copied().unwrap_or_else(|| num(&d["bitrate"])); // lo bajado por la prioridad manda
            let top = self.top.load(SeqCst);
            if top > 0 && kbps >= top {
                kbps = 0; // más que el estudio no hay
            }
            let recode = top == 0 && kbps > 0;
            let o = match old.iter().find(|(i, _)| *i == id).map(|(_, o)| o.clone()) {
                Some(o) if o.url == url && o.recode == recode && (!recode || o.bitrate.load(SeqCst) == kbps) => {
                    o.bitrate.store(kbps, SeqCst);
                    o
                }
                before => {
                    before.iter().for_each(|b| b.close());
                    Output::new(url, kbps, recode, before)
                }
            };
            list.push((id, o));
        }
        old.iter().filter(|(id, _)| !list.iter().any(|(i, _)| i == id)).for_each(|(_, o)| o.close());
        *self.outs.lock() = Arc::new(list);
    }

    /// Las calidades que el estudio tiene que mandar además de la principal, en kbps.
    fn qualities(&self) -> Vec<u32> {
        let (cfg, cut, top) = (self.cfg.lock().clone(), self.prio.lock().cut.clone(), self.top.load(SeqCst));
        let mine: Vec<&Value> = dests(&cfg).iter().filter(|d| enabled(d) && is_vertical(d) == self.main.get().is_some()).collect();
        let mut l: Vec<u32> = mine.iter().map(|d| num(&d["bitrate"])).chain(cut.into_values()).collect();
        // con delay lo que se pida ahora sale recién dentro de un rato: la del piso va siempre, por si hay que bajar a las demás
        if mine.len() > 1 && mine.iter().any(|d| d["id"] == cfg["principal"]) && self.behind() > 0. {
            l.push(floor(&cfg));
        }
        l.retain(|k| (1..top).contains(k));
        l.sort();
        l.dedup();
        l
    }

    fn emit(&self, t: Tag) {
        let outs = self.outs();
        let mut e = self.emitter.lock();
        match t.part {
            Part::Resync => e.synced = false,
            Part::End => {
                outs.iter().for_each(|(_, o)| o.stop());
                self.previews[1].stop();
                e.synced = false;
            }
            Part::Header => {
                put_header(&mut e.headers, &t);
                self.previews[1].feed(&t, e.last_out);
                let t = Tag { ts: e.last_out, ..t };
                outs.iter().for_each(|(_, o)| o.header(t.clone()));
            }
            Part::Alt if t.kind() == Part::Header => put_header(&mut e.headers, &t),
            Part::Key | Part::Frame | Part::Alt => {
                let Some(ts) = e.time(&t) else { return };
                self.previews[1].feed(&t, ts);
                let t = Tag { ts, ..t };
                outs.iter().for_each(|(_, o)| o.send(&t, &e.headers));
            }
            Part::Skip | Part::Cut => {}
        }
    }

    fn run(&self) {
        loop {
            let todo = {
                let mut s = self.st.lock();
                self.cv.wait_for(&mut s, Duration::from_millis(5));
                s.step(clock())
            };
            todo.into_iter().for_each(|t| self.emit(t));
        }
    }

    /// El video vertical se usa: el estudio lo manda y alguien lo quiere.
    fn wanted(&self) -> bool {
        let cfg = self.cfg.lock();
        cfg["vertical"].is_object() && dests(&cfg).iter().any(|d| enabled(d) && is_vertical(d))
    }

    /// Recibe el stream: del estudio directo, o de otro programa por RTMP.
    fn receive(&self) {
        let tall = self.main.get().is_some();
        // lejos del otro: buscando un puerto libre a la vez podrían elegir el mismo
        let first = num(&self.cfg.lock()["listen_port"]).clamp(1, 65000) as u16 + if tall { 100 } else { 0 };
        loop {
            if tall && !self.wanted() {
                self.port.store(0, SeqCst);
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            // el de siempre, salvo que lo tenga otro programa (por ejemplo, otro Rust Live abierto)
            let port = win::free_port(first);
            let Ok(l) = TcpListener::bind(("127.0.0.1", port)) else {
                std::thread::sleep(Duration::from_secs(5));
                continue;
            };
            if self.port.swap(port as u32, SeqCst) != port as u32 {
                log(&format!("Esperando el stream en el puerto {port} (rtmp://127.0.0.1:{port}/live para otro programa)."));
            }
            for c in l.incoming().map_while(Result::ok) {
                let mut kind = [0];
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                let ok = c.peek(&mut kind).is_ok();
                let _ = c.set_read_timeout(None);
                match kind[0] {
                    b'F' if ok => self.take(c),
                    3 if ok => self.translate(c, port).unwrap_or_else(|e| log(&e)),
                    _ => {}
                }
                if tall && !self.wanted() {
                    break;
                }
            }
        }
    }

    /// Otro programa que transmite acá: un ffmpeg habla RTMP con él y entrega FLV.
    fn translate(&self, mut from: TcpStream, port: u16) -> Res<()> {
        let inner = win::free_port(port + 1);
        let mut child = tool("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-listen", "1", "-i", &format!("rtmp://127.0.0.1:{inner}/live/stream")])
            .args(["-map", "0", "-c", "copy", "-f", "flv", "-flush_packets", "1", "-"])
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| "Falta ffmpeg: winget install ffmpeg.")?;
        let out = child.stdout.take().unwrap();
        let proc = Proc::new(child);
        *self.ingest.lock() = Some(proc.clone());
        // tarda un poco en escuchar
        let to = (0..100).find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            TcpStream::connect(("127.0.0.1", inner)).ok()
        });
        if let Some(mut to) = to
            && let (Ok(mut back), Ok(mut reply)) = (to.try_clone(), from.try_clone())
        {
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(std::net::Shutdown::Both);
            });
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut back, &mut reply);
                let _ = reply.shutdown(std::net::Shutdown::Both);
            });
            self.take(out);
        }
        proc.kill();
        let _ = proc.wait(Duration::from_secs(5));
        Ok(())
    }

    /// Lo que llega, hasta que se corta.
    fn take(&self, from: impl Read) {
        let tall = self.main.get().is_some();
        let mut connected = false;
        for mut t in Reader::new(BufReader::with_capacity(1 << 16, from)).into_iter().flatten() {
            if t.part != Part::Alt {
                self.received.fetch_add(t.size() as u64, SeqCst);
            }
            if !std::mem::replace(&mut connected, true) {
                log(if tall { "Entrada vertical conectada." } else { "Entrada conectada." });
                // si el horizontal ya va con delay, el vertical entra igual de atrasado
                let late = self.main.get().and_then(Weak::upgrade).map_or(0., |m| m.behind());
                let mut s = self.st.lock();
                if late > 0. && !s.filling && s.delay == 0. {
                    s.delay = late;
                }
                s.connected = true;
                drop(s);
                self.previews[0].stop(); // los tiempos vuelven a 0: decodificador nuevo
            }
            if t.typ == 18 {
                // cada entrada dice si puede mandar otras calidades
                let top = std::mem::take(&mut t.kbps);
                if self.top.swap(top, SeqCst) != top {
                    self.sync();
                }
            }
            if t.part == Part::Skip {
                continue;
            }
            self.previews[0].feed(&t, t.ts);
            if t.part == Part::Key && self.st.lock().has_filler() && self.delay_again.swap(false, SeqCst) {
                log("Estaba con delay antes de la caída: se vuelve a activar.");
                self.request(Want::Delay);
            }
            let mut s = self.st.lock();
            if t.kind() == Part::Header {
                put_header(&mut s.live, &t);
            }
            s.buf.push_back(In { at: clock(), tag: t });
            drop(s);
            self.cv.notify_one();
        }
        if connected {
            log("Entrada desconectada.");
            self.previews[0].stop(); // sin esto el panel queda con el último cuadro congelado
            let mut s = self.st.lock();
            s.connected = false;
            s.buf.push_back(In { at: clock(), tag: Tag::mark(Part::Cut) });
        }
    }

    /// Cada segundo: kbps de entrada y de cada salida, la pérdida de la red (últimos 10 s) y la prioridad.
    fn measure(&self) {
        let mut before = self.received.load(SeqCst);
        let mut sent: HashMap<usize, VecDeque<u64>> = HashMap::new();
        let mut inputs: VecDeque<u32> = VecDeque::new();
        let mut window: VecDeque<(u64, u64)> = VecDeque::new();
        let mut seen: HashMap<usize, u32> = HashMap::new();
        let mut tcp = tcp_segments();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let total = self.received.load(SeqCst);
            let input = ((total - before) * 8 / 1000) as u32;
            before = total;
            self.in_kbps.store(input, SeqCst);
            push(&mut inputs, input, 10); // el límite va con el pico: un bache de la entrada no hace tirar de más
            let top = inputs.iter().max().copied().unwrap_or(0);
            // el primer segundo viene cortado: sin esperar otros, lo que se junta mientras conecta parecería atraso
            let known = inputs.iter().filter(|i| **i > 0).count() > 2;
            let outs = self.outs();
            let key = |o: &Arc<Output>| Arc::as_ptr(o) as usize;
            sent.retain(|k, _| outs.iter().any(|(_, o)| key(o) == *k));
            seen.retain(|k, _| outs.iter().any(|(_, o)| key(o) == *k));
            for (id, o) in outs.iter() {
                // promedio de 5 s: ffmpeg cuenta lo que sale de a bloques
                let done = o.sent.load(SeqCst);
                let s = sent.entry(key(o)).or_default();
                push(s, done, 6);
                o.kbps.store((s[s.len() - 1].saturating_sub(s[0]) * 8 / 1000 / (s.len() as u64 - 1).max(1)) as u32, SeqCst);
                o.limit.store(if known { o.pace(top) as u64 * 1000 / 8 * MAX_LATE } else { 0 }, SeqCst);
                let drops = o.drops.load(SeqCst);
                if drops > seen.insert(key(o), drops).unwrap_or(0) {
                    push(&mut self.jumps.lock(), (now() as u64, id.clone()), 300);
                }
            }
            let fresh = tcp_segments();
            if let (Some(a), Some(b)) = (fresh, tcp) {
                push(&mut window, (a.0.wrapping_sub(b.0) as u64, a.1.wrapping_sub(b.1) as u64), 10); // los contadores dan la vuelta
                let (out, again) = window.iter().fold((0, 0), |s, w| (s.0 + w.0, s.1 + w.1));
                *self.loss.lock() = (out > 500).then(|| (again as f64 * 1e4 / out as f64).round() / 100.);
            }
            tcp = fresh;
            self.prioritize(input);
            if self.st.lock().connected || outs.iter().any(|(_, o)| o.running()) {
                let d: Map<String, Value> = outs
                    .iter()
                    .filter(|(_, o)| o.running())
                    .map(|(id, o)| (id.clone(), json!([o.kbps.load(SeqCst), round1(o.late(input))])))
                    .collect();
                push(&mut self.history.lock(), json!({ "t": now() as u64, "in": input, "perdida": *self.loss.lock(), "d": d }), 1800);
            }
        }
    }

    fn prioritize(&self, input: u32) {
        let cfg = self.cfg.lock().clone();
        let outs = self.outs();
        let links: Vec<Link> = dests(&cfg)
            .iter()
            .filter_map(|d| {
                let (_, o) = outs.iter().find(|(id, _)| id == str_of(d, "id"))?;
                Some(Link {
                    id: str_of(d, "id").into(),
                    name: str_of(d, "name").into(),
                    running: o.running(),
                    bitrate: o.bitrate.load(SeqCst),
                    wanted: num(&d["bitrate"]),
                    late: o.late(input),
                    drops: o.drops.load(SeqCst),
                })
            })
            .collect();
        let told = self.prio.lock().step(clock(), str_of(&cfg, "principal"), floor(&cfg), input, &links);
        if let Some(t) = told {
            log(&t);
            self.sync();
        }
    }

    /// Mide cuánto sube la conexión hasta Twitch con su modo de prueba (?bandwidthtest=true: no sale en vivo). Manda ruido
    /// y cuenta lo que pasa. Solo sin stream: si no, competiría con él.
    fn test_upload(self: &Arc<Core>) -> Res<()> {
        let cfg = self.cfg.lock().clone();
        let mut t = self.test.lock();
        if str_of(&t, "estado") == "probando" {
            return Err("Ya se está probando.".into());
        }
        if self.st.lock().connected || self.sending() {
            return Err("Probá la subida sin stream: si no, la prueba le quita lugar a la transmisión.".into());
        }
        let twitch = dests(&cfg).iter().find(|d| str_of(d, "url").contains("twitch.tv") && !str_of(d, "key").is_empty());
        let Some(d) = twitch else {
            return Err("Para probar hace falta Twitch con su clave en Plataformas: la prueba usa su modo sin salir en vivo.".into());
        };
        *t = json!({ "estado": "probando", "progreso": 0, "mbps": 0 });
        let (me, url) = (self.clone(), format!("{}?bandwidthtest=true", dest_url(d)));
        let active = dests(&cfg).iter().filter(|d| enabled(d)).count();
        std::thread::spawn(move || {
            let r = safe::catch(|| me.upload(&url, active)).unwrap_or(Err("La prueba falló: quedó en el log.".into()));
            *me.test.lock() = r.unwrap_or_else(|e| json!({ "estado": "error", "error": e, "hora": now() }));
        });
        Ok(())
    }

    fn upload(&self, url: &str, active: usize) -> Res<Value> {
        const SECS: f64 = 20.;
        const MBPS: f64 = 25.;
        let mut child = low("ffmpeg")
            .args("-hide_banner -loglevel error -re -f lavfi -i color=s=1280x720:r=30:d=20,noise=alls=80:allf=t".split(' '))
            .args("-f lavfi -i anullsrc=r=48000:cl=stereo -shortest -c:v libx264 -preset ultrafast -tune zerolatency -b:v 25M".split(' '))
            .args("-maxrate 25M -bufsize 25M -g 60 -c:a aac -b:a 128k -progress pipe:1 -stats_period 1 -f flv".split(' '))
            .arg(url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("No se pudo abrir ffmpeg: {e}"))?;
        let (out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let (proc, start) = (Proc::new(child), Instant::now());
        std::thread::spawn(move || {
            if proc.wait(Duration::from_secs_f64(SECS + 15.)).is_none() {
                proc.kill(); // trabada: no se espera para siempre
            }
        });
        let rate = |a: (f64, f64), b: (f64, f64)| (b.1 - a.1) * 8. / 1e6 / (b.0 - a.0).max(0.1);
        let mut all: Vec<(f64, f64)> = vec![];
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            let Some(n) = l.strip_prefix("total_size=").and_then(|v| v.trim().parse().ok()) else { continue };
            all.push((start.elapsed().as_secs_f64(), n));
            if let [.., a, b] = all[..] {
                *self.test.lock() = json!({ "estado": "probando", "mbps": round1(rate(a, b)), "progreso": (b.0 / SECS).min(1.) });
            }
        }
        let mut text = String::new();
        let _ = err.read_to_string(&mut text);
        let useful: Vec<_> = all.into_iter().filter(|m| m.0 >= 5.).collect(); // los primeros segundos llenan buffers
        if useful.len() < 3 {
            let why: String = text.replace(url, &safe_url(url)).trim().chars().take(200).collect();
            return Err(format!("No se pudo medir ({}).", if why.is_empty() { "ffmpeg no mandó nada".into() } else { hide_key(&why) }));
        }
        let total = round1(rate(useful[0], useful[useful.len() - 1]));
        let top = total >= MBPS * 0.9;
        let kbps = advise(total, top, active);
        log(&format!("Prueba de subida: {total} Mb/s; recomendado {kbps} kbps por plataforma ({active})."));
        Ok(json!({ "estado": "listo", "mbps": total, "tope": top, "recomendado": kbps, "plataformas": active.max(1), "hora": now(), "progreso": 1 }))
    }

    fn files(&self) -> Vec<Value> {
        let Ok(list) = std::fs::read_dir(videos_dir()) else { return vec![] };
        let mut names: Vec<(String, PathBuf)> = list.flatten().map(|f| (f.file_name().to_string_lossy().into_owned(), f.path())).collect();
        names.sort();
        let each = |(name, path): (String, PathBuf)| {
            let at = path.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            let known = self.lengths.lock().get(&(name.clone(), at)).copied();
            let len = known.unwrap_or_else(|| {
                let d = duration(&path);
                self.lengths.lock().insert((name.clone(), at), d);
                d
            });
            Some(json!({ "name": name, "duration": len }))
        };
        names.into_iter().filter(|(n, _)| can_upload(n)).filter_map(each).collect()
    }

    /// Lo corto, para la botonera.
    fn brief(&self) -> Value {
        let s = self.st.lock();
        let mode = if s.filling { "filler" } else if s.delay > 0. { "delayed" } else { "live" };
        let left = match (s.filling, s.filler.first(), s.filler.last()) {
            (true, Some(a), Some(b)) => (b.ts - a.ts) as f64 / 1000. - (clock() - s.t0),
            _ => 0.,
        };
        json!({ "mode": mode, "delay": round1(s.delay), "filler_left": left.round().max(0.) as u32, "obs": s.connected, "volviendo": s.hold.is_some() })
    }

    fn status(&self) -> Value {
        let mut s = self.brief();
        let cfg = self.cfg.lock().clone();
        let input = self.in_kbps.load(SeqCst);
        s["vertical_port"] = self.tall.get().map_or(0, |t| t.port.load(SeqCst)).into();
        (s["sending"], s["ffmpeg"], s["port"]) = (self.sending().into(), has_ffmpeg().into(), self.port.load(SeqCst).into());
        s["destinations"] = dests(&cfg)
            .iter()
            .map(|d| {
                let id = str_of(d, "id");
                let c = self.of(d);
                let (outs, input, cut) = (c.outs(), c.in_kbps.load(SeqCst), c.prio.lock().cut.clone());
                let mut v = json!({ "id": id, "name": d["name"], "url": d["url"], "enabled": enabled(d), "bitrate": num(&d["bitrate"]),
                                    "bajado": cut.get(id).copied().unwrap_or(0), "state": "off", "error": "", "vertical": is_vertical(d) });
                if let Some((_, o)) = outs.iter().find(|(i, _)| i == id) {
                    let (state, error) = o.state();
                    let late = if input > 0 && state == "live" { round1(o.late(input)) } else { 0. };
                    (v["state"], v["error"], v["kbps"]) = (state.into(), error.into(), o.kbps.load(SeqCst).into());
                    (v["recomprime"], v["atraso"]) = (o.recode.into(), late.into());
                    (v["descartes"], v["ultimo_descarte"]) = (o.drops.load(SeqCst).into(), (*o.last_drop.lock()).into());
                }
                v
            })
            .collect();
        s["red"] = json!({ "entrada_kbps": input, "perdida": *self.loss.lock() });
        s["prioridad"] = json!({ "principal": str_of(&cfg, "principal"), "piso": floor(&cfg) });
        (s["calidades"], s["calidades_vertical"]) = (self.qualities().into(), self.tall.get().map(|t| t.qualities()).unwrap_or_default().into());
        s["prueba"] = self.test.lock().clone();
        let file = Path::new(str_of(&cfg, "filler_file")).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        s["filler"] = json!({ "mode": cfg["filler_mode"].as_str().unwrap_or("text"), "file": file, "loops": num(&cfg["filler_loops"]).max(1),
                              "text": cfg["filler_text"].as_str().unwrap_or("Activando delay"), "seconds": cfg["delay_seconds"] });
        (s["busy"], s["files"]) = (self.busy.lock().clone().into(), self.files().into());
        s
    }

    /// Los procesos del núcleo, para Consumo: nombre, detalle, pid y bytes mandados.
    fn parts(&self) -> Value {
        let alive = |p: &Option<Arc<Proc>>| p.as_ref().filter(|p| p.running()).map(|p| p.pid);
        let all = |c: &Core| c.outs().iter().map(|(_, o)| o.sent.load(SeqCst)).sum::<u64>();
        let sent = all(self) + self.tall.get().map_or(0, |t| all(t));
        let mut l = vec![
            json!(["Núcleo de transmisión", "Recibe el stream, guarda el delay y manda a cada plataforma", std::process::id(), sent]),
            json!(["Recepción", "ffmpeg que recibe el stream de otro programa", alive(&self.ingest.lock()), self.received.load(SeqCst)]),
        ];
        let cfg = self.cfg.lock().clone();
        for d in dests(&cfg) {
            if let Some((_, o)) = self.of(d).outs().iter().find(|(id, _)| id == str_of(d, "id")) {
                let name = format!("Envío a {}", str_of(d, "name"));
                l.push(json!([name, "ffmpeg que recomprime el video a su bitrate y lo manda", o.pid(), o.sent.load(SeqCst)]));
            }
        }
        for (p, name) in self.previews.iter().zip(["Vista previa de lo que entra", "Vista previa de lo que sale"]) {
            l.push(json!([name, "ffmpeg de la página Delay: se apaga solo al cerrarla", p.pid(), null]));
        }
        l.into()
    }

    /// Arma los videos en segundo plano y, si sale bien, usa y guarda la config nueva.
    fn apply(self: &Arc<Core>, changes: Value) -> Res<()> {
        {
            let mut b = self.busy.lock();
            if b.starts_with("Preparando") {
                return Err("Ya se está preparando un video.".into());
            }
            *b = "Preparando el video de delay...".into();
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let r = safe::catch(|| -> Res<()> {
                let mut cfg = me.cfg.lock().clone();
                merge(&mut cfg, &changes);
                let (filler, sign) = (make_filler(&cfg, "filler")?, make_hold(&cfg, "ya-volvemos"));
                let up = upright(&cfg).map(|c| Ok::<_, String>((make_filler(&c, "filler-vertical")?, make_hold(&c, "ya-volvemos-vertical")))).transpose()?;
                merge(&mut me.cfg.lock(), &changes);
                let mut s = me.st.lock();
                (s.next_filler, s.sign) = (Some(filler), sign);
                drop(s);
                me.tune();
                if let Some(t) = me.tall.get() {
                    if let Some((filler, sign)) = up {
                        let mut s = t.st.lock();
                        (s.next_filler, s.sign) = (Some(filler), sign);
                    }
                    t.tune();
                }
                me.save()
            });
            *me.busy.lock() = r.unwrap_or(Err("No se pudo preparar el video: quedó en el log.".into())).err().unwrap_or_default();
        });
        Ok(())
    }

    /// El estudio avisa que sale al aire o que corta, y con qué medidas.
    fn studio(self: &Arc<Core>, v: &Value) -> Res<()> {
        if let Some(on) = v["on"].as_bool() {
            self.st.lock().on_air = on;
            self.tall.get().inspect(|t| t.st.lock().on_air = on && v["vertical"].is_object());
        }
        if !v["vertical"].is_object() {
            self.cfg.lock()["vertical"] = Value::Null;
        }
        const KEYS: [&str; 4] = ["resolution", "fps", "video_bitrate_kbps", "vertical"];
        let cfg = self.cfg.lock().clone();
        if KEYS.iter().any(|k| !v[k].is_null() && v[k] != cfg[k]) {
            let mut c = json!({});
            KEYS.iter().filter(|k| !v[k].is_null()).for_each(|k| c[k] = v[k].clone());
            self.apply(c)?; // si justo se está armando otro, el estudio avisa de nuevo enseguida
        }
        Ok(())
    }

    fn settings(self: &Arc<Core>, s: &Value) -> Res<Value> {
        let number = |k: &str, default: f64| match &s[k] {
            Value::Null => Ok(default),
            v => v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).ok_or("Revisá los números."),
        };
        let (mut seconds, loops) = (number("seconds", 0.)?, number("loops", 1.)? as i64);
        let mut c = match str_of(s, "mode") {
            "file" => {
                let name = str_of(s, "file");
                let files = self.files();
                let f = files.iter().find(|f| f["name"] == name).ok_or("Elegí un video o imagen.")?;
                if let Some(d) = f["duration"].as_f64() {
                    if !(1..=100).contains(&loops) {
                        return Err("Las vueltas tienen que ser entre 1 y 100.".into());
                    }
                    seconds = round1(d * loops as f64); // el delay sale de duración × vueltas
                }
                json!({ "filler_mode": "file", "filler_file": format!("videos/{name}"), "filler_loops": loops })
            }
            "text" => {
                let t = str_of(s, "text").trim();
                if !(1..=200).contains(&t.chars().count()) {
                    return Err("Escribí un texto de hasta 200 caracteres.".into());
                }
                json!({ "filler_mode": "text", "filler_text": t })
            }
            "rewind" => json!({ "filler_mode": "rewind" }),
            _ => return Err("Modo desconocido.".into()),
        };
        if !(5. ..=600.).contains(&seconds) {
            return Err(format!("El delay tiene que quedar entre 5 s y 10 min (así daría {seconds} s)."));
        }
        c["delay_seconds"] = seconds.into();
        self.apply(c)?;
        Ok(json!({}))
    }

    fn destinations(&self, action: &str, s: &Value) -> Res<Value> {
        const BAD_URL: &str = "La URL tiene que empezar con rtmp:// o rtmps://";
        const BAD_KEY: &str = "La clave no puede tener espacios.";
        let text = |k: &str| str_of(s, k).trim().to_string();
        let good_url = |u: &str| ["rtmp://", "rtmps://"].iter().any(|p| u.strip_prefix(p).is_some_and(|r| !r.is_empty())) && !u.contains(char::is_whitespace);
        let good_key = |k: &str| k.chars().count() <= 300 && !k.contains(char::is_whitespace);
        let kbps = |k: &str, what: &str| match &s[k] {
            Value::Null => Ok(0),
            v => v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()).ok_or(format!("{what} tiene que ser un número.")),
        };
        let mut guard = self.cfg.lock();
        let cfg = &mut *guard;
        if !cfg["destinations"].is_array() {
            cfg["destinations"] = json!([]);
        }
        let at = dests(cfg).iter().position(|d| d["id"] == s["id"] && !s["id"].is_null());
        match (action, at) {
            ("add", _) => {
                let (name, url, key) = (text("name"), text("url"), text("key"));
                if name.is_empty() || name.chars().count() > 40 {
                    return Err("Poné un nombre (hasta 40 letras).".into());
                }
                if !good_url(&url) {
                    return Err(BAD_URL.into());
                }
                if !good_key(&key) {
                    return Err(BAD_KEY.into());
                }
                let d = json!({ "id": short_id(), "name": name, "url": url, "key": key, "enabled": true, "vertical": s["vertical"] == true });
                cfg["destinations"].as_array_mut().unwrap().push(d);
            }
            ("prioridad", _) => {
                let main = text("principal");
                if !main.is_empty() && !dests(cfg).iter().any(|d| d["id"] == main.as_str()) {
                    return Err("No encuentro esa plataforma.".into());
                }
                let floor = Some(kbps("piso", "El piso")?).filter(|f| *f != 0).unwrap_or(FLOOR as i64);
                if !(500..=20000).contains(&floor) {
                    return Err("El piso tiene que estar entre 500 y 20000 kbps.".into());
                }
                if main != str_of(cfg, "principal") {
                    let mut p = self.prio.lock(); // otra principal: las demás vuelven a lo suyo y se empieza de cero
                    p.cut.clear();
                    (p.no_help, p.full) = (false, false);
                }
                (cfg["principal"], cfg["piso"]) = (main.into(), floor.into());
            }
            (_, None) => return Err("No encuentro ese destino.".into()),
            ("delete", Some(i)) => _ = cfg["destinations"].as_array_mut().unwrap().remove(i),
            ("enable", Some(i)) => cfg["destinations"][i]["enabled"] = s["enabled"].as_bool().unwrap_or(false).into(),
            ("bitrate", Some(i)) => {
                let k = kbps("bitrate", "El bitrate")?;
                if k != 0 && !(500..=20000).contains(&k) {
                    return Err("El bitrate tiene que estar entre 500 y 20000 kbps (o 0: lo que manda OBS).".into());
                }
                cfg["destinations"][i]["bitrate"] = k.into();
                self.of(&cfg["destinations"][i]).prio.lock().cut.remove(str_of(s, "id")); // lo que se elige a mano manda sobre lo que bajó la prioridad
            }
            ("update", Some(i)) => {
                // otra clave (o URL) sin quitarlo: si estaba transmitiendo, se reconecta solo ese destino
                let d = &mut cfg["destinations"][i];
                let (url, key) = (if s["url"].is_null() { str_of(d, "url").to_string() } else { text("url") }, text("key"));
                if !good_url(&url) {
                    return Err(BAD_URL.into());
                }
                if !good_key(&key) {
                    return Err(BAD_KEY.into());
                }
                d["url"] = url.into();
                if let Some(v) = s["vertical"].as_bool() {
                    d["vertical"] = v.into();
                }
                if !key.is_empty() {
                    d["key"] = key.into(); // vacía: queda la que estaba
                }
            }
            _ => return Err("Pedido inválido.".into()),
        }
        drop(guard);
        self.save()?;
        self.sync_all();
        Ok(json!({}))
    }

    fn api(self: &Arc<Core>, q: &mut Request) -> Reply {
        match (q.method.as_str(), q.path.as_str()) {
            ("GET", "/api/state") => Reply::json(self.status()),
            ("GET", "/api/deck") => {
                let s = self.brief();
                Reply::json(json!({ "mode": s["mode"], "delay": s["delay"], "filler_left": s["filler_left"] }))
            }
            ("GET", "/snap/in.jpg" | "/snap/out.jpg") => match self.previews[(q.path == "/snap/out.jpg") as usize].latest() {
                Some(j) => Reply::new(200, "image/jpeg", j),
                None => Reply::empty(204),
            },
            ("GET", "/nucleo/partes") => Reply::json(self.parts()),
            ("GET", "/api/red/historial") => {
                let cfg = self.cfg.lock().clone();
                let names: Map<String, Value> = dests(&cfg).iter().map(|d| (str_of(d, "id").into(), d["name"].clone())).collect();
                Reply::json(json!({ "muestras": *self.history.lock(), "saltos": *self.jumps.lock(), "destinos": names }))
            }
            ("POST", "/api/deck/toggle") => {
                // el botón de la botonera: necesita la clave que se le instaló
                let key = str_of(&self.cfg.lock(), "deck_token").to_string();
                if key.is_empty() || !same_secret(&unquote(&q.query), &key) {
                    return Reply::empty(403);
                }
                self.request(Want::Toggle);
                Reply::json(json!({}))
            }
            ("POST", p @ ("/api/delay" | "/api/live")) => {
                self.request(if p == "/api/delay" { Want::Delay } else { Want::Live });
                Reply::json(json!({}))
            }
            ("POST", "/salir") => {
                self.tall.get().inspect(|t| t.outs().iter().for_each(|(_, o)| o.close()));
                self.outs().iter().for_each(|(_, o)| o.close()); // bien cerrados: la plataforma suelta la clave
                Reply::json(json!({}))
            }
            ("POST", "/api/red/prueba") => self.test_upload().map(|_| json!({})).into(),
            ("POST", "/nucleo/deck_token") => {
                let mut cfg = self.cfg.lock();
                if str_of(&cfg, "deck_token").is_empty() {
                    cfg["deck_token"] = token(16).into();
                }
                let t = cfg["deck_token"].clone();
                drop(cfg);
                self.save().map(|_| json!({ "token": t })).into()
            }
            ("POST", p) => {
                let p = p.to_string();
                let s = match q.json() {
                    Ok(s) => s,
                    Err(e) => return e,
                };
                match p.as_str() {
                    "/api/settings" => self.settings(&s).into(),
                    "/nucleo/estudio" => self.studio(&s).map(|_| json!({})).into(),
                    "/nucleo/importar" => {
                        if self.st.lock().connected || self.sending() {
                            return Reply::error("Cortá la transmisión antes de traer los datos.");
                        }
                        let r = super::import(Path::new(str_of(&s, "carpeta")));
                        if r.is_ok() {
                            let _ = super::call("bot", "POST", "/reiniciar", &Value::Null);
                            super::leave_soon(crate::guardian::AGAIN);
                        }
                        r.map(|_| json!({})).into()
                    }
                    _ => match p.strip_prefix("/api/destinations/") {
                        Some(a) => self.destinations(a, &s).into(),
                        None => Reply::empty(404),
                    },
                }
            }
            _ => Reply::empty(404),
        }
    }

    /// Lo que hay que saber si este proceso se cae: si estaba con delay y si el estudio estaba al aire.
    fn remember(&self) {
        let mut last = None;
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let s = self.st.lock();
            let is = Some((s.filling || s.delay > 0. || self.delay_again.load(SeqCst), s.on_air));
            drop(s);
            if is != last && write_json(&dir().join("nucleo-estado.json"), &json!({ "delay": is.unwrap().0, "al_aire": is.unwrap().1 })).is_ok() {
                last = is;
            }
        }
    }
}

fn push<T>(q: &mut VecDeque<T>, v: T, max: usize) {
    if q.len() >= max {
        q.pop_front();
    }
    q.push_back(v);
}

fn round1(v: f64) -> f64 {
    (v * 10.).round() / 10.
}

fn merge(cfg: &mut Value, with: &Value) {
    for (k, v) in with.as_object().into_iter().flatten() {
        cfg[k] = v.clone();
    }
}

/// Sin cortar en la primera letra distinta: el tiempo no dice cuánto acertó.
pub fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |s, (x, y)| s | (x ^ y)) == 0
}

/// La config, con lo que falte o venga de versiones viejas ya arreglado.
fn load() -> Res<Value> {
    let mut cfg = config("config.json")?;
    if !cfg["destinations"].is_array() {
        // de antes: un solo destino en output_url y stream_key
        let o = cfg.as_object_mut().unwrap();
        let (url, key) = (o.remove("output_url").unwrap_or_default(), o.remove("stream_key").unwrap_or_default());
        let url = url.as_str().unwrap_or("").to_string();
        let name = if url.contains("twitch") { "Twitch" } else { "Destino" };
        cfg["destinations"] = if url.is_empty() { json!([]) } else { json!([{ "id": "twitch", "name": name, "url": url, "key": key, "enabled": true }]) };
    }
    for (k, v) in [("delay_seconds", json!(15)), ("resolution", json!("1920x1080")), ("fps", json!(60)), ("video_bitrate_kbps", json!(6000)), ("listen_port", json!(1935))] {
        if cfg[k].is_null() {
            cfg[k] = v;
        }
    }
    if cfg["filler_mode"].is_null() {
        cfg["filler_mode"] = if str_of(&cfg, "filler_file").is_empty() { "text" } else { "file" }.into();
    }
    if cfg["panel_lan"] == true && str_of(&cfg, "lan_key").is_empty() {
        cfg["lan_key"] = token(6).into(); // el panel solo la lee
    }
    Ok(cfg)
}

/// El proceso `--nucleo`.
pub fn main(recovered: bool) {
    let cfg = load().unwrap_or_else(|e| {
        log(&e);
        let _ = std::fs::rename(dir().join("config.json"), dir().join("config.rota.json")); // queda para rescatarla
        load().expect("no se puede escribir en la carpeta de datos")
    });
    if let Some(f) = Some(str_of(&cfg, "ffmpeg")).filter(|f| f.contains(['/', '\\'])) {
        let _ = crate::output::FFMPEG.set(f.into());
    }
    let core = Core::new(cfg);
    let tall = core.stand_up();
    if recovered {
        let was = read_json(&dir().join("nucleo-estado.json")).unwrap_or_default();
        core.delay_again.store(was["delay"] == true, SeqCst);
        core.st.lock().on_air = was["al_aire"] == true;
        tall.st.lock().on_air = was["al_aire"] == true;
    }
    if let Err(e) = core.save() {
        log(&e);
    }
    let _ = core.apply(json!({})); // los videos ya armados sirven; armarlos de nuevo no frena la recepción
    let c = core.clone();
    super::listen("nucleo", move |q| c.api(q)).expect("sin puertos libres");
    let each: [(&str, fn(&Core)); 4] = [("Recepción", Core::receive), ("Envío", Core::run), ("Medición", Core::measure), ("Estado", Core::remember)];
    for (name, f) in each {
        let c = core.clone();
        safe::keep(name, move || f(&c));
    }
    // shortcut: la prioridad de cada puente mira solo los suyos: un vertical que se atrasa no baja a los horizontales, ni al revés
    let each: [(&str, fn(&Core)); 3] = [("Recepción vertical", Core::receive), ("Envío vertical", Core::run), ("Medición vertical", Core::measure)];
    for (name, f) in each {
        let c = tall.clone();
        safe::keep(name, move || f(&c));
    }
    log("Núcleo listo.");
    crate::guardian::stay();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(ts: i64) -> Tag {
        Tag::new(9, ts, b"\x17\x01\0\0\0v")
    }
    fn at(at: f64, tag: Tag) -> In {
        In { at, tag }
    }
    fn filler() -> Vec<Tag> {
        vec![key(0), Tag::new(9, 33, b"\x27\x01\0\0\0v")]
    }

    #[test]
    fn upload_advice() {
        // una conexión: sin llegar al tope, cada plataforma puede eso; al tope, se reparte
        assert_eq!([advise(4.3, false, 2), advise(4.3, false, 1), advise(24., true, 2), advise(24., true, 3), advise(0.4, false, 1)], [3000, 3000, 8000, 6000, 0]);
        assert!(tcp_segments().is_some());
    }

    #[test]
    fn no_delay_without_signal() {
        let mut s = State { seconds: 1., next_filler: Some(filler()), want: Some(Want::Delay), ..Default::default() };
        assert!(s.step(0.).is_empty() && !s.filling && s.delay == 0.);
        s.want = Some(Want::Toggle);
        assert!(s.step(0.1).is_empty() && !s.filling);
    }

    #[test]
    fn signal_lost_during_the_filler_closes() {
        let mut s = State { seconds: 1., next_filler: Some(filler()), want: Some(Want::Delay), connected: true, ..Default::default() };
        s.step(0.);
        s.buf.push_back(at(0.5, Tag::mark(Part::Cut)));
        assert!(s.filling);
        let out = s.step(10.);
        assert!(out.iter().any(|t| t.part == Part::End) && !s.filling);
    }

    #[test]
    fn vertical_has_its_own_destinations_and_the_same_delay() {
        let _one = crate::kit::tests::ALONE.lock();
        let c = Core::new(json!({ "delay_seconds": 7 }));
        let t = c.stand_up();
        c.destinations("add", &json!({ "name": "Twitch", "url": "rtmp://a/b", "key": "1" })).unwrap();
        c.destinations("add", &json!({ "name": "Shorts", "url": "rtmp://a/b", "key": "2", "vertical": true })).unwrap();
        let urls = |c: &Core| c.outs().iter().map(|(_, o)| o.url.clone()).collect::<Vec<_>>();
        assert_eq!((urls(&c), urls(&t)), (vec!["rtmp://a/b/1".to_string()], vec!["rtmp://a/b/2".to_string()]));
        assert!(!t.wanted());
        c.cfg.lock()["vertical"] = json!({ "resolution": "1080x1920" });
        assert!(t.wanted() && upright(&c.cfg.lock()).unwrap()["resolution"] == "1080x1920");
        let id = t.outs()[0].0.clone();
        c.destinations("update", &json!({ "id": id, "vertical": false })).unwrap();
        assert!(urls(&c).len() == 2 && urls(&t).is_empty());
        // sin video de espera no muestra el vivo: se queda quieta esos segundos
        t.st.lock().connected = true;
        c.request(Want::Toggle);
        let mut s = t.st.lock();
        s.buf.push_back(at(1., key(0)));
        assert!(!s.step(1.).contains(&key(0)) && s.delay == 7.);
        assert!(s.step(8.1).contains(&key(0)));
        drop(s);
        c.st.lock().delay = 7.;
        assert_eq!(c.behind(), 7.);
        c.request(Want::Toggle);
        t.st.lock().step(9.);
        assert_eq!(t.st.lock().delay, 0.);
    }

    #[test]
    fn rewind_goes_back_to_a_key_frame() {
        let mut s = State { seconds: 3., rewind: true, connected: true, ..Default::default() };
        for i in 0..10 {
            s.buf.push_back(at(i as f64, key(i * 1000)));
            s.step(i as f64);
        }
        s.want = Some(Want::Delay);
        let out = s.step(9.5);
        assert!(s.delay == 3.5 && out.last() == Some(&key(6000)), "{} {out:?}", s.delay);
        s.want = Some(Want::Live);
        s.step(9.6);
        assert!(s.delay == 0. && s.buf.is_empty() && s.hist.is_empty());
    }

    #[test]
    fn holds_the_platforms_until_the_studio_is_back() {
        let has = |o: &[Tag], p| o.iter().any(|t| t.part == p);
        let mut s = State { connected: true, on_air: true, sign: filler(), ..Default::default() };
        s.buf.push_back(at(1., Tag::mark(Part::Cut)));
        let out = s.step(1.);
        assert!(has(&out, Part::Key) && !has(&out, Part::End) && s.hold.is_some());
        s.step(1.05);
        assert!(has(&s.step(1.1), Part::Key)); // en loop
        s.buf.push_back(at(2., Tag::new(9, 5, b"\x27\x01\0\0\0v")));
        s.step(2.);
        assert!(s.hold.is_some()); // vuelve en un cuadro clave
        s.buf.push_back(at(3., key(9)));
        assert!(s.step(3.).contains(&key(9)) && s.hold.is_none());
        // ahora a propósito
        s.on_air = false;
        s.buf.push_back(at(4., Tag::mark(Part::Cut)));
        assert!(has(&s.step(4.), Part::End) && s.hold.is_none());
        // y si no vuelve nunca, se cierra
        s.on_air = true;
        s.buf.push_back(at(5., Tag::mark(Part::Cut)));
        s.step(5.);
        assert!(has(&s.step(5. + HOLD_MAX + 1.), Part::End));
    }

    #[test]
    fn times_never_go_back() {
        let mut e = Emitter::default();
        assert_eq!(e.time(&Tag::new(9, 0, b"\x27\x01\0\0\0v")), None); // arranca en cuadro clave
        let a = e.time(&key(5000)).unwrap();
        let b = e.time(&key(5040)).unwrap();
        assert_eq!(b - a, 40);
        e.synced = false;
        let c = e.time(&key(0)).unwrap();
        assert!(c >= b + 33, "{c} {b}");
        assert!(e.time(&key(0)).unwrap() >= c);
    }

    #[test]
    fn destinations_are_checked() {
        let _one = crate::kit::tests::ALONE.lock();
        let c = Core::new(json!({ "delay_seconds": 1 }));
        let add = |c: &Core, v: Value| c.destinations("add", &v);
        assert!(add(&c, json!({ "name": "x", "url": "http://x" })).is_err() && add(&c, json!({ "url": "rtmp://x/y" })).is_err());
        assert!(add(&c, json!({ "name": "x", "url": "rtmp://x/y", "key": "a b" })).is_err());
        add(&c, json!({ "name": "Kick", "url": "rtmps://kick.test/app/", "key": "k" })).unwrap();
        let (id, o) = c.outs()[0].clone();
        assert!(o.url == "rtmps://kick.test/app/k");
        assert!(c.destinations("bitrate", &json!({ "id": id, "bitrate": 300 })).is_err());
        c.destinations("bitrate", &json!({ "id": id, "bitrate": 6000 })).unwrap();
        assert!(c.outs()[0].1.bitrate.load(SeqCst) == 6000 && c.outs()[0].1.recode);
        // si el estudio manda otras calidades se le pide, y cambiar no reconecta
        c.top.store(8000, SeqCst);
        c.sync();
        let o = c.outs()[0].1.clone();
        assert!(!o.recode && c.qualities() == [6000]);
        c.destinations("bitrate", &json!({ "id": id, "bitrate": 3000 })).unwrap();
        assert!(Arc::ptr_eq(&o, &c.outs()[0].1) && o.bitrate.load(SeqCst) == 3000 && c.qualities() == [3000]);
        c.destinations("bitrate", &json!({ "id": id, "bitrate": 9000 })).unwrap();
        assert!(o.bitrate.load(SeqCst) == 0 && c.qualities().is_empty()); // más que el estudio: lo del estudio
        add(&c, json!({ "name": "Twitch", "url": "rtmp://x/y", "key": "b" })).unwrap();
        c.destinations("prioridad", &json!({ "principal": id, "piso": 2000 })).unwrap();
        assert!(c.qualities().is_empty());
        c.st.lock().delay = 9.;
        assert_eq!(c.qualities(), [2000]);
        let other = c.outs()[1].0.clone();
        c.destinations("delete", &json!({ "id": other })).unwrap();
        assert!(c.destinations("bitrate", &json!({ "id": "otro", "bitrate": 0 })).is_err());
        c.destinations("delete", &json!({ "id": id })).unwrap();
        assert!(c.outs().is_empty());
        assert!(c.test_upload().unwrap_err().contains("Twitch")); // sin Twitch configurado no hay contra qué probar
    }
}
