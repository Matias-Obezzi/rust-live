//! Servidor HTTP mínimo: un pedido por conexión, cada uno en su hilo. Si uno se cae, contesta 500 y los demás siguen.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

const MAX_OPEN: usize = 256;

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub peer: IpAddr,
    headers: Vec<(String, String)>,
    /// Lo que falta leer del cuerpo.
    pub body: std::io::Take<BufReader<TcpStream>>,
}

impl Request {
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map_or("", |h| &h.1)
    }
    /// El cuerpo entero; `None` si pasa de `max` o llegó cortado.
    pub fn read(&mut self, max: u64) -> Option<Vec<u8>> {
        let size = self.body.limit();
        let mut b = vec![];
        (size <= max && self.body.read_to_end(&mut b).is_ok() && b.len() as u64 == size).then_some(b)
    }
    pub fn json(&mut self) -> Result<Value, Reply> {
        let b = self.read(4 << 20).ok_or_else(|| Reply::error("Pedido inválido."))?;
        if b.is_empty() { Ok(json!({})) } else { serde_json::from_slice(&b).map_err(|_| Reply::error("Pedido inválido.")) }
    }
}

pub struct Reply {
    pub code: u16,
    pub kind: String,
    pub body: Vec<u8>,
    pub headers: Vec<(&'static str, String)>,
}

impl Reply {
    pub fn new(code: u16, kind: &str, body: impl Into<Vec<u8>>) -> Reply {
        Reply { code, kind: kind.into(), body: body.into(), headers: vec![] }
    }
    pub fn empty(code: u16) -> Reply {
        Reply::new(code, "application/json", vec![])
    }
    pub fn json(v: Value) -> Reply {
        Reply::new(200, "application/json", v.to_string())
    }
    pub fn text(code: u16, t: &str) -> Reply {
        Reply::new(code, "text/plain; charset=utf-8", t)
    }
    pub fn error(e: impl ToString) -> Reply {
        Reply { code: 400, ..Reply::json(json!({ "error": e.to_string() })) }
    }
}

/// Lo que salió bien como JSON, o el motivo como error 400.
impl From<Result<Value, String>> for Reply {
    fn from(r: Result<Value, String>) -> Reply {
        r.map_or_else(Reply::error, Reply::json)
    }
}

pub fn serve(l: TcpListener, f: impl Fn(&mut Request) -> Reply + Send + Sync + 'static) {
    let (f, open) = (Arc::new(f), Arc::new(AtomicUsize::new(0)));
    for c in l.incoming() {
        let Ok(c) = c else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        if open.load(SeqCst) >= MAX_OPEN {
            continue;
        }
        open.fetch_add(1, SeqCst);
        let (f, open) = (f.clone(), open.clone());
        std::thread::spawn(move || {
            let _ = answer(c, &*f);
            open.fetch_sub(1, SeqCst);
        });
    }
}

pub fn answer(c: TcpStream, f: &dyn Fn(&mut Request) -> Reply) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(30)))?;
    c.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut out = c.try_clone()?;
    let Some(mut q) = parse(c) else {
        out.write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")?;
        return close(out);
    };
    let r = crate::safe::catch(|| f(&mut q)).unwrap_or_else(|| Reply { code: 500, ..Reply::error("Error interno: quedó en el log.") });
    let reason = match r.code {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        303 => "See Other",
        _ if r.code < 500 => "Error",
        _ => "Server Error",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n", r.code, r.kind, r.body.len());
    for (k, v) in &r.headers {
        head += &format!("{k}: {v}\r\n");
    }
    head += "\r\n";
    out.write_all(head.as_bytes())?;
    out.write_all(&r.body)?;
    close(out)
}

/// Cerrar de golpe hace que Windows a veces tire la respuesta: se avisa que terminó y se lee lo que quede, con un tope,
/// hasta que cierre el otro lado.
fn close(c: TcpStream) -> std::io::Result<()> {
    c.shutdown(std::net::Shutdown::Write)?;
    c.set_read_timeout(Some(Duration::from_millis(500)))?;
    let _ = std::io::copy(&mut c.take(1 << 20), &mut std::io::sink());
    Ok(())
}

fn parse(c: TcpStream) -> Option<Request> {
    let peer = c.peer_addr().ok()?.ip();
    let mut r = BufReader::new(c);
    let mut left = 64 * 1024u64;
    let mut line = || -> Option<String> {
        let mut b = vec![];
        let n = (&mut r).take(left).read_until(b'\n', &mut b).ok()?;
        left -= n as u64;
        b.ends_with(b"\n").then(|| String::from_utf8_lossy(&b).trim_end().to_string())
    };
    let first = line()?;
    let mut parts = first.split(' ');
    let (method, target) = (parts.next()?.to_string(), parts.next()?.to_string());
    if !target.starts_with('/') {
        return None;
    }
    let mut headers = vec![];
    loop {
        let l = line()?;
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':')?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let size = headers.iter().find(|h| h.0.eq_ignore_ascii_case("content-length")).map_or(Some(0), |h| h.1.parse().ok())?;
    Some(Request { method, path: path.into(), query: query.into(), peer, headers, body: r.take(size) })
}

/// `%20` → espacio. Un `%` suelto queda como está.
pub fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten() {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn quote(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn form(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{k}={}", quote(v))).collect::<Vec<_>>().join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_back() {
        assert_eq!(unquote("a%20b%C3%B1%2"), "a bñ%2");
        assert_eq!(unquote(&quote("título & más/ñ%")), "título & más/ñ%");
    }

    #[test]
    fn one_bad_request_does_not_stop_the_server() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            serve(l, |q| match q.path.as_str() {
                "/rompe" => panic!("a propósito"),
                _ => q.json().map_or_else(|e| e, Reply::json),
            })
        });
        let ask = |raw: &str| {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            c.write_all(raw.as_bytes()).unwrap();
            let mut s = String::new();
            c.read_to_string(&mut s).unwrap();
            s
        };
        assert!(ask("GET /rompe HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 500"));
        assert!(ask("cualquier cosa\r\n\r\n").starts_with("HTTP/1.1 400"));
        assert!(ask("POST / HTTP/1.1\r\nContent-Length: 7\r\n\r\n{\"a\":1}").ends_with("{\"a\":1}"));
    }
}
