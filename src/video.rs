//! Cámaras, videos y URLs: un ffmpeg decodifica y acá se reciben los cuadros y el audio.
use crate::audio::Feed;
use crate::gpu::{BGRA, Gpu, RGBA, Tex};
use crate::output::tool;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::os::windows::io::FromRawHandle;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS};
use windows::core::HSTRING;

#[derive(Default)]
struct Inbox {
    /// Ancho y alto: se saben cuando ffmpeg abre la entrada.
    size: Option<(u32, u32)>,
    fps: f64,
    /// Cada cuadro con su número: el 0 es el del arranque.
    frames: VecDeque<(u64, Vec<u8>)>,
}

/// El audio de un archivo espera acá a que el reloj del video llegue a su instante: decodificar video tarda más.
#[derive(Default)]
struct Gate {
    waiting: VecDeque<f32>,
    sent: usize,
    /// Muestras que ya se pueden soltar; nada: todas (no hay video).
    until: Option<usize>,
}

impl Gate {
    fn release(&mut self, feed: &Feed) {
        let n = self.until.map_or(usize::MAX, |u| u.saturating_sub(self.sent)).min(self.waiting.len());
        if n > 0 {
            self.sent += n;
            feed.push(&self.waiting.drain(..n).collect::<Vec<_>>());
        }
    }
}

pub struct Video {
    child: Child,
    inbox: Arc<Mutex<Inbox>>,
    alpha: bool,
    pub feed: Arc<Feed>,
    /// Terminó o falló.
    pub done: Arc<AtomicBool>,
    planes: Option<(Tex, Tex)>,
    pub tex: Option<Tex>,
    gate: Arc<Mutex<Gate>>,
    /// Cuándo fue el cuadro 0. Las cámaras no tienen: se muestra lo último que llegó.
    origin: Option<Instant>,
    polled: Instant,
    paced: bool,
}

pub struct Info {
    video: bool,
    audio: bool,
    alpha: bool,
    mono: bool,
    codec: String,
    /// Una cámara que ya entrega lo que se necesita: se pasa tal cual, que gasta un tercio.
    raw: bool,
}

/// Qué trae un archivo o una URL. Lo dice ffmpeg al abrirlo: ffprobe, en algunas PC, tarda más de un segundo solo en arrancar.
fn probe(path: &str) -> Info {
    let out = tool("ffmpeg").args(["-hide_banner", "-i", path]).output();
    info_in(&out.map(|o| String::from_utf8_lossy(&o.stderr).into_owned()).unwrap_or_default())
}

fn info_in(text: &str) -> Info {
    // «  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709), 1920x1080, 60 fps», y abajo sus etiquetas
    let mut streams: Vec<(&str, Vec<String>, bool)> = vec![];
    for l in text.lines().map(str::trim) {
        if l.starts_with("Stream #") {
            let mut parts = l.splitn(3, ": ").skip(1);
            let (kind, rest) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let mut depth = 0;
            let bare: String = rest
                .chars()
                .filter(|c| {
                    depth += (*c == '(') as i32;
                    let keep = depth == 0;
                    depth -= (*c == ')') as i32;
                    keep
                })
                .collect();
            streams.push((kind, bare.split(',').map(|s| s.trim().to_string()).collect(), false));
        } else if let (Some(s), Some((k, v))) = (streams.last_mut(), l.split_once(':')) {
            s.2 |= k.trim().eq_ignore_ascii_case("alpha_mode") && v.trim() == "1";
        }
    }
    let first = |kind| streams.iter().find(|s| s.0 == kind);
    let (video, audio) = (first("Video"), first("Audio"));
    let field = |n: usize| video.and_then(|v| v.1.get(n)).map_or("", String::as_str);
    let fmt = field(1);
    Info {
        video: video.is_some(),
        audio: audio.is_some(),
        alpha: video.is_some_and(|v| v.2) || ["yuva", "rgba", "bgra", "argb", "abgr", "gbrap", "ya8", "ya16", "pal8"].iter().any(|a| fmt.starts_with(a)),
        mono: audio.is_some_and(|a| a.1.iter().any(|f| f == "mono" || f == "1 channels")),
        codec: field(0).into(),
        raw: false,
    }
}

impl Video {
    /// Pregunta qué resoluciones hay, y eso tarda: se llama desde un hilo aparte.
    pub fn camera(device: &str, mode: (u32, u32, u32), deinterlace: bool) -> Result<Video, String> {
        let lines = camera_lines(device);
        let (w, h, fps) = if mode.0 > 0 { mode } else { best_mode(&modes_in(&lines)) };
        let raw = !deinterlace && gives_raw(&lines, (w, h, fps));
        let mut input: Vec<String> = ["-f", "dshow", "-rtbufsize", "256M", "-fflags", "nobuffer"].map(String::from).into();
        if w > 0 && h > 0 {
            input.extend(["-video_size".into(), format!("{w}x{h}")]);
        }
        if fps > 0 {
            input.extend(["-framerate".into(), fps.to_string()]);
        }
        if raw {
            input.extend(["-pixel_format", "yuyv422"].map(String::from));
        }
        input.extend(["-i".into(), format!("video={device}")]);
        Video::start(input, Info { video: true, audio: false, alpha: false, mono: false, codec: String::new(), raw }, deinterlace, 1., false)
    }

    /// Bloquea mientras averigua qué trae el archivo: se llama desde un hilo aparte.
    pub fn file(path: &str, looped: bool, deinterlace: bool, hw: bool, speed: f32) -> Result<Video, String> {
        let info = probe(path);
        if !info.video && !info.audio {
            return Err(format!("No se pudo abrir {}", crate::output::hide_key(path)));
        }
        let speed = if speed > 0. { speed.clamp(0.5, 2.) } else { 1. };
        let mut input: Vec<String> = vec![];
        let live = ["rtmp", "rtsp", "srt:", "udp:", "rtp:"].iter().any(|s| path.starts_with(s));
        if !live {
            input.extend(["-readrate".into(), speed.to_string()]);
        }
        if looped && !live {
            input.extend(["-stream_loop", "-1"].map(String::from));
        }
        if hw && !info.alpha {
            input.extend(["-hwaccel", "auto"].map(String::from));
        }
        if info.alpha && matches!(info.codec.as_str(), "vp8" | "vp9") {
            // el decodificador de fábrica de ffmpeg ignora la transparencia de los webm
            input.extend(["-c:v".into(), if info.codec == "vp8" { "libvpx".into() } else { "libvpx-vp9".into() }]);
        }
        input.extend(["-i".into(), path.into()]);
        Video::start(input, info, deinterlace, speed, true)
    }

    fn start(input: Vec<String>, info: Info, deinterlace: bool, speed: f32, paced: bool) -> Result<Video, String> {
        let mut c = tool("ffmpeg");
        c.args(["-hide_banner", "-nostats", "-loglevel", "info"]).args(&input);
        // el driver de algunas cámaras (Insta360) escribe su registro en la salida de ffmpeg, y ahí corría la imagen: van por otro lado
        let own = if paced { None } else { Some(named_pipe().map_err(|e| e.to_string())?) };
        if info.video {
            let mut vf = if deinterlace { "bwdif,".to_string() } else { String::new() };
            if speed != 1. {
                vf += &format!("setpts=PTS/{speed},");
            }
            // NV12 necesita lados pares, y siempre BT.709 limitado, así el sombreador es uno solo
            // las cámaras van en YUYV, casi siempre como llegan: pasarlas a NV12 acá gasta cinco veces más procesador
            vf += if !paced {
                "scale=trunc(iw/2)*2:ih:out_color_matrix=bt601:out_range=tv,format=yuyv422"
            } else if info.alpha {
                "format=bgra"
            } else { "scale=trunc(iw/2)*2:trunc(ih/2)*2:out_color_matrix=bt709:out_range=tv,format=nv12"
            };
            c.args(["-map", "0:v:0"]);
            if info.raw { c.args(["-c:v", "copy"]) } else { c.args(["-vf", &vf]) };
            // con cuadros parejos, el número de cada uno dice su instante
            c.args(if paced { &["-fps_mode", "cfr", "-fpsmax", "120"][..] } else { &["-fps_mode", "passthrough"] });
            // con -y no pregunta si ya existe, que sería abrirlo y cerrarlo
            c.args(["-f", "rawvideo", "-y", own.as_ref().map_or("pipe:1", |o| &o.1)]);
        }
        let feed = Arc::new(Feed::default());
        let done = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(Mutex::new(Gate { until: info.video.then_some(0), ..Default::default() }));
        if info.audio {
            let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let port = l.local_addr().map_err(|e| e.to_string())?.port();
            // con silencio en los huecos (al repetir, o si arranca tarde), cada muestra queda en su instante
            // (atempo, aun en 1, corre el audio 20 ms: solo si hace falta)
            let tempo = if speed != 1. { format!("atempo={speed},") } else { String::new() };
            // ffmpeg le baja 3 dB al mono cuando lo pasa a estéreo; OBS lo deja igual en los dos lados
            let both = if info.mono { "pan=stereo|c0=c0|c1=c0," } else { "" };
            c.args(["-af", &format!("{tempo}{both}aresample=async=1:min_hard_comp=0.01:first_pts=0")]);
            c.args(["-map", "0:a:0", "-f", "f32le", "-ar", "48000", "-ac", "2", &format!("tcp://127.0.0.1:{port}")]);
            let (f, d, gate) = (feed.clone(), done.clone(), gate.clone());
            std::thread::spawn(move || {
                let _ = l.set_nonblocking(true);
                let conn = loop {
                    match l.accept() {
                        Ok((c, _)) => break c,
                        Err(_) if d.load(Relaxed) => return,
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                };
                let _ = conn.set_nonblocking(false);
                let (mut r, mut buf) = (BufReader::new(conn), [0u8; 1920]);
                let mut samples = [0f32; 480];
                while r.read_exact(&mut buf).is_ok() {
                    samples.iter_mut().zip(buf.chunks_exact(4)).for_each(|(s, b)| *s = f32::from_le_bytes(b.try_into().unwrap()));
                    let mut g = gate.lock();
                    g.waiting.extend(&samples);
                    g.release(&f);
                }
            });
        }
        let mut child = c.stdout(if paced { Stdio::piped() } else { Stdio::null() }).stderr(Stdio::piped()).spawn().map_err(|e| format!("No se pudo abrir ffmpeg: {e}"))?;
        let (out, err) = (child.stdout.take(), child.stderr.take().unwrap());
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let (known, size) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut output = false;
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                output |= line.starts_with("Output #0");
                if output && line.contains("Video: rawvideo") {
                    let _ = known.send(size_in(&line).zip(fps_in(&line)));
                }
                let low = line.to_lowercase();
                if ["error", "could not", "invalid", "no such"].iter().any(|e| low.contains(e)) {
                    crate::log(&format!("ffmpeg: {}", crate::output::hide_key(&line)));
                }
            }
        });
        let (box_, d, alpha) = (inbox.clone(), done.clone(), info.alpha);
        std::thread::spawn(move || {
            if let Ok(Some(((w, h), fps))) = size.recv() {
                (box_.lock().size, box_.lock().fps) = (Some((w, h)), fps);
                // ffmpeg abre el suyo antes de decir el tamaño
                let mut out: Box<dyn Read> = match (own, out) {
                    (Some((pipe, _)), _) => Box::new(pipe),
                    (_, Some(o)) => Box::new(o),
                    _ => return d.store(true, Relaxed),
                };
                let bytes = (w * h) as usize * if alpha { 8 } else if paced { 3 } else { 4 } / 2;
                let room = if paced { (200_000_000 / bytes).clamp(4, 30) } else { 3 };
                for n in 0.. {
                    let mut px = vec![0u8; bytes];
                    if out.read_exact(&mut px).is_err() {
                        break;
                    }
                    // lleno: el de un archivo espera, y ffmpeg con él; de una cámara se descarta el más viejo
                    while paced && box_.lock().frames.len() >= room && !d.load(Relaxed) {
                        std::thread::sleep(Duration::from_millis(3));
                    }
                    let mut b = box_.lock();
                    b.frames.push_back((n, px));
                    if b.frames.len() > room {
                        b.frames.pop_front();
                    }
                }
            } else if let Some(mut out) = out {
                let _ = std::io::copy(&mut out, &mut std::io::sink()); // solo audio: termina cuando cierra ffmpeg
            }
            d.store(true, Relaxed);
        });
        Ok(Video { child, inbox, alpha, feed, done, planes: None, tex: None, gate, origin: None, polled: Instant::now(), paced })
    }

    /// El cuadro que toca según el reloj, y suelta el audio hasta ese instante.
    fn due(&mut self, b: &mut Inbox) -> Option<Vec<u8>> {
        let now = Instant::now();
        if let Some((n, _)) = b.frames.front() {
            let at = Duration::from_secs_f64(*n as f64 / b.fps);
            let origin = self.origin.get_or_insert(now);
            // llegó muy tarde (disco o red lentos): el reloj se corre, para el video y para el audio
            if now > *origin + at + Duration::from_millis(100) {
                *origin = now - at;
            }
        }
        let t = (now - self.origin?).as_secs_f64();
        let mut out = None;
        while b.frames.front().is_some_and(|(n, _)| *n as f64 <= t * b.fps) {
            out = b.frames.pop_front().map(|f| f.1);
        }
        let mut g = self.gate.lock();
        let over = self.done.load(Relaxed) && b.frames.is_empty();
        // con la anticipación justa: el colchón del mezclador y lo que tarda el motor en volver a pasar por acá
        let ahead = 0.02 + 1.5 * (now - std::mem::replace(&mut self.polled, now)).as_secs_f64().min(0.05);
        g.until = (!over).then_some(((t + ahead) * 48000.) as usize * 2);
        g.release(&self.feed);
        out
    }

    /// Sube el próximo cuadro. Devuelve si hubo uno.
    pub fn poll(&mut self, gpu: &Gpu) -> windows::core::Result<bool> {
        let (frame, size) = {
            let inbox = self.inbox.clone();
            let mut b = inbox.lock();
            (if self.paced { self.due(&mut b) } else { b.frames.drain(..).last().map(|f| f.1) }, b.size)
        };
        let (Some(f), Some((w, h))) = (frame, size) else { return Ok(false) };
        if self.tex.is_none() {
            self.tex = Some(gpu.texture(w, h, RGBA, None)?);
            self.planes = Some(if !self.paced {
                let t = gpu.texture(w / 2, h, RGBA, None)?;
                (t.clone(), t)
            } else if self.alpha {
                let t = gpu.texture(w, h, BGRA, None)?;
                (t.clone(), t)
            } else {
                (gpu.texture(w, h, DXGI_FORMAT_R8_UNORM, None)?, gpu.texture(w / 2, h / 2, DXGI_FORMAT_R8G8_UNORM, None)?)
            });
        }
        let (tex, (a, b)) = (self.tex.as_ref().unwrap(), self.planes.as_ref().unwrap());
        if !self.paced {
            gpu.upload(a, &f, w * 2);
            gpu.draw(tex, "ps_yuyv", &[Some(a.srv.clone())], &[], &crate::gpu::FULL, None);
        } else if self.alpha {
            gpu.upload(a, &f, w * 4);
            gpu.draw(tex, "ps_premul", &[Some(a.srv.clone())], &[], &crate::gpu::FULL, None);
        } else {
            gpu.upload(a, &f, w);
            gpu.upload(b, &f[(w * h) as usize..], w);
            gpu.draw(tex, "ps_nv12", &[Some(a.srv.clone()), Some(b.srv.clone())], &[[0.; 4]], &crate::gpu::FULL, None);
        }
        Ok(true)
    }

    /// No queda nada por mostrar.
    pub fn finished(&self) -> bool {
        self.done.load(Relaxed) && self.inbox.lock().frames.is_empty()
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.done.store(true, Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// El primer "1920x1080" de una línea de ffmpeg.
fn size_in(line: &str) -> Option<(u32, u32)> {
    line.split([' ', ',']).find_map(|w| {
        let (a, b) = w.split_once('x')?;
        Some((a.parse().ok().filter(|v| *v > 1)?, b.parse().ok().filter(|v| *v > 1)?))
    })
}

fn dshow(args: &[&str]) -> Vec<String> {
    let out = tool("ffmpeg").args(["-hide_banner", "-f", "dshow"]).args(args).stdout(Stdio::null()).output();
    out.map(|o| String::from_utf8_lossy(&o.stderr).lines().map(String::from).collect()).unwrap_or_default()
}

fn fps_in(line: &str) -> Option<f64> {
    line.split(", ").find_map(|w| w.trim().strip_suffix(" fps")?.parse().ok()).filter(|f| *f > 0.)
}

pub fn cameras() -> Vec<String> {
    let lines = dshow(&["-list_devices", "true", "-i", "dummy"]);
    lines.iter().filter(|l| l.ends_with("(video)")).filter_map(|l| l.split('"').nth(1).map(String::from)).collect()
}

fn camera_lines(device: &str) -> Vec<String> {
    dshow(&["-list_options", "true", "-i", &format!("video={device}")])
}

/// Resoluciones de una cámara: ancho, alto y los cuadros por segundo máximos.
pub fn camera_modes(device: &str) -> Vec<(u32, u32, u32)> {
    modes_in(&camera_lines(device))
}

fn modes_in(lines: &[String]) -> Vec<(u32, u32, u32)> {
    let mut modes: Vec<(u32, u32, u32)> = lines.iter().filter_map(|l| mode_in(l)).collect();
    modes.sort_by(|a, b| b.cmp(a));
    modes.dedup_by_key(|m| (m.0, m.1));
    modes
}

/// Si en esa resolución entrega YUYV sin comprimir. Con otro rango o matriz de color lo aclara entre paréntesis: hay que convertirlo.
fn gives_raw(lines: &[String], mode: (u32, u32, u32)) -> bool {
    lines.iter().any(|l| l.contains("pixel_format=yuyv422 ") && !l.contains('(') && mode_in(l).is_some_and(|m| m == mode || mode.2 == 0 && (m.0, m.1) == (mode.0, mode.1)))
}

/// Un caño propio para que ffmpeg escriba, y su nombre. Es bastante más barato que pasar los cuadros por la red.
fn named_pipe() -> windows::core::Result<(File, String)> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let name = format!(r"\\.\pipe\rust-live-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
    // de a un cliente, y solo de esta PC
    let h = unsafe { CreateNamedPipeW(&HSTRING::from(&name), PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_REJECT_REMOTE_CLIENTS, 1, 0, 1 << 22, 0, None) };
    if h.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    Ok((unsafe { File::from_raw_handle(h.0) }, name))
}

/// La mejor hasta 1080p: en 4K muchas cámaras no llegan a sus cuadros por segundo. Ceros: que decida la cámara.
fn best_mode(modes: &[(u32, u32, u32)]) -> (u32, u32, u32) {
    modes.iter().copied().filter(|&(w, h, fps)| w >= h && h <= 1080 && fps >= 24).max_by_key(|&(w, h, fps)| (w * h, fps)).unwrap_or_default()
}

fn mode_in(line: &str) -> Option<(u32, u32, u32)> {
    let max = line.split("max s=").nth(1)?;
    let (size, fps) = max.split_once(" fps=")?;
    let (w, h) = size.split_once('x')?;
    let fps = fps.split_whitespace().next()?.parse::<f32>().ok()?;
    Some((w.parse().ok()?, h.parse().ok()?, fps.round() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_a_file_brings() {
        let dir = crate::model::data_dir().join("formatos");
        std::fs::create_dir_all(&dir).unwrap();
        // (archivo, cómo se hace, códec, audio, transparencia, mono)
        let files: [(&str, &str, &str, bool, bool, bool); 8] = [
            ("a.mp4", "-c:v libx264 -pix_fmt yuv420p -c:a aac -ac 2", "h264", true, false, false),
            ("b.mov", "-c:v prores_ks -pix_fmt yuva444p10le -an", "prores", false, true, false),
            ("c.webm", "-c:v libvpx-vp9 -pix_fmt yuva420p -c:a libopus -ac 1", "vp9", true, true, true),
            ("d.webm", "-c:v libvpx -pix_fmt yuva420p -auto-alt-ref 0 -an", "vp8", false, true, false),
            ("e.webm", "-c:v libvpx-vp9 -pix_fmt yuv420p -c:a libopus -ac 2", "vp9", true, false, false),
            ("f.gif", "-an", "gif", false, true, false),
            ("g.mov", "-c:v qtrle -pix_fmt argb -c:a pcm_s16le -ac 1", "qtrle", true, true, true),
            ("h.mp3", "-vn -ac 1", "", true, false, true),
        ];
        for (name, how, codec, audio, alpha, mono) in files {
            let path = dir.join(name);
            let made = tool("ffmpeg")
                .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc=s=64x64:d=0.3", "-f", "lavfi", "-i", "sine=d=0.3"])
                .args(["-metadata", "title=Stream #0:0: Video: h264, rgba"])
                .args(how.split(' '))
                .arg(&path)
                .status()
                .unwrap();
            assert!(made.success(), "{name}");
            let i = probe(&path.to_string_lossy());
            assert_eq!((i.video, i.codec.as_str(), i.audio, i.alpha, i.mono), (!codec.is_empty(), codec, audio, alpha, mono), "{name}");
        }
        let none = probe(&dir.join("no está.mp4").to_string_lossy());
        assert!(!none.video && !none.audio);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn automatic_camera_mode_stays_smooth() {
        assert_eq!(best_mode(&[(3840, 2160, 30), (1920, 1440, 30), (1920, 1080, 30), (1280, 720, 60), (1080, 1920, 30)]), (1920, 1080, 30));
        assert_eq!(best_mode(&[(1920, 1080, 5), (1280, 720, 30)]), (1280, 720, 30));
        assert_eq!(best_mode(&[]), (0, 0, 0));
    }

    #[test]
    fn audio_waits_for_its_frame() {
        let (feed, mut g) = (Feed::default(), Gate { until: Some(0), ..Default::default() });
        g.waiting.extend([0.; 1000]);
        g.release(&feed);
        assert_eq!((g.sent, g.waiting.len()), (0, 1000));
        g.until = Some(400);
        g.release(&feed);
        assert_eq!((g.sent, g.waiting.len()), (400, 600));
        g.until = None;
        g.release(&feed);
        assert_eq!(g.sent, 1000);
    }

    #[test]
    fn reads_ffmpeg_lines() {
        let l = "  Stream #0:0: Video: rawvideo (NV12 / 0x3231564E), nv12(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], q=2-31, 60 fps";
        assert_eq!((size_in(l), fps_in(l)), (Some((1920, 1080)), Some(60.)));
        assert_eq!(mode_in("[dshow @ 0] vcodec=mjpeg  min s=1280x720 fps=5 max s=1280x720 fps=60.0002"), Some((1280, 720, 60)));
        assert_eq!(mode_in("[dshow @ 0] DirectShow video device options"), None);
        let lines = [
            "[dshow @ 0]   pixel_format=yuyv422  min s=1920x1080 fps=5 max s=1920x1080 fps=5",
            "[dshow @ 0]   vcodec=mjpeg  min s=1920x1080 fps=30 max s=1920x1080 fps=30",
            "[dshow @ 0]   pixel_format=yuyv422  min s=1280x720 fps=30 max s=1280x720 fps=30 (pc, bt709/bt709/unknown, center)",
        ].map(String::from);
        assert!(gives_raw(&lines, (1920, 1080, 5)) && !gives_raw(&lines, (1920, 1080, 30)) && !gives_raw(&lines, (1280, 720, 30)));
    }

    #[test]
    fn ffmpeg_writes_to_our_pipe() {
        let (mut pipe, name) = named_pipe().unwrap();
        let mut c = tool("ffmpeg").args(["-loglevel", "error", "-f", "lavfi", "-i", "color=red:s=64x32:r=10:d=1", "-f", "rawvideo", "-pix_fmt", "yuyv422", "-y", &name]).spawn().unwrap();
        c.wait().unwrap(); // entra todo en el caño: lo que escribió se lee igual, aunque ya se haya ido
        let mut all = vec![];
        let _ = pipe.read_to_end(&mut all);
        assert_eq!(all.len(), 64 * 32 * 2 * 10);
    }
}
