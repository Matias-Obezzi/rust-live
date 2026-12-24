//! Salidas: transmisión, grabación y repetición. Cada una es un ffmpeg que recibe el video y sus pistas. Con NVIDIA el video
//! llega ya codificado y ffmpeg solo arma el archivo o el envío; si no, le llega crudo (NV12) y lo codifica él.
use crate::audio::Mix;
use crate::gpu::Nv12;
use crate::kit::flv::Tag;
use crate::live::{self, Extras, To};
use crate::model::*;
use crate::nvenc::{self, Rate, Sink, Sinks};
use crate::win::{self, NO_WINDOW};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, channel, sync_channel};
use parking_lot::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub enum Frame {
    Memory(Arc<Vec<u8>>),
    Gpu(Arc<Nv12>),
}

/// Otro ffmpeg, elegido en la config de Rust Live.
pub static FFMPEG: OnceLock<PathBuf> = OnceLock::new();

/// ffmpeg al lado del .exe si está, si no el del PATH.
pub fn tool(name: &str) -> Command {
    let here = FFMPEG.get().cloned().or_else(|| std::env::current_exe().ok());
    let local = here.and_then(|e| Some(e.parent()?.join(format!("{name}.exe")))).filter(|p| p.exists());
    let mut c = Command::new(local.unwrap_or_else(|| name.into()));
    c.creation_flags(NO_WINDOW).stdin(Stdio::null());
    c
}

static FOUND: OnceLock<Encoder> = OnceLock::new();

/// Si ya se sabe cuál es, sin esperar.
pub fn encoder_ready() -> bool {
    FOUND.get().is_some()
}

/// El codificador H.264 que anda en esta PC. La primera vez lo prueba y tarda un poco.
pub fn auto_encoder() -> Encoder {
    *FOUND.get_or_init(|| {
        let works = |name: &str| {
            let args = ["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=s=256x144:d=0.2", "-c:v", name, "-f", "null", "-"];
            tool("ffmpeg").args(args).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
        };
        [Encoder::NvH264, Encoder::QsvH264, Encoder::AmfH264].into_iter().find(|e| works(codec(*e))).unwrap_or(Encoder::X264)
    })
}

fn finishes_mp4() -> bool {
    static KNOWS: OnceLock<bool> = OnceLock::new();
    *KNOWS.get_or_init(|| {
        let help = tool("ffmpeg").args(["-hide_banner", "-h", "muxer=mp4"]).output();
        help.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("hybrid_fragmented"))
    })
}

fn codec(e: Encoder) -> &'static str {
    match e {
        Encoder::Auto => codec(auto_encoder()),
        Encoder::NvH264 => "h264_nvenc",
        Encoder::NvHevc => "hevc_nvenc",
        Encoder::NvAv1 => "av1_nvenc",
        Encoder::X264 => "libx264",
        Encoder::QsvH264 => "h264_qsv",
        Encoder::AmfH264 => "h264_amf",
    }
}

/// Con qué se codifica: bitrate fijo para transmitir, calidad constante para grabar.
type Video = (Encoder, Rate);

/// Si la placa codifica sola, cómo. AV1 no entra en MPEG-TS: lo sigue haciendo ffmpeg.
fn direct((e, rate): Video, fps: u32) -> Option<nvenc::Config> {
    let name = codec(e);
    let ours = matches!(name, "h264_nvenc" | "hevc_nvenc") && nvenc::ready();
    ours.then(|| nvenc::Config { hevc: name == "hevc_nvenc", rate, fps })
}

/// Las opciones para que codifique ffmpeg. Un cuadro clave cada 2 s.
fn video_args((e, rate): Video, fps: u32) -> Vec<String> {
    let name = codec(e);
    let mut a: Vec<String> = vec!["-c:v".into(), name.into(), "-g".into(), (fps * 2).to_string()];
    let mut add = |s: &str| a.extend(s.split_whitespace().map(String::from));
    // el video ya viene en BT.709 limitado: que quede escrito en el archivo
    add("-color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709");
    if name.ends_with("_nvenc") {
        add("-preset p5 -tune hq -bf 2");
    }
    match rate {
        Rate::Cbr(k) => {
            add(&format!("-profile:v high -pix_fmt yuv420p -b:v {k}k -maxrate {k}k -bufsize {}k", k * 2));
            match name {
                "libx264" => add("-preset veryfast -sc_threshold 0 -x264-params nal-hrd=cbr"),
                "h264_qsv" => add("-preset faster"),
                "h264_amf" => add("-rc cbr -quality balanced"),
                _ => add("-rc cbr"),
            }
        }
        Rate::Quality(q) => match name {
            "libx264" => add(&format!("-preset veryfast -crf {q}")),
            "h264_qsv" => add(&format!("-global_quality {q}")),
            "h264_amf" => add(&format!("-rc cqp -qp_i {q} -qp_p {q}")),
            _ => add(&format!("-rc vbr -cq {q} -b:v 0")),
        },
    }
    a
}

#[derive(Clone, Default, Debug)]
pub struct Stats {
    pub kbps: u32,
    /// Cuadros que se repitieron porque el codificador no daba abasto.
    pub skipped: u64,
    pub error: String,
    pub bytes: u64,
}

pub struct Output {
    child: Arc<Mutex<Child>>,
    /// Por acá va crudo, si lo codifica ffmpeg.
    video: Option<SyncSender<(Arc<Vec<u8>>, u32)>>,
    /// Pista y por dónde va a ffmpeg.
    audio: Vec<(usize, Sender<Vec<u8>>)>,
    /// Veces que hay que repetir el próximo cuadro para no perder la sincronía.
    owed: u32,
    rolling: bool,
    /// Silencio al principio: por memoria, el video llega acá tres cuadros después del audio de su mismo instante.
    lead: usize,
    pub started: Instant,
    pub stats: Arc<Mutex<Stats>>,
    pub path: PathBuf,
    size: (u32, u32),
    /// El video lo codifica la placa, sin pasar por la memoria: cómo, y por dónde llega.
    direct: Option<(nvenc::Config, Arc<Sink>)>,
    /// Al transmitir: el mismo video en otras calidades.
    extras: Extras,
    /// Al transmitir: por dónde sale todo, y quién lo manda.
    live: Option<SyncSender<Result<Vec<u8>, String>>>,
    sender: Option<JoinHandle<()>>,
    fps: u32,
    frames: u64,
}

impl Output {
    /// `to`: a dónde se transmite; si no, `rest` dice en qué archivo escribe ffmpeg.
    fn start(s: &Settings, video: Video, tracks: &[usize], rest: Vec<String>, path: PathBuf, to: Option<To>) -> Result<Output, String> {
        let mut c = tool("ffmpeg");
        let size = format!("{}x{}", s.out_width, s.out_height);
        let direct = direct(video, s.fps);
        c.args(["-y", "-hide_banner", "-loglevel", "error"]);
        if to.is_none() {
            c.args(["-progress", "pipe:1", "-stats_period", "1"]);
        }
        // al transmitir lo que codifica la placa, ffmpeg solo comprime el audio
        let video_in = to.is_none() || direct.is_none();
        if video_in {
            c.args(["-thread_queue_size", "64"]);
        }
        if !video_in {
        } else if direct.is_some() {
            c.args(["-analyzeduration", "500000", "-f", "mpegts", "-i", "pipe:0"]);
        } else {
            c.args(["-probesize", "32", "-analyzeduration", "0", "-f", "rawvideo", "-pix_fmt", "nv12", "-s", &size, "-r", &s.fps.to_string()])
                .args(["-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-i", "pipe:0"]);
        }
        let mut audio = vec![];
        let mut sockets = vec![];
        for t in tracks {
            let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let port = l.local_addr().map_err(|e| e.to_string())?.port();
            c.args(["-thread_queue_size", "1024", "-probesize", "32", "-analyzeduration", "0", "-f", "f32le", "-ar", "48000", "-ch_layout", "stereo"])
                .args(["-i", &format!("tcp://127.0.0.1:{port}")]);
            let (tx, rx) = channel::<Vec<u8>>();
            audio.push((*t, tx));
            sockets.push((l, rx));
        }
        if video_in {
            c.args(["-map", "0:v"]);
        }
        for i in 0..tracks.len() {
            c.args(["-map", &format!("{}:a", i + video_in as usize)]);
        }
        if direct.is_none() {
            c.args(video_args(video, s.fps));
        } else if video_in {
            c.args(["-c:v", "copy"]);
        }
        c.args(&rest);
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // si el estudio se cae, ffmpeg no se va con él: ve que se cerró la entrada y termina bien el archivo
        let mut child = c
            .creation_flags(NO_WINDOW | win::ABOVE_NORMAL | win::BREAKAWAY)
            .spawn()
            .or_else(|_| c.creation_flags(NO_WINDOW | win::ABOVE_NORMAL).spawn())
            .map_err(|e| format!("No se pudo abrir ffmpeg ({e}). Instalalo con: winget install ffmpeg"))?;

        let stats = Arc::new(Mutex::new(Stats::default()));
        let (pipe, out, err) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let child = Arc::new(Mutex::new(child));
        let (mut raw, mut live, mut sender) = (None, None, None);
        let (progress, sound) = if to.is_some() { (None, Some(out)) } else { (Some(out), None) };
        if let (Some(to), Some(sound)) = (to, sound) {
            // chico: si la red no da abasto hay que saltear cuadros enseguida, no atrasarse
            let (tx, rx) = sync_channel(4);
            let (about, audios, c, st) = (live::about(s, direct.is_some()), tracks.len() as u8, child.clone(), stats.clone());
            sender = Some(std::thread::spawn(move || live::run(rx, to, about, audios, &c, &st)));
            let (late, t) = (if direct.is_some() { nvenc::shift(s.fps).1 } else { 0 }, tx.clone());
            std::thread::spawn(move || live::from_ffmpeg(sound, t, late));
            live = Some(tx);
        }
        let direct = match direct {
            Some(cfg) if live.is_some() => {
                drop(pipe);
                Some((cfg, Sink::live(0, 0, live.clone().unwrap())))
            }
            Some(cfg) => {
                // un archivo puede trabarse un rato (el disco, ffmpeg que abre) sin frenar al otro que usa el mismo video
                let (tx, rx) = sync_channel(s.fps as usize * 4);
                let (killer, st) = (child.clone(), stats.clone());
                std::thread::spawn(move || write_encoded(pipe, rx, &killer, &st));
                Some((cfg, Sink::new(cfg.hevc, tx)))
            }
            None => {
                let (tx, rx) = sync_channel(s.fps as usize / 2 + 1);
                raw = Some(tx);
                std::thread::spawn(move || write_video(pipe, rx));
                None
            }
        };
        for (l, rx) in sockets {
            let child = child.clone();
            std::thread::spawn(move || write_audio(l, rx, &child));
        }
        let st = stats.clone();
        std::thread::spawn(move || {
            for line in progress.into_iter().flat_map(|p| BufReader::new(p).lines()).map_while(Result::ok) {
                if let Some(total) = line.strip_prefix("total_size=").and_then(|v| v.parse::<u64>().ok()) {
                    let mut s = st.lock();
                    s.kbps = (total.saturating_sub(s.bytes) * 8 / 1000) as u32;
                    s.bytes = total;
                }
            }
        });
        let st = stats.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                crate::log(&format!("ffmpeg: {}", hide_key(&line)));
                st.lock().error = hide_key(&line);
            }
        });
        let size = (s.out_width, s.out_height);
        let lead = if direct.is_some() { 0 } else { 3 * 48000 / s.fps as usize * 8 };
        Ok(Output { child, video: raw, audio, owed: 0, rolling: false, lead, started: Instant::now(), stats, path, size, direct, extras: Extras::default(), live, sender, fps: s.fps, frames: 0 })
    }

    pub fn stream(s: &Settings, kit_port: u16) -> Result<Output, String> {
        let c = &s.stream;
        let to = if c.via_kit {
            To::Kit(kit_port)
        } else if c.url.trim().is_empty() {
            return Err("Falta el servidor RTMP en Ajustes → Transmisión.".into());
        } else if c.key.trim().is_empty() {
            To::Server(c.url.trim().to_string())
        } else {
            To::Server(format!("{}/{}", c.url.trim().trim_end_matches('/'), c.key.trim()))
        };
        // RTMP clásico es H.264: es lo que aceptan Rust Live y todas las plataformas
        let enc = if matches!(c.encoder, Encoder::NvHevc | Encoder::NvAv1) { Encoder::NvH264 } else { c.encoder };
        let mut rest = vec!["-c:a".into(), "aac".into(), "-b:a".into(), format!("{}k", c.audio_kbps)];
        rest.extend(["-flvflags", "no_duration_filesize", "-flush_packets", "1", "-f", "flv", "pipe:1"].map(String::from));
        let mut tracks = vec![c.track.clamp(1, 6) as usize - 1];
        if c.vod {
            tracks.push(c.vod_track.clamp(1, 6) as usize - 1);
        }
        Output::start(s, (enc, Rate::Cbr(c.kbps)), &tracks, rest, PathBuf::new(), Some(to))
    }

    pub fn record(s: &Settings) -> Result<Output, String> {
        let r = &s.record;
        std::fs::create_dir_all(&r.dir).map_err(|e| format!("No se pudo usar {}: {e}", r.dir.display()))?;
        let path = r.dir.join(format!("{}.{}", stamp(), r.container.label()));
        let flv = r.container == Container::Flv;
        let enc = if flv && matches!(r.encoder, Encoder::NvHevc | Encoder::NvAv1) { Encoder::NvH264 } else { r.encoder };
        let mut rest = vec!["-c:a".into(), "aac".into(), "-b:a".into(), format!("{}k", r.audio_kbps)];
        if matches!(r.container, Container::Mp4 | Container::Mov) {
            // fragmentado: se puede ver aunque se corte la luz en medio de la grabación. Al parar queda como un MP4 común, que abren
            // todos los editores, si ffmpeg es de los que saben (7.1 o más nuevo)
            let whole = if finishes_mp4() { "+hybrid_fragmented" } else { "" };
            rest.extend(["-movflags".into(), format!("+frag_keyframe+empty_moov+default_base_moof{whole}")]);
        }
        rest.push(path.to_string_lossy().into_owned());
        let mut tracks: Vec<usize> = (0..6).filter(|t| r.tracks >> t & 1 != 0).collect();
        if tracks.is_empty() || flv {
            tracks = vec![tracks.first().copied().unwrap_or(0)];
        }
        Output::start(s, (enc, Rate::Quality(r.quality)), &tracks, rest, path, None)
    }

    /// Graba de a 2 segundos en un anillo de archivos; guardar la repetición es unir los últimos.
    pub fn replay(s: &Settings) -> Result<Output, String> {
        let dir = data_dir().join("repeticion");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let enc = if matches!(s.record.encoder, Encoder::NvAv1) { Encoder::NvH264 } else { s.record.encoder }; // MPEG-TS no lleva AV1
        let keep = s.replay_seconds.div_ceil(2).max(1);
        let wrap = (keep + 3).to_string(); // de sobra, para no unir uno que se está pisando
        let keep = keep.to_string();
        let mut rest = ["-c:a", "aac", "-b:a", "192k", "-f", "segment", "-segment_time", "2", "-segment_format", "mpegts"].map(String::from).to_vec();
        rest.extend(["-segment_wrap", &wrap, "-reset_timestamps", "1", "-segment_list_type", "flat", "-segment_list_size", &keep].map(String::from));
        rest.extend(["-segment_list".into(), dir.join("cerrados.txt").to_string_lossy().into_owned()]);
        rest.push(dir.join("%03d.ts").to_string_lossy().into_owned());
        Output::start(s, (enc, Rate::Quality(s.record.quality)), &[0], rest, dir, None)
    }

    /// `times`: cuántos cuadros dura en la salida (más de 1 si el motor se atrasó).
    fn raw_video(&mut self, px: &Arc<Vec<u8>>, times: u32) {
        // si cambió la resolución de salida, esta sigue con la suya hasta que se corte
        let (w, h) = self.size;
        if self.direct.is_some() || px.len() != (w * h * 3 / 2) as usize {
            return;
        }
        self.roll(times);
        self.owed += times;
        let Some(tx) = &self.video else { return };
        match tx.try_send((px.clone(), self.owed)) {
            Ok(()) => self.owed = 0,
            Err(TrySendError::Full(_)) => self.stats.lock().skipped += times as u64,
            Err(TrySendError::Disconnected(_)) => self.video = None,
        }
    }

    /// Suma y saca calidades. Solo donde al video principal le toca un cuadro clave: así caen siempre juntos, y una plataforma puede
    /// pasar de una a otra sin que se note.
    fn tune(&mut self) {
        let (Some(tx), Some((main, _)), true) = (&self.live, &self.direct, self.frames.is_multiple_of(self.fps as u64 * 2)) else { return };
        let x = &mut self.extras;
        x.on.retain(|(k, ..)| x.want.contains(k));
        for k in &x.want {
            let cfg = nvenc::Config { rate: Rate::Cbr(*k), ..*main };
            if cfg != *main && !x.refused.contains(k) && !x.on.iter().any(|(o, ..)| o == k) {
                x.on.push((*k, cfg, Sink::live(*k, self.frames, tx.clone())));
            }
        }
    }

    /// Los videos que quiere de la placa.
    fn sinks(&self) -> impl Iterator<Item = (nvenc::Config, &Arc<Sink>)> {
        self.direct.iter().map(|(c, s)| (*c, s)).chain(self.extras.on.iter().map(|(_, c, s)| (*c, s)))
    }

    fn roll(&mut self, times: u32) {
        self.rolling = true;
        self.frames += times as u64;
    }

    fn audio(&mut self, mix: &Mix) {
        if !self.rolling {
            return; // audio y video arrancan juntos
        }
        let lead = std::mem::take(&mut self.lead);
        for (t, tx) in &self.audio {
            if lead > 0 {
                let _ = tx.send(vec![0; lead]);
            }
            let _ = tx.send(mix[*t].iter().flat_map(|s| s.to_le_bytes()).collect());
        }
    }

    /// Lo que lleva grabado o transmitido, sin contar las pausas.
    pub fn time(&self) -> Duration {
        Duration::from_secs_f64(self.frames as f64 / self.fps as f64)
    }

    pub fn alive(&self) -> bool {
        matches!(self.child.lock().try_wait(), Ok(None))
    }

    /// Corta bien: ffmpeg termina de escribir y cierra el archivo. Sigue en otro hilo.
    fn finish(mut self) -> JoinHandle<()> {
        (self.video, self.direct, self.live, self.extras) = (None, None, None, Extras::default());
        self.audio.clear();
        std::thread::spawn(move || {
            let limit = Instant::now() + Duration::from_secs(15);
            while (self.alive() || self.sender.as_ref().is_some_and(|s| !s.is_finished())) && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(30));
            }
            let _ = self.child.lock().kill();
        })
    }
}

/// Un video codificado por la placa. Las salidas que lo quieren igual usan el mismo.
struct Coder {
    cfg: nvenc::Config,
    size: (u32, u32),
    /// Del lienzo vertical.
    up: bool,
    tx: SyncSender<(Arc<Nv12>, Vec<(Sinks, u32)>)>,
    /// Cuadros que todavía no pudo tomar, y para quién eran.
    owed: Vec<(Sinks, u32)>,
}

impl Coder {
    fn new(cfg: nvenc::Config, size: (u32, u32), up: bool) -> Coder {
        let (tx, rx) = sync_channel(cfg.fps as usize / 2 + 1);
        std::thread::spawn(move || encode(rx, cfg));
        Coder { cfg, size, up, tx, owed: vec![] }
    }

    fn video(&mut self, t: &Arc<Nv12>, times: u32, to: Vec<Arc<Sink>>) -> Result<(), TrySendError<()>> {
        let to = Arc::new(to);
        match self.owed.last_mut() {
            Some((last, n)) if nvenc::same(last, &to) => *n += times,
            _ => self.owed.push((to, times)),
        }
        self.tx.try_send((t.clone(), std::mem::take(&mut self.owed))).map_err(|e| match e {
            TrySendError::Full((_, owed)) => {
                self.owed = owed;
                TrySendError::Full(())
            }
            TrySendError::Disconnected(_) => TrySendError::Disconnected(()),
        })
    }
}

fn encode(rx: Receiver<(Arc<Nv12>, Vec<(Sinks, u32)>)>, cfg: nvenc::Config) {
    let mut last = Sinks::default();
    let run = || {
        let mut session = None;
        for (t, owed) in rx {
            for (to, times) in owed {
                last = to;
                let s = match &mut session {
                    Some(s) => s,
                    // si no abre, la próxima va por memoria
                    None => session.insert(nvenc::Session::open(&t, cfg).inspect_err(|_| {
                        if !last.iter().all(|s| s.extra) {
                            nvenc::HERE.store(false, Relaxed);
                        }
                    })?),
                };
                for _ in 0..times {
                    s.push(&t, &last)?;
                }
            }
        }
        session.map_or(Ok(()), |s| s.finish())
    };
    if let Err(e) = run() {
        crate::log(&e);
        last.iter().for_each(|s| s.fail(&e));
    }
}

fn write_video(mut pipe: ChildStdin, rx: Receiver<(Arc<Vec<u8>>, u32)>) {
    for (px, times) in rx {
        for _ in 0..times {
            if pipe.write_all(&px).is_err() {
                return;
            }
        }
    }
}

fn write_encoded(mut pipe: ChildStdin, rx: Receiver<Result<Vec<u8>, String>>, child: &Mutex<Child>, stats: &Mutex<Stats>) {
    for b in rx {
        match b {
            Ok(b) if pipe.write_all(&b).is_ok() => {}
            Ok(_) => return,
            Err(e) => {
                // sin video no sirve seguir: al cortarse, la interfaz lo vuelve a abrir
                stats.lock().error = e;
                let _ = child.lock().kill();
                return;
            }
        }
    }
}

fn write_audio(l: TcpListener, rx: Receiver<Vec<u8>>, child: &Mutex<Child>) {
    let _ = l.set_nonblocking(true);
    let mut conn = loop {
        match l.accept() {
            Ok((c, _)) => break c,
            Err(_) if !matches!(child.lock().try_wait(), Ok(None)) => return,
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let _ = conn.set_nonblocking(false);
    for b in rx {
        if conn.write_all(&b).is_err() {
            return;
        }
    }
}

/// La clave de transmisión va al final de la URL: que no quede en pantalla ni en el log.
pub fn hide_key(line: &str) -> String {
    line.split(' ')
        .map(|w| match w.find("rtmp").map(|i| (i, w.rfind('/').unwrap_or(0))) {
            Some((i, slash)) if slash > i + 8 => format!("{}/***", &w[..slash]),
            _ => w.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Fecha y hora local para nombres de archivo.
pub fn stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Une los últimos pedazos de la repetición. Espera a que cierre el que se está escribiendo, así entra lo que recién pasó.
pub fn save_replay(ring: &Path, seconds: u32, dir: &Path) -> Result<PathBuf, String> {
    let closed = || std::fs::read_to_string(ring.join("cerrados.txt")).unwrap_or_default();
    let (before, limit) = (closed(), Instant::now() + Duration::from_secs(6));
    while closed() == before && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(50));
    }
    let list = closed();
    let names: Vec<&str> = list.lines().filter_map(|l| l.rsplit(['/', '\\']).next()).filter(|l| !l.is_empty()).collect();
    if names.is_empty() {
        return Err("Todavía no hay nada para guardar.".into());
    }
    let keep = (seconds.div_ceil(2) as usize).min(names.len());
    let text: String = names[names.len() - keep..].iter().map(|n| format!("file '{n}'\n")).collect();
    let index = ring.join("unir.txt");
    std::fs::write(&index, text).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let out = dir.join(format!("Repetición {}.mp4", stamp()));
    let r = tool("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "concat", "-safe", "0", "-i"])
        .arg(&index)
        .args(["-c", "copy", "-bsf:a", "aac_adtstoasc", "-movflags", "+faststart"])
        .arg(&out)
        .output()
        .map_err(|e| e.to_string())?;
    if r.status.success() { Ok(out) } else { Err(String::from_utf8_lossy(&r.stderr).trim().to_string()) }
}

#[derive(Default)]
pub struct Outputs {
    pub stream: Option<Output>,
    /// La del lienzo vertical.
    pub vertical: Option<Output>,
    pub record: Option<Output>,
    pub replay: Option<Output>,
    pub paused: bool,
    /// La última repetición guardada.
    pub saved: Option<PathBuf>,
    coders: Vec<Coder>,
    closing: Vec<JoinHandle<()>>,
}

impl Outputs {
    pub fn any(&self) -> bool {
        self.all().into_iter().any(Option::is_some)
    }
    fn all(&self) -> [&Option<Output>; 4] {
        [&self.stream, &self.record, &self.replay, &self.vertical]
    }
    /// Las que llevan el lienzo vertical, o las otras.
    fn of(&self, up: bool) -> impl Iterator<Item = &Output> {
        let [a, b, c, v] = self.all();
        if up { [v, &None, &None] } else { [a, b, c] }.into_iter().flatten()
    }
    /// Cuadros que los codificadores no llegaron a tomar.
    pub fn skipped(&self) -> u64 {
        self.all().into_iter().flatten().map(|o| o.stats.lock().skipped).sum()
    }
    /// Si alguna quiere el video en la placa, y si alguna lo quiere por memoria.
    pub fn wants(&self, up: bool) -> (bool, bool) {
        let has = |direct| self.of(up).any(|o| o.direct.is_some() == direct);
        (has(true), has(false))
    }
    fn each(&mut self, up: bool) -> impl Iterator<Item = &mut Output> {
        let record = if self.paused { None } else { self.record.as_mut() };
        let flat = if up { [None, None, None] } else { [self.stream.as_mut(), record, self.replay.as_mut()] };
        flat.into_iter().flatten().chain(self.vertical.as_mut().filter(|_| up))
    }
    pub fn video(&mut self, f: &Frame, times: u32, up: bool) {
        let t = match f {
            Frame::Memory(px) => return self.each(up).for_each(|o| o.raw_video(px, times)),
            Frame::Gpu(t) => t,
        };
        let size = (t.w, t.h);
        let mut groups: Vec<(nvenc::Config, Vec<Arc<Sink>>)> = vec![];
        for o in self.each(up).filter(|o| o.size == size) {
            if o.direct.is_none() {
                continue;
            }
            o.tune();
            for (cfg, sink) in o.sinks() {
                match groups.iter_mut().find(|g| g.0 == cfg) {
                    Some(g) => g.1.push(sink.clone()),
                    None => groups.push((cfg, vec![sink.clone()])),
                }
            }
            o.roll(times);
        }
        for (cfg, to) in groups {
            let i = self.coders.iter().position(|c| (c.cfg, c.size, c.up) == (cfg, size, up)).unwrap_or_else(|| {
                self.coders.push(Coder::new(cfg, size, up));
                self.coders.len() - 1
            });
            match self.coders[i].video(t, times, to) {
                Ok(()) => {}
                Err(TrySendError::Full(())) => {
                    self.each(up).filter(|o| o.size == size && o.direct.as_ref().is_some_and(|d| d.0 == cfg)).for_each(|o| o.stats.lock().skipped += times as u64)
                }
                Err(TrySendError::Disconnected(())) => {
                    drop(self.coders.remove(i));
                    for o in self.each(up) {
                        let x = &mut o.extras;
                        let lost: Vec<u32> = x.on.extract_if(.., |e| e.1 == cfg).map(|e| e.0).collect();
                        if let (false, Some(tx)) = (lost.is_empty(), &o.live) {
                            crate::log(&format!("La placa no puede codificar otra calidad ({lost:?} kbps): la recomprime el núcleo."));
                            let _ = tx.send(Ok(Tag::new(18, 0, &[]).bytes(0))); // sin kbps: que no cuente más con esto
                        }
                        x.refused.extend(lost);
                    }
                }
            }
        }
        self.tidy();
    }
    /// En qué otras calidades hay que transmitir, en kbps.
    pub fn qualities(&mut self, up: bool, want: Vec<u32>) {
        let o = if up { &mut self.vertical } else { &mut self.stream };
        if let Some(x) = o.as_mut().map(|o| &mut o.extras).filter(|x| x.want != want) {
            (x.want, x.refused) = (want, vec![]);
        }
    }
    pub fn audio(&mut self, mix: &Mix) {
        self.each(false).for_each(|o| o.audio(mix));
        self.each(true).for_each(|o| o.audio(mix));
    }
    /// Un codificador que ya no usa nadie entrega lo que le queda y se cierra.
    fn tidy(&mut self) {
        let mut coders = std::mem::take(&mut self.coders);
        coders.retain(|c| self.of(c.up).any(|o| o.size == c.size && o.sinks().any(|s| s.0 == c.cfg)));
        self.coders = coders;
    }
    /// `o` ya tiene que estar afuera de acá.
    pub fn close(&mut self, o: Option<Output>) {
        self.tidy();
        self.closing.retain(|h| !h.is_finished());
        self.closing.extend(o.map(Output::finish));
    }
    /// Lo que se cortó ya terminó de escribirse.
    pub fn settled(&self) -> bool {
        self.closing.iter().all(JoinHandle::is_finished)
    }
    /// Al salir: corta todo. Hay que esperar lo que devuelve para que las grabaciones queden enteras.
    pub fn close_all(&mut self) -> Vec<JoinHandle<()>> {
        for o in [self.stream.take(), self.vertical.take(), self.record.take(), self.replay.take()] {
            self.close(o);
        }
        std::mem::take(&mut self.closing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_stream_keys() {
        assert_eq!(hide_key("Error opening output rtmp://live.twitch.tv/app/live_123_abc: I/O"), "Error opening output rtmp://live.twitch.tv/app/*** I/O");
        assert_eq!(hide_key("[flv @ 0x1] algo"), "[flv @ 0x1] algo");
    }

    /// Cada tanto un destello y un pitido juntos: tienen que seguir juntos en los dos archivos, con una pausa en el medio.
    #[test]
    fn recording_and_replay_share_one_video() {
        use crate::{audio::TRACKS, dsp::BLOCK};
        let g = crate::gpu::Gpu::new().unwrap();
        nvenc::HERE.store(g.nvidia(), Relaxed);
        if !nvenc::ready() {
            return eprintln!("sin NVIDIA: no se prueba");
        }
        let dir = data_dir().join("compartido");
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Settings { out_width: 320, out_height: 180, fps: 60, ..Default::default() };
        (s.record.dir, s.record.container, s.record.encoder, s.record.tracks) = (dir.clone(), Container::Mkv, Encoder::NvH264, 1);
        let pool: Vec<_> = (0..60).map(|_| Arc::new(g.nv12(320, 180).unwrap())).collect();
        let flash = |k: u64| k % 60 == 30;
        let mut o = Outputs { replay: Some(Output::replay(&s).unwrap()), ..Default::default() };
        let (mut heard, mut path, begin) = (0, PathBuf::new(), Instant::now());
        for k in 0..420u64 {
            match k {
                80 => {
                    o.record = Some(Output::record(&s).unwrap());
                    path = o.record.as_ref().unwrap().path.clone();
                }
                150 | 200 => o.paused = k == 150,
                290 => {
                    let old = o.record.take();
                    o.close(old);
                }
                _ => {}
            }
            let t = pool.iter().find(|t| Arc::strong_count(t) == 1).expect("no devuelve las texturas");
            unsafe {
                g.ctx.ClearRenderTargetView(&t.planes[0], &[if flash(k) { 0.9 } else { 0.1 }, 0., 0., 0.]);
                g.ctx.ClearRenderTargetView(&t.planes[1], &[0.5, 0.5, 0., 0.]);
            }
            o.video(&Frame::Gpu(t.clone()), 1, false);
            assert_eq!(o.coders.len(), 1, "un solo codificador para los dos");
            while heard < (k + 1) * 800 {
                let mut mix = Box::new([[0.; BLOCK]; TRACKS]);
                for (i, v) in mix[0].iter_mut().enumerate() {
                    let at = heard + i as u64 / 2;
                    *v = if flash(at / 800) { (at as f32 * 0.13).sin() * 0.8 } else { 0. };
                }
                o.audio(&mix);
                heard += BLOCK as u64 / 2;
            }
            std::thread::sleep((begin + Duration::from_micros(16_667 * k)).saturating_duration_since(Instant::now()));
        }
        assert_eq!(o.skipped(), 0);
        let ring = o.replay.as_ref().unwrap().path.clone();
        o.close_all().into_iter().for_each(|h| h.join().unwrap());
        let closed = ring.join("cerrados.txt");
        assert!(o.coders.is_empty());

        let check = |f: &Path, frames: usize, flashes: usize, joins: usize| {
            let run = |tool_: &str, args: &[&str]| tool(tool_).args(["-v", "error"]).arg("-i").arg(f).args(args).output().unwrap().stdout;
            let times = run("ffprobe", &["-select_streams", "v", "-show_entries", "packet=pts_time", "-of", "csv=p=0"]);
            let mut times: Vec<f64> = String::from_utf8(times).unwrap().lines().filter_map(|l| l.trim_end_matches(',').parse().ok()).collect();
            times.sort_by(f64::total_cmp);
            let luma: Vec<u8> = run("ffmpeg", &["-map", "0:v", "-fps_mode", "passthrough", "-vf", "scale=1:1", "-f", "rawvideo", "-pix_fmt", "gray", "-"]);
            assert_eq!(times.len(), luma.len(), "{f:?}");
            assert_eq!(luma.len(), frames, "{f:?}");
            let jumps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0] - 1. / 60.).filter(|d| d.abs() > 0.002).collect();
            // al pegar los pedazos de la repetición, ffmpeg deja un par de cuadros de aire
            assert!(jumps.len() <= joins && jumps.iter().all(|d| d.abs() < 0.05), "{f:?}: saltos {jumps:.3?}");
            let seen: Vec<f64> = times.iter().zip(&luma).filter(|(_, y)| **y > 120).map(|(t, _)| *t).collect();
            let sound = run("ffmpeg", &["-map", "0:a", "-ac", "1", "-af", "aresample=async=1:min_hard_comp=0.01:first_pts=0", "-ar", "48000", "-f", "f32le", "-"]);
            let loud = sound.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()).abs() > 0.3).enumerate().filter(|(_, l)| *l).map(|(i, _)| i as f64 / 48000.);
            let mut beeps: Vec<f64> = vec![];
            let mut last = -1.;
            for t in loud {
                if t - last > 0.1 {
                    beeps.push(t);
                }
                last = t;
            }
            println!("{f:?}: destellos {seen:.3?} pitidos {beeps:.3?}");
            assert_eq!((seen.len(), beeps.len()), (flashes, flashes), "{f:?}");
            assert!(seen.iter().zip(&beeps).all(|(a, b)| (a - b).abs() < 0.03), "{f:?}: {seen:.3?} {beeps:.3?}");
        };
        // de 80 a 150 y de 200 a 290, con destellos en 90, 210 y 270
        check(&path, 160, 3, 0);
        let names = std::fs::read_to_string(&closed).unwrap();
        let list: String = names.lines().map(|n| format!("file '{}'\n", n.rsplit(['/', '\\']).next().unwrap())).collect();
        std::fs::write(ring.join("todo.txt"), list).unwrap();
        let whole = dir.join("repeticion.mkv");
        let ok = tool("ffmpeg").args(["-y", "-v", "error", "-f", "concat", "-safe", "0", "-i"]).arg(ring.join("todo.txt")).args(["-c", "copy"]).arg(&whole).status().unwrap();
        assert!(ok.success());
        check(&whole, 420, 7, names.lines().count() - 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
