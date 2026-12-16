//! Título y categoría según la escena: cada escena puede tener un preset de /canal. Mientras se transmite, si cambiás de escena y
//! te quedás unos segundos, se pone su preset en Twitch y Kick. El estudio cuenta en qué escena está en `estudio.json`.
use super::{Res, channel, dir, now, read_json, str_of, write_json};
use crate::win::Process;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Pasar de largo por una escena no cambia nada.
const STAY: Duration = Duration::from_secs(5);

static STATE: LazyLock<Mutex<Value>> = LazyLock::new(|| Mutex::new(json!({ "estado": "desconectado", "escena": "", "escenas": [], "en_vivo": false, "ultimo": null })));

fn rules() -> Map<String, Value> {
    read_json(&dir().join("escenas-canal.json")).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

pub fn read() -> Value {
    let mut v = STATE.lock().clone();
    v["reglas"] = rules().into();
    v
}

/// {escena: nombre de preset}. Una escena sin preset no se guarda.
pub fn save(v: &Value) -> Res<()> {
    let all = v.as_object().filter(|m| m.len() <= 100).ok_or("Pedido inválido.")?;
    let names = channel::presets();
    let mut clean = Map::new();
    for (scene, preset) in all {
        let p = preset.as_str().filter(|_| scene.chars().count() <= 200).ok_or("Pedido inválido.")?;
        if p.is_empty() {
            continue;
        }
        if !names.iter().any(|n| str_of(n, "nombre") == p) {
            return Err(format!("No hay un preset «{p}»."));
        }
        clean.insert(scene.clone(), p.into());
    }
    write_json(&dir().join("escenas-canal.json"), &clean.into())
}

/// Pone el preset en las plataformas conectadas y devuelve lo que pasó en cada una.
pub fn place(name: &str) -> Res<Value> {
    let mut p = channel::presets().into_iter().find(|p| str_of(p, "nombre") == name).ok_or("Ese preset ya no está.")?;
    let on: Vec<&str> = channel::BOTH.into_iter().filter(|p| channel::token_file(p).exists()).collect();
    if on.is_empty() {
        return Err("Falta conectar tu cuenta de Twitch o de Kick en Ajustes → Plataformas".into());
    }
    let ids: Map<String, Value> = p["categorias"].as_object().into_iter().flatten().map(|(k, c)| (k.clone(), c["id"].clone())).collect();
    (p["plataformas"], p["categorias"]) = (json!(on), ids.into());
    channel::save(&p)
}

fn apply(scene: &str, name: &str) {
    let r = place(name).unwrap_or_else(|e| json!({ "error": e }));
    crate::log(&format!("Escena «{scene}»: preset «{name}»: {r}"));
    STATE.lock()["ultimo"] = json!({ "escena": scene, "preset": name, "cuando": now(), "resultado": r });
}

/// Decide cuándo aplicar.
#[derive(Default)]
struct Guard {
    scene: String,
    live: bool,
    pending: Option<Instant>,
    /// El último preset puesto en este stream.
    placed: String,
    known: bool,
}

impl Guard {
    /// Cómo está el estudio ahora. Devuelve la escena y el preset que toca poner.
    fn step(&mut self, scene: &str, live: bool, rules: &Map<String, Value>, now: Instant) -> Option<String> {
        if !self.known {
            // al arrancar solo se mira dónde está: si el panel se reinicia en pleno stream, no pisa el título que tengas
            (self.scene, self.live, self.known) = (scene.into(), live, true);
            return None;
        }
        if live && !self.live {
            (self.pending, self.placed) = (Some(now), String::new()); // la escena en la que arranca cuenta como recién elegida
        }
        if scene != self.scene {
            (self.pending, self.scene) = (Some(now), scene.into());
        }
        self.live = live;
        if !live || self.pending.is_none_or(|t| now.duration_since(t) < STAY) {
            return None;
        }
        self.pending = None;
        // volver a una escena con el mismo preset no lo pone de nuevo
        let p = rules.get(scene)?.as_str().filter(|p| *p != self.placed)?.to_string();
        self.placed = p.clone();
        Some(p)
    }
}

pub fn watch() {
    let mut g = Guard::default();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let s = read_json(&dir().join("estudio.json")).unwrap_or_default();
        let open = s["pid"].as_u64().is_some_and(|p| Process::mine(p as u32).is_some());
        {
            let mut st = STATE.lock();
            st["estado"] = if open { "conectado" } else { "desconectado" }.into();
            st["en_vivo"] = (open && s["en_vivo"] == true).into();
            if open {
                (st["escena"], st["escenas"]) = (s["escena"].clone(), s["escenas"].clone());
            }
        }
        // con el estudio cerrado no se decide nada: si se cayó en pleno stream, al volver sigue donde estaba
        if open && let Some(p) = g.step(str_of(&s, "escena"), s["en_vivo"] == true, &rules(), Instant::now()) {
            apply(str_of(&s, "escena"), &p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preset_goes_once_and_only_if_you_stay() {
        let rules = json!({ "Juego": "Ranked", "Pausa": "Ranked", "Charla": "Charla" }).as_object().unwrap().clone();
        let (mut g, t) = (Guard::default(), Instant::now());
        let mut at = |s: u64, scene: &str, live| g.step(scene, live, &rules, t + Duration::from_secs(s));
        assert_eq!(at(0, "Juego", false), None);
        assert_eq!(at(1, "Juego", true), None);
        assert_eq!(at(6, "Juego", true), Some("Ranked".into())); // el stream arrancó en esa escena
        assert_eq!(at(7, "Charla", true), None);
        assert_eq!(at(9, "Juego", true), None); // pasó de largo
        assert_eq!(at(20, "Juego", true), None); // y volvió a la del mismo preset
        assert_eq!(at(21, "Pausa", true), None);
        assert_eq!(at(30, "Pausa", true), None);
        assert_eq!(at(31, "Charla", true), None);
        assert_eq!(at(36, "Charla", true), Some("Charla".into()));
        assert_eq!(at(40, "Juego", false), None);
        assert_eq!(at(60, "Juego", false), None);
    }

    #[test]
    fn a_panel_that_restarts_while_live_changes_nothing() {
        let rules = json!({ "Juego": "Ranked" }).as_object().unwrap().clone();
        let (mut g, t) = (Guard::default(), Instant::now());
        assert_eq!(g.step("Juego", true, &rules, t), None);
        assert_eq!(g.step("Juego", true, &rules, t + Duration::from_secs(60)), None);
    }
}
