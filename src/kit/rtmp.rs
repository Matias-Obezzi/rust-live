//! RTMP de salida: lo justo para publicar en una plataforma, sin otro proceso en el medio. Junta todo lo que haya para mandar en una
//! sola escritura: ffmpeg lo parte de a 128 bytes, y a 6 Mb/s eso solo gastaba un cuarto de núcleo por destino.
use super::flv::Tag;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// En qué paso falló: cada uno se explica distinto.
#[derive(Debug)]
pub enum Fail {
    /// No se llegó al servidor.
    Connect(String),
    /// Contestó, pero no deja publicar.
    Rejected(String),
    /// Ya estaba andando.
    Cut(String),
}

impl Fail {
    pub fn text(&self) -> &str {
        let (Fail::Connect(t) | Fail::Rejected(t) | Fail::Cut(t)) = self;
        t
    }
}

trait Net: Read + Write + Send {}
impl<T: Read + Write + Send> Net for T {}

/// De a cuánto se parte cada mensaje. El protocolo arranca en 128 para los dos lados.
const CHUNK: usize = 4096;
const LIMIT: Duration = Duration::from_secs(10);

/// Un mensaje que está llegando en pedazos.
#[derive(Default)]
struct Incoming {
    len: usize,
    typ: u8,
    long: bool,
    body: Vec<u8>,
}

pub struct Rtmp {
    net: Box<dyn Net>,
    tcp: TcpStream,
    out: Vec<u8>,
    chunk: usize,
    buf: Vec<u8>,
    their_chunk: usize,
    incoming: HashMap<u32, Incoming>,
    /// Bytes recibidos, cuántos se avisaron y cada cuántos lo pide el servidor.
    got: usize,
    told: usize,
    window: usize,
    stream: u32,
    key: String,
    heard: Instant,
}

/// Cifrado, servidor, puerto, aplicación y clave.
fn split(url: &str) -> Option<(bool, &str, u16, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "rtmp" => false,
        "rtmps" => true,
        _ => return None,
    };
    let (host, path) = rest.split_once('/')?;
    // la clave puede traer barras después del «?»
    let cut = path[..path.find('?').unwrap_or(path.len())].rfind('/')?;
    let port = if tls { 443 } else { 1935 };
    let (host, port) = match host.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (host, port),
    };
    Some((tls, host, port, &path[..cut], &path[cut + 1..]))
}

impl Rtmp {
    /// Se conecta y queda publicando.
    pub fn publish(url: &str) -> Result<Rtmp, Fail> {
        let (tls, host, port, app, key) = split(url).ok_or(Fail::Connect("la URL no sirve".into()))?;
        let off = |e: &dyn std::fmt::Display| Fail::Connect(e.to_string());
        let mut last = "no se encontró el servidor".to_string();
        let tcp = (host, port).to_socket_addrs().map_err(|e| off(&e))?.find_map(|a| TcpStream::connect_timeout(&a, LIMIT).map_err(|e| last = e.to_string()).ok());
        let tcp = tcp.ok_or(Fail::Connect(last))?;
        tcp.set_nodelay(true).and_then(|_| tcp.set_read_timeout(Some(LIMIT))).and_then(|_| tcp.set_write_timeout(Some(LIMIT))).map_err(|e| off(&e))?;
        let clone = || tcp.try_clone().map_err(|e| off(&e));
        let net: Box<dyn Net> = if tls {
            let c = native_tls::TlsConnector::new().map_err(|e| off(&e))?;
            Box::new(c.connect(host, clone()?).map_err(|e| off(&e))?)
        } else {
            Box::new(clone()?)
        };
        let mut r = Rtmp {
            net, tcp, out: vec![], chunk: 128, buf: vec![], their_chunk: 128, incoming: HashMap::new(),
            got: 0, told: 0, window: usize::MAX, stream: 0, key: key.into(), heard: Instant::now(),
        };
        let place = format!("{}://{}/{app}", if tls { "rtmps" } else { "rtmp" }, url.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or(""));
        r.handshake().map_err(|e| off(&e))?;
        r.start(app, &place).map_err(Fail::Rejected)?;
        Ok(r)
    }

    fn handshake(&mut self) -> std::io::Result<()> {
        let mut c = vec![3u8; 1];
        c.extend([0; 8]);
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u32) | 1;
        c.extend((0..1528).map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        }));
        self.net.write_all(&c)?;
        let mut s = vec![0; 1 + 1536 * 2];
        self.net.read_exact(&mut s)?;
        self.net.write_all(&s[1..1537])
    }

    fn start(&mut self, app: &str, place: &str) -> Result<(), String> {
        self.command(0, &[json!("connect"), json!(1), json!({ "app": app, "type": "nonprivate", "flashVer": "FMLE/3.0 (compatible; RustLive)", "tcUrl": place })])?;
        self.answer(1.)?;
        self.put(2, 0, 1, 0, &(CHUNK as u32).to_be_bytes());
        self.chunk = CHUNK;
        let key = self.key.clone();
        // las dos primeras son de antes: hay servidores que las esperan y otros que contestan con un error que no importa
        self.command(0, &[json!("releaseStream"), json!(2), Value::Null, json!(key)])?;
        self.command(0, &[json!("FCPublish"), json!(3), Value::Null, json!(key)])?;
        self.command(0, &[json!("createStream"), json!(4), Value::Null])?;
        self.stream = self.answer(4.)?.get(3).and_then(Value::as_f64).unwrap_or(1.) as u32;
        self.command(self.stream, &[json!("publish"), json!(5), Value::Null, json!(key), json!("live")])?;
        loop {
            let c = self.wait()?;
            if c[0] == "onStatus" && status(&c)? == "NetStream.Publish.Start" {
                return Ok(());
            }
        }
    }

    /// La respuesta a un pedido.
    fn answer(&mut self, id: f64) -> Result<Vec<Value>, String> {
        loop {
            let c = self.wait()?;
            if c.get(1).and_then(Value::as_f64) == Some(id) {
                match c[0].as_str() {
                    Some("_result") => return Ok(c),
                    Some("_error") => return Err(status(&c).err().unwrap_or("pedido rechazado".into())),
                    _ => {}
                }
            }
        }
    }

    /// El próximo aviso del servidor.
    fn wait(&mut self) -> Result<Vec<Value>, String> {
        let end = Instant::now() + LIMIT;
        loop {
            while let Some((typ, body)) = self.next() {
                if let Some(c) = self.handle(typ, &body) {
                    return Ok(c);
                }
            }
            self.flush()?;
            if Instant::now() > end {
                return Err("el servidor no contesta".into());
            }
            self.read()?;
        }
    }

    fn read(&mut self) -> Result<usize, String> {
        let mut b = [0; 4096];
        match self.net.read(&mut b) {
            Ok(0) => Err("el servidor cerró la conexión".into()),
            Ok(n) => {
                self.buf.extend_from_slice(&b[..n]);
                self.got += n;
                Ok(n)
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e.to_string()),
        }
    }

    /// El próximo mensaje entero de lo que ya llegó.
    fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            let b = &self.buf[..];
            let first = *b.first()?;
            let (id, mut at) = match first & 63 {
                0 => (64 + *b.get(1)? as u32, 2),
                1 => (64 + *b.get(1)? as u32 + *b.get(2)? as u32 * 256, 3),
                n => (n as u32, 1),
            };
            let size = [11, 7, 3, 0][(first >> 6) as usize];
            let h = b.get(at..at + size)?;
            at += size;
            let m = self.incoming.entry(id).or_default();
            let long = if size > 0 { h[..3] == [0xFF; 3] } else { m.long };
            let (len, typ) = if size >= 7 { (u32::from_be_bytes([0, h[3], h[4], h[5]]) as usize, h[6]) } else { (m.len, m.typ) };
            at += if long { 4 } else { 0 };
            let part = len.saturating_sub(m.body.len()).min(self.their_chunk);
            let data = b.get(at..at + part)?;
            (m.len, m.typ, m.long) = (len, typ, long);
            m.body.extend_from_slice(data);
            let whole = (m.body.len() >= m.len).then(|| (m.typ, std::mem::take(&mut m.body)));
            self.buf.drain(..at + part);
            if whole.is_some() {
                return whole;
            }
        }
    }

    /// Contesta lo que es del protocolo. Devuelve los avisos.
    fn handle(&mut self, typ: u8, b: &[u8]) -> Option<Vec<Value>> {
        let n = b.get(..4).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize);
        match (typ, n) {
            (1, Some(n)) => self.their_chunk = n.clamp(1, 1 << 24),
            (5, Some(n)) => self.window = n.max(1),
            // ¿seguís ahí?
            (4, _) if b.len() >= 6 && b[..2] == [0, 6] => {
                let reply = [&[0, 7], &b[2..6]].concat();
                self.put(2, 0, 4, 0, &reply);
            }
            (20, _) => return Some(decode(b)).filter(|c| !c.is_empty()),
            (17, _) => return Some(decode(b.get(1..)?)).filter(|c| !c.is_empty()),
            _ => {}
        }
        None
    }

    fn command(&mut self, stream: u32, args: &[Value]) -> Result<(), String> {
        let mut b = vec![];
        args.iter().for_each(|v| encode(&mut b, v));
        self.put(3, 0, 20, stream, &b);
        self.flush()
    }

    fn put(&mut self, channel: u8, ts: u32, typ: u8, stream: u32, body: &[u8]) {
        let long = ts >= 0xFF_FFFF; // a las 4,6 horas el tiempo deja de entrar en los tres bytes
        let o = &mut self.out;
        o.push(channel);
        o.extend(&ts.min(0xFF_FFFF).to_be_bytes()[1..]);
        o.extend(&(body.len() as u32).to_be_bytes()[1..]);
        o.push(typ);
        o.extend(stream.to_le_bytes());
        for (i, part) in body.chunks(self.chunk).enumerate() {
            if i > 0 {
                o.push(0xC0 | channel);
            }
            if long {
                o.extend(ts.to_be_bytes());
            }
            o.extend_from_slice(part);
        }
    }

    fn flush(&mut self) -> Result<(), String> {
        let r = self.net.write_all(&self.out).and_then(|_| self.net.flush());
        self.out.clear();
        r.map_err(|e| e.to_string())
    }

    /// Manda esos tags juntos. Devuelve cuántos bytes fueron.
    pub fn send(&mut self, tags: &[Tag]) -> Result<usize, Fail> {
        for t in tags {
            match t.typ {
                8 => self.put(4, t.ts as u32, 8, self.stream, &t.data),
                9 => self.put(6, t.ts as u32, 9, self.stream, &t.data),
                18 => {
                    let mut b = vec![];
                    encode(&mut b, &json!("@setDataFrame"));
                    b.extend_from_slice(&t.data);
                    self.put(4, t.ts as u32, 18, self.stream, &b);
                }
                _ => {}
            }
        }
        let n = self.out.len();
        self.flush().map_err(Fail::Cut)?;
        if self.heard.elapsed() > Duration::from_millis(500) {
            self.heard = Instant::now();
            self.listen().map_err(Fail::Cut)?;
        }
        Ok(n)
    }

    /// Lo que haya dicho el servidor, sin esperarlo.
    fn listen(&mut self) -> Result<(), String> {
        self.tcp.set_nonblocking(true).map_err(|e| e.to_string())?;
        let r = loop {
            match self.read() {
                Ok(0) => break Ok(()),
                Ok(_) => {}
                Err(e) => break Err(e),
            }
        };
        self.tcp.set_nonblocking(false).map_err(|e| e.to_string())?;
        // antes de cerrar suele decir por qué
        while let Some((typ, body)) = self.next() {
            if let Some(c) = self.handle(typ, &body).filter(|c| c[0] == "onStatus") {
                status(&c)?;
            }
        }
        r?;
        if self.got - self.told >= self.window / 2 {
            self.told = self.got;
            self.put(2, 0, 3, 0, &(self.got as u32).to_be_bytes());
        }
        self.flush()
    }

    /// Termina bien, así la plataforma suelta la clave enseguida.
    pub fn close(mut self) {
        let key = self.key.clone();
        let _ = self.command(0, &[json!("FCUnpublish"), json!(6), Value::Null, json!(key)]);
        let _ = self.command(0, &[json!("deleteStream"), json!(7), Value::Null, json!(self.stream)]);
        let _ = self.tcp.shutdown(Shutdown::Write);
        // cortar con algo sin leer le llegaría como un error
        let _ = self.tcp.set_read_timeout(Some(Duration::from_millis(500)));
        let end = Instant::now() + Duration::from_secs(1);
        while Instant::now() < end && self.read().is_ok_and(|n| n > 0) {}
    }
}

/// El código del aviso, o qué dice si es un error.
fn status(c: &[Value]) -> Result<&str, String> {
    let info = c.iter().rev().find(|v| v.is_object()).unwrap_or(&Value::Null);
    let text = |k: &str| info[k].as_str().unwrap_or("");
    let code = text("code");
    if text("level") == "error" || c[0] == "_error" { Err(format!("{code} {}", text("description")).trim().into()) } else { Ok(code) }
}

/// AMF0, el formato de los avisos.
pub fn encode(b: &mut Vec<u8>, v: &Value) {
    let name = |b: &mut Vec<u8>, s: &str| {
        b.extend((s.len() as u16).to_be_bytes());
        b.extend(s.as_bytes());
    };
    match v {
        Value::Number(n) => {
            b.push(0);
            b.extend(n.as_f64().unwrap_or(0.).to_be_bytes());
        }
        Value::Bool(v) => b.extend([1, *v as u8]),
        Value::String(s) => {
            b.push(2);
            name(b, s);
        }
        Value::Object(o) => {
            b.push(3);
            for (k, v) in o {
                name(b, k);
                encode(b, v);
            }
            b.extend([0, 0, 9]);
        }
        _ => b.push(5),
    }
}

/// Lo que se entienda, hasta algo cortado o desconocido.
fn decode(mut b: &[u8]) -> Vec<Value> {
    fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (a, rest) = b.split_at_checked(n)?;
        *b = rest;
        Some(a)
    }
    fn text(b: &mut &[u8]) -> Option<String> {
        let n = u16::from_be_bytes(take(b, 2)?.try_into().ok()?);
        Some(String::from_utf8_lossy(take(b, n as usize)?).into_owned())
    }
    fn value(b: &mut &[u8], deep: u32) -> Option<Value> {
        Some(match take(b, 1)?[0] {
            0 => json!(f64::from_be_bytes(take(b, 8)?.try_into().ok()?)),
            1 => json!(take(b, 1)?[0] != 0),
            2 => json!(text(b)?),
            t @ (3 | 8) if deep < 8 => {
                if t == 8 {
                    take(b, 4)?;
                }
                let mut o = Map::new();
                loop {
                    let k = text(b)?;
                    if k.is_empty() && b.first() == Some(&9) {
                        take(b, 1)?;
                        break;
                    }
                    o.insert(k, value(b, deep + 1)?);
                }
                Value::Object(o)
            }
            5 | 6 => Value::Null,
            _ => return None,
        })
    }
    std::iter::from_fn(|| value(&mut b, 0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::flv::{HEADER, Reader};
    use crate::output::tool;
    use std::process::Stdio;

    #[test]
    fn finds_the_key_in_the_url() {
        assert_eq!(split("rtmp://live.twitch.tv/app/live_1?bandwidthtest=true"), Some((false, "live.twitch.tv", 1935, "app", "live_1?bandwidthtest=true")));
        assert_eq!(split("rtmps://a.b:8443/x/y/clave?f=a/b"), Some((true, "a.b", 8443, "x/y", "clave?f=a/b")));
        assert_eq!(split("rtmps://a.b/app/k").unwrap().2, 443);
        assert!(split("http://a/b/c").is_none() && split("rtmp://a").is_none() && split("rtmp://a/b").is_none());
    }

    #[test]
    fn answers_survive_the_trip() {
        let all = [json!("_error"), json!(1.5), Value::Null, json!({ "level": "error", "code": "X.Y", "description": "no", "ok": true })];
        let mut b = vec![];
        all.iter().for_each(|v| encode(&mut b, v));
        assert_eq!(decode(&b), all);
        assert_eq!(status(&all), Err("X.Y no".into()));
        assert!(decode(&b[..b.len() - 1]).len() == 3); // cortado
        assert!(decode(&[3; 5000]).is_empty());
    }

    /// Contra el servidor de ffmpeg: llega byte por byte, también pasadas las 4,6 horas, donde cambia cómo viaja el tiempo.
    #[test]
    fn a_server_gets_every_byte() {
        let dir = crate::model::data_dir().join("rtmp");
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("va.flv");
        let made = tool("ffmpeg").args("-y -v error -f lavfi -i testsrc=s=320x180:r=30:d=3 -f lavfi -i sine=d=3 -c:v libx264 -g 30 -b:v 3M -c:a aac -f flv".split(' ')).arg(&src).status().unwrap();
        assert!(made.success());
        let tags: Vec<Tag> = Reader::new(&std::fs::read(&src).unwrap()[..]).unwrap().collect();
        for start in [0, 0xFF_FFFF - 1500] {
            let port = crate::win::free_port(19410);
            let mut server = tool("ffmpeg")
                .args(["-v", "error", "-listen", "1", "-i", &format!("rtmp://127.0.0.1:{port}/live/k"), "-map", "0", "-c", "copy", "-copyts", "-f", "flv", "-"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let out = server.stdout.take().unwrap();
            let got = std::thread::spawn(move || Reader::new(std::io::BufReader::new(out)).unwrap().collect::<Vec<_>>());
            let mut r = (0..50)
                .find_map(|_| {
                    std::thread::sleep(Duration::from_millis(100));
                    Rtmp::publish(&format!("rtmp://127.0.0.1:{port}/live/k")).ok()
                })
                .expect("no conectó");
            let sent: Vec<Tag> = tags.iter().map(|t| Tag { ts: t.ts + start, ..t.clone() }).collect();
            sent.chunks(7).for_each(|c| _ = r.send(c).unwrap());
            r.close();
            let got = got.join().unwrap();
            let _ = server.wait();
            for typ in [8, 9] {
                let of = |l: &[Tag]| l.iter().filter(|t| t.typ == typ && t.data.len() > 5).map(|t| t.data.to_vec()).collect::<Vec<_>>();
                assert!(of(&sent).len() > 80 && of(&got) == of(&sent), "tipo {typ} desde {start}: {} de {}", of(&got).len(), of(&sent).len());
            }
        }
        assert!(HEADER.len() == 13);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Solo hasta que el servidor contesta: no publica nada ni usa ninguna clave.
    #[test]
    #[ignore = "usa internet"]
    fn talks_to_a_real_server_with_tls() {
        let e = Rtmp::publish("rtmps://a.rtmps.youtube.com/no-existe/x").err().unwrap();
        println!("{e:?}");
        assert!(matches!(e, Fail::Rejected(_)), "{e:?}");
    }
}
