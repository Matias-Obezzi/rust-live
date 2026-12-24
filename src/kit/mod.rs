//! Lo que sale en vivo: delay, multistream, bot, chat, pantallas y título. Cada parte corre en su proceso (el mismo .exe con otra
//! opción, ver guardian.rs) y se hablan por HTTP local: cada una publica su puerto y una clave en su archivo `<parte>.json`.
pub mod accounts;
pub mod bot;
pub mod botcfg;
pub mod channel;
pub mod core;
pub mod deck;
pub mod flv;
pub mod http;
pub mod mcp;
pub mod metrics;
pub mod net;
pub mod outputs;
pub mod panel;
pub mod priority;
pub mod rtmp;
pub mod scenes;
pub mod screens;

use crate::model;
use http::{Reply, Request};
use include_dir::{Dir, include_dir};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// Las páginas: el panel armado (`npm run build` en panel/ui) y las pantallas para la fuente de navegador.
pub static WEB: Dir = include_dir!("$CARGO_MANIFEST_DIR/panel/web");
pub static DECK: Dir = include_dir!("$CARGO_MANIFEST_DIR/panel/recursos/streamdock");
pub const GUIDE: &str = include_str!("../../llms.txt");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub type Res<T> = Result<T, String>;

/// Donde están la config, las cuentas y los videos.
pub fn dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = match model::load().settings.kit.data.trim() {
            "" => home(&model::data_dir()),
            d => d.into(),
        };
        let _ = std::fs::create_dir_all(d.join("bot"));
        d
    })
}

/// La carpeta de siempre, salvo que haya quedado la de antes de renombrarla.
fn home(data: &Path) -> PathBuf {
    let (new, old) = (data.join("plataformas"), data.join(OLD));
    if old.exists() && !new.exists() { old } else { new }
}

/// Le pone a la carpeta su nombre de ahora. La llama el guardián antes de abrir las partes: así todas usan la misma. Si no se
/// puede (algo la está usando), se sigue con la de antes y se prueba la próxima vez.
// shortcut: se puede borrar, con OLD, cuando nadie venga de una versión anterior a diciembre de 2026
pub fn move_home(data: &Path) {
    let old = home(data);
    if old.ends_with(OLD)
        && let Err(e) = std::fs::rename(&old, data.join("plataformas"))
    {
        crate::log(&format!("La carpeta {} sigue con el nombre de antes: {e}", old.display()));
    }
}
const OLD: &str = "stream-kit";

pub fn now() -> f64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0., |d| d.as_secs_f64())
}

/// Una clave al azar, que va bien en una URL.
pub fn token(bytes: usize) -> String {
    crate::obsws::random(bytes).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

/// Un id corto: 8 letras y números.
pub fn short_id() -> String {
    crate::obsws::random_bytes(4).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// Entero o nada: si se corta en el medio, queda el de antes.
pub fn write_json(p: &Path, v: &Value) -> Res<()> {
    static TURN: Mutex<()> = Mutex::new(()); // dos hilos con el mismo .tmp se lo pisarían
    let _turn = TURN.lock();
    let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
    let text = serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?;
    let fail = |e: std::io::Error| format!("No se pudo guardar {}: {e}", p.display());
    std::fs::write(&tmp, text).map_err(fail)?;
    let mut tries = 0;
    while let Err(e) = std::fs::rename(&tmp, p) {
        tries += 1;
        if tries > 20 {
            let _ = std::fs::remove_file(&tmp);
            return Err(fail(e));
        }
        std::thread::sleep(Duration::from_millis(10)); // justo lo está leyendo otro
    }
    Ok(())
}

/// La config de una parte. La primera vez se crea con la de ejemplo.
pub fn config(name: &str) -> Res<Value> {
    let p = dir().join(name);
    if !p.exists() {
        let example = match name {
            "config.json" => include_str!("../../panel/recursos/ejemplos/config.json"),
            _ => include_str!("../../panel/recursos/ejemplos/bot/config.json"),
        };
        std::fs::write(&p, example).map_err(|e| format!("No se pudo crear {}: {e}", p.display()))?;
    }
    read_json(&p).filter(Value::is_object).ok_or_else(|| format!("No pude leer {}: está roto.", p.display()))
}

pub fn bot_dir() -> PathBuf {
    dir().join("bot")
}

pub fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

// ------------------------------------------------------------------ hablar entre las partes

/// Atiende a las otras partes: puerto libre y clave nueva, publicados en `<name>.json`. Solo contesta con la clave.
pub fn listen(name: &str, f: impl Fn(&mut Request) -> Reply + Send + Sync + 'static) -> Res<()> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let key = token(24);
    publish(name, l.local_addr().map_err(|e| e.to_string())?.port(), &key)?;
    std::thread::spawn(move || {
        http::serve(l, move |q| {
            if q.header("X-Kit") != key {
                return Reply::empty(403);
            }
            if q.path == "/salir" {
                leave_soon(0);
            }
            f(q)
        });
    });
    Ok(())
}

pub fn publish(name: &str, port: u16, key: &str) -> Res<()> {
    write_json(&dir().join(format!("{name}.json")), &json!({ "port": port, "key": key, "pid": std::process::id() }))
}

/// Un pedido a otra parte: código, tipo y cuerpo. `None` si no contesta (se cayó y está por volver).
pub fn ask(name: &str, method: &str, path: &str, body: &[u8], wait: u64) -> Option<(u16, String, Vec<u8>)> {
    let to = read_json(&dir().join(format!("{name}.json")))?;
    let port = to["port"].as_u64()? as u16;
    let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(wait))).ok()?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Kit: {}\r\nX-Panel: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        str_of(&to, "key"),
        body.len()
    );
    s.write_all(&[head.as_bytes(), body].concat()).ok()?;
    let mut r = vec![];
    s.read_to_end(&mut r).ok()?;
    let cut = r.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&r[..cut]).into_owned();
    let kind = head.lines().find_map(|l| l.strip_prefix("Content-Type: ")).unwrap_or("application/json").to_string();
    Some((head.split(' ').nth(1)?.parse().ok()?, kind, r.split_off(cut + 4)))
}

/// Lo mismo con JSON de ida y de vuelta; el error viene en palabras.
pub fn call(name: &str, method: &str, path: &str, body: &Value) -> Res<Value> {
    let b = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
    let (code, _, b) = ask(name, method, path, &b, 40).ok_or("no contesta: si se cayó, vuelve sola en unos segundos.")?;
    let v: Value = serde_json::from_slice(&b).unwrap_or_default();
    if code < 300 { Ok(v) } else { Err(v["error"].as_str().map_or(format!("respondió {code}"), String::from)) }
}

/// Que esta parte termine. Con `guardian::AGAIN` la vuelven a levantar enseguida, con la config nueva.
pub fn leave_soon(code: i32) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800)); // que salga la respuesta y cierren los ffmpeg
        crate::win::exit_now(code);
    });
}

/// Trae los datos de otra carpeta: config, cuentas, pantallas, imágenes y videos.
pub fn import(from: &Path) -> Res<()> {
    if !from.join("config.json").exists() {
        return Err("Esa no es una carpeta de datos: adentro tiene que estar config.json.".into());
    }
    let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if same(from, dir()) {
        return Err("Esos datos ya son los que se están usando.".into());
    }
    let fail = |e: std::io::Error| format!("No se pudo copiar: {e}");
    let copy = |rel: &str| -> Res<()> {
        let (a, b) = (from.join(rel), dir().join(rel));
        if a.is_dir() {
            std::fs::create_dir_all(&b).map_err(fail)?;
            for f in std::fs::read_dir(&a).map_err(fail)?.flatten().filter(|f| f.path().is_file()) {
                std::fs::copy(f.path(), b.join(f.file_name())).map_err(fail)?;
            }
        } else if a.is_file() {
            if b.exists() {
                std::fs::copy(&b, b.with_extension("antes.json")).map_err(fail)?; // lo que había no se pierde
            }
            std::fs::copy(&a, &b).map_err(fail)?;
        }
        Ok(())
    };
    for f in ["config.json", "pantallas.json", "textos.json", "temas.json", "presets-canal.json", "escenas-canal.json", "videos", "imagenes"] {
        copy(f)?;
    }
    for f in ["config.json", "token.json", "token-kick.json", "token-canal.json", "token-canal-kick.json", "apoyos.json", "eventos.json"] {
        copy(&format!("bot/{f}"))?;
    }
    // el video de espera ya se copió: que no siga dependiendo de la otra carpeta
    let mut c = config("config.json")?;
    if let Ok(rest) = Path::new(str_of(&c, "filler_file")).strip_prefix(from) {
        c["filler_file"] = dir().join(rest).to_string_lossy().into();
        write_json(&dir().join("config.json"), &c).map_err(|e| format!("No se pudo copiar: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Para las pruebas que escriben las mismas configs.
    pub static ALONE: Mutex<()> = Mutex::new(());

    #[test]
    fn the_old_folder_is_renamed_once() {
        let d = std::env::temp_dir().join(format!("rust-live-{}", short_id()));
        let write = |f: &str, t: &str| {
            std::fs::create_dir_all(d.join(f)).unwrap();
            std::fs::write(d.join(f).join("config.json"), t).unwrap();
        };
        assert!(home(&d).ends_with("plataformas")); // instalación nueva
        write(OLD, "mio");
        assert!(home(&d).ends_with(OLD));
        move_home(&d);
        assert!(home(&d).ends_with("plataformas") && !d.join(OLD).exists());
        write(OLD, "otro"); // aparece de nuevo: no pisa lo que ya está
        move_home(&d);
        assert_eq!(std::fs::read_to_string(home(&d).join("config.json")).unwrap(), "mio");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn parts_talk_only_with_the_key() {
        listen("prueba", |q| Reply::json(json!({ "path": q.path, "body": q.json().unwrap_or_default() }))).unwrap();
        assert_eq!(call("prueba", "POST", "/x", &json!({ "a": 1 })).unwrap(), json!({ "path": "/x", "body": { "a": 1 } }));
        let mut other = read_json(&dir().join("prueba.json")).unwrap();
        other["key"] = "otra".into();
        write_json(&dir().join("prueba2.json"), &other).unwrap();
        assert_eq!(call("prueba2", "GET", "/x", &Value::Null), Err("respondió 403".into()));
        assert!(call("nadie", "GET", "/x", &Value::Null).is_err());
    }

    #[test]
    fn many_threads_can_save_the_same_file() {
        let p = dir().join("muchos.json");
        std::thread::scope(|s| {
            for i in 0..8 {
                let p = &p;
                s.spawn(move || (0..20).for_each(|_| write_json(p, &json!({ "i": i })).unwrap()));
            }
        });
        assert!(read_json(&p).unwrap()["i"].is_number());
    }
}
