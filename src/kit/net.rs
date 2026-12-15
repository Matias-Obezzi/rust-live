//! Pedidos a Twitch y Kick: HTTPS con JSON y websockets. Todo con límite de tiempo: nada se queda esperando para siempre.
use super::http::form;
use serde_json::Value;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::LazyLock;
use std::time::Duration;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Error, Message, WebSocket, stream::MaybeTlsStream};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

#[derive(Debug)]
pub enum Fail {
    /// Contestó, pero que no: código y lo que dijo.
    Http(u16, String),
    /// No hay sesión conectada para esto.
    Missing,
    /// La plataforma ya no acepta la sesión: hay que conectar la cuenta de nuevo.
    Expired,
    Io(String),
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Fail::Http(code, _) => write!(f, "HTTP {code}"),
            Fail::Expired => f.write_str("venció la sesión: conectá la cuenta de nuevo"),
            Fail::Missing => f.write_str("falta conectar la cuenta"),
            Fail::Io(e) => f.write_str(e),
        }
    }
}

impl From<String> for Fail {
    fn from(e: String) -> Fail {
        Fail::Io(e)
    }
}
impl From<&str> for Fail {
    fn from(e: &str) -> Fail {
        Fail::Io(e.into())
    }
}

pub type Net<T> = Result<T, Fail>;

/// En las pruebas, todo va a un servidor de esta PC (`KIT_API=http://127.0.0.1:puerto`) en vez de a internet.
fn real(url: &str) -> String {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("KIT_API") {
        let (kind, rest) = url.split_once("://").unwrap_or(("", url));
        let base = if kind.starts_with("ws") { base.replacen("http", "ws", 1) } else { base };
        return format!("{base}/{rest}");
    }
    url.into()
}

pub fn fetch(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Net<Value> {
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
        let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .user_agent("StreamKit")
            .tls_config(tls)
            .build()
            .into()
    });
    let mut q = ureq::http::Request::builder().method(method).uri(real(url));
    for (k, v) in headers {
        q = q.header(*k, *v);
    }
    let bad = |e: &dyn std::fmt::Display| Fail::Io(e.to_string());
    let r = match body {
        Some(b) => AGENT.run(q.body(b).map_err(|e| bad(&e))?),
        None => AGENT.run(q.body(()).map_err(|e| bad(&e))?),
    };
    let mut r = r.map_err(|e| bad(&e))?;
    let text = r.body_mut().read_to_string().map_err(|e| bad(&e))?;
    let code = r.status().as_u16();
    if code >= 300 {
        return Err(Fail::Http(code, text));
    }
    if text.is_empty() { Ok(serde_json::json!({})) } else { serde_json::from_str(&text).map_err(|e| bad(&e)) }
}

/// Un formulario, como piden los logins.
pub fn post_form(url: &str, fields: &[(&str, &str)]) -> Net<Value> {
    fetch("POST", url, &[("Content-Type", "application/x-www-form-urlencoded")], Some(form(fields).as_bytes()))
}

/// "2026-11-15T01:00:00Z" en segundos desde 1970.
pub fn date(s: &str) -> Option<f64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let secs = n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    let rest = &s[19..];
    let cut = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
    let part: f64 = if cut > 1 { format!("0{}", &rest[..cut]).parse().ok()? } else { 0. };
    let zone = match rest.get(cut..cut + 6).filter(|z| z.starts_with(['+', '-'])) {
        Some(z) => z[1..3].parse::<i64>().ok()? * 3600 + z[4..6].parse::<i64>().ok()? * 60,
        None => 0,
    } * if rest[cut..].starts_with('-') { -1 } else { 1 };
    // días desde 1970 con el año empezando en marzo: así febrero queda al final
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = y * 365 + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (m * 153 + 2) / 5 + d - 719469;
    Some((days * 86400 + secs - zone) as f64 + part)
}

pub struct Ws(WebSocket<MaybeTlsStream<TcpStream>>);

impl Ws {
    /// `tick`: cada cuánto vuelve `read` aunque no llegue nada.
    pub fn connect(url: &str, origin: Option<&str>, tick: u64) -> Net<Ws> {
        let url = real(url);
        let mut q = url.as_str().into_client_request().map_err(|e| e.to_string())?;
        q.headers_mut().insert("User-Agent", "StreamKit".parse().unwrap());
        if let Some(o) = origin {
            q.headers_mut().insert("Origin", o.parse().map_err(|_| "origen inválido")?);
        }
        let host = q.uri().host().ok_or("dirección inválida")?.to_string();
        let port = q.uri().port_u16().unwrap_or(if url.starts_with("wss") { 443 } else { 80 });
        let mut last = Fail::Io(format!("no encontré {host}"));
        for a in (host.as_str(), port).to_socket_addrs().map_err(|e| e.to_string())? {
            let s = match TcpStream::connect_timeout(&a, Duration::from_secs(10)) {
                Ok(s) => s,
                Err(e) => {
                    last = e.to_string().into();
                    continue;
                }
            };
            let set = |t: u64| s.set_read_timeout(Some(Duration::from_secs(t))).map_err(|e| e.to_string());
            set(15)?;
            s.set_write_timeout(Some(Duration::from_secs(15))).map_err(|e| e.to_string())?;
            let same = s.try_clone().map_err(|e| e.to_string())?;
            let (ws, _) = tungstenite::client_tls(q, same).map_err(|e| e.to_string())?;
            set(tick)?;
            return Ok(Ws(ws));
        }
        Err(last)
    }

    /// `None` si no llegó nada; vacío si llegó algo que no es texto (cuenta como señal).
    pub fn read(&mut self) -> Net<Option<String>> {
        match self.0.read() {
            Ok(Message::Text(t)) => Ok(Some(t.to_string())),
            Ok(Message::Close(_)) => Err("cerraron la conexión".into()),
            Ok(_) => {
                let _ = self.0.flush(); // la respuesta a un ping
                Ok(Some(String::new()))
            }
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => Ok(None),
            Err(e) => Err(e.to_string().into()),
        }
    }

    pub fn send(&mut self, text: String) -> Net<()> {
        self.0.send(Message::text(text)).map_err(|e| e.to_string().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date("2026-11-15T01:00:00Z"), Some(1794704400.));
        assert_eq!(date("2026-11-15T01:00:00.5+00:00"), Some(1794704400.5));
        assert_eq!(date("2026-11-14T22:00:00-03:00"), Some(1794704400.));
        assert_eq!(date("2024-02-29T00:00:00Z"), Some(1709164800.));
        assert_eq!(date("cualquiera"), None);
        assert_eq!(date(""), None);
    }
}
