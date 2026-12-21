//! Los ffmpeg del núcleo: uno por destino, los de las vistas previas y los que arman los videos de relleno.
use super::flv::{self, Part, Reader, Tag};
use super::{Res, dir, now, read_json, str_of, write_json};
use crate::model::Encoder;
use crate::output::{auto_encoder, encoder_ready, hide_key, tool};
use crate::{log, win};
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const IMAGES: [&str; 5] = [".png", ".jpg", ".jpeg", ".webp", ".bmp"];
const VIDEOS: [&str; 6] = [".mp4", ".mov", ".mkv", ".webm", ".flv", ".avi"];
/// Segundos que una plataforma puede quedar atrás por la red antes de tirar lo atrasado.
pub const MAX_LATE: u64 = 10;
const LOW: u32 = win::NO_WINDOW | 0x4000; // prioridad baja, para no competir con el estudio

pub fn ends_with(name: &str, list: &[&str]) -> bool {
    let n = name.to_lowercase();
    list.iter().any(|e| n.ends_with(e))
}

pub fn can_upload(name: &str) -> bool {
    ends_with(name, &IMAGES) || ends_with(name, &VIDEOS)
}

pub fn videos_dir() -> PathBuf {
    dir().join("videos")
}

/// Segundos desde que arrancó el proceso.
pub fn clock() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

pub fn low(name: &str) -> Command {
    let mut c = tool(name);
    c.creation_flags(LOW);
    c
}

/// Si está instalado. Se revisa cada tanto: se puede instalar con la app abierta.
pub fn has_ffmpeg() -> bool {
    static SEEN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut s = SEEN.lock();
    if let Some((at, ok)) = *s
        && (ok || at.elapsed() < Duration::from_secs(5))
    {
        return ok;
    }
    let ok = tool("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    *s = Some((Instant::now(), ok));
    ok
}

pub fn dest_url(d: &Value) -> String {
    match (str_of(d, "url").trim(), str_of(d, "key").trim()) {
        (url, "") => url.into(),
        (url, key) => format!("{}/{key}", url.trim_end_matches('/')),
    }
}

/// La URL sin la clave, para el log.
pub fn safe_url(url: &str) -> String {
    format!("{}/***", url.rsplit_once('/').map_or(url, |u| u.0))
}

pub fn num(v: &Value) -> u32 {
    v.as_f64().unwrap_or(0.).clamp(0., 1e9) as u32
}

/// Recomprimir a kbps propios: bitrate fijo con un cuadro clave cada 2 s, lo que piden Twitch, Kick y YouTube.
fn encode_args(kbps: u32) -> Vec<String> {
    let enc = match auto_encoder() {
        Encoder::NvH264 => "h264_nvenc -preset p4 -rc cbr",
        Encoder::QsvH264 => "h264_qsv -preset faster",
        Encoder::AmfH264 => "h264_amf -rc cbr -quality speed",
        _ => "libx264 -preset veryfast -tune zerolatency",
    };
    format!("-c:v {enc} -b:v {kbps}k -maxrate {kbps}k -bufsize {}k -force_key_frames expr:gte(t,n_forced*2) -pix_fmt yuv420p", kbps * 2)
        .split(' ')
        .map(String::from)
        .collect()
}

// ------------------------------------------------------------------ videos de relleno

/// Arma el video de relleno con la misma resolución, fps y bitrate que el stream. Si ya estaba armado igual, usa ese.
pub fn make_filler(cfg: &Value, name: &str) -> Res<Vec<Tag>> {
    if str_of(cfg, "filler_mode") == "rewind" {
        return Ok(vec![]); // sin relleno: se repite lo último que salió
    }
    let (w, h) = str_of(cfg, "resolution").split_once('x').ok_or("La resolución está mal en config.json.")?;
    let (fps, kbps, secs) = (num(&cfg["fps"]).max(1), num(&cfg["video_bitrate_kbps"]).max(500), cfg["delay_seconds"].as_f64().unwrap_or(15.));
    let side = w.parse::<u32>().unwrap_or(1920).min(h.parse().unwrap_or(1080)); // el lado corto: en vertical el texto tiene que entrar a lo ancho
    let file = if str_of(cfg, "filler_mode") == "file" { str_of(cfg, "filler_file") } else { "" };
    let file = if file.is_empty() { None } else { Some(dir().join(file)) };
    let text = Some(str_of(cfg, "filler_text")).filter(|t| !t.is_empty()).unwrap_or("Activando delay");
    let modified = file.as_ref().and_then(|f| f.metadata().ok()?.modified().ok()).map(|t| format!("{t:?}"));
    let recipe = json!([w, h, fps, kbps, secs, file, modified, text]);
    let (path, note) = (dir().join(format!("{name}.flv")), dir().join(format!("{name}.receta.json")));
    let load = || {
        let tags: Vec<Tag> = Reader::new(BufReader::new(std::fs::File::open(&path).ok()?))?.collect();
        tags.iter().any(|t| t.part == Part::Key).then_some(tags)
    };
    if read_json(&note).as_ref() == Some(&recipe)
        && let Some(t) = load()
    {
        return Ok(t);
    }
    let fail = || "No se pudo armar el video de delay (¿está instalado ffmpeg y el archivo es válido?).".to_string();
    let mut input: Vec<String> = vec![];
    let mut add = |a: &[&str]| input.extend(a.iter().map(|s| s.to_string()));
    let mut audio = "1:a";
    let filter = match &file {
        Some(f) => {
            let f = f.to_string_lossy().into_owned();
            if ends_with(&f, &IMAGES) {
                add(&["-loop", "1", "-framerate", &fps.to_string(), "-i", &f]);
            } else {
                // video: se repite las veces elegidas (delay_seconds = duración × vueltas), con su audio si tiene
                add(&["-stream_loop", "-1", "-i", &f]);
                let r = low("ffprobe").args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0", &f]).output();
                if r.is_ok_and(|r| !r.stdout.trim_ascii().is_empty()) {
                    audio = "0:a:0";
                }
            }
            format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1")
        }
        None => {
            let txt = dir().join(format!("{name}.txt"));
            std::fs::write(&txt, text).map_err(|e| e.to_string())?;
            add(&["-f", "lavfi", "-i", &format!("color=black:s={w}x{h}:r={fps}")]);
            let esc = |p: PathBuf| p.to_string_lossy().replace('\\', "/").replace(':', "\\:"); // "C:" rompe el filtro
            let font = Path::new(&std::env::var("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts\\arialbd.ttf");
            format!(
                "drawtext=fontfile='{}':textfile='{}':expansion=none:text_align=C:fontsize={}:fontcolor=white:x=(w-tw)/2:y=(h-th)/2",
                esc(font),
                esc(txt),
                side / 12
            )
        }
    };
    log(&format!("Preparando el video «{name}»…"));
    let tmp = dir().join(format!("{name}.nuevo.flv"));
    // NVENC como el estudio (high, 2 B-frames, CBR), así Twitch no recibe otra config de H.264 al cambiar; x264 si no hay
    let ok = ["h264_nvenc -preset p5 -rc cbr -profile:v high -bf 2", "libx264 -preset veryfast -sc_threshold 0"].iter().any(|codec| {
        low("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error", "-nostdin"])
            .args(&input)
            .args(["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo", "-t", &secs.to_string(), "-map", "0:v:0", "-map", audio, "-vf"])
            .arg(format!("{filter},format=yuv420p"))
            .args(["-r", &fps.to_string(), "-c:v"])
            .args(codec.split(' '))
            .args(format!("-b:v {kbps}k -maxrate {kbps}k -bufsize {}k -g {}", kbps * 2, fps * 2).split(' '))
            .args("-c:a aac -b:a 160k -ar 48000 -ac 2 -f flv".split(' '))
            .arg(&tmp)
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    if !ok {
        return Err(fail());
    }
    let _ = std::fs::remove_file(&note);
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    write_json(&note, &recipe)?;
    load().ok_or_else(fail)
}

/// El cartel que sostiene las conexiones mientras el estudio vuelve.
pub fn make_hold(cfg: &Value, name: &str) -> Vec<Tag> {
    let mut c = cfg.clone();
    (c["filler_mode"], c["filler_text"], c["delay_seconds"]) = ("text".into(), "Ya volvemos".into(), 10.into());
    make_filler(&c, name).unwrap_or_else(|e| {
        log(&format!("Sin cartel de «Ya volvemos»: {e}"));
        vec![]
    })
}

/// Duración en segundos de un video; `None` si es una imagen o no se puede leer.
pub fn duration(path: &Path) -> Option<f64> {
    if ends_with(&path.to_string_lossy(), &IMAGES) {
        return None;
    }
    let r = tool("ffprobe").args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"]).arg(path).output().ok()?;
    let s: f64 = String::from_utf8_lossy(&r.stdout).trim().parse().ok()?;
    Some((s * 100.).round() / 100.)
}

// ------------------------------------------------------------------ procesos y colas

pub struct Proc {
    child: Mutex<Child>,
    pub pid: u32,
}

impl Proc {
    pub fn new(child: Child) -> Arc<Proc> {
        Arc::new(Proc { pid: child.id(), child: Mutex::new(child) })
    }
    pub fn running(&self) -> bool {
        matches!(self.child.lock().try_wait(), Ok(None))
    }
    /// Espera a que termine; devuelve si salió bien, o `None` si no terminó a tiempo.
    pub fn wait(&self, limit: Duration) -> Option<bool> {
        let end = Instant::now() + limit;
        loop {
            match self.child.lock().try_wait() {
                Ok(Some(s)) => return Some(s.success()),
                Err(_) => return Some(false),
                Ok(None) if Instant::now() > end => return None,
                Ok(None) => {}
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    pub fn kill(&self) {
        let _ = self.child.lock().kill();
    }
}

type Blob = Arc<[u8]>;

/// Lo que espera para salir por un ffmpeg. `None` adentro: terminar.
#[derive(Default)]
struct Queue {
    list: Mutex<VecDeque<Option<Blob>>>,
    cv: Condvar,
}

impl Queue {
    fn push(&self, b: Option<Blob>) {
        self.list.lock().push_back(b);
        self.cv.notify_one();
    }
    /// `None`: no llegó nada en un segundo.
    fn pop(&self) -> Option<Option<Blob>> {
        let mut l = self.list.lock();
        if l.is_empty() {
            self.cv.wait_for(&mut l, Duration::from_secs(1));
        }
        l.pop_front()
    }
    fn len(&self) -> usize {
        self.list.lock().len()
    }
    fn clear(&self) {
        self.list.lock().clear();
    }
}

/// La última config de cada pista, en el orden en que llegaron.
pub type Headers = Vec<((u8, u8, u8), Tag)>;

pub fn put_header(h: &mut Headers, t: &Tag) {
    match h.iter_mut().find(|(k, _)| *k == t.track()) {
        Some((_, old)) => *old = t.clone(),
        None => h.push((t.track(), t.clone())),
    }
}

// ------------------------------------------------------------------ destinos

#[derive(Default)]
struct OutState {
    proc: Option<Arc<Proc>>,
    q: Arc<Queue>,
    /// El que reemplaza (cambió el bitrate o la clave con el stream andando): hasta que ese no cierre no se conecta,
    /// porque la plataforma rechaza una segunda conexión con la misma clave.
    before: Option<Arc<Output>>,
    error: String,
    retry_at: f64,
    need_key: bool,
    closed: bool,
}

/// Un destino (Twitch, YouTube, Kick…): su propio ffmpeg y su cola, así uno lento o caído no frena a los demás.
#[derive(Default)]
pub struct Output {
    pub url: String,
    /// kbps propios: se recomprime el video. 0: se manda tal cual llega.
    pub bitrate: u32,
    /// La pista del VOD es cosa de Twitch: a los demás no se les manda.
    vod: bool,
    replaced: f64,
    st: Mutex<OutState>,
    pub sent: AtomicU64,
    /// Bytes que salieron de verdad cuando se recomprime (los cuenta ffmpeg).
    pub encoded: AtomicU64,
    pub pending: AtomicI64,
    pub drops: AtomicU32,
    pub last_drop: Mutex<f64>,
    pub kbps: AtomicU32,
    /// Bytes: MAX_LATE segundos al ritmo de entrada. 0: sin medir todavía.
    pub limit: AtomicU64,
}

impl Output {
    pub fn new(url: String, bitrate: u32, before: Option<Arc<Output>>) -> Arc<Output> {
        if bitrate > 0 {
            std::thread::spawn(auto_encoder); // saber cuál hay tarda: que no frene al hilo del stream cuando arranque
        }
        let vod = url.contains("twitch.tv");
        let replaced = if before.is_some() { clock() } else { f64::MIN / 2. };
        Arc::new(Output { url, bitrate, vod, replaced, st: Mutex::new(OutState { before, ..Default::default() }), ..Default::default() })
    }

    pub fn pid(&self) -> Option<u32> {
        self.st.lock().proc.as_ref().filter(|p| p.running()).map(|p| p.pid)
    }

    pub fn running(&self) -> bool {
        self.pid().is_some()
    }

    pub fn state(&self) -> (&'static str, String) {
        let s = self.st.lock();
        let live = s.proc.as_ref().is_some_and(|p| p.running());
        (if live { "live" } else if s.error.is_empty() { "idle" } else { "error" }, s.error.clone())
    }

    /// Lo llama el hilo del stream con el tag ya armado: nunca bloquea.
    pub fn send(self: &Arc<Output>, blob: &Blob, t: &Tag, headers: &Headers, ts: i64) {
        let mut s = self.st.lock();
        if s.closed || (t.extra() && !self.vod) {
            return;
        }
        if !s.proc.as_ref().is_some_and(|p| p.running()) {
            if t.part != Part::Key || clock() < s.retry_at || (self.bitrate > 0 && !encoder_ready()) || s.before.as_ref().is_some_and(|b| b.running()) {
                return;
            }
            s.before = None;
            if let Err(e) = self.start(&mut s, headers, ts) {
                (s.error, s.retry_at) = (e, clock() + 5.);
                return;
            }
        } else if s.need_key {
            if t.part != Part::Key {
                return;
            }
            s.need_key = false;
        }
        self.enqueue(&mut s, blob);
    }

    fn enqueue(&self, s: &mut OutState, blob: &Blob) {
        // red lenta: con más de MAX_LATE segundos en la cola se tira lo pendiente y sigue en el próximo cuadro clave. La
        // cuenta de paquetes queda por si todavía no hay medida (3000 son 20 a 40 s según los fps y las pistas)
        let (pending, limit) = (self.pending.load(SeqCst), self.limit.load(SeqCst) as i64);
        if (limit > 0 && pending > limit) || s.q.len() > 3000 {
            s.q.clear();
            s.need_key = true;
            self.pending.store(0, SeqCst);
            let n = self.drops.fetch_add(1, SeqCst) + 1;
            *self.last_drop.lock() = now();
            log(&format!("[{}] la red no da abasto: se tiró lo atrasado (van {n}).", safe_url(&self.url)));
            return;
        }
        self.pending.fetch_add(blob.len() as i64, SeqCst);
        s.q.push(Some(blob.clone()));
    }

    pub fn header(&self, blob: &Blob, extra: bool) {
        let s = self.st.lock();
        if !s.closed && (self.vod || !extra) && s.proc.as_ref().is_some_and(|p| p.running()) {
            self.pending.fetch_add(blob.len() as i64, SeqCst);
            s.q.push(Some(blob.clone()));
        }
    }

    /// Termina la transmisión en ese destino.
    pub fn stop(&self) {
        self.st.lock().q.push(None);
    }

    /// Destino borrado, apagado o reemplazado: no vuelve a arrancar. Lo atrasado ya no se va a ver: cierra enseguida y
    /// bien, así la plataforma suelta la clave.
    pub fn close(&self) {
        let mut s = self.st.lock();
        s.closed = true;
        s.q.clear();
        s.q.push(None);
        self.pending.store(0, SeqCst);
    }

    fn start(self: &Arc<Output>, s: &mut OutState, headers: &Headers, ts: i64) -> Res<()> {
        // el video siempre primero: con el audio primero, Kick corta cada 18 s. Twitch lleva todos los audios (el VOD)
        let mut c = tool("ffmpeg");
        c.args(["-hide_banner", "-loglevel", "error"]);
        if self.bitrate > 0 {
            c.args(["-hwaccel", "auto"]); // se decodifica y se vuelve a codificar solo el video; el audio va tal cual
        }
        c.args(["-f", "flv", "-i", "pipe:0", "-map", "0:v:0", "-map", if self.vod { "0:a?" } else { "0:a:0?" }]);
        if self.bitrate > 0 {
            c.args(encode_args(self.bitrate)).args(["-c:a", "copy", "-progress", "pipe:1", "-stats_period", "1"]);
        } else {
            c.args(["-c", "copy"]);
        }
        let mut child = c
            .args(["-f", "flv", "-y", &self.url])
            .stdin(Stdio::piped())
            .stdout(if self.bitrate > 0 { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("No se pudo abrir ffmpeg: {e}"))?;
        let (mut pipe, out, mut err) = (child.stdin.take().unwrap(), child.stdout.take(), child.stderr.take().unwrap());
        let proc = Proc::new(child);
        let q = Arc::new(Queue::default());
        let mut first = flv::HEADER.to_vec();
        headers.iter().filter(|(_, t)| self.vod || !t.extra()).for_each(|(_, t)| first.extend(t.bytes(ts)));
        q.push(Some(first.into()));
        (s.proc, s.q, s.need_key) = (Some(proc.clone()), q.clone(), false);
        s.error.clear();
        self.pending.store(0, SeqCst);
        self.encoded.store(0, SeqCst);

        let (me, p) = (self.clone(), proc.clone());
        std::thread::spawn(move || {
            loop {
                match q.pop() {
                    Some(Some(b)) => {
                        if pipe.write_all(&b).is_err() {
                            return p.kill();
                        }
                        me.sent.fetch_add(b.len() as u64, SeqCst);
                        let _ = me.pending.fetch_update(SeqCst, SeqCst, |v| Some((v - b.len() as i64).max(0)));
                    }
                    Some(None) => break,
                    None if !p.running() => return,
                    None => {}
                }
            }
            drop(pipe);
            if p.wait(Duration::from_secs(5)).is_none() {
                p.kill();
            }
        });
        if let Some(out) = out {
            let me = self.clone();
            std::thread::spawn(move || {
                for l in BufReader::new(out).lines().map_while(Result::ok) {
                    if let Some(n) = l.strip_prefix("total_size=").and_then(|v| v.trim().parse().ok()) {
                        me.encoded.store(n, SeqCst);
                    }
                }
            });
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let mut text = vec![];
            let _ = err.read_to_end(&mut text);
            let ok = proc.wait(Duration::from_secs(30)) == Some(true);
            let mut s = me.st.lock();
            if ok || s.closed {
                return s.error.clear();
            }
            let text = String::from_utf8_lossy(&text).replace(&me.url, &safe_url(&me.url));
            log(&format!("[{}] ffmpeg terminó con error: {}", safe_url(&me.url), hide_key(text.trim())));
            s.retry_at = clock() + 5.; // no martillar la plataforma si la clave está mal
            s.error = me.explain(&text).into();
        });
        Ok(())
    }

    /// Mensajes propios: los de ffmpeg dicen "I/O error" para todo.
    fn explain(&self, text: &str) -> &'static str {
        let t = text.to_lowercase();
        if ["resolve", "connection to tcp", "refused", "timed out"].iter().any(|w| t.contains(w)) {
            "No se pudo conectar con el servidor: revisá la URL y tu internet."
        } else if t.contains("error opening output") && clock() - self.replaced < 90. {
            // recién reemplazado: la plataforma todavía tiene la conexión anterior (Twitch la guarda hasta ~30 s)
            "Esperando que la plataforma suelte la conexión anterior; reintentando."
        } else if t.contains("error opening output") {
            "La plataforma rechazó la conexión: revisá la clave de transmisión."
        } else {
            "Se cortó la conexión con la plataforma; reintentando."
        }
    }
}

// ------------------------------------------------------------------ vistas previas

#[derive(Default)]
struct PreviewState {
    proc: Option<Arc<Proc>>,
    q: Arc<Queue>,
    header: Option<Tag>,
    need_key: bool,
    asked: f64,
    jpg: Arc<Mutex<Option<Vec<u8>>>>,
}

/// Video para el panel: un ffmpeg aparte decodifica una copia del stream. Solo corre mientras el panel lo pide.
#[derive(Default)]
pub struct Preview(Mutex<PreviewState>);

impl Preview {
    pub fn pid(&self) -> Option<u32> {
        self.0.lock().proc.as_ref().filter(|p| p.running()).map(|p| p.pid)
    }

    pub fn feed(&self, t: &Tag, ts: i64) {
        if t.typ != 9 {
            return;
        }
        let mut s = self.0.lock();
        if t.part == Part::Header {
            s.header = Some(t.clone());
        }
        if s.proc.is_none() {
            return;
        }
        if clock() - s.asked > 5. {
            return s.off(); // panel cerrado o escondido
        }
        if s.need_key {
            let Some(h) = s.header.clone().filter(|_| t.part == Part::Key) else { return };
            s.need_key = false;
            s.q.push(Some(h.bytes(ts).into()));
        }
        if s.q.len() > 120 {
            s.need_key = true; // el decodificador quedó atrás: se saltea hasta el próximo cuadro clave
            return;
        }
        s.q.push(Some(t.bytes(ts).into()));
    }

    pub fn stop(&self) {
        self.0.lock().off();
    }

    /// Último cuadro en JPG. Arranca el decodificador si no estaba corriendo.
    pub fn latest(&self) -> Option<Vec<u8>> {
        let mut s = self.0.lock();
        s.asked = clock();
        if !s.proc.as_ref().is_some_and(|p| p.running()) {
            s.start()?;
        }
        let jpg = s.jpg.clone();
        drop(s);
        jpg.lock().clone()
    }
}

impl PreviewState {
    fn off(&mut self) {
        if let Some(p) = self.proc.take() {
            p.kill();
        }
        self.jpg = Arc::default();
    }

    fn start(&mut self) -> Option<()> {
        let mut child = low("ffmpeg")
            .args("-hide_banner -loglevel quiet -hwaccel auto -threads 2 -probesize 32768 -analyzeduration 0 -f flv -i pipe:0 -an".split(' '))
            .args("-vf fps=20,scale=960:-2 -c:v mjpeg -q:v 5 -f mpjpeg pipe:1".split(' '))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let (mut pipe, out) = (child.stdin.take()?, child.stdout.take()?);
        let proc = Proc::new(child);
        let (q, jpg) = (Arc::new(Queue::default()), Arc::new(Mutex::new(None)));
        (self.proc, self.q, self.jpg, self.need_key) = (Some(proc.clone()), q.clone(), jpg.clone(), true);
        std::thread::spawn(move || {
            let mut ok = pipe.write_all(b"FLV\x01\x01\x00\x00\x00\x09\x00\x00\x00\x00").is_ok(); // solo video
            while ok && proc.running() {
                if let Some(Some(b)) = q.pop() {
                    ok = pipe.write_all(&b).is_ok();
                }
            }
        });
        std::thread::spawn(move || {
            // mpjpeg: cabeceras por cuadro con Content-length y después el JPG
            let mut f = BufReader::new(out);
            loop {
                let mut line = String::new();
                if !f.read_line(&mut line).is_ok_and(|n| n > 0) {
                    return;
                }
                let Some(n) = line.to_lowercase().strip_prefix("content-length:").and_then(|n| n.trim().parse::<usize>().ok()) else { continue };
                let mut b = vec![0; n.min(16 << 20)];
                if f.read_line(&mut line).is_err() || f.read_exact(&mut b).is_err() {
                    return;
                }
                *jpg.lock() = Some(b);
            }
        });
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_network_drops_what_is_late() {
        let o = Output::new("rtmps://kick/app/secreta".into(), 0, None);
        let blob: Blob = vec![0; 100].into();
        let mut s = OutState::default();
        (0..3001).for_each(|_| o.enqueue(&mut s, &blob));
        assert!(o.pending.load(SeqCst) == 300_100 && o.drops.load(SeqCst) == 0);
        o.enqueue(&mut s, &blob);
        assert!(o.drops.load(SeqCst) == 1 && o.pending.load(SeqCst) == 0 && s.need_key && s.q.len() == 0);
        o.limit.store(1_250_000, SeqCst); // con la medida, se tira por segundos y no por cantidad de paquetes
        o.pending.store(1_300_000, SeqCst);
        o.enqueue(&mut s, &blob);
        assert_eq!(o.drops.load(SeqCst), 2);
    }

    #[test]
    fn only_twitch_gets_the_vod_track() {
        assert!(Output::new("rtmp://live.twitch.tv/app/x".into(), 0, None).vod && !Output::new("rtmps://kick/app/x".into(), 0, None).vod);
        assert_eq!(dest_url(&json!({ "url": "rtmp://live.twitch.tv/app/", "key": "abc" })), "rtmp://live.twitch.tv/app/abc");
        assert_eq!(safe_url("rtmp://live.twitch.tv/app/abc"), "rtmp://live.twitch.tv/app/***");
    }
}
