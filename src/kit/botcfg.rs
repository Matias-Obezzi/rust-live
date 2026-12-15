//! Lo que el panel necesita del bot: leer y guardar su config, ver cómo está y mandarle órdenes.
use super::channel::fits;
use super::{Res, bot_dir, call, config, dir, now, read_json, str_of, write_json};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

/// El bot escribe su estado cada 5 s.
pub const NO_SIGNAL: f64 = 20.;
/// El máximo de Twitch y Kick.
const MAX_MESSAGE: usize = 500;
const EDITABLE: [&str; 5] = ["comandos", "espera_lista_comandos", "timers", "banear_frases", "no_banear"];

/// Cambia la config del bot. De a uno por vez: la tocan los logins y la pantalla del bot.
pub fn change(f: impl FnOnce(&mut Value)) -> Res<()> {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock();
    let before = config("bot/config.json")?;
    let mut c = before.clone();
    f(&mut c);
    if c == before { Ok(()) } else { write_json(&dir().join("bot/config.json"), &c) }
}

/// Si no estaba corriendo, el guardián ya lo está levantando.
pub fn restart() {
    let _ = call("bot", "POST", "/reiniciar", &Value::Null);
}

fn message(v: &Value, what: &str) -> Res<String> {
    let t = v.as_str().ok_or(format!("{what}: tiene que ser texto."))?.trim();
    if !fits(t, 1, MAX_MESSAGE, |_| true) {
        return Err(format!("{what}: tiene que tener entre 1 y {MAX_MESSAGE} caracteres."));
    }
    if t.contains(|c: char| c.is_ascii_control()) {
        return Err(format!("{what}: no puede tener saltos de línea.")); // en el chat de Twitch sería otra orden
    }
    if t.starts_with(['/', '.']) {
        return Err(format!("{what}: no puede empezar con / ni con punto.")); // el chat los toma como comandos: /ban, .ban
    }
    Ok(t.into())
}

fn whole(v: &Value, min: i64, max: i64, what: &str) -> Res<i64> {
    let n = v.as_f64().filter(|n| n.fract() == 0. && (min as f64..=max as f64).contains(n));
    n.map(|n| n as i64).ok_or(format!("{what}: tiene que ser un número entero entre {min} y {max}."))
}

fn phrases(v: &Value, what: &str) -> Res<Vec<String>> {
    let l = v.as_array().filter(|l| l.len() <= 200).ok_or(format!("{what}: revisá la lista."))?;
    l.iter()
        .map(|f| {
            let f = f.as_str().filter(|f| fits(f, 0, 100, |_| true)).ok_or(format!("{what}: cada una puede tener hasta 100 caracteres."))?;
            // el bot ignora signos y mayúsculas: con menos de 4 letras o números, una frase banearía a medio chat
            if f.nfkd().flat_map(char::to_lowercase).filter(char::is_ascii_alphanumeric).count() < 4 {
                return Err(format!("{what}: \"{f}\" es muy corta. Tiene que tener al menos 4 letras o números."));
            }
            Ok(f.trim().to_string())
        })
        .collect()
}

/// Solo los campos editables, listos para guardar.
fn check(v: &Value) -> Res<Value> {
    let given = v["comandos"].as_object().ok_or("Pedido inválido.")?;
    if given.len() > 100 {
        return Err("Son demasiados comandos: el máximo es 100.".into());
    }
    let mut commands = serde_json::Map::new();
    for (name, c) in given {
        let name = name.trim().to_lowercase();
        if !name.strip_prefix('!').is_some_and(|n| fits(n, 1, 30, |c| c.is_alphanumeric() || c == '_')) {
            return Err(format!("\"{name}\": un comando empieza con ! y sigue con letras o números, sin espacios."));
        }
        match name.as_str() {
            "!comandos" => return Err("!comandos ya existe: el bot lo arma solo con la lista.".into()),
            "!clip" => return Err("!clip ya existe: crea un clip en Twitch.".into()),
            "!titulo" | "!título" | "!juego" | "!categoria" | "!categoría" => return Err(format!("{name} ya existe: los mods cambian con eso el título o la categoría.")),
            _ if commands.contains_key(&name) => return Err(format!("{name} está dos veces.")),
            _ => {}
        }
        let ok = json!({ "respuesta": message(&c["respuesta"], &name)?, "espera": whole(&c["espera"], 0, 3600, &format!("Espera de {name}"))? });
        commands.insert(name, ok);
    }
    let all: Vec<&str> = commands.keys().map(String::as_str).collect();
    if !fits(&format!("Comandos: {}", all.join(" ")), 0, MAX_MESSAGE, |_| true) {
        return Err("La lista de !comandos no entra en un mensaje: acortá nombres o quitá alguno.".into());
    }
    let timers = v["timers"].as_array().filter(|t| t.len() <= 20).ok_or("Mensajes automáticos: revisá la lista, el máximo es 20.")?;
    let timers = timers
        .iter()
        .map(|t| Ok(json!({ "texto": message(&t["texto"], "Mensaje automático")?, "minutos": whole(&t["minutos"], 1, 240, "Minutos del mensaje automático")? })))
        .collect::<Res<Vec<Value>>>()?;
    Ok(json!({
        "comandos": commands,
        "espera_lista_comandos": whole(&v["espera_lista_comandos"], 0, 3600, "Espera de !comandos")?,
        "timers": timers,
        "banear_frases": phrases(&v["banear_frases"], "Frases que banean")?,
        "no_banear": phrases(&v["no_banear"], "Excepciones")?,
    }))
}

/// Si cambió algo, lo guarda y reinicia el bot.
pub fn save(v: &Value) -> Res<bool> {
    let new = check(v)?;
    let mut changed = false;
    change(|c| {
        for k in EDITABLE {
            changed |= c[k] != new[k];
            c[k] = new[k].clone(); // las cuentas y las claves quedan como estaban
        }
    })?;
    if changed {
        restart();
    }
    Ok(changed)
}

/// La última advertencia o error de bot.log, sin leer el archivo entero.
fn last_notice(p: &Path) -> String {
    let tail = || -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(p)?;
        let size = f.metadata()?.len();
        f.seek(SeekFrom::Start(size.saturating_sub(16384)))?;
        let mut b = vec![];
        f.read_to_end(&mut b)?;
        Ok(b)
    };
    let b = tail().unwrap_or_default();
    let text = String::from_utf8_lossy(&b);
    text.lines().rev().find(|l| matches!(l.split(' ').nth(2), Some("WARNING" | "ERROR" | "CRITICAL"))).unwrap_or("").into()
}

/// Lo que dice el bot, si está vivo.
pub fn bot_state() -> Option<Value> {
    read_json(&bot_dir().join("estado.json")).filter(|b| now() - b["actualizado"].as_f64().unwrap_or(0.) < NO_SIGNAL)
}

pub fn services() -> Value {
    read_json(&dir().join("servicios.json")).unwrap_or_default()
}

/// Con la config rota el estado se sigue viendo: es justo cuando más hace falta.
pub fn state() -> Value {
    let (alive, all) = (bot_state(), services());
    let b = alive.clone().unwrap_or_default();
    let none = json!({ "reinicios": 0, "ultimo_fallo": "" });
    let part = |k: &str| if all[k].is_object() { all[k].clone() } else { none.clone() };
    let mut bot = json!({ "vivo": alive.is_some(), "aviso": last_notice(&bot_dir().join("bot.log")),
        "viewers": if b["viewers"].is_object() { b["viewers"].clone() } else { json!({}) }, "ids": if b["ids"].is_object() { b["ids"].clone() } else { json!({}) } });
    for k in ["twitch", "kick", "follows", "moderacion"] {
        bot[k] = str_of(&b, k).into();
    }
    for (k, v) in part("bot").as_object().unwrap() {
        bot[k] = v.clone();
    }
    let (editable, error) = match config("bot/config.json") {
        Ok(c) => (EDITABLE.iter().map(|k| (k.to_string(), c[*k].clone())).collect::<serde_json::Map<_, _>>().into(), String::new()),
        Err(e) => (Value::Null, e),
    };
    json!({ "config": editable, "error": error, "bot": bot, "delay": part("delay"), "guardian": crate::win::guardian_alive() })
}

/// Sin `from`: lo último, para llenar el chat al abrirlo. Si no, solo lo que llegó después de ese id.
pub fn events(from: Option<i64>) -> Value {
    static LAST: Mutex<Vec<Value>> = Mutex::new(vec![]);
    let p = bot_dir().join("eventos.json");
    let mut list = LAST.lock();
    match read_json(&p) {
        Some(Value::Array(l)) => *list = l,
        _ if !p.exists() => list.clear(),
        _ => {} // lo están reemplazando justo ahora: vale lo último que se leyó
    }
    let id = |e: &Value| e["id"].as_i64().unwrap_or(0);
    let some: Vec<&Value> = match from {
        None => list[list.len().saturating_sub(200)..].iter().collect(),
        Some(f) => list.iter().filter(|e| id(e) > f).collect(),
    };
    json!({ "eventos": some, "ultimo": list.last().map_or(0, id) })
}

fn to_bot(method: &str, path: &str, v: &Value) -> Res<Value> {
    call("bot", method, path, v).map_err(|e| if e.starts_with("no contesta") { "El bot no contestó. Fijate en Inicio si está corriendo.".into() } else { e })
}

/// Borrar, timeout y ban desde la vista de chat. Los hace el bot, que tiene las sesiones de moderador.
pub fn act(v: &Value) -> Res<()> {
    let (action, platform) = (str_of(v, "accion"), str_of(v, "plataforma"));
    if !["borrar", "timeout", "banear", "desbanear"].contains(&action) || !["twitch", "kick"].contains(&platform) {
        return Err("Pedido inválido.".into());
    }
    let user: String = str_of(v, "usuario").chars().take(60).collect();
    let mut order = json!({ "accion": action, "plataforma": platform, "usuario": user });
    if action == "borrar" {
        let mid = v["mid"].as_str().filter(|m| fits(m, 1, 64, |c| c.is_ascii_alphanumeric() || c == '-'));
        order["mid"] = mid.ok_or("Ese mensaje no se puede borrar: no tiene id.")?.into();
    } else {
        let uid = v["uid"].as_str().map_or_else(|| v["uid"].to_string(), String::from); // Kick los da como número
        order["uid"] = Some(uid).filter(|u| fits(u, 1, 20, |c| c.is_ascii_digit())).ok_or("Ese usuario no tiene id.")?.into();
    }
    if action == "timeout" {
        order["minutos"] = whole(&v["minutos"], 1, 10080, "Minutos del timeout")?.into(); // el máximo de Kick: una semana
    }
    to_bot("POST", "/accion", &order).map(|_| ())
}

pub fn who() -> Res<Value> {
    to_bot("GET", "/quienes", &Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_good_configs_are_saved() {
        let ok = json!({ "comandos": { "!Redes ": { "respuesta": " Mis redes ", "espera": 15 } }, "espera_lista_comandos": 15,
            "timers": [{ "texto": "Escribí !redes", "minutos": 15 }], "banear_frases": ["streamboo"], "no_banear": [] });
        let c = check(&ok).unwrap();
        assert_eq!(c["comandos"], json!({ "!redes": { "respuesta": "Mis redes", "espera": 15 } }));
        for (path, bad) in [
            ("/comandos", json!({ "redes": { "respuesta": "a", "espera": 1 } })),
            ("/comandos", json!({ "!clip": { "respuesta": "a", "espera": 1 } })),
            ("/comandos", json!({ "!a": { "respuesta": "/ban alguien", "espera": 1 } })),
            ("/comandos", json!({ "!a": { "respuesta": "dos\nlíneas", "espera": 1 } })),
            ("/comandos", json!({ "!a": { "respuesta": "a", "espera": 1.5 } })),
            ("/comandos", json!({ "!a": { "respuesta": "a", "espera": true } })),
            ("/comandos", json!({ "!a": { "respuesta": "a", "espera": 1 }, "!A": { "respuesta": "a", "espera": 1 } })),
            ("/timers", json!([{ "texto": "a", "minutos": 0 }])),
            ("/banear_frases", json!(["a.b.c!"])),
            ("/no_banear", json!("streamboost")),
        ] {
            let mut v = ok.clone();
            *v.pointer_mut(path).unwrap() = bad.clone();
            assert!(check(&v).is_err(), "{bad}");
        }
    }

    #[test]
    fn orders_are_checked_before_reaching_the_bot() {
        for bad in [
            json!({ "accion": "otra", "plataforma": "twitch", "uid": "1" }),
            json!({ "accion": "borrar", "plataforma": "twitch", "mid": "a&b=c" }),
            json!({ "accion": "banear", "plataforma": "kick", "uid": "1 or 1" }),
            json!({ "accion": "timeout", "plataforma": "kick", "uid": 5, "minutos": 99999 }),
        ] {
            assert!(!act(&bad).unwrap_err().starts_with("El bot no"), "{bad}");
        }
    }
}
