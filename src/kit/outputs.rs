//! Lo que sale del núcleo: la conexión con cada destino, las vistas previas y los videos de relleno.
use super::flv::{self, Part, Reader, Tag, Track};
use super::rtmp::{Fail, Rtmp};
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
use std::process::{Child, ChildStderr, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::SeqCst};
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
/// shortcut: es uno solo: a las plataformas con menos bitrate les llega también al del estudio. Si alguna se queja, armar uno por calidad.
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

/// Lo que espera para salir. `None` adentro: terminar.
#[derive(Default)]
struct Queue {
    list: Mutex<VecDeque<Option<Tag>>>,
    cv: Condvar,
}

impl Queue {
    fn push(&self, b: Option<Tag>) {
        self.list.lock().push_back(b);
        self.cv.notify_one();
    }
    /// `None`: no llegó nada en un segundo.
    fn pop(&self) -> Option<Option<Tag>> {
        let mut l = self.list.lock();
        if l.is_empty() {
            self.cv.wait_for(&mut l, Duration::from_secs(1));
        }
        l.pop_front()
    }
    /// Todo lo que haya, hasta unos 200 KB. Al final avisa si hay que terminar.
    fn batch(&self) -> (Vec<Tag>, bool) {
        let mut next = self.pop();
        let (mut all, mut size) = (vec![], 0);
        while let Some(Some(t)) = next {
            size += t.size();
            all.push(t);
            if size > 200_000 {
                return (all, false);
            }
            next = self.list.lock().pop_front();
        }
        (all, next.is_some())
    }
    fn len(&self) -> usize {
        self.list.lock().len()
    }
    fn clear(&self) {
        self.list.lock().clear();
    }
}

/// La última config de cada pista, en el orden en que llegaron.
pub type Headers = Vec<(Track, Tag)>;

pub fn put_header(h: &mut Headers, t: &Tag) {
    match h.iter_mut().find(|(k, _)| *k == t.track()) {
        Some((_, old)) => *old = t.clone(),
        None => h.push((t.track(), t.clone())),
    }
}

// ------------------------------------------------------------------ destinos

/// Elige qué calidad del video sigue. Se cambia en un cuadro clave, sin cortar; mientras la elegida no esté va la principal.
#[derive(Default)]
struct Picker {
    /// kbps de la que se está mandando. 0: la principal. `None`: todavía no arrancó.
    on: Option<u32>,
    /// Desde un cuadro clave de otra calidad, por si la elegida no viene. Con el audio de ese rato.
    stash: Vec<Tag>,
}

impl Picker {
    /// ms que se espera a la elegida.
    const WAIT: i64 = 100;

    fn step(&mut self, t: Tag, want: u32) -> Vec<Tag> {
        let key = t.kind() == Part::Key;
        let lane = self.stash.first().map(|s| s.kbps);
        if t.typ != 9 {
            if lane.is_none() {
                return if self.on.is_some() { vec![t] } else { vec![] }; // el video siempre primero
            }
            self.stash.push(t);
        } else if t.kbps == want && (key || self.on == Some(want)) || !key && self.on == Some(t.kbps) && lane != self.on {
            // la elegida, o la que venía, que sigue
            let mut out = std::mem::take(&mut self.stash);
            out.retain(|s| s.typ != 9 && self.on.is_some());
            self.on = Some(t.kbps);
            out.push(t);
            return out;
        } else if key && (self.on == Some(t.kbps) || t.kbps == 0) {
            self.stash.retain(|s| s.typ != 9);
            self.stash.insert(0, t);
        } else if lane == Some(t.kbps) {
            self.stash.push(t);
        }
        match (self.stash.first(), self.stash.last()) {
            (Some(a), Some(b)) if b.ts - a.ts > Picker::WAIT => {
                self.on = Some(a.kbps);
                std::mem::take(&mut self.stash)
            }
            _ => vec![],
        }
    }
}

/// Una conexión con la plataforma.
#[derive(Default)]
struct Job {
    done: AtomicBool,
    /// Si el video lo recomprime ffmpeg, que también lo manda.
    proc: Option<Arc<Proc>>,
}

#[derive(Default)]
struct OutState {
    job: Option<Arc<Job>>,
    q: Arc<Queue>,
    pick: Picker,
    /// Las configs que ya se mandaron por esta conexión.
    told: Headers,
    last_video: i64,
    /// El que reemplaza (cambió el bitrate o la clave con el stream andando): hasta que ese no cierre no se conecta,
    /// porque la plataforma rechaza una segunda conexión con la misma clave.
    before: Option<Arc<Output>>,
    error: String,
    retry_at: f64,
    closed: bool,
}

impl OutState {
    fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.done.load(SeqCst))
    }
}

/// Un destino (Twitch, YouTube, Kick…): su propia conexión y su cola, así uno lento o caído no frena a los demás.
#[derive(Default)]
pub struct Output {
    pub url: String,
    /// kbps propios. 0: el video principal. Se puede cambiar en vivo si el estudio manda esa calidad.
    pub bitrate: AtomicU32,
    /// El estudio no puede mandar otra calidad (no hay NVIDIA, o es OBS): la hace ffmpeg.
    pub recode: bool,
    /// kbps de la calidad que está saliendo. 0: la principal.
    pub using: AtomicU32,
    /// La pista del VOD es cosa de Twitch: a los demás no se les manda.
    vod: bool,
    replaced: f64,
    st: Mutex<OutState>,
    pub sent: AtomicU64,
    pub pending: AtomicI64,
    pub drops: AtomicU32,
    pub last_drop: Mutex<f64>,
    pub kbps: AtomicU32,
    /// Bytes: MAX_LATE segundos al ritmo de entrada. 0: sin medir todavía.
    pub limit: AtomicU64,
}

impl Output {
    pub fn new(url: String, bitrate: u32, recode: bool, before: Option<Arc<Output>>) -> Arc<Output> {
        if recode {
            std::thread::spawn(auto_encoder); // saber cuál hay tarda: que no frene al hilo del stream cuando arranque
        }
        let vod = url.contains("twitch.tv");
        let replaced = if before.is_some() { clock() } else { f64::MIN / 2. };
        Arc::new(Output { url, bitrate: bitrate.into(), recode, vod, replaced, st: Mutex::new(OutState { before, ..Default::default() }), ..Default::default() })
    }

    /// El del ffmpeg que recomprime, si hay.
    pub fn pid(&self) -> Option<u32> {
        self.st.lock().job.as_ref()?.proc.as_ref().filter(|p| p.running()).map(|p| p.pid)
    }

    pub fn running(&self) -> bool {
        self.st.lock().running()
    }

    /// kbps que le tocan, si entran `input`.
    pub fn pace(&self, input: u32) -> u32 {
        match self.using.load(SeqCst) {
            0 => input,
            k => input.min(k + 200), // más el audio
        }
    }

    /// Segundos de atraso.
    pub fn late(&self, input: u32) -> f64 {
        self.pending.load(SeqCst) as f64 / (self.pace(input) as f64 * 125.).max(1.)
    }

    pub fn state(&self) -> (&'static str, String) {
        let s = self.st.lock();
        (if s.running() { "live" } else if s.error.is_empty() { "idle" } else { "error" }, s.error.clone())
    }

    /// Lo llama el hilo del stream, con el tiempo ya puesto: nunca bloquea.
    pub fn send(self: &Arc<Output>, t: &Tag, headers: &Headers) {
        let mut s = self.st.lock();
        if s.closed || (t.extra() && !self.vod) {
            return;
        }
        if !s.running() {
            if t.part != Part::Key || clock() < s.retry_at || (self.recode && !encoder_ready()) || s.before.as_ref().is_some_and(|b| b.running()) {
                return;
            }
            s.before = None;
            if let Err(e) = self.start(&mut s, headers) {
                (s.error, s.retry_at) = (e, clock() + 5.);
                return;
            }
        }
        let want = if self.recode { 0 } else { self.bitrate.load(SeqCst) };
        for mut t in s.pick.step(t.clone(), want) {
            if t.typ == 9 {
                if t.kind() == Part::Key {
                    self.using.store(t.kbps, SeqCst);
                    // la config de esa calidad, si no es la que ya tiene
                    let h = headers.iter().find(|(k, _)| *k == t.track()).map(|(_, h)| Tag { ts: t.ts, kbps: 0, ..h.clone() });
                    // el video siempre primero: con el audio primero, Kick corta cada 18 s. Twitch lleva todos los audios (el VOD)
                    let sound = headers.iter().map(|(_, h)| h).filter(|h| h.typ == 8 && (self.vod || !h.extra()));
                    for h in h.into_iter().chain(sound.map(|h| Tag { ts: t.ts, ..h.clone() })) {
                        self.tell(&mut s, h);
                    }
                }
                // al pasar de una calidad a otra que no va a la par
                t.ts = t.ts.max(s.last_video + 1);
                s.last_video = t.ts;
            }
            self.enqueue(&mut s, t);
        }
    }

    fn enqueue(&self, s: &mut OutState, t: Tag) {
        // red lenta: con más de MAX_LATE segundos en la cola se tira lo pendiente y sigue en el próximo cuadro clave. La
        // cuenta de paquetes queda por si todavía no hay medida (3000 son 20 a 40 s según los fps y las pistas)
        let (pending, limit) = (self.pending.load(SeqCst), self.limit.load(SeqCst) as i64);
        if (limit > 0 && pending > limit) || s.q.len() > 3000 {
            s.q.clear();
            s.pick = Picker::default();
            s.told.clear(); // lo tirado podía ser una config
            self.pending.store(0, SeqCst);
            let n = self.drops.fetch_add(1, SeqCst) + 1;
            *self.last_drop.lock() = now();
            log(&format!("[{}] la red no da abasto: se tiró lo atrasado (van {n}).", safe_url(&self.url)));
            return;
        }
        if s.pick.on.is_none() && t.part != Part::Header {
            return; // recién tirado
        }
        self.pending.fetch_add(t.size(), SeqCst);
        s.q.push(Some(t));
    }

    /// Una config, si no es la última que se mandó.
    fn tell(&self, s: &mut OutState, t: Tag) {
        if !s.told.iter().any(|(_, o)| o.track() == t.track() && o.data == t.data) {
            put_header(&mut s.told, &t);
            self.pending.fetch_add(t.size(), SeqCst);
            s.q.push(Some(t));
        }
    }

    /// La config del audio. La del video va con su cuadro clave.
    pub fn header(&self, t: Tag) {
        let mut s = self.st.lock();
        if t.typ == 8 && !s.closed && (self.vod || !t.extra()) && s.running() && s.pick.on.is_some() {
            self.tell(&mut s, t);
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

    fn start(self: &Arc<Output>, s: &mut OutState, headers: &Headers) -> Res<()> {
        let mut to = None;
        let mut job = Job::default();
        if self.recode {
            let (p, pipe, err) = self.recoder()?;
            job.proc = Some(p);
            to = Some((pipe, err));
        }
        let (job, q) = (Arc::new(job), Arc::new(Queue::default()));
        (s.job, s.q, s.pick, s.last_video) = (Some(job.clone()), q.clone(), Picker::default(), i64::MIN);
        s.error.clear();
        s.told.clear();
        self.pending.store(0, SeqCst);
        self.sent.store(0, SeqCst);
        // las medidas; las configs van con el primer cuadro clave
        for (_, h) in headers.iter().filter(|(_, h)| h.typ == 18) {
            self.tell(s, Tag { ts: 0, ..h.clone() });
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let end = match (to, &job.proc) {
                (Some((pipe, err)), Some(p)) => me.feed(&q, p, pipe, err),
                _ => me.publish(&q),
            };
            let mut s = me.st.lock();
            if let Err(e) = end
                && !s.closed
            {
                // el servidor puede contestar repitiendo la clave
                let key = me.url.rsplit('/').next().filter(|k| k.len() > 3).unwrap_or("\0");
                let text = e.text().replace(&me.url, &safe_url(&me.url)).replace(key, "***");
                log(&format!("[{}] {}", safe_url(&me.url), hide_key(text.trim())));
                s.retry_at = clock() + 5.; // no martillar la plataforma si la clave está mal
                s.error = me.explain(&e).into();
            } else {
                s.error.clear();
            }
            job.done.store(true, SeqCst);
        });
        Ok(())
    }

    /// Manda la cola hasta que haya que terminar.
    fn publish(&self, q: &Queue) -> Result<(), Fail> {
        let mut r = Rtmp::publish(&self.url)?;
        loop {
            let (tags, end) = q.batch();
            self.sent.fetch_add(r.send(&tags)? as u64, SeqCst);
            self.done(&tags);
            if end {
                r.close();
                return Ok(());
            }
        }
    }

    fn done(&self, tags: &[Tag]) {
        let n: i64 = tags.iter().map(Tag::size).sum();
        let _ = self.pending.fetch_update(SeqCst, SeqCst, |v| Some((v - n).max(0)));
    }

    /// ffmpeg decodifica y vuelve a codificar solo el video; el audio va tal cual.
    fn recoder(self: &Arc<Output>) -> Res<(Arc<Proc>, ChildStdin, ChildStderr)> {
        let mut child = tool("ffmpeg")
            .args("-hide_banner -loglevel error -hwaccel auto -f flv -i pipe:0 -map 0:v:0 -map".split(' '))
            .arg(if self.vod { "0:a?" } else { "0:a:0?" })
            .args(encode_args(self.bitrate.load(SeqCst)))
            .args("-c:a copy -progress pipe:1 -stats_period 1 -f flv -y".split(' '))
            .arg(&self.url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("No se pudo abrir ffmpeg: {e}"))?;
        let (pipe, out, err) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let me = self.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(n) = l.strip_prefix("total_size=").and_then(|v| v.trim().parse().ok()) {
                    me.sent.store(n, SeqCst); // lo que sale, no lo que entra
                }
            }
        });
        Ok((Proc::new(child), pipe, err))
    }

    fn feed(&self, q: &Queue, p: &Proc, mut pipe: ChildStdin, mut err: ChildStderr) -> Result<(), Fail> {
        let text = std::thread::spawn(move || {
            let mut text = vec![];
            let _ = err.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        });
        let mut ok = pipe.write_all(flv::HEADER).is_ok();
        while ok && p.running() {
            let (tags, end) = q.batch();
            ok = tags.iter().all(|t| pipe.write_all(&t.bytes(t.ts)).is_ok());
            self.done(&tags);
            if end {
                break;
            }
        }
        drop(pipe);
        let ok = p.wait(Duration::from_secs(5));
        p.kill();
        let text = text.join().unwrap_or_default();
        if ok == Some(true) {
            return Ok(());
        }
        let t = text.to_lowercase();
        Err(if ["resolve", "connection to tcp", "refused", "timed out"].iter().any(|w| t.contains(w)) {
            Fail::Connect(text)
        } else if t.contains("error opening output") {
            Fail::Rejected(text)
        } else {
            Fail::Cut(text)
        })
    }

    fn explain(&self, e: &Fail) -> &'static str {
        match e {
            Fail::Connect(_) => "No se pudo conectar con el servidor: revisá la URL y tu internet.",
            // recién reemplazado: la plataforma todavía tiene la conexión anterior (Twitch la guarda hasta ~30 s)
            Fail::Rejected(_) if clock() - self.replaced < 90. => "Esperando que la plataforma suelte la conexión anterior; reintentando.",
            Fail::Rejected(_) => "La plataforma rechazó la conexión: revisá la clave de transmisión.",
            Fail::Cut(_) => "Se cortó la conexión con la plataforma; reintentando.",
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
        if t.typ != 9 || t.part == Part::Alt {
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
            s.q.push(Some(Tag { ts, ..h }));
        }
        if s.q.len() > 120 {
            s.need_key = true; // el decodificador quedó atrás: se saltea hasta el próximo cuadro clave
            return;
        }
        s.q.push(Some(Tag { ts, ..t.clone() }));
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
                if let Some(Some(t)) = q.pop() {
                    ok = pipe.write_all(&t.bytes(t.ts)).is_ok();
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
        let o = Output::new("rtmps://kick/app/secreta".into(), 0, false, None);
        let tag = Tag::new(9, 0, &[0x27; 85]); // 100 bytes
        let mut s = OutState { pick: Picker { on: Some(0), stash: vec![] }, ..Default::default() };
        (0..3001).for_each(|_| o.enqueue(&mut s, tag.clone()));
        assert!(o.pending.load(SeqCst) == 300_100 && o.drops.load(SeqCst) == 0);
        o.enqueue(&mut s, tag.clone());
        assert!(o.drops.load(SeqCst) == 1 && o.pending.load(SeqCst) == 0 && s.pick.on.is_none() && s.q.len() == 0);
        o.enqueue(&mut s, tag.clone());
        assert!(s.q.len() == 0); // hasta un cuadro clave no sigue
        o.limit.store(1_250_000, SeqCst); // con la medida, se tira por segundos y no por cantidad de paquetes
        o.pending.store(1_300_000, SeqCst);
        o.enqueue(&mut s, tag);
        assert_eq!(o.drops.load(SeqCst), 2);
    }

    #[test]
    fn changes_quality_on_a_key_frame() {
        let v = |ts, key: bool, kbps| Tag::new(9, ts, if key { b"\x17\x01\0\0\0v" } else { b"\x27\x01\0\0\0v" }).of(kbps);
        let a = |ts| Tag::new(8, ts, b"\xaf\x01a");
        let mut p = Picker::default();
        let mut run = |tags: Vec<Tag>, want| tags.into_iter().flat_map(|t| p.step(t, want)).map(|t| (t.typ, t.ts, t.kbps)).collect::<Vec<_>>();
        assert_eq!(run(vec![a(0), v(0, false, 0), v(10, true, 0), a(12), v(26, false, 0)], 0), [(9, 10, 0), (8, 12, 0), (9, 26, 0)]);
        // la otra calidad: espera su cuadro clave y no repite el principal
        assert_eq!(run(vec![v(42, false, 0), v(42, false, 2500)], 2500), [(9, 42, 0)]);
        assert_eq!(run(vec![v(58, true, 0), a(58), v(58, true, 2500), v(74, false, 0), v(74, false, 2500)], 2500), [(8, 58, 0), (9, 58, 2500), (9, 74, 2500)]);
        // los cuadros clave que no coinciden no la cortan
        assert_eq!(run(vec![v(90, true, 0), v(90, false, 2500), v(106, false, 0), v(106, false, 2500)], 2500), [(9, 90, 2500), (9, 106, 2500)]);
        // el relleno viene en una sola: sigue con esa, entera
        let filler: Vec<Tag> = (0..9).map(|i| v(122 + i * 16, i == 0, 0)).collect();
        assert_eq!(run(filler, 2500), (0..9).map(|i| (9, 122 + i * 16, 0)).collect::<Vec<_>>());
        // y vuelve a la elegida, aunque llegue a destiempo
        assert_eq!(run(vec![v(270, false, 0), v(275, true, 2500), v(286, false, 0), v(291, false, 2500)], 2500), [(9, 270, 0), (9, 275, 2500), (9, 291, 2500)]);
        // de una calidad a otra, las dos juntas
        let next = vec![v(300, true, 0), v(300, true, 2500), v(300, true, 4000), v(316, false, 2500), v(316, false, 4000)];
        assert_eq!(run(next, 4000), [(9, 300, 4000), (9, 316, 4000)]);
        assert_eq!(run(vec![v(332, true, 0), v(332, true, 4000), v(348, false, 0)], 0), [(9, 332, 0), (9, 348, 0)]);
    }

    #[test]
    fn only_twitch_gets_the_vod_track() {
        assert!(Output::new("rtmp://live.twitch.tv/app/x".into(), 0, false, None).vod && !Output::new("rtmps://kick/app/x".into(), 0, false, None).vod);
        assert_eq!(dest_url(&json!({ "url": "rtmp://live.twitch.tv/app/", "key": "abc" })), "rtmp://live.twitch.tv/app/abc");
        assert_eq!(safe_url("rtmp://live.twitch.tv/app/abc"), "rtmp://live.twitch.tv/app/***");
    }
}
