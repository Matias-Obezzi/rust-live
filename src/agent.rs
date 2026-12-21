//! Lo que un agente de IA puede ver y cambiar del estudio. El MCP vive en el panel, que es otro proceso: le pide las cosas a este
//! por «mando». Los cambios los aplica la interfaz, como los de una persona: se pueden deshacer.
use crate::kit::http::Reply;
use crate::kit::{Res, str_of};
use crate::model::*;
use crate::{Cmd, Shared, audio, filters, kit, text, video, win};
use base64::Engine as _;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// Lo que se muestra en vez de una clave. Si vuelve en un cambio, queda la que había.
const HIDDEN: &str = "***";

pub fn serve(sh: &Arc<Shared>) {
    let s = sh.clone();
    let r = kit::listen("mando", move |q| {
        let body = match q.json() {
            Ok(b) => b,
            Err(e) => return e,
        };
        match q.path.as_str() {
            "/ver" => look(&view(&s.project()), str_of(&body, "ruta")),
            "/opciones" => options(str_of(&body, "lista")),
            "/captura" => picture(&s),
            "/estado" => ask(&s, json!({ "pedido": "estado" })).map(|v| state(&s, v)),
            "/cambiar" => ask(&s, json!({ "pedido": "cambiar", "cambios": body["cambios"] })),
            "/botonera" => Ok(deck(&s)),
            "/boton" => press(&s, &body),
            "/accion" => ask(&s, json!({ "pedido": "accion", "accion": body["accion"], "fuente": body["fuente"] })),
            _ => return Reply::empty(404),
        }
        .into()
    });
    if let Err(e) = r {
        crate::log(&format!("Agentes: {e}"));
    }
}

/// Se lo pide a la interfaz y espera la respuesta.
fn ask(sh: &Shared, v: Value) -> Res<Value> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    sh.send(Cmd::Agent(v, tx));
    rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "El estudio no respondió. Fijate con ver_estado si el cambio entró.".to_string())?
}

fn state(sh: &Shared, mut v: Value) -> Value {
    let (o, s) = (sh.outputs.lock(), sh.stats.lock().clone());
    let seconds = |o: &Option<crate::output::Output>| o.as_ref().map(|o| o.time().as_secs());
    (v["segundos_al_aire"], v["segundos_grabando"]) = (seconds(&o.stream).into(), seconds(&o.record).into());
    v["rendimiento"] = json!({ "fps": s.fps, "ms_por_cuadro": s.render_ms, "cuadros_atrasados": s.lagged, "cpu": s.cpu, "memoria_mb": s.memory });
    v
}

/// Lo que muestran las teclas de la botonera. Se pide cada segundo: sale de lo publicado, sin frenar la ventana.
fn deck(sh: &Shared) -> Value {
    let (p, o) = (sh.project(), sh.outputs.lock());
    let seconds = |o: &Option<crate::output::Output>| o.as_ref().map(|o| o.time().as_secs());
    let name = |id: Id| p.source(id).map_or("", |s| &s.name);
    json!({
        "transmitiendo": sh.on_air.load(Relaxed), "al_aire": seconds(&o.stream), "grabando": seconds(&o.record), "pausada": o.paused,
        "recordando": o.replay.is_some(), "recuerda": p.settings.replay_seconds, "estudio": p.studio, "previa_viva": !p.settings.pause_preview,
        "programa": p.program, "preparada": p.studio.then_some(p.preview),
        "escenas": p.scenes.iter().map(|s| json!({
            "id": s.id, "nombre": s.name, "items": s.items.iter().map(|i| json!({ "id": i.id, "nombre": name(i.source), "visible": i.visible })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "fuentes": p.sources.iter().map(|s| json!({
            "id": s.id, "nombre": s.name, "audio": s.kind.has_audio(), "silenciada": s.audio.muted, "db": s.audio.db,
        })).collect::<Vec<_>>(),
    })
}

/// Una tecla de la botonera. El error se ve en la tecla.
fn press(sh: &Shared, v: &Value) -> Res<Value> {
    let p = sh.project();
    let source = || v["fuente"].as_u64().and_then(|id| p.source(id)).ok_or("Esa fuente ya no está.");
    if let Some(step) = v["volumen"].as_f64() {
        let s = source()?;
        sh.send(Cmd::Volume(s.id, (s.audio.db + step as f32).clamp(-60., 26.)));
        return Ok(json!({}));
    }
    if v["reiniciar"] == true {
        sh.restart.lock().push(source()?.id);
        return Ok(json!({}));
    }
    let a: Action = serde_json::from_value(v["accion"].clone()).map_err(|_| "No conozco esa acción.")?;
    let o = sh.outputs.lock();
    let (recording, remembering) = (o.record.is_some(), o.replay.is_some());
    drop(o);
    let why = match a {
        Action::Scene(id) if !p.scenes.iter().any(|s| s.id == id) => "Esa escena ya no está.",
        Action::ToggleMute(id) if p.source(id).is_none() => "Esa fuente ya no está.",
        Action::ToggleItem(s, i) if !p.scene(s).is_some_and(|s| s.items.iter().any(|x| x.id == i)) => "Esa fuente ya no está en la escena.",
        Action::TogglePause if !recording => "No está grabando.",
        Action::SaveReplay if !remembering => "No está recordando los últimos segundos.",
        Action::Transition if !p.studio => "El modo estudio está apagado.",
        _ => {
            sh.send(Cmd::Do(a));
            return Ok(json!({}));
        }
    };
    Err(why.into())
}

/// Lo que sale al aire, achicado para que le sirva a un modelo.
fn picture(sh: &Shared) -> Res<Value> {
    let path = data_dir().join("captura-agente.png");
    let _ = std::fs::remove_file(&path);
    *sh.screenshot.lock() = Some(path.clone());
    let end = Instant::now() + Duration::from_secs(4);
    let img = loop {
        std::thread::sleep(Duration::from_millis(60));
        if let Ok(i) = image::open(&path) {
            break i; // a medio escribir no abre
        }
        if Instant::now() > end {
            return Err("El motor de video no entregó la imagen. Probá de nuevo.".into());
        }
    };
    let _ = std::fs::remove_file(&path);
    let mut jpg = std::io::Cursor::new(vec![]);
    img.thumbnail(1280, 1280).to_rgb8().write_to(&mut jpg, image::ImageFormat::Jpeg).map_err(|e| e.to_string())?;
    Ok(json!({ "jpeg": base64::engine::general_purpose::STANDARD.encode(jpg.into_inner()) }))
}

/// Pasa por texto para que 0.08 no se lea 0.07999999821186066.
fn plain(v: &impl Serialize) -> Value {
    serde_json::to_string(v).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn view(p: &Project) -> Value {
    let mut p = p.clone();
    if !p.settings.stream.key.is_empty() {
        p.settings.stream.key = HIDDEN.into();
    }
    for f in p.sources.iter_mut().flat_map(|s| &mut s.afx) {
        if let AudioFx::Vst { state, .. } = &mut f.fx {
            state.clear(); // pesa mucho y no se lee
        }
    }
    plain(&p)
}

fn options(list: &str) -> Res<Value> {
    fn all<T: Serialize + Copy>(l: &[T], name: fn(T) -> &'static str) -> Value {
        l.iter().map(|v| json!({ "valor": plain(v), "nombre": name(*v) })).collect()
    }
    Ok(match list {
        "fuentes" => Kind::all().iter().map(|k| json!({ "nombre": k.label(), "video": k.has_video(), "audio": k.has_audio(), "kind": plain(k) })).collect(),
        "filtros" => json!({
            "video (fx de una fuente o escena)": VideoFx::all().iter().map(|f| json!({ "nombre": f.label(), "fx": plain(f) })).collect::<Vec<_>>(),
            "audio (afx de una fuente)": AudioFx::all().iter().filter(|f| !matches!(f, AudioFx::Vst { .. })).map(|f| json!({ "nombre": f.label(), "fx": plain(f) })).collect::<Vec<_>>(),
        }),
        "transiciones" => TransitionKind::all().iter().map(|t| json!({ "nombre": t.label(), "kind": plain(t) })).collect(),
        "valores" => json!({
            "Blend": all(Blend::ALL, Blend::label), "BlurShape": all(BlurShape::ALL, BlurShape::label), "Scaling": all(Scaling::ALL, Scaling::label), "Bounds": all(Bounds::ALL, Bounds::label),
            "Monitor": all(Monitor::ALL, Monitor::label), "Align": all(Align::ALL, Align::label), "Direction": all(Direction::ALL, Direction::label),
            "Encoder": all(Encoder::ALL, Encoder::label), "Container": all(Container::ALL, Container::label), "MaskType": all(MaskType::ALL, MaskType::label),
            "KeyColor": all(KeyColor::ALL, KeyColor::label), "Detector": all(Detector::ALL, Detector::label), "Tonemap": all(Tonemap::ALL, Tonemap::label),
            "Matte": all(Matte::ALL, Matte::label), "Wipe": all(Wipe::ALL, Wipe::label),
        }),
        "dispositivos" => {
            let _ = wasapi::initialize_mta();
            json!({
                "monitores": win::screens().iter().map(|s| json!({ "monitor": s.id, "nombre": s.label() })).collect::<Vec<_>>(),
                "ventanas": win::windows().iter().map(|w| json!({ "title": w.title, "exe": w.exe })).collect::<Vec<_>>(),
                "camaras": video::cameras(),
                "entradas_de_audio": audio::devices(wasapi::Direction::Capture),
                "salidas_de_audio": audio::devices(wasapi::Direction::Render),
            })
        }
        "letras" => json!(text::fonts()),
        _ => return Err("lista tiene que ser fuentes, filtros, transiciones, valores, dispositivos o letras.".into()),
    })
}

// ------------------------------------------------------------------ cambios

/// "/scenes/Juego/items/0" → partes, con los escapes de JSON Pointer.
fn parts(path: &str) -> Res<Vec<String>> {
    match path.strip_prefix('/') {
        Some(p) => Ok(p.split('/').map(|t| t.replace("~1", "/").replace("~0", "~")).collect()),
        None if path.is_empty() => Ok(vec![]),
        None => Err(format!("La ruta «{path}» tiene que empezar con /.")),
    }
}

/// El lugar en una lista: por número, por nombre o, en los ítems de una escena, por el nombre de su fuente.
fn place(list: &[Value], token: &str, names: &[(Value, Value)]) -> Option<usize> {
    if let Ok(i) = token.parse::<usize>() {
        return (i < list.len()).then_some(i);
    }
    list.iter().position(|v| v["name"] == token || names.iter().any(|(id, name)| !v["source"].is_null() && v["source"] == *id && name == token))
}

fn names(doc: &Value) -> Vec<(Value, Value)> {
    doc["sources"].as_array().into_iter().flatten().map(|s| (s["id"].clone(), s["name"].clone())).collect()
}

fn walk<'a>(mut v: &'a mut Value, path: &[String], names: &[(Value, Value)]) -> Res<&'a mut Value> {
    for t in path {
        let missing = || format!("No existe «{t}» en la ruta /{}.", path.join("/"));
        v = match v {
            Value::Array(l) => place(l, t, names).and_then(|i| l.get_mut(i)),
            Value::Object(m) => m.get_mut(t),
            _ => None,
        }
        .ok_or_else(missing)?;
    }
    Ok(v)
}

fn look(doc: &Value, path: &str) -> Res<Value> {
    let names = names(doc);
    walk(&mut doc.clone(), &parts(path)?, &names).map(|v| v.take())
}

/// Un paso de JSON Patch: add, replace, remove o move.
fn step(doc: &mut Value, c: &Value) -> Res<()> {
    let (op, path) = (str_of(c, "op"), parts(str_of(c, "path"))?);
    let names = names(doc);
    let Some((last, parent)) = path.split_last() else { return Err("Falta path, o apunta al proyecto entero.".into()) };
    if op == "move" {
        let from = parts(str_of(c, "from"))?;
        let Some((l, p)) = from.split_last() else { return Err("Falta from.".into()) };
        let value = take(walk(doc, p, &names)?, l, &names)?;
        return put(walk(doc, parent, &names)?, last, value, &names);
    }
    let value = || c.get("value").cloned().ok_or(format!("Falta value en el cambio de /{}.", path.join("/")));
    match op {
        "add" => put(walk(doc, parent, &names)?, last, value()?, &names),
        "replace" => {
            *walk(doc, &path, &names)? = value()?;
            Ok(())
        }
        "remove" => take(walk(doc, parent, &names)?, last, &names).map(|_| ()),
        _ => Err(format!("op «{op}» no sirve: usá add, replace, remove o move.")),
    }
}

fn take(at: &mut Value, key: &str, names: &[(Value, Value)]) -> Res<Value> {
    match at {
        Value::Array(l) => place(l, key, names).map(|i| l.remove(i)),
        Value::Object(m) => m.shift_remove(key),
        _ => None,
    }
    .ok_or(format!("No existe «{key}»."))
}

fn put(at: &mut Value, key: &str, v: Value, names: &[(Value, Value)]) -> Res<()> {
    match at {
        Value::Array(l) => {
            let i = if key == "-" { Some(l.len()) } else { key.parse().ok().filter(|i| *i <= l.len()).or_else(|| place(l, key, names)) };
            l.insert(i.ok_or(format!("«{key}» no es un lugar de la lista: usá un número, un nombre o - para el final."))?, v);
        }
        Value::Object(m) => _ = m.insert(key.into(), v),
        _ => return Err(format!("No se puede poner «{key}» ahí.")),
    }
    Ok(())
}

/// Completa lo que falta de `{"Tipo": {…}}` con los valores de fábrica de ese tipo.
fn fill(v: &mut Value, all: &Value) {
    let Some((k, given)) = v.as_object_mut().and_then(|m| m.iter_mut().next()) else { return };
    let base = all.as_array().into_iter().flatten().find_map(|t| t.get(k));
    if let (Some(base), Some(given)) = (base, given.as_object_mut()) {
        missing(given, base);
    }
}

fn missing(given: &mut Map<String, Value>, base: &Value) {
    for (k, d) in base.as_object().into_iter().flatten() {
        given.entry(k).or_insert_with(|| d.clone());
    }
}

/// Deja escribir menos: nombres en vez de números, y lo que falta con su valor de siempre.
fn complete(doc: &mut Value) -> Res<()> {
    fn highest(v: &Value) -> u64 {
        match v {
            Value::Array(l) => l.iter().map(highest).max().unwrap_or(0),
            Value::Object(m) => m.values().map(highest).max().unwrap_or(0).max(v["id"].as_u64().unwrap_or(0)),
            _ => 0,
        }
    }
    let item = plain(&Item::default());
    let mut next = doc["next_id"].as_u64().unwrap_or(1).max(highest(doc) + 1);
    let mut id = |m: &mut Map<String, Value>| {
        let new = m.get("id").is_none_or(|i| i.is_null() || *i == 0);
        if new {
            m.insert("id".into(), next.into());
            next += 1;
        }
        new
    };
    let (kinds, fx, afx, transitions) = (plain(&Kind::all()), plain(&VideoFx::all()), plain(&AudioFx::all()), plain(&TransitionKind::all()));
    let filters = |list: &mut Value, all: &Value, id: &mut dyn FnMut(&mut Map<String, Value>) -> bool| {
        for f in list.as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
            id(f);
            f.entry("enabled").or_insert(true.into());
            f.entry("name").or_insert("".into());
            f.get_mut("fx").map(|v| fill(v, all));
        }
    };
    for (part, base) in [("scenes", plain(&Scene::default())), ("verticals", plain(&Scene::default())), ("sources", json!({ "fx": [], "afx": [], "audio": plain(&AudioCfg::default()) }))] {
        for m in doc[part].as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
            id(m);
            missing(m, &base);
            m.get_mut("fx").map(|l| filters(l, &fx, &mut id));
            m.get_mut("afx").map(|l| filters(l, &afx, &mut id));
            m.get_mut("kind").map(|k| fill(k, &kinds));
            m.get_mut("transition").and_then(|t| t.get_mut("kind")).map(|k| fill(k, &transitions));
        }
    }
    doc["transition"].get_mut("kind").map(|k| fill(k, &transitions));
    let ids = |doc: &Value, part: &str| -> Vec<(Value, Value)> { doc[part].as_array().into_iter().flatten().map(|s| (s["name"].clone(), s["id"].clone())).collect() };
    let (scenes, sources) = (ids(doc, "scenes"), ids(doc, "sources"));
    let by_name = |v: &mut Value, list: &[(Value, Value)], what: &str| -> Res<()> {
        if v.is_string() {
            *v = list.iter().find(|(n, _)| n == v).ok_or(format!("No hay una {what} que se llame {v}."))?.1.clone();
        }
        Ok(())
    };
    by_name(&mut doc["program"], &scenes, "escena")?;
    by_name(&mut doc["preview"], &scenes, "escena")?;
    for g in doc["globals"].as_array_mut().into_iter().flatten() {
        by_name(g, &sources, "fuente")?;
    }
    for s in doc["sources"].as_array_mut().into_iter().flatten() {
        if let Some(v) = s["kind"].get_mut("Scene").and_then(|k| k.get_mut("scene")) {
            by_name(v, &scenes, "escena")?;
        }
    }
    let mut both = [doc["scenes"].take(), doc["verticals"].take()];
    for it in both.iter_mut().filter_map(Value::as_array_mut).flatten().filter_map(|s| s.get_mut("items")?.as_array_mut()).flatten().filter_map(Value::as_object_mut) {
        if let Some(v) = it.get_mut("source") {
            by_name(v, &sources, "fuente")?;
        }
        // sin posición ni tamaño: se centra sola cuando se sepa cuánto mide, como al agregarla a mano
        if id(it) && !["x", "y", "sx", "sy", "bounds"].iter().any(|k| it.contains_key(*k)) {
            it.insert("autofit".into(), true.into());
        }
        missing(it, &item);
    }
    [doc["scenes"], doc["verticals"]] = both;
    doc["next_id"] = next.into();
    Ok(())
}

/// El primer campo pedido que el proyecto no tiene: serde lo ignora y el agente creería que anduvo.
fn unknown(want: &Value, got: &Value, path: &str) -> Option<String> {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => w.iter().find_map(|(k, v)| match g.get(k) {
            Some(x) => unknown(v, x, &format!("{path}/{k}")),
            None => Some(format!("{path}/{k}")),
        }),
        (Value::Array(w), Value::Array(g)) => w.iter().zip(g).enumerate().find_map(|(i, (a, b))| unknown(a, b, &format!("{path}/{i}"))),
        _ => None,
    }
}

/// Aplica los cambios todos juntos: si uno no va, no queda ninguno.
pub fn edit(old: &Project, changes: &Value, busy: bool) -> Res<Project> {
    let list = changes.as_array().filter(|l| !l.is_empty() && l.len() <= 500).ok_or("cambios tiene que ser una lista con entre 1 y 500 cambios.")?;
    let mut doc = plain(old);
    for (i, c) in list.iter().enumerate() {
        // completo en cada paso: el cambio siguiente ya puede tocar lo que se agregó
        step(&mut doc, c).and_then(|_| complete(&mut doc)).map_err(|e| format!("Cambio {}: {e}", i + 1))?;
    }
    let mut p: Project = serde_json::from_value(doc.clone()).map_err(|e| format!("No se puede aplicar: {e}"))?;
    if let Some(field) = unknown(&doc, &plain(&p), "") {
        return Err(format!("No existe el campo {field}."));
    }
    if p.settings.stream.key == HIDDEN {
        p.settings.stream.key = old.settings.stream.key.clone();
    }
    for f in p.sources.iter_mut().flat_map(|s| &mut s.afx).filter(|f| f.name.is_empty()) {
        f.name = f.fx.label().into();
    }
    for f in p.sources.iter_mut().flat_map(|s| &mut s.fx).filter(|f| f.name.is_empty()) {
        f.name = f.fx.label().into();
    }
    for f in p.scenes.iter_mut().flat_map(|s| &mut s.fx).filter(|f| f.name.is_empty()) {
        f.name = f.fx.label().into();
    }
    plugins(old, &mut p)?;
    check(&p)?;
    let video = |p: &Project| (p.settings.width, p.settings.height, p.settings.out_width, p.settings.out_height, p.settings.fps, p.settings.scaling, p.settings.vertical.width, p.settings.vertical.height);
    if busy && video(old) != video(&p) {
        return Err("Para cambiar la resolución o los cuadros por segundo, primero hay que cortar la transmisión, la grabación y «Recordar los últimos segundos».".into());
    }
    p.collect_unused();
    Ok(p)
}

/// Un plugin es código que corre en la PC: un agente puede moverlo, apagarlo o sacarlo, pero elegirlo es de la persona.
fn plugins(old: &Project, p: &mut Project) -> Res<()> {
    let vst = |f: &AudioFilter| match &f.fx {
        AudioFx::Vst { path, state } => Some((f.id, path.clone(), state.clone())),
        _ => None,
    };
    let had: Vec<_> = old.sources.iter().flat_map(|s| &s.afx).filter_map(vst).collect();
    for f in p.sources.iter_mut().flat_map(|s| &mut s.afx) {
        let id = f.id;
        if let AudioFx::Vst { path, state } = &mut f.fx {
            let was = had.iter().find(|h| h.0 == id && h.1 == *path);
            *state = was.ok_or("Los plugins VST se agregan desde la ventana de Rust Live, en los filtros de la fuente.")?.2.clone();
        }
    }
    Ok(())
}

fn check(p: &Project) -> Res<()> {
    if p.scenes.is_empty() {
        return Err("Tiene que quedar al menos una escena.".into());
    }
    let mut seen = HashSet::new();
    let items = || p.all_scenes().flat_map(|s| s.items.iter().map(move |i| (s, i)));
    let sound = p.sources.iter().flat_map(|s| &s.afx).map(|f| f.id);
    let image = p.sources.iter().flat_map(|s| &s.fx).chain(p.all_scenes().flat_map(|s| &s.fx)).map(|f| f.id);
    for id in p.all_scenes().map(|s| s.id).chain(p.sources.iter().map(|s| s.id)).chain(items().map(|(_, i)| i.id)).chain(sound).chain(image) {
        if !seen.insert(id) {
            return Err(format!("El id {id} está repetido. En lo nuevo, no pongas id: se asigna solo."));
        }
    }
    for n in p.scenes.iter().map(|s| &s.name).chain(p.sources.iter().map(|s| &s.name)) {
        if n.trim().is_empty() || n.chars().count() > 100 {
            return Err("Las escenas y las fuentes necesitan un nombre de hasta 100 caracteres.".into());
        }
    }
    for id in [p.program, p.preview] {
        p.scenes.iter().find(|s| s.id == id).ok_or(format!("No hay una escena con el id {id}: program y preview tienen que apuntar a una."))?;
    }
    for id in &p.globals {
        p.source(*id).filter(|s| s.kind.has_audio()).ok_or(format!("globals tiene {id}, que no es una fuente con audio."))?;
    }
    for (s, i) in items() {
        let source = p.source(i.source).ok_or(format!("En «{}» hay un ítem con una fuente que no existe ({}).", s.name, i.source))?;
        if let Kind::Scene { scene } = source.kind {
            let inner = p.scene(scene).ok_or(format!("«{}» apunta a una escena que no existe.", source.name))?;
            if loops(p, scene, p.scenes.len()) {
                return Err(format!("«{}» adentro de «{}» haría un ciclo.", inner.name, s.name));
            }
        }
    }
    for s in &p.sources {
        within("el volumen", s.audio.db, -100., 26.)?;
        within("el balance", s.audio.balance, -1., 1.)?;
        within("offset_ms", s.audio.offset_ms, 0, 5000)?;
        match &s.kind {
            Kind::Browser { w, h, .. } | Kind::Color { w, h, .. } => size(&s.name, *w, *h)?,
            Kind::Text(t) => within("el tamaño de la letra", t.size, 1., 1000.)?,
            _ => {}
        }
    }
    for f in p.sources.iter().flat_map(|s| &s.fx).chain(p.all_scenes().flat_map(|s| &s.fx)) {
        match &f.fx {
            VideoFx::VideoDelay { ms } | VideoFx::RenderDelay { ms } => within("el retardo de video", *ms, 0, filters::MAX_DELAY_MS)?,
            VideoFx::Scale { w, h, .. } => size("Escala", *w, *h)?,
            _ => {}
        }
    }
    let s = &p.settings;
    size("el lienzo", s.width, s.height)?;
    size("la salida", s.out_width, s.out_height)?;
    if s.out_width % 2 + s.out_height % 2 > 0 {
        return Err("out_width y out_height tienen que ser pares.".into());
    }
    size("el lienzo vertical", s.vertical.width, s.vertical.height)?;
    if s.vertical.width % 2 + s.vertical.height % 2 > 0 {
        return Err("El lienzo vertical tiene que tener medidas pares.".into());
    }
    within("vertical.kbps", s.vertical.kbps, 500, 50000)?;
    within("fps", s.fps, 10, 144)?;
    within("stream.kbps", s.stream.kbps, 500, 50000)?;
    within("stream.audio_kbps", s.stream.audio_kbps, 64, 320)?;
    within("stream.track", s.stream.track, 1, 6)?;
    within("stream.vod_track", s.stream.vod_track, 1, 6)?;
    within("record.quality", s.record.quality, 12, 34)?;
    within("record.audio_kbps", s.record.audio_kbps, 64, 320)?;
    within("replay_seconds", s.replay_seconds, 5, 600)
}

/// Si al entrar en las escenas anidadas no se termina nunca.
fn loops(p: &Project, scene: Id, left: usize) -> bool {
    let inside = p.scene(scene).into_iter().flat_map(|s| &s.items).filter_map(|i| match p.source(i.source)?.kind {
        Kind::Scene { scene } => Some(scene),
        _ => None,
    });
    left == 0 || inside.into_iter().any(|s| loops(p, s, left - 1))
}

fn within<T: PartialOrd + std::fmt::Display>(what: &str, v: T, min: T, max: T) -> Res<()> {
    if v >= min && v <= max { Ok(()) } else { Err(format!("{what} es {v}: tiene que estar entre {min} y {max}.")) }
}

fn size(what: &str, w: u32, h: u32) -> Res<()> {
    within(&format!("El ancho de {what}"), w, 1, 7680)?;
    within(&format!("El alto de {what}"), h, 1, 4320)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> Project {
        let mut p = Project::default();
        p.settings.stream.key = "secreta".into();
        p.sources[1].afx.push(Filter { id: 90, name: "v".into(), enabled: true, fx: AudioFx::Vst { path: "a.dll".into(), state: "datos".into() } });
        p
    }

    #[test]
    fn the_deck_only_presses_what_exists() {
        let (sh, rx) = Shared::new(Project::default());
        let d = deck(&sh);
        assert_eq!((&d["programa"], &d["escenas"][0]["id"], &d["fuentes"][0]["nombre"]), (&json!(1), &json!(1), &json!("Audio del escritorio")));
        assert!(press(&sh, &json!({ "accion": { "ToggleMute": 2 } })).is_ok());
        assert!(matches!(rx.try_recv(), Ok(Cmd::Do(Action::ToggleMute(2)))));
        assert!(press(&sh, &json!({ "fuente": 3, "volumen": -3 })).is_ok());
        assert!(matches!(rx.try_recv(), Ok(Cmd::Volume(3, db)) if db == -3.));
        for bad in [json!({ "accion": { "Scene": 99 } }), json!({ "accion": "SaveReplay" }), json!({ "accion": "Romper" }), json!({ "fuente": 99, "volumen": 3 }), json!({})] {
            assert!(press(&sh, &bad).is_err(), "{bad}");
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn adds_a_scene_with_little_writing() {
        let p = edit(
            &project(),
            &json!([
                { "op": "add", "path": "/scenes/-", "value": { "name": "Juego" } },
                { "op": "add", "path": "/sources/-", "value": { "name": "Título", "kind": { "Text": { "text": "Hola" } } } },
                { "op": "add", "path": "/scenes/Juego/items/0", "value": { "source": "Título" } },
                { "op": "add", "path": "/sources/-", "value": { "name": "Cámara", "kind": { "Camera": {} }, "fx": [{ "fx": { "ChromaKey": { "similarity": 300 } } }] } },
                { "op": "add", "path": "/scenes/Juego/items/-", "value": { "source": "Cámara", "x": 10, "sx": 0.5, "sy": 0.5 } },
                { "op": "replace", "path": "/sources/Título/kind/Text/size", "value": 50 },
                { "op": "replace", "path": "/sources/Cámara/audio/db", "value": -3 },
                { "op": "replace", "path": "/scenes/Juego/items/Cámara/rot", "value": 5 },
                { "op": "replace", "path": "/program", "value": "Juego" },
            ]),
            false,
        )
        .unwrap();
        let s = p.scene(p.program).unwrap();
        assert_eq!((s.name.as_str(), s.items.len(), s.items[0].autofit, s.items[1].autofit), ("Juego", 2, true, false));
        assert!(matches!(&p.source(s.items[0].source).unwrap().kind, Kind::Text(t) if t.text == "Hola" && t.size == 50. && t.font == "Segoe UI"));
        assert!(matches!(p.source(s.items[1].source).unwrap().fx[0].fx, VideoFx::ChromaKey { similarity: 300., smoothness: 80., .. }));
        assert!(p.settings.stream.key == "secreta");
        // sacar el único ítem que la usa borra la fuente
        let p = edit(&p, &json!([{ "op": "remove", "path": "/scenes/Juego/items/Título" }]), false).unwrap();
        assert!(!p.sources.iter().any(|s| s.name == "Título"));
        let p = edit(&p, &json!([{ "op": "move", "from": "/scenes/Juego", "path": "/scenes/0" }]), false).unwrap();
        assert!(p.scenes[0].name == "Juego");
    }

    #[test]
    fn what_is_wrong_changes_nothing() {
        let p = project();
        for (c, why) in [
            (json!([]), "entre 1 y 500"),
            (json!([{ "op": "remove", "path": "/scenes/0" }]), "al menos una escena"),
            (json!([{ "op": "replace", "path": "/scenes/Nada/name", "value": "x" }]), "No existe «Nada»"),
            (json!([{ "op": "add", "path": "/settings/volumen", "value": 1 }]), "No existe el campo /settings/volumen"),
            (json!([{ "op": "replace", "path": "/settings/fps", "value": 9000 }]), "entre 10 y 144"),
            (json!([{ "op": "replace", "path": "/settings/fps", "value": "muchos" }]), "No se puede aplicar"),
            (json!([{ "op": "replace", "path": "/program", "value": 77 }]), "No hay una escena"),
            (json!([{ "op": "add", "path": "/scenes/0/items/0", "value": { "source": 77 } }]), "no existe"),
            (json!([{ "op": "add", "path": "/scenes/-", "value": { "id": 1, "name": "x" } }]), "repetido"),
            (json!([{ "op": "replace", "path": "/sources/1/afx/0/fx/Vst/path", "value": "b.dll" }]), "VST"),
            (json!([{ "op": "add", "path": "/sources/0/afx/-", "value": { "fx": { "Vst": { "path": "a.dll" } } } }]), "VST"),
            (
                json!([{ "op": "add", "path": "/sources/-", "value": { "name": "yo", "kind": { "Scene": { "scene": "Escena" } } } }, { "op": "add", "path": "/scenes/0/items/0", "value": { "source": "yo" } }]),
                "ciclo",
            ),
        ] {
            let e = edit(&p, &c, false).err().unwrap_or_else(|| panic!("entró {c}"));
            assert!(e.contains(why), "{c}: {e}");
        }
        assert!(edit(&p, &json!([{ "op": "replace", "path": "/settings/fps", "value": 30 }]), true).is_err());
    }

    #[test]
    fn keys_are_never_shown_nor_lost() {
        let p = project();
        let v = view(&p);
        assert!(!v.to_string().contains("secreta") && look(&v, "/settings/stream/key").unwrap() == HIDDEN);
        let p = edit(&p, &json!([{ "op": "replace", "path": "/settings/stream", "value": v["settings"]["stream"] }, { "op": "replace", "path": "/sources/1", "value": v["sources"][1] }]), false).unwrap();
        assert!(p.settings.stream.key == "secreta" && matches!(&p.sources[1].afx[0].fx, AudioFx::Vst { state, .. } if state == "datos"));
    }
}
