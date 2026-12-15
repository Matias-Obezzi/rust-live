//! Título, categoría, idioma y etiquetas del stream en Twitch y Kick, con tu cuenta (no la del bot).
use super::http::form;
use super::net::{self, Fail, Net};
use super::{Res, bot_dir, config, dir, read_json, str_of, write_json};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub const BOTH: [&str; 2] = ["twitch", "kick"];
const LANGUAGES: [&str; 4] = ["es", "en", "pt", "other"];
/// El máximo de Twitch; Kick acepta eso también.
const MAX_TITLE: usize = 140;
const MAX_PRESETS: usize = 30;

/// Dónde queda la sesión. No compartir: con esto se cambia tu canal.
pub fn token_file(platform: &str) -> PathBuf {
    bot_dir().join(if platform == "twitch" { "token-canal.json" } else { "token-canal-kick.json" })
}

pub fn cap(platform: &str) -> &'static str {
    if platform == "twitch" { "Twitch" } else { "Kick" }
}

/// `s` mide entre `min` y `max` y todas sus letras pasan `f`.
pub fn fits(s: &str, min: usize, max: usize, f: impl Fn(char) -> bool) -> bool {
    (min..=max).contains(&s.chars().count()) && s.chars().all(f)
}

/// Pide una sesión nueva, salvo que otro ya lo haya hecho mientras este esperaba: los refresh token son de un solo uso.
pub fn refresh(platform: &str, file: &std::path::Path, used: &str) -> Net<()> {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock();
    let mut t = read_json(file).ok_or(Fail::Missing)?;
    if str_of(&t, "access_token") != used {
        return Ok(());
    }
    let c = config("bot/config.json")?;
    let mut fields = vec![("grant_type", "refresh_token"), ("refresh_token", str_of(&t, "refresh_token"))];
    let url = if platform == "twitch" {
        fields.push(("client_id", str_of(&c, "client_id")));
        "https://id.twitch.tv/oauth2/token"
    } else {
        fields.extend([("client_id", str_of(&c, "kick_client_id")), ("client_secret", str_of(&t, "client_secret"))]);
        "https://id.kick.com/oauth/token"
    };
    let n = match net::post_form(url, &fields) {
        Ok(n) => n,
        // el bot y el panel usan la misma sesión desde dos procesos: si el otro la acaba de renovar, vale la suya
        Err(_) if read_json(file).is_some_and(|t| str_of(&t, "access_token") != used) => return Ok(()),
        Err(Fail::Http(400 | 401, _)) => return Err(Fail::Expired),
        Err(e) => return Err(e),
    };
    let new = n["access_token"].as_str().ok_or("la respuesta no trae la sesión")?;
    t["access_token"] = new.into();
    if let Some(r) = n["refresh_token"].as_str() {
        t["refresh_token"] = r.into();
    }
    Ok(write_json(file, &t)?)
}

/// Un pedido a la API con la sesión de `file`; si venció, la renueva y prueba de nuevo.
pub fn api_with(platform: &str, file: &std::path::Path, method: &str, path: &str, body: Option<&Value>) -> Net<Value> {
    let mut again = true;
    loop {
        let t = read_json(file).ok_or(Fail::Missing)?;
        let used = str_of(&t, "access_token");
        let auth = format!("Bearer {used}");
        let mut headers = vec![("Authorization", auth.as_str()), ("Accept", "application/json")];
        let c = config("bot/config.json")?;
        let url = if platform == "twitch" {
            headers.push(("Client-Id", str_of(&c, "client_id")));
            format!("https://api.twitch.tv/helix/{path}")
        } else {
            format!("https://api.kick.com/public/{path}")
        };
        let body = body.map(|b| b.to_string());
        if body.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        match net::fetch(method, &url, &headers, body.as_ref().map(|b| b.as_bytes())) {
            Err(Fail::Http(401, _)) if again => {
                refresh(platform, file, used)?;
                again = false;
            }
            r => return r,
        }
    }
}

fn api(platform: &str, method: &str, path: &str, body: Option<&Value>) -> Net<Value> {
    api_with(platform, &token_file(platform), method, path, body)
}

/// El error en palabras, con lo que dice la plataforma si lo dice.
fn reason(platform: &str, e: &Fail) -> String {
    let name = cap(platform);
    match e {
        Fail::Missing => format!("Falta conectar tu cuenta de {name}: andá a Ajustes → Plataformas"),
        Fail::Expired => format!("Venció tu sesión de {name}: conectala de nuevo en Ajustes → Plataformas"),
        Fail::Io(e) => format!("No pude hablar con {name}: {e}"),
        Fail::Http(code, text) => {
            let said = serde_json::from_str::<Value>(text).ok().and_then(|v| v["message"].as_str().map(String::from)).unwrap_or_default();
            let detail = if matches!(code, 401 | 403) || (*code == 400 && said.is_empty()) {
                let app = if platform == "kick" { "Revisá que la app de Kick tenga los permisos del canal y " } else { "" };
                format!("la sesión venció o no tiene permiso. {app}conectala de nuevo")
            } else {
                said
            };
            format!("{name} respondió {code}{}", if detail.is_empty() { detail } else { format!(": {detail}") })
        }
    }
}

fn my_id() -> Net<String> {
    let t = read_json(&token_file("twitch")).ok_or(Fail::Missing)?;
    Ok(t["user_id"].as_str().ok_or("la sesión está incompleta")?.into())
}

fn first(v: &Value) -> Net<&Value> {
    v["data"].get(0).ok_or("no encontré el canal".into())
}

/// Lo que tiene puesto cada canal ahora.
pub fn read() -> Value {
    let twitch = || -> Net<Value> {
        let v = api("twitch", "GET", &format!("channels?broadcaster_id={}", my_id()?), None)?;
        let c = first(&v)?;
        Ok(json!({ "titulo": c["title"], "categoria": { "id": c["game_id"], "nombre": c["game_name"] },
            "idioma": c["broadcaster_language"], "etiquetas": c["tags"].as_array().cloned().unwrap_or_default() }))
    };
    let kick = || -> Net<Value> {
        let v = api("kick", "GET", "v1/channels", None)?; // sin parámetros devuelve el canal de la sesión
        let c = first(&v)?;
        let (cat, s) = (&c["category"], &c["stream"]);
        // sin stream, la API de Kick devuelve el título y la categoría vacíos
        Ok(json!({ "titulo": c["stream_title"], "categoria": { "id": cat["id"], "nombre": str_of(cat, "name") }, "idioma": str_of(s, "language"),
            "etiquetas": s["custom_tags"].as_array().cloned().unwrap_or_default(), "en_vivo": s["is_live"] == true }))
    };
    let or = |p, r: Net<Value>| r.unwrap_or_else(|e| json!({ "error": reason(p, &e) }));
    json!({ "twitch": or("twitch", twitch()), "kick": or("kick", kick()) })
}

/// Categorías que coinciden en cada plataforma: cada una tiene sus propios ids.
pub fn search(text: &str) -> Value {
    let text: String = text.trim().chars().take(100).collect();
    let mut r = json!({ "twitch": [], "kick": [] });
    if text.chars().count() < 3 {
        return r; // Kick pide al menos 3 letras
    }
    for (p, path) in [("twitch", format!("search/categories?{}", form(&[("query", &text), ("first", "10")]))), ("kick", format!("v2/categories?{}", form(&[("name", &text), ("limit", "10")])))] {
        match api(p, "GET", &path, None) {
            Ok(v) => r[p] = v["data"].as_array().into_iter().flatten().map(|c| json!({ "id": c["id"], "nombre": c["name"] })).collect(),
            Err(e) => r[format!("error_{p}")] = reason(p, &e).into(),
        }
    }
    r
}

/// Lo que manda la web, revisado.
struct Wanted {
    title: String,
    language: String,
    tags: Vec<String>,
    /// Plataformas elegidas, con su categoría si hay que cambiarla.
    on: Vec<(&'static str, Option<String>)>,
}

/// Un id que puede venir como texto o como número.
fn id_text(v: &Value) -> String {
    v.as_str().map_or_else(|| if v.is_null() { String::new() } else { v.to_string() }, String::from)
}

fn check(v: &Value) -> Res<Wanted> {
    if !v.is_object() {
        return Err("Pedido inválido.".into());
    }
    let title = v["titulo"].as_str().unwrap_or("").trim();
    if !fits(title, 1, MAX_TITLE, |_| true) {
        return Err(format!("El título tiene que tener entre 1 y {MAX_TITLE} caracteres."));
    }
    if v["titulo"].as_str().unwrap_or("").contains(|c: char| c.is_ascii_control()) {
        return Err("El título no puede tener saltos de línea.".into());
    }
    let language = v["idioma"].as_str().filter(|l| LANGUAGES.contains(l)).ok_or("Elegí un idioma de la lista.")?;
    let tags = v["etiquetas"].as_array().filter(|t| t.len() <= 10).ok_or("Hasta 10 etiquetas.")?;
    let mut clean: Vec<String> = vec![];
    for t in tags {
        // la regla de Twitch: sin espacios ni signos, hasta 25. Kick acepta lo mismo
        let Some(s) = t.as_str().filter(|s| fits(s, 1, 25, char::is_alphanumeric)) else {
            return Err(format!("\"{}\": cada etiqueta va sin espacios ni signos, hasta 25 letras o números.", id_text(t)));
        };
        if clean.iter().any(|c| c.to_lowercase() == s.to_lowercase()) {
            return Err("Hay una etiqueta repetida.".into());
        }
        clean.push(s.into());
    }
    let chosen = v["plataformas"].as_array().filter(|l| !l.is_empty()).ok_or("Elegí al menos una plataforma.")?;
    if chosen.iter().any(|p| !BOTH.iter().any(|b| p == b)) {
        return Err("Elegí al menos una plataforma.".into());
    }
    let mut on = vec![];
    for p in BOTH.into_iter().filter(|b| chosen.iter().any(|p| p == b)) {
        let c = id_text(&v["categorias"][p]);
        if !c.is_empty() && !fits(&c, 1, 12, |c| c.is_ascii_digit()) {
            return Err(format!("Categoría inválida en {p}."));
        }
        on.push((p, Some(c).filter(|c| !c.is_empty()))); // sin categoría elegida, esa plataforma la deja como está
    }
    Ok(Wanted { title: title.into(), language: language.into(), tags: clean, on })
}

fn change(platform: &str, body: &Value) -> Net<()> {
    let path = if platform == "twitch" { format!("channels?broadcaster_id={}", my_id()?) } else { "v1/channels".into() };
    api(platform, "PATCH", &path, Some(body)).map(|_| ())
}

/// Cambia cada plataforma elegida. Devuelve el resultado de cada una: si una falla, la otra igual se cambia.
pub fn save(v: &Value) -> Res<Value> {
    let w = check(v)?;
    let mut r = json!({});
    for (p, category) in &w.on {
        let body = if *p == "twitch" {
            let mut b = json!({ "title": w.title, "broadcaster_language": w.language, "tags": w.tags });
            if let Some(c) = category {
                b["game_id"] = c.as_str().into();
            }
            b
        } else {
            // Kick no deja cambiar el idioma por API: queda el del canal
            let mut b = json!({ "stream_title": w.title, "custom_tags": w.tags });
            if let Some(c) = category {
                b["category_id"] = c.parse::<i64>().unwrap_or(0).into();
            }
            b
        };
        r[*p] = match change(p, &body) {
            Ok(()) => json!({ "ok": true }),
            Err(e) => json!({ "ok": false, "error": reason(p, &e) }),
        };
    }
    Ok(r)
}

/// !titulo y !juego de los mods: cambia solo eso, en cada plataforma con sesión conectada. Devuelve el texto para el chat, sin
/// repetir lo que escribió el mod (el bot nunca repite texto del chat).
pub fn from_chat(title: bool, value: &str) -> String {
    let on: Vec<&str> = BOTH.into_iter().filter(|p| token_file(p).exists()).collect();
    let value = value.trim();
    if value.is_empty() {
        return if title { "Uso: !titulo <título nuevo>" } else { "Uso: !juego <categoría>" }.into();
    }
    if on.is_empty() {
        return "No pude: falta conectar la cuenta del canal en Ajustes → Plataformas".into();
    }
    if title && !fits(value, 1, MAX_TITLE, |c| !c.is_ascii_control()) {
        return format!("El título va hasta {MAX_TITLE} caracteres");
    }
    let found = if title { Value::Null } else { search(value) };
    let (mut done, mut errors, mut names): (Vec<&str>, Vec<String>, Vec<String>) = Default::default();
    for p in on {
        let body = if title {
            json!({ (if p == "twitch" { "title" } else { "stream_title" }): value })
        } else {
            let list = found[p].as_array().cloned().unwrap_or_default();
            // el nombre exacto si está; si no, lo primero que da la búsqueda
            let Some(c) = list.iter().find(|x| str_of(x, "nombre").to_lowercase() == value.to_lowercase()).or(list.first()) else {
                let e = found[format!("error_{p}")].as_str().map(String::from);
                errors.push(e.unwrap_or(format!("{}: no encontré esa categoría", cap(p))));
                continue;
            };
            names.push(str_of(c, "nombre").into());
            json!({ (if p == "twitch" { "game_id" } else { "category_id" }): c["id"] })
        };
        match change(p, &body) {
            Ok(()) => done.push(cap(p)),
            Err(e) => errors.push(reason(p, &e)),
        }
    }
    names.dedup();
    let mut all = vec![];
    if !done.is_empty() {
        let what = if title { "Título cambiado".into() } else { format!("Categoría: {}", names.join(" / ")) };
        all.push(format!("{what} en {}", done.join(" y ")));
    }
    all.extend(errors);
    all.join(". ")
}

fn presets_file() -> PathBuf {
    dir().join("presets-canal.json")
}

pub fn presets() -> Vec<Value> {
    read_json(&presets_file()).and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

/// Guarda (o reemplaza, si ya hay uno con ese nombre) un preset de título, categoría, idioma y etiquetas.
pub fn save_preset(v: &Value) -> Res<()> {
    let name = v["nombre"].as_str().unwrap_or("").trim();
    if !fits(name, 1, 40, |_| true) {
        return Err("El preset necesita un nombre de hasta 40 caracteres.".into());
    }
    if !v["categorias"].is_null() && !v["categorias"].is_object() {
        return Err("Pedido inválido.".into());
    }
    let (mut categories, mut ids) = (Map::new(), Map::new());
    for p in BOTH {
        let c = &v["categorias"][p];
        if c.is_null() {
            continue;
        }
        let label = c["nombre"].as_str().ok_or(format!("Categoría inválida en {p}."))?;
        let id = id_text(&c["id"]);
        categories.insert(p.into(), json!({ "id": id, "nombre": label.chars().take(100).collect::<String>() }));
        ids.insert(p.into(), id.into());
    }
    // las mismas reglas que al cambiar el canal: un preset que no se puede aplicar no sirve
    let mut whole = v.clone();
    whole["plataformas"] = json!(BOTH);
    whole["categorias"] = ids.into();
    let w = check(&whole)?;
    let mut list = presets();
    list.retain(|p| p["nombre"] != name);
    if list.len() >= MAX_PRESETS {
        return Err(format!("Hasta {MAX_PRESETS} presets: borrá alguno."));
    }
    list.push(json!({ "nombre": name, "titulo": w.title, "idioma": w.language, "etiquetas": w.tags, "categorias": categories }));
    write_json(&presets_file(), &list.into())
}

pub fn delete_preset(name: &str) -> Res<()> {
    let mut list = presets();
    list.retain(|p| p["nombre"] != name);
    write_json(&presets_file(), &list.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_and_tags_are_checked() {
        let ok = json!({ "titulo": " Hola ", "idioma": "es", "etiquetas": ["Español", "fps"], "plataformas": ["kick", "twitch"], "categorias": { "twitch": "509658", "kick": null } });
        let w = check(&ok).unwrap();
        assert_eq!((w.title.as_str(), w.on), ("Hola", vec![("twitch", Some("509658".into())), ("kick", None)]));
        for (k, bad) in [
            ("titulo", json!("")),
            ("titulo", json!("a".repeat(141))),
            ("titulo", json!("dos\nlíneas")),
            ("idioma", json!("xx")),
            ("etiquetas", json!(["con espacio"])),
            ("etiquetas", json!(["Uno", "uno"])),
            ("etiquetas", json!(["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"])),
            ("plataformas", json!([])),
            ("plataformas", json!(["youtube"])),
            ("categorias", json!({ "kick": "1;drop" })),
        ] {
            let mut v = ok.clone();
            v[k] = bad;
            assert!(check(&v).is_err(), "{k}");
        }
    }

    #[test]
    fn presets_are_replaced_by_name() {
        let _alone = super::super::tests::ALONE.lock();
        let _ = std::fs::remove_file(presets_file());
        let mut p = json!({ "nombre": "Ranked", "titulo": "Uno", "idioma": "es", "etiquetas": [], "categorias": { "kick": { "id": 15, "nombre": "Just Chatting" } } });
        save_preset(&p).unwrap();
        p["titulo"] = "Dos".into();
        save_preset(&p).unwrap();
        assert_eq!(presets().len(), 1);
        assert_eq!((&presets()[0]["titulo"], &presets()[0]["categorias"]["kick"]["id"]), (&json!("Dos"), &json!("15")));
        p["titulo"] = "".into();
        assert!(save_preset(&p).is_err());
        delete_preset("Ranked").unwrap();
        assert!(presets().is_empty());
    }
}
