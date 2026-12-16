//! Salidas: transmisión, grabación y repetición. Cada una es un ffmpeg que recibe el video y sus pistas. Con NVIDIA el video
//! llega ya codificado y ffmpeg solo arma el archivo o el envío; si no, le llega crudo (NV12) y lo codifica él.
use crate::audio::Mix;
use crate::gpu::Nv12;
use crate::model::*;
use crate::nvenc::{self, Rate};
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
    video: Option<SyncSender<(Frame, u32)>>,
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
    /// El video lo codifica la placa, sin pasar por la memoria.
    direct: bool,
    fps: u32,
    frames: u64,
}

impl Output {
    fn start(s: &Settings, video: Video, tracks: &[usize], rest: Vec<String>, path: PathBuf) -> Result<Output, String> {
        let mut c = tool("ffmpeg");
        let size = format!("{}x{}", s.out_width, s.out_height);
        let direct = direct(video, s.fps);
        c.args(["-y", "-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-stats_period", "1", "-thread_queue_size", "64"]);
        if direct.is_some() {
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
        c.args(["-map", "0:v"]);
        for i in 0..tracks.len() {
            c.args(["-map", &format!("{}:a", i + 1)]);
        }
        c.args(if direct.is_some() { vec!["-c:v".into(), "copy".into()] } else { video_args(video, s.fps) }).args(&rest);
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
        let (vtx, vrx) = sync_channel(s.fps as usize / 2 + 1);
        let (killer, st) = (child.clone(), stats.clone());
        std::thread::spawn(move || {
            let Some(cfg) = direct else { return write_video(pipe, vrx) };
            if let Err(e) = encode_video(pipe, vrx, cfg) {
                crate::log(&e);
                // sin video no sirve seguir: al cortarse, la interfaz lo vuelve a abrir
                let _ = killer.lock().kill();
                st.lock().error = e;
            }
        });
        for (l, rx) in sockets {
            let child = child.clone();
            std::thread::spawn(move || write_audio(l, rx, &child));
        }
        let st = stats.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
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
        let (direct, size) = (direct.is_some(), (s.out_width, s.out_height));
        let lead = if direct { 0 } else { 3 * 48000 / s.fps as usize * 8 };
        Ok(Output { child, video: Some(vtx), audio, owed: 0, rolling: false, lead, started: Instant::now(), stats, path, size, direct, fps: s.fps, frames: 0 })
    }

    pub fn stream(s: &Settings, kit_port: u16) -> Result<Output, String> {
        let c = &s.stream;
        let url = if c.via_kit {
            format!("rtmp://127.0.0.1:{kit_port}/live/stream")
        } else if c.url.trim().is_empty() {
            return Err("Falta el servidor RTMP en Ajustes → Transmisión.".into());
        } else if c.key.trim().is_empty() {
            c.url.trim().to_string()
        } else {
            format!("{}/{}", c.url.trim().trim_end_matches('/'), c.key.trim())
        };
        // RTMP clásico es H.264: es lo que aceptan Rust Live y todas las plataformas
        let enc = if matches!(c.encoder, Encoder::NvHevc | Encoder::NvAv1) { Encoder::NvH264 } else { c.encoder };
        let mut rest = vec!["-c:a".into(), "aac".into(), "-b:a".into(), format!("{}k", c.audio_kbps)];
        rest.extend(["-flvflags", "no_duration_filesize", "-f", "flv", &url].map(String::from));
        let mut tracks = vec![c.track.clamp(1, 6) as usize - 1];
        if c.vod {
            tracks.push(c.vod_track.clamp(1, 6) as usize - 1);
        }
        Output::start(s, (enc, Rate::Cbr(c.kbps)), &tracks, rest, PathBuf::new())
    }

    pub fn record(s: &Settings) -> Result<Output, String> {
        let r = &s.record;
        std::fs::create_dir_all(&r.dir).map_err(|e| format!("No se pudo usar {}: {e}", r.dir.display()))?;
        let path = r.dir.join(format!("{}.{}", stamp(), r.container.label()));
        let flv = r.container == Container::Flv;
        let enc = if flv && matches!(r.encoder, Encoder::NvHevc | Encoder::NvAv1) { Encoder::NvH264 } else { r.encoder };
        let mut rest = vec!["-c:a".into(), "aac".into(), "-b:a".into(), format!("{}k", r.audio_kbps)];
        if matches!(r.container, Container::Mp4 | Container::Mov) {
            // fragmentado: se puede ver aunque se corte la luz en medio de la grabación
            rest.extend(["-movflags", "+frag_keyframe+empty_moov+default_base_moof"].map(String::from));
        }
        rest.push(path.to_string_lossy().into_owned());
        let mut tracks: Vec<usize> = (0..6).filter(|t| r.tracks >> t & 1 != 0).collect();
        if tracks.is_empty() || flv {
            tracks = vec![tracks.first().copied().unwrap_or(0)];
        }
        Output::start(s, (enc, Rate::Quality(r.quality)), &tracks, rest, path)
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
        Output::start(s, (enc, Rate::Quality(s.record.quality)), &[0], rest, dir)
    }

    /// `times`: cuántos cuadros dura en la salida (más de 1 si el motor se atrasó).
    fn video(&mut self, f: &Frame, times: u32) {
        // si cambió la resolución de salida, esta sigue con la suya hasta que se corte
        let (w, h) = self.size;
        let mine = match f {
            Frame::Memory(px) => !self.direct && px.len() == (w * h * 3 / 2) as usize,
            Frame::Gpu(t) => self.direct && (t.w, t.h) == (w, h),
        };
        if !mine {
            return;
        }
        self.rolling = true;
        self.owed += times;
        self.frames += times as u64;
        let Some(tx) = &self.video else { return };
        match tx.try_send((f.clone(), self.owed)) {
            Ok(()) => self.owed = 0,
            Err(TrySendError::Full(_)) => self.stats.lock().skipped += times as u64,
            Err(TrySendError::Disconnected(_)) => self.video = None,
        }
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
        self.video = None;
        self.audio.clear();
        std::thread::spawn(move || {
            let limit = Instant::now() + Duration::from_secs(15);
            while self.alive() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(30));
            }
            let _ = self.child.lock().kill();
        })
    }
}

fn write_video(mut pipe: ChildStdin, rx: Receiver<(Frame, u32)>) {
    for (f, times) in rx {
        let Frame::Memory(px) = f else { continue };
        for _ in 0..times {
            if pipe.write_all(&px).is_err() {
                return;
            }
        }
    }
}

fn encode_video(mut pipe: ChildStdin, rx: Receiver<(Frame, u32)>, cfg: nvenc::Config) -> Result<(), String> {
    let mut session = None;
    for (f, times) in rx {
        let Frame::Gpu(t) = f else { continue };
        let s = match &mut session {
            Some(s) => s,
            // si no abre, la próxima va por memoria
            None => session.insert(nvenc::Session::open(&t, cfg).inspect_err(|_| nvenc::HERE.store(false, Relaxed))?),
        };
        for _ in 0..times {
            s.push(&t, &mut pipe)?;
        }
    }
    session.map_or(Ok(()), |s| s.finish(&mut pipe))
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
    pub record: Option<Output>,
    pub replay: Option<Output>,
    pub paused: bool,
    /// La última repetición guardada.
    pub saved: Option<PathBuf>,
    closing: Vec<JoinHandle<()>>,
}

impl Outputs {
    pub fn any(&self) -> bool {
        self.stream.is_some() || self.record.is_some() || self.replay.is_some()
    }
    /// Si alguna quiere el video en la placa, y si alguna lo quiere por memoria.
    pub fn wants(&self) -> (bool, bool) {
        let all = [&self.stream, &self.record, &self.replay];
        let has = |direct| all.iter().any(|o| o.as_ref().is_some_and(|o| o.direct == direct));
        (has(true), has(false))
    }
    fn each(&mut self) -> impl Iterator<Item = &mut Output> {
        let record = if self.paused { None } else { self.record.as_mut() };
        self.stream.as_mut().into_iter().chain(record).chain(self.replay.as_mut())
    }
    pub fn video(&mut self, f: &Frame, times: u32) {
        self.each().for_each(|o| o.video(f, times));
    }
    pub fn audio(&mut self, mix: &Mix) {
        self.each().for_each(|o| o.audio(mix));
    }
    pub fn close(&mut self, o: Option<Output>) {
        self.closing.retain(|h| !h.is_finished());
        self.closing.extend(o.map(Output::finish));
    }
    /// Lo que se cortó ya terminó de escribirse.
    pub fn settled(&self) -> bool {
        self.closing.iter().all(JoinHandle::is_finished)
    }
    /// Al salir: corta todo. Hay que esperar lo que devuelve para que las grabaciones queden enteras.
    pub fn close_all(&mut self) -> Vec<JoinHandle<()>> {
        for o in [self.stream.take(), self.record.take(), self.replay.take()] {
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
}
