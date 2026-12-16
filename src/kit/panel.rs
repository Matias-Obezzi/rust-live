//! La web del panel (http://127.0.0.1:8080): panel, chat, título, pantallas y MCP. Lo que toca el delay (estado, activar,
//! destinos, vistas previas) se lo pide al núcleo, que corre en otro proceso: si esto se cae, el stream sigue.
use super::core::same_secret;
use super::http::{self, Reply, Request, unquote};
use super::{GUIDE, Res, VERSION, WEB, accounts, ask, botcfg, call, channel, config, deck, mcp, metrics, outputs, read_json, scenes, screens, str_of};
use crate::{guardian, log, safe, win};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::path::Path;
use std::time::Duration;

/// Las de ui/src/rutas.tsx: la misma página para todas, la ruta la resuelve ella.
const PAGES: [&str; 8] = ["/", "/delay", "/chat", "/canal", "/pantallas", "/bot", "/metricas", "/config"];
const CORE_DOWN: &str = "El núcleo de transmisión no contesta: si se cayó, vuelve solo en unos segundos.";

/// IP de esta PC en la red de la casa (UDP connect no manda nada: solo elige la interfaz).
fn lan_ip() -> String {
    let ip = || UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("10.255.255.255:1").and_then(|_| s.local_addr()));
    ip().map_or("127.0.0.1".into(), |a| a.ip().to_string())
}

struct Panel {
    port: u16,
    lan: bool,
    /// Con esta clave hablan el guardián y las otras partes.
    key: String,
}

fn kind_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "svg" => "image/svg+xml",
        "woff2" => "font/woff2",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "application/octet-stream",
    }
}

fn page(name: &str) -> Reply {
    match WEB.get_file(name) {
        Some(f) => Reply::new(200, kind_of(name), f.contents()),
        None => Reply::empty(404),
    }
}

fn core(method: &str, path: &str, body: &[u8]) -> Reply {
    match ask("nucleo", method, path, body, 15) {
        Some((code, kind, b)) => Reply::new(code, &kind, b),
        None => Reply { code: 503, ..Reply::error(CORE_DOWN) },
    }
}

fn done(r: Res<()>) -> Reply {
    r.map(|_| json!({})).into()
}

/// Guarda el cuerpo del pedido en `p`. Si llega cortado, no queda nada a medias.
fn receive(q: &mut Request, p: &Path) -> Res<()> {
    let fail = |e: std::io::Error| format!("No se pudo guardar: {e}");
    let size = q.body.limit();
    std::fs::create_dir_all(p.parent().unwrap()).map_err(fail)?;
    let tmp = p.with_extension(format!("{}.subiendo", super::short_id()));
    let r = std::fs::File::create(&tmp).and_then(|mut f| std::io::copy(&mut q.body, &mut f));
    match r {
        Ok(n) if n == size && size > 0 => std::fs::rename(&tmp, p).map_err(fail),
        r => {
            let _ = std::fs::remove_file(&tmp);
            Err(r.err().map_or("El archivo llegó cortado: probá de nuevo.".into(), fail))
        }
    }
}

impl Panel {
    /// Desde esta PC siempre; desde el celular, con la clave del link (queda en una cookie).
    fn allowed(&self, q: &Request, here: bool, secret: &str) -> bool {
        // Host: una página web con un dominio que apunte a esta IP (DNS rebinding) no puede usar el panel
        let host = q.header("Host");
        let host = host.rsplit_once(':').map_or(host, |h| h.0);
        if host != "127.0.0.1" && host != "localhost" && !(self.lan && host == lan_ip()) {
            return false;
        }
        let cookie = || q.header("Cookie").split(';').find_map(|c| c.trim().strip_prefix("k=").map(String::from));
        here || (self.lan && !secret.is_empty() && cookie().is_some_and(|k| same_secret(&k, secret)))
    }

    fn answer(&self, q: &mut Request) -> Reply {
        let here = q.peer == IpAddr::V4(Ipv4Addr::LOCALHOST);
        if q.path == "/salir" {
            if !here || !same_secret(q.header("X-Kit"), &self.key) {
                return Reply::empty(403);
            }
            super::leave_soon(0);
            return Reply::json(json!({}));
        }
        let secret = if self.lan { config("config.json").map_or(String::new(), |c| str_of(&c, "lan_key").into()) } else { String::new() };
        let mut r = match q.method.as_str() {
            "GET" => self.get(q, here, &secret),
            "POST" => self.post(q, here, &secret),
            _ => Reply::empty(405),
        };
        // el botón de StreamDock y las alertas (archivos locales) corren en otra página. El chat es público igual
        if q.path.starts_with("/api/deck") || q.path.starts_with("/api/eventos") {
            r.headers.push(("Access-Control-Allow-Origin", "*".into()));
        }
        r
    }

    fn get(&self, q: &mut Request, here: bool, secret: &str) -> Reply {
        let path = q.path.clone();
        if path == "/" && self.lan && q.query.starts_with("k=") {
            // link del celular: guarda la clave y la saca de la URL
            if secret.is_empty() || !same_secret(&unquote(&q.query[2..]), secret) {
                return Reply::text(403, "Link viejo o incompleto: copiá el de nuevo del panel en la PC.");
            }
            let mut r = Reply::empty(303);
            r.headers = vec![("Set-Cookie", format!("k={secret}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000")), ("Location", "/".into())];
            return r;
        }
        if !self.allowed(q, here, secret) {
            return Reply::text(403, "Abrí el link que muestra el panel en la PC.");
        }
        if matches!(path.as_str(), "/config" | "/api/config") && !here {
            return Reply::text(403, "La configuración solo se abre desde la PC."); // claves y sesiones
        }
        if PAGES.contains(&path.as_str()) {
            return page("app/index.html");
        }
        if let Some(name) = path.strip_prefix("/assets/") {
            return page(&format!("app/assets/{name}"));
        }
        if let Some(id) = path.strip_prefix("/pantalla/") {
            return if channel::fits(id, 1, 16, |c| c.is_ascii_lowercase() || c.is_ascii_digit()) { page("pantalla.html") } else { Reply::empty(404) };
        }
        if let Some(name) = path.strip_prefix("/imagenes/") {
            let p = screens::image(&unquote(name));
            return p.and_then(|p| std::fs::read(&p).ok()).map_or(Reply::empty(404), |b| Reply::new(200, kind_of(name), b));
        }
        match path.as_str() {
            "/api/deck/todo" => return if self.deck_key(q, here) { Reply::json(deck::everything()) } else { Reply::empty(403) },
            "/mcp" => {
                let mut r = Reply::empty(405); // el MCP solo habla por POST
                r.headers.push(("Allow", "POST".into()));
                r
            }
            "/plataformas.js" | "/emotes.js" => page(&path[1..]),
            "/piezas.js" => {
                // con su esquema adelante: así carga de una vez, sin pedir otro archivo
                let code = WEB.get_file("piezas.js").map_or(&b""[..], |f| f.contents());
                Reply::new(200, kind_of("x.js"), [format!("window.PIEZAS_ESQUEMA = {};\n", *screens::SCHEMA).as_bytes(), code].concat())
            }
            "/llms.txt" => Reply::new(200, "text/markdown; charset=utf-8", GUIDE.to_string() + &screens::reference()),
            "/api/pantallas" => Reply::json(screens::all().into()),
            "/api/pantallas/datos" => Reply::json(screens::live_data()),
            "/api/pantallas/textos" => Reply::json(screens::texts()),
            "/api/pantallas/temas" => Reply::json(screens::themes().into()),
            "/api/pantallas/imagenes" => Reply::json(screens::images().into()),
            "/api/config" => accounts::read().into(),
            "/api/botonera" => Reply::json(deck::apps()),
            "/api/canal" => Reply::json(channel::read()),
            "/api/canal/presets" => Reply::json(channel::presets().into()),
            "/api/canal/escenas" => Reply::json(scenes::read()),
            "/api/canal/buscar" => Reply::json(channel::search(&unquote(q.query.strip_prefix("q=").unwrap_or("")))),
            "/api/eventos" => match q.query.strip_prefix("desde=").filter(|d| !d.is_empty()) {
                None => Reply::json(botcfg::events(None)),
                Some(d) => d.parse().map_or_else(|_| Reply::error("desde tiene que ser un número."), |d| Reply::json(botcfg::events(Some(d)))),
            },
            "/api/chat/quienes" => botcfg::who().into(),
            "/api/bot" => Reply::json(botcfg::state()),
            "/api/version" => Reply::json(json!({ "actual": VERSION })),
            "/api/metricas" => Reply::json(metrics::measure(&parts())),
            "/api/state" => match call("nucleo", "GET", "/api/state", &Value::Null) {
                Ok(mut s) => {
                    if self.lan && here && !secret.is_empty() {
                        s["phone"] = format!("http://{}:{}/?k={secret}", lan_ip(), self.port).into(); // la clave solo se le muestra a la PC
                    }
                    Reply::json(s)
                }
                Err(_) => Reply { code: 503, ..Reply::error(CORE_DOWN) },
            },
            "/api/deck" | "/snap/in.jpg" | "/snap/out.jpg" | "/api/red/historial" => core("GET", &path, b""),
            _ => Reply::empty(404),
        }
    }

    fn post(&self, q: &mut Request, here: bool, secret: &str) -> Reply {
        if !self.allowed(q, here, secret) {
            return Reply::empty(403);
        }
        let path = q.path.clone();
        match path.as_str() {
            // botón de StreamDock: la clave la revisa el núcleo
            "/api/deck/toggle" => return core("POST", &format!("{path}?{}", q.query), b""),
            "/api/deck/accion" => {
                if !self.deck_key(q, here) {
                    return Reply::empty(403);
                }
                return q.json().map_or_else(|e| e, |s| deck::press(&s).into());
            }
            "/mcp" => return self.mcp(q, here),
            _ => {}
        }
        // header propio: una página web cualquiera no puede mandarlo sin permiso (CORS), así no maneja el panel
        if q.header("X-Panel") != "1" {
            return Reply::empty(403);
        }
        let only_here = ["/api/abrir", "/api/botonera/instalar", "/api/config/guardar", "/api/config/conectar"];
        if only_here.contains(&path.as_str()) && !here {
            return Reply::empty(403);
        }
        match path.as_str() {
            "/api/delay" | "/api/live" | "/api/red/prueba" => return core("POST", &path, b""),
            "/api/pantallas/imagen" => {
                // el cuerpo es la imagen; el nombre va en la query
                let r = screens::place_for(&unquote(&q.query), q.body.limit()).and_then(|p| receive(q, &p).map(|_| p));
                return r.map(|p| json!({ "nombre": p.file_name().unwrap().to_string_lossy(), "imagenes": screens::images() })).into();
            }
            "/api/upload" => {
                let name = unquote(&q.query);
                let name = name.rsplit(['/', '\\']).next().unwrap_or("");
                if !outputs::can_upload(name) {
                    return Reply::error("Formato no soportado.");
                }
                return receive(q, &outputs::videos_dir().join(name)).map(|_| json!({ "name": name })).into();
            }
            _ => {}
        }
        if path == "/api/settings" || path.starts_with("/api/destinations/") {
            return q.read(1 << 20).map_or_else(|| Reply::error("Pedido inválido."), |b| core("POST", &path, &b));
        }
        let s = match q.json() {
            Ok(s) => s,
            Err(e) => return e,
        };
        match path.as_str() {
            "/api/abrir" => {
                // links del panel en el navegador de siempre, no en la ventana de la app
                let url = str_of(&s, "url");
                let rest = url.strip_prefix("https://").or(url.strip_prefix("http://"));
                if !rest.is_some_and(|r| channel::fits(r, 1, 2000, |c| !c.is_whitespace() && !c.is_control() && !"\"<>".contains(c))) {
                    return Reply::error("Link inválido.");
                }
                done(std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn().map(|_| ()).map_err(|e| e.to_string()))
            }
            "/api/bot/guardar" => botcfg::save(&s).map(|c| json!({ "cambio": c })).into(),
            "/api/bot/reiniciar" => {
                botcfg::restart();
                Reply::json(json!({}))
            }
            "/api/chat/accion" => done(botcfg::act(&s)),
            "/api/canal/guardar" => channel::save(&s).into(),
            "/api/canal/escenas/guardar" => scenes::save(&s["reglas"]).map(|_| scenes::read()).into(),
            "/api/canal/presets/guardar" => channel::save_preset(&s).map(|_| channel::presets().into()).into(),
            "/api/canal/presets/borrar" => channel::delete_preset(str_of(&s, "nombre")).map(|_| channel::presets().into()).into(),
            "/api/pantallas/temas" => screens::save_themes(&s).into(),
            "/api/pantallas/textos" => screens::save_texts(&s).into(),
            "/api/pantallas/guardar" => screens::save(&s).into(),
            "/api/pantallas/borrar" => done(screens::delete(str_of(&s, "id"))),
            "/api/botonera/instalar" => self.install_deck().into(),
            "/api/config/guardar" => accounts::save(&s).and_then(|_| accounts::read()).into(),
            "/api/config/conectar" => accounts::start(str_of(&s, "tipo")).into(),
            _ => Reply::empty(404),
        }
    }

    /// La clave que se le instaló a la botonera: sin ella, una página web no ve las escenas ni maneja nada.
    fn deck_key(&self, q: &Request, here: bool) -> bool {
        let key = config("config.json").map_or(String::new(), |c| str_of(&c, "deck_token").into());
        here && !key.is_empty() && same_secret(&unquote(&q.query), &key)
    }

    /// Con una clave propia: así ninguna página web puede tocar el delay.
    fn install_deck(&self) -> Res<Value> {
        let v = call("nucleo", "POST", "/nucleo/deck_token", &Value::Null).map_err(|_| CORE_DOWN)?;
        deck::install(self.port, str_of(&v, "token"))
    }

    /// Solo desde esta PC, y nunca desde una página web: el navegador manda Origin, y JSON obliga a pedir permiso antes (CORS),
    /// que acá no se da.
    fn mcp(&self, q: &mut Request, here: bool) -> Reply {
        let origin = q.header("Origin");
        if !here || !(origin.is_empty() || origin == format!("http://127.0.0.1:{}", self.port) || origin == format!("http://localhost:{}", self.port)) {
            return Reply::empty(403);
        }
        if !q.header("Content-Type").starts_with("application/json") {
            return Reply::empty(415);
        }
        let Some(m) = q.read(1 << 20).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
            return Reply { code: 400, ..Reply::json(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "JSON roto." } })) };
        };
        mcp::answer(&m, self.port).map_or(Reply::empty(202), Reply::json)
    }
}

/// Cada proceso de la app, con lo que hace.
fn parts() -> Vec<Value> {
    let s = botcfg::services();
    let mut all = vec![
        json!(["Guardián", "Abre las demás partes y las levanta si se caen", s["pid"], null]),
        json!(["Estudio", "La ventana: escenas, audio, grabación y transmisión", s["estudio"]["pid"], null]),
        json!(["Web", "Sirve este panel, el chat, las pantallas y el MCP", std::process::id(), null]),
        json!(["Bot", "Chats de Twitch y Kick, comandos, alertas y moderación", s["bot"]["pid"], null]),
    ];
    if let Ok(Value::Array(l)) = call("nucleo", "GET", "/nucleo/partes", &Value::Null) {
        all.extend(l);
    }
    all
}

fn wanted() -> Option<(u16, bool)> {
    let c = read_json(&super::dir().join("config.json"))?;
    Some((c["panel_port"].as_u64().unwrap_or(8080) as u16, c["panel_lan"] == true))
}

pub fn main() {
    let _ = config("config.json"); // la primera vez la crea
    let start = wanted().unwrap_or((8080, false));
    let mut tries = 0;
    let (l, port) = loop {
        // si se acaba de caer, el puerto de siempre se libera en un momento; si lo usa otro programa, el que sigue
        let port = if tries < 10 { start.0 } else { win::free_port(start.0) };
        let on = if start.1 { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
        if win::free_port(port) == port
            && let Ok(l) = TcpListener::bind((on, port))
        {
            break (l, port);
        }
        tries += 1;
        std::thread::sleep(Duration::from_millis(500));
    };
    if port != start.0 {
        log(&format!("El puerto {} está ocupado: el panel quedó en el {port}.", start.0));
    }
    let p = Panel { port, lan: start.1, key: super::token(24) };
    if let Err(e) = super::publish("panel", port, &p.key) {
        log(&e);
        win::exit_now(1);
    }
    log(&format!("Panel en http://127.0.0.1:{port}"));
    std::thread::spawn(move || http::serve(l, move |q| p.answer(q)));
    safe::keep("El título según la escena", scenes::watch);
    safe::keep("La config del panel", move || {
        loop {
            std::thread::sleep(Duration::from_secs(2));
            if wanted().is_some_and(|w| w != start) {
                win::exit_now(guardian::AGAIN); // otro puerto, o se prendió el acceso desde el celular
            }
        }
    });
    guardian::stay();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn who_gets_in() {
        let _alone = super::super::tests::ALONE.lock();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let p = Panel { port, lan: false, key: "clave".into() };
        std::thread::spawn(move || http::serve(l, move |q| p.answer(q)));
        let send = |head: &str, body: &str| {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(c, "{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            let mut s = vec![];
            c.read_to_end(&mut s).unwrap();
            let s = String::from_utf8_lossy(&s).into_owned();
            (s[9..12].parse::<u16>().unwrap(), s)
        };
        let get = |path: &str| send(&format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}"), "");
        let post = |path: &str, head: &str, body: &str| send(&format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}{head}"), body);
        for p in PAGES.iter().chain(&["/pantalla/abc1", "/piezas.js", "/llms.txt", "/api/bot", "/api/config", "/api/pantallas", "/api/eventos", "/api/canal/escenas", "/api/metricas"]) {
            assert_eq!(get(p).0, 200, "{p}");
        }
        assert!(get("/piezas.js").1.contains("window.PIEZAS_ESQUEMA = {"));
        for p in ["/nada", "/pantalla/..%2fx", "/assets/../index.html", "/imagenes/..%5c..%5cconfig.json"] {
            assert_eq!(get(p).0, 404, "{p}");
        }
        assert_eq!(send("GET / HTTP/1.1\r\nHost: malo.com", "").0, 403);
        assert_eq!(get("/api/eventos?desde=x").0, 400);
        assert_eq!(get("/mcp").0, 405);
        assert_eq!(post("/api/pantallas/textos", "", "{}").0, 403); // sin X-Panel
        assert_eq!(post("/api/pantallas/textos", "\r\nX-Panel: 1", "{\"tema\":\"Ranked\"}").0, 200);
        assert_eq!(post("/api/pantallas/textos", "\r\nX-Panel: 1", "{roto").0, 400);
        assert_eq!(post("/api/abrir", "\r\nX-Panel: 1", "{\"url\":\"file:///c:/x\"}").0, 400);
        assert_eq!(post("/salir", "\r\nX-Kit: otra", "").0, 403);
        let ping = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
        assert_eq!(post("/mcp", "\r\nContent-Type: application/json", ping).0, 200);
        assert_eq!(post("/mcp", "\r\nContent-Type: text/plain", ping).0, 415);
        assert_eq!(post("/mcp", "\r\nContent-Type: application/json\r\nOrigin: https://malo.com", ping).0, 403);
        assert_eq!(post("/api/pantallas/imagen?a%20b.png", "\r\nX-Panel: 1", "datos").0, 200);
        assert!(get("/imagenes/a%20b.png").1.ends_with("datos"));
        assert_eq!(post("/api/pantallas/imagen?a.svg", "\r\nX-Panel: 1", "datos").0, 400);
    }
}
