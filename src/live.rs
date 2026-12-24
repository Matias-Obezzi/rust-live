//! La salida en vivo del estudio: junta el video que codificó la placa, en las calidades que hagan falta, con el audio que comprime
//! ffmpeg, y los manda en orden al núcleo o directo a un servidor.
use crate::kit::flv::{self, Part, Reader, Tag};
use crate::kit::rtmp::{Rtmp, encode};
use crate::model::Settings;
use crate::output::Stats;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::process::Child;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};

pub enum To {
    /// El núcleo, en este puerto.
    Kit(u16),
    Server(String),
}

/// ms que se espera a una pista que se atrasa antes de seguir sin ella.
const PATIENCE: i64 = 1000;

struct Line {
    /// Calidad, tipo y pista.
    id: (u32, u8, u8),
    q: VecDeque<Tag>,
    /// -1: todavía no llegó nada.
    last: i64,
    /// Una calidad que ya no se manda.
    over: bool,
}

/// Ordena por tiempo lo que llega por separado. A igual tiempo, primero el video principal: es el que manda los cortes.
pub struct Weave {
    lines: Vec<Line>,
    newest: i64,
}

impl Weave {
    fn new(audios: u8) -> Weave {
        // se sabe de antemano qué viene: el video no sale solo mientras el audio arranca
        let ids = std::iter::once((0, 9, 0)).chain((0..audios).map(|n| (0, 8, n)));
        Weave { lines: ids.map(|id| Line { id, q: VecDeque::new(), last: -1, over: false }).collect(), newest: 0 }
    }

    fn push(&mut self, t: Tag) {
        let (typ, n, _, kbps) = t.track();
        let id = (kbps, typ, n);
        self.newest = self.newest.max(t.ts);
        let i = self.lines.iter().position(|l| l.id == id).unwrap_or_else(|| {
            self.lines.push(Line { id, q: VecDeque::new(), last: 0, over: false });
            self.lines.len() - 1
        });
        if t.part == Part::Skip && typ == 9 {
            return self.lines[i].over = true;
        }
        self.lines[i].over = false;
        self.lines[i].last = t.ts;
        self.lines[i].q.push_back(t);
    }

    /// Lo próximo que ya se sabe que va. `end`: no llega más nada.
    fn pop(&mut self, end: bool) -> Option<Tag> {
        let old = self.newest - PATIENCE;
        self.lines.retain(|l| !l.q.is_empty() || l.id.0 == 0 || !l.over && l.last >= old);
        let i = (0..self.lines.len()).filter(|i| !self.lines[*i].q.is_empty()).min_by_key(|i| (self.lines[*i].q[0].ts, self.lines[*i].id.0))?;
        let ts = self.lines[i].q[0].ts;
        // de una pista que ya pasó ese momento no puede llegar nada anterior. Abrir ffmpeg tarda: al principio se espera más
        let due = |l: &Line| l.q.is_empty() && l.last < ts && (l.last >= old || l.last < 0 && self.newest < 4 * PATIENCE);
        if !end && self.lines.iter().any(due) {
            return None;
        }
        self.lines[i].q.pop_front()
    }
}

enum Wire {
    Kit(TcpStream),
    Server(Box<Rtmp>),
}

impl Wire {
    fn open(to: &To) -> Result<Wire, String> {
        Ok(match to {
            To::Kit(port) => {
                let mut c = TcpStream::connect(("127.0.0.1", *port)).map_err(|e| format!("no se pudo conectar con el núcleo: {e}"))?;
                let _ = c.set_nodelay(true);
                c.write_all(flv::HEADER).map_err(|e| e.to_string())?;
                Wire::Kit(c)
            }
            To::Server(url) => Wire::Server(Box::new(Rtmp::publish(url).map_err(|f| f.text().to_string())?)),
        })
    }
    fn send(&mut self, tags: &[Tag]) -> Result<(), String> {
        match self {
            Wire::Kit(c) => c.write_all(&tags.iter().flat_map(|t| t.bytes(t.ts)).collect::<Vec<_>>()).map_err(|e| e.to_string()),
            Wire::Server(r) => r.send(tags).map(|_| ()).map_err(|f| f.text().to_string()),
        }
    }
}

/// Las medidas del video, que las plataformas leen al empezar. `extras`: el estudio puede sumar calidades; el núcleo lo sabe porque
/// ahí van los kbps de la principal.
pub fn about(s: &Settings, extras: bool) -> Tag {
    let mut b = vec![];
    encode(&mut b, &json!("onMetaData"));
    encode(&mut b, &json!({
        "duration": 0, "width": s.out_width, "height": s.out_height, "framerate": s.fps, "videocodecid": 7, "videodatarate": s.stream.kbps,
        "audiocodecid": 10, "audiodatarate": s.stream.audio_kbps, "audiosamplerate": 48000, "audiosamplesize": 16, "stereo": true, "encoder": "Rust Live"
    }));
    Tag::new(18, 0, &b).of(if extras { s.stream.kbps } else { 0 })
}

/// Los pedazos de FLV que llegan por `rx`, hasta que no quede quién los mande. Si se corta, cierra ffmpeg: la interfaz lo ve y reintenta.
pub fn run(rx: Receiver<Result<Vec<u8>, String>>, to: To, about: Tag, audios: u8, child: &Mutex<Child>, stats: &Mutex<Stats>) {
    let r = (|| {
        let mut wire = Wire::open(&to)?;
        wire.send(&[about])?;
        let (mut weave, mut since, mut before) = (Weave::new(audios), Instant::now(), 0);
        let mut send = |weave: &mut Weave, end| -> Result<(), String> {
            let tags: Vec<Tag> = std::iter::from_fn(|| weave.pop(end)).collect();
            if tags.is_empty() {
                return Ok(());
            }
            let mut s = stats.lock();
            s.bytes += tags.iter().filter(|t| t.part != Part::Alt).map(|t| t.size() as u64).sum::<u64>();
            if since.elapsed() >= Duration::from_secs(1) {
                s.kbps = ((s.bytes - before) as f64 * 8. / 1000. / since.elapsed().as_secs_f64()) as u32;
                (since, before) = (Instant::now(), s.bytes);
            }
            drop(s);
            wire.send(&tags)
        };
        for b in rx {
            Reader::bare(&b?[..]).for_each(|t| weave.push(t));
            send(&mut weave, false)?;
        }
        send(&mut weave, true)?;
        if let Wire::Server(r) = wire {
            r.close();
        }
        Ok::<_, String>(())
    })();
    if let Err(e) = r {
        crate::log(&format!("Transmisión: {e}"));
        stats.lock().error = e;
        let _ = child.lock().kill();
    }
}

/// Lo que sale de ffmpeg: el audio, y también el video si lo codifica él. `shift`: ms que se corre.
pub fn from_ffmpeg(out: impl Read, tx: SyncSender<Result<Vec<u8>, String>>, shift: i64) {
    // las medidas ya las mandó el estudio
    for t in Reader::new(BufReader::new(out)).into_iter().flatten().filter(|t| t.typ != 18 && t.part != Part::Skip) {
        if tx.send(Ok(t.bytes(t.ts + shift))).is_err() {
            return;
        }
    }
}

/// Las calidades que faltan, para saber cuáles agregar y cuáles sacar.
#[derive(Default)]
pub struct Extras {
    pub want: Vec<u32>,
    /// Las que la placa no pudo abrir: no se insiste hasta que cambie lo que se pide.
    pub refused: Vec<u32>,
    pub on: Vec<(u32, crate::nvenc::Config, Arc<crate::nvenc::Sink>)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_comes_out_in_order() {
        let mut w = Weave::new(1);
        let v = |ts, kbps| Tag::new(9, ts, b"\x17\x01\0\0\0v").of(kbps);
        let a = |ts| Tag::new(8, ts, b"\xaf\x01a");
        w.push(v(0, 0));
        assert!(w.pop(false).is_none()); // falta saber del audio
        w.push(a(12));
        assert_eq!(w.pop(false), Some(v(0, 0)));
        assert!(w.pop(false).is_none());
        w.push(v(16, 2500)); // la otra calidad llega antes que la principal
        assert_eq!(w.pop(false), None);
        w.push(v(16, 0));
        w.push(a(33));
        let out: Vec<Tag> = std::iter::from_fn(|| w.pop(false)).collect();
        assert_eq!(out, [a(12), v(16, 0), v(16, 2500)]);
        w.push(v(33, 0));
        assert_eq!(w.pop(false), None); // falta la otra
        w.push(Tag::new(9, 0, b"").of(2500)); // terminó: no se la espera
        assert_eq!([w.pop(false), w.pop(false)], [Some(v(33, 0)), Some(a(33))]);
        w.push(v(40, 2500));
        // la de más dejó de llegar: se la espera un rato y se sigue sin ella
        for i in 0..80 {
            w.push(v(50 + i * 16, 0));
            w.push(a(50 + i * 16));
        }
        let out: Vec<Tag> = std::iter::from_fn(|| w.pop(false)).collect();
        assert!(out.len() > 150 && out.windows(2).all(|p| p[0].ts <= p[1].ts) && w.lines.len() == 2, "{}", out.len());
        w.push(v(5000, 0));
        assert_eq!(std::iter::from_fn(|| w.pop(true)).last(), Some(v(5000, 0)));
    }
}
