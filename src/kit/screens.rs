//! Pantallas para la fuente de navegador: cada una es un lienzo con piezas (chat, alertas, marco, metas...) que se arma en
//! /pantallas y se ve en /pantalla/<id>. Las piezas se dibujan en la web (web/piezas.js); acá se guardan, se revisan y se juntan
//! los datos en vivo que usan.
use super::channel::{self, fits};
use super::{Res, WEB, bot_dir, botcfg, dir, now, read_json, short_id, str_of, write_json};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::LazyLock;

/// Fijos: así cualquier tema le sirve a cualquier pantalla.
const THEME_COLORS: [&str; 4] = ["texto", "fondo", "acento", "acento2"];
const MAX_IMAGE: u64 = 15 << 20;
/// De a un cambio por vez.
static TURN: Mutex<()> = Mutex::new(());

/// Qué opciones tiene cada pieza: lo comparten la web, el editor y el MCP. Las de animación son las mismas para todas: se suman a
/// cada pieza, con los valores de siempre de esa pieza.
pub static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let mut all: Map<String, Value> = serde_json::from_slice(WEB.get_file("piezas.json").expect("piezas.json").contents()).expect("piezas.json");
    let animation = all.shift_remove("_animacion").unwrap_or_default();
    for p in all.values_mut() {
        let p = p.as_object_mut().unwrap();
        let wanted = p.shift_remove("animacion").unwrap_or_default();
        let defaults = p.shift_remove("animacion_def").unwrap_or_default();
        for k in wanted.as_array().into_iter().flatten().filter_map(Value::as_str) {
            let mut o = animation["opciones"].as_array().unwrap().iter().find(|o| o["clave"] == k).unwrap().clone();
            if let Some(d) = defaults.get(k) {
                o["def"] = d.clone();
            }
            p["opciones"].as_array_mut().unwrap().push(o);
        }
    }
    all.into()
});

pub fn kinds() -> Vec<String> {
    SCHEMA.as_object().unwrap().keys().cloned().collect()
}

fn list(file: &str) -> Vec<Value> {
    read_json(&dir().join(file)).and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

pub fn all() -> Vec<Value> {
    list("pantallas.json")
}

fn is_id(s: &str) -> bool {
    fits(s, 1, 16, |c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn is_color(s: &str) -> bool {
    s.strip_prefix('#').is_some_and(|h| fits(h, 6, 6, |c| c.is_ascii_hexdigit()))
}

fn whole(v: &Value, min: i64, max: i64, what: &str) -> Res<i64> {
    let n = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| n.is_finite());
    Ok((n.ok_or(format!("{what} tiene que ser un número."))?.round() as i64).clamp(min, max))
}

/// Las opciones de una pieza, revisadas con piezas.json. Lo que falta toma el valor de siempre al dibujarse. Los textos se
/// muestran como texto, nunca como HTML.
fn options(kind: &str, op: &Value) -> Res<Value> {
    if op.is_null() {
        return Ok(json!({}));
    }
    let given = op.as_object().ok_or("Las opciones de una pieza van como un objeto.")?;
    let known = SCHEMA[kind]["opciones"].as_array().unwrap();
    let mut clean = Map::new();
    for (k, v) in given {
        let Some(o) = known.iter().find(|o| o["clave"] == k.as_str()) else {
            let all: Vec<&str> = known.iter().map(|o| str_of(o, "clave")).collect();
            return Err(format!("La pieza {kind} no tiene la opción \"{k}\". Tiene: {}.", all.join(", ")));
        };
        let what = format!("La opción \"{k}\" de {kind}");
        let mut v = v.clone();
        match str_of(o, "tipo") {
            "si" => {
                if !v.is_boolean() {
                    return Err(format!("{what} va con true o false."));
                }
            }
            "numero" => {
                let n = v.as_f64().ok_or(format!("{what} tiene que ser un número."))?;
                if o["min"].as_f64().is_some_and(|m| n < m) {
                    v = o["min"].clone();
                } else if o["max"].as_f64().is_some_and(|m| n > m) {
                    v = o["max"].clone();
                }
            }
            "color" => {
                if !v.as_str().is_some_and(|s| is_color(s) || s.strip_prefix("tema:").is_some_and(|t| THEME_COLORS.contains(&t))) {
                    return Err(format!("{what} es un color como #8b5cf6, o uno del tema: {}.", THEME_COLORS.map(|c| format!("tema:{c}")).join(", ")));
                }
            }
            "elegir" => {
                let valid: Vec<&str> = o["valores"].as_array().into_iter().flatten().filter_map(|v| v[0].as_str()).collect();
                if !v.as_str().is_some_and(|s| valid.contains(&s)) {
                    return Err(format!("{what} tiene que ser uno de: {}.", valid.join(", ")));
                }
            }
            "imagen" => {
                let link = |s: &str| s.strip_prefix("https://").is_some_and(|r| fits(r, 1, 500, |c| !c.is_whitespace() && !"\"'<>".contains(c)));
                if !v.as_str().is_some_and(|s| s.is_empty() || image_name(s) || link(s)) {
                    return Err(format!("{what} es el nombre de una imagen subida (png, jpg, gif o webp) o un link https."));
                }
            }
            _ => {
                let s: String = v.as_str().ok_or(format!("{what} tiene que ser un texto."))?.chars().take(300).collect();
                if let Some(p) = o["patron"].as_str()
                    && !Regex::new(&format!("^(?:{p})$")).is_ok_and(|r| r.is_match(&s))
                {
                    return Err(format!("{what} va solo con letras, números y espacios, hasta 60."));
                }
                v = s.into();
            }
        }
        clean.insert(k.clone(), v);
    }
    Ok(clean.into())
}

fn check(v: &Value) -> Res<Value> {
    if !v.is_object() {
        return Err("Pedido inválido.".into());
    }
    let name: String = str_of(v, "nombre").trim().chars().take(60).collect();
    if name.is_empty() {
        return Err("Ponele un nombre a la pantalla.".into());
    }
    let (format, w, h) = if v["formato"] == "vertical" { ("vertical", 1080, 1920) } else { ("horizontal", 1920, 1080) };
    let given = v["piezas"].as_array().cloned().unwrap_or_default();
    if given.len() > 40 {
        return Err("Una pantalla puede tener hasta 40 piezas.".into());
    }
    let mut pieces = vec![];
    for p in &given {
        let kind = p["tipo"].as_str().filter(|k| SCHEMA.get(k).is_some()).ok_or_else(|| format!("Hay una pieza que no existe. Las que hay: {}.", kinds().join(", ")))?;
        let class = str_of(p, "clase");
        if !class.is_empty() && !(fits(class, 1, 40, |c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && class.starts_with(|c: char| c.is_ascii_alphabetic())) {
            return Err("La clase CSS de una pieza va con letras, números, - y _, y empieza con una letra.".into());
        }
        let (pw, ph) = (whole(&p["w"], 20, w * 2, "El ancho")?, whole(&p["h"], 20, h * 2, "El alto")?);
        let mut one = json!({ "tipo": kind, "x": whole(&p["x"], 10 - pw, w - 10, "La posición")?, "y": whole(&p["y"], 10 - ph, h - 10, "La posición")?,
            "w": pw, "h": ph, "op": options(kind, &p["op"])? });
        if !class.is_empty() {
            one["clase"] = class.into();
        }
        pieces.push(one);
    }
    let (id, theme) = (str_of(v, "id"), str_of(v, "tema"));
    if !id.is_empty() && !is_id(id) {
        return Err("Pedido inválido.".into());
    }
    if !theme.is_empty() && !is_id(theme) {
        return Err("El tema va con el id de uno que exista (ver_temas).".into());
    }
    let css = if v["css"].is_null() { "" } else { v["css"].as_str().filter(|c| fits(c, 0, 20000, |_| true)).ok_or("El CSS tiene que ser un texto de hasta 20000 caracteres.")? };
    let id = if id.is_empty() { short_id() } else { id.into() };
    let mut r = json!({ "id": id, "nombre": name, "formato": format, "piezas": pieces, "css": css, "actualizado": now() });
    if !theme.is_empty() {
        r["tema"] = theme.into();
    }
    Ok(r)
}

pub fn save(v: &Value) -> Res<Value> {
    let s = check(v)?;
    let _turn = TURN.lock();
    let mut l = all();
    match l.iter().position(|p| p["id"] == s["id"]) {
        Some(i) => l[i] = s.clone(), // queda en su lugar
        None if l.len() >= 50 => return Err("Podés tener hasta 50 pantallas.".into()),
        None => l.push(s.clone()),
    }
    write_json(&dir().join("pantallas.json"), &l.into())?;
    Ok(s)
}

pub fn delete(id: &str) -> Res<()> {
    let _turn = TURN.lock();
    let mut l = all();
    let n = l.len();
    l.retain(|p| p["id"] != id);
    if l.len() == n {
        return Err("Esa pantalla ya no existe.".into());
    }
    write_json(&dir().join("pantallas.json"), &l.into())
}

/// Sin carpetas y con una extensión de imagen.
fn image_name(n: &str) -> bool {
    fits(n, 1, 100, |c| c.is_alphanumeric() || "_ .()-".contains(c))
        && n.starts_with(|c: char| c.is_alphanumeric() || c == '_')
        && !n.contains("..")
        && super::outputs::ends_with(n, &[".png", ".jpg", ".jpeg", ".gif", ".webp"])
}

/// Dónde está una imagen subida, si el nombre es válido.
pub fn image(name: &str) -> Option<PathBuf> {
    image_name(name).then(|| dir().join("imagenes").join(name))
}

pub fn images() -> Vec<String> {
    let mut l: Vec<String> = std::fs::read_dir(dir().join("imagenes")).into_iter().flatten().flatten().filter_map(|f| f.file_name().into_string().ok()).filter(|n| image_name(n)).collect();
    l.sort();
    l
}

/// Dónde guardar una imagen que se sube.
pub fn place_for(name: &str, size: u64) -> Res<PathBuf> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or("");
    let p = image(name).ok_or("La imagen tiene que ser png, jpg, gif o webp, con un nombre sin caracteres raros.")?;
    if size > MAX_IMAGE { Err("La imagen puede pesar hasta 15 MB.".into()) } else { Ok(p) }
}

/// Los textos compartidos: una pieza muestra el de "tema" donde diga {tema}.
pub fn texts() -> Value {
    let all = read_json(&dir().join("textos.json")).and_then(|v| v.as_object().cloned()).unwrap_or_default();
    all.into_iter().filter(|(_, v)| v.is_string()).collect::<Map<_, _>>().into()
}

/// Reemplaza todos.
pub fn save_texts(v: &Value) -> Res<Value> {
    let given = v.as_object().ok_or("Los textos van como un objeto: {\"tema\": \"Ranked\"}.")?;
    if given.len() > 30 {
        return Err("Hay lugar para 30 textos.".into());
    }
    let mut clean = Map::new();
    for (k, t) in given {
        if !fits(k, 1, 30, |c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            return Err(format!("El nombre \"{k}\" va en minúsculas, sin espacios ni acentos (letras, números y _), hasta 30."));
        }
        let t = t.as_str().ok_or(format!("El texto de \"{k}\" tiene que ser un texto."))?;
        clean.insert(k.clone(), t.chars().take(300).collect::<String>().into());
    }
    write_json(&dir().join("textos.json"), &clean.clone().into())?;
    Ok(clean.into())
}

pub fn themes() -> Vec<Value> {
    list("temas.json")
}

/// Uno sin id (recién creado o importado) recibe uno nuevo.
fn theme(t: &Value, i: usize) -> Res<Value> {
    if !t.is_object() {
        return Err("Cada tema va como un objeto: {\"nombre\": \"Mi marca\", \"colores\": {...}, \"letra\": \"Anton\"}.".into());
    }
    let name: String = str_of(t, "nombre").trim().chars().take(40).collect();
    if name.is_empty() {
        return Err(format!("Ponele un nombre al tema {}.", i + 1));
    }
    if !t["colores"].is_object() {
        return Err(format!("El tema \"{name}\" necesita sus colores: {}.", THEME_COLORS.join(", ")));
    }
    let mut colors = Map::new();
    for c in THEME_COLORS {
        let v = t["colores"][c].as_str().filter(|v| is_color(v)).ok_or(format!("El color \"{c}\" del tema \"{name}\" es un color como #8b5cf6."))?;
        colors.insert(c.into(), v.to_lowercase().into());
    }
    let letter = str_of(t, "letra").trim();
    if !fits(letter, 0, 60, |c| c.is_ascii_alphanumeric() || c == ' ') {
        return Err(format!("La letra del tema \"{name}\" es el nombre de una fuente de Google: letras, números y espacios."));
    }
    let id = Some(str_of(t, "id")).filter(|i| is_id(i)).map_or_else(short_id, String::from);
    Ok(json!({ "id": id, "nombre": name, "colores": colors, "letra": letter }))
}

/// Reemplaza todos. Las pantallas eligen el suyo por id.
pub fn save_themes(v: &Value) -> Res<Value> {
    let given = v.as_array().ok_or("Los temas van como una lista.")?;
    if given.len() > 20 {
        return Err("Podés tener hasta 20 temas.".into());
    }
    let clean = given.iter().enumerate().map(|(i, t)| theme(t, i)).collect::<Res<Vec<_>>>()?;
    if clean.iter().enumerate().any(|(i, t)| clean[..i].iter().any(|o| o["id"] == t["id"])) {
        return Err("Hay dos temas con el mismo id.".into());
    }
    let clean = Value::from(clean);
    write_json(&dir().join("temas.json"), &clean)?;
    Ok(clean)
}

/// Lo que pasó desde que arrancó el stream, para las metas: follows, subs (con las regaladas), bits y kicks.
fn count(support: &[Value], since: Option<f64>) -> Value {
    let (mut follows, mut subs, mut bits, mut kicks) = (0, 0, 0, 0);
    for a in support.iter().filter(|a| since.is_some_and(|s| a["t"].as_f64().unwrap_or(0.) >= s)) {
        let n = a["cantidad"].as_i64().unwrap_or(0);
        match str_of(a, "tipo") {
            "follow" => follows += 1,
            "sub" | "resub" => subs += 1,
            "regalo" => subs += n.max(1),
            "bits" => bits += n,
            "kicks" => kicks += n,
            _ => {}
        }
    }
    json!({ "follows": follows, "subs": subs, "bits": bits, "kicks": kicks })
}

/// Se piden a Twitch y Kick como mucho una vez por minuto, en otro hilo: la pantalla no espera a internet.
fn titles() -> Value {
    static LAST: Mutex<(f64, Value)> = Mutex::new((0., Value::Null));
    let mut l = LAST.lock();
    if now() - l.0 > 60. {
        l.0 = now();
        std::thread::spawn(|| {
            let v = channel::read();
            let all: Map<String, Value> = channel::BOTH.into_iter().filter(|p| !str_of(&v[p], "titulo").is_empty()).map(|p| (p.into(), v[p]["titulo"].clone())).collect();
            LAST.lock().1 = all.into();
        });
    }
    if l.1.is_null() { json!({}) } else { l.1.clone() }
}

pub fn live_data() -> Value {
    let bot = botcfg::bot_state().unwrap_or_default();
    let start = bot["inicio"].as_object().into_iter().flatten().filter_map(|(_, t)| t.as_f64()).filter(|t| *t > 0.).reduce(f64::min);
    let viewers: Map<String, Value> = bot["viewers"].as_object().into_iter().flatten().filter(|(_, n)| n.is_number()).map(|(k, n)| (k.clone(), n.clone())).collect();
    let support = read_json(&bot_dir().join("apoyos.json")).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let followers = if bot["seguidores"].is_object() { bot["seguidores"].clone() } else { json!({}) };
    json!({ "viewers": viewers, "seguidores": followers, "stream": count(&support, start), "en_vivo": start.is_some(), "titulo": titles(), "textos": texts() })
}

/// Las piezas y sus opciones en Markdown, para el final de /llms.txt: sale de piezas.json, así nunca queda vieja.
pub fn reference() -> String {
    let mut r = String::from("\n## Piezas y opciones\n\nGenerado de web/piezas.json. Formato de cada opción: `clave` (tipo, valor de siempre).\n\n");
    for (kind, e) in SCHEMA.as_object().unwrap() {
        r += &format!("### `{kind}`: {}\n\n{} Tamaño de siempre: {} × {}.\n\n", str_of(e, "nombre"), str_of(e, "descripcion"), e["w"], e["h"]);
        for o in e["opciones"].as_array().into_iter().flatten() {
            let extra = match str_of(o, "tipo") {
                "numero" => format!(", de {} a {}", o["min"], o["max"]),
                "elegir" => {
                    let all: Vec<String> = o["valores"].as_array().into_iter().flatten().map(|v| format!("`{}` ({})", v[0].as_str().unwrap_or(""), v[1].as_str().unwrap_or(""))).collect();
                    format!(", uno de: {}", all.join(", "))
                }
                _ => String::new(),
            };
            r += &format!("- `{}` ({}, {}{extra}): {}\n", str_of(o, "clave"), str_of(o, "tipo"), o["def"], str_of(o, "nombre"));
        }
        r.push('\n');
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(op: Value) -> Value {
        json!({ "nombre": "Chat", "piezas": [{ "tipo": "chat", "x": 0, "y": 0, "w": 400, "h": 300, "op": op }] })
    }

    #[test]
    fn pieces_are_checked() {
        let s = check(&json!({ "nombre": " A ", "formato": "vertical", "piezas": [{ "tipo": "texto", "x": 99999, "y": "-5", "w": 1, "h": 100.4, "clase": "mia" }] })).unwrap();
        let p = &s["piezas"][0];
        assert_eq!((&p["x"], &p["y"], &p["w"], &p["h"], &p["clase"]), (&json!(1070), &json!(-5), &json!(20), &json!(100), &json!("mia")));
        let ok = check(&with(json!({ "duracion": 999999, "color": "tema:acento", "entrada": "zoom", "fuente_google": "Bebas Neue" }))).unwrap();
        assert_eq!(ok["piezas"][0]["op"]["duracion"], 3600);
        for bad in [json!({ "nada": 1 }), json!({ "color": "red" }), json!({ "color": "#fff;}" }), json!({ "duracion": "5" }), json!({ "entrada": "girar" }), json!({ "fuente_google": "x');" }), json!([])] {
            assert!(check(&with(bad.clone())).is_err(), "{bad}");
        }
        for bad in [json!({ "nombre": "" }), json!({ "nombre": "A", "id": "../x" }), json!({ "nombre": "A", "piezas": [{ "tipo": "otra" }] }), json!({ "nombre": "A", "css": 5 }), json!(null)] {
            assert!(check(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn saved_replaced_and_deleted() {
        let _alone = super::super::tests::ALONE.lock();
        let a = save(&with(json!({}))).unwrap();
        let mut again = with(json!({}));
        (again["id"], again["nombre"]) = (a["id"].clone(), "Otra".into());
        save(&again).unwrap();
        let mine: Vec<Value> = all().into_iter().filter(|p| p["id"] == a["id"]).collect();
        assert!(mine.len() == 1 && mine[0]["nombre"] == "Otra");
        delete(str_of(&a, "id")).unwrap();
        assert!(delete(str_of(&a, "id")).is_err());
    }

    #[test]
    fn names_of_images_stay_in_their_folder() {
        assert!(image("logo (1).PNG").is_some() && image("año.webp").is_some());
        for bad in ["../x.png", "a/b.png", "a\\b.png", "x.svg", ".png", "a..png", ""] {
            assert!(image(bad).is_none(), "{bad}");
        }
        assert!(place_for("C:\\fotos\\a.png", 10).unwrap().ends_with("imagenes/a.png"));
        assert!(place_for("a.png", MAX_IMAGE + 1).is_err());
    }

    #[test]
    fn goals_count_only_this_stream() {
        let l = [json!({ "t": 5, "tipo": "follow" }), json!({ "t": 10, "tipo": "follow" }), json!({ "t": 11, "tipo": "regalo", "cantidad": 5 }), json!({ "t": 12, "tipo": "sub" }), json!({ "t": 13, "tipo": "bits", "cantidad": 100 })];
        assert_eq!(count(&l, Some(10.)), json!({ "follows": 1, "subs": 6, "bits": 100, "kicks": 0 }));
        assert_eq!(count(&l, None), json!({ "follows": 0, "subs": 0, "bits": 0, "kicks": 0 }));
    }

    #[test]
    fn themes_and_texts() {
        let _alone = super::super::tests::ALONE.lock();
        let t = json!({ "nombre": "Mi marca", "colores": { "texto": "#FFFFFF", "fondo": "#000000", "acento": "#8b5cf6", "acento2": "#111111" } });
        let saved = save_themes(&json!([t])).unwrap();
        assert!(saved[0]["colores"]["texto"] == "#ffffff" && is_id(str_of(&saved[0], "id")));
        assert!(save_themes(&json!([saved[0], saved[0]])).is_err());
        assert!(save_themes(&json!([{ "nombre": "x", "colores": {} }])).is_err());
        assert_eq!(save_texts(&json!({ "tema": "Ranked" })).unwrap(), texts());
        assert!(save_texts(&json!({ "Con Espacio": "x" })).is_err());
        assert!(reference().contains("### `chat`"));
    }
}
