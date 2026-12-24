//! Lo que el estudio sabe de lo que sale en vivo: sigue el estado del núcleo y le cuenta qué está pasando acá.
use crate::model::Settings;
use crate::{Shared, kit};
use serde_json::{Value, json};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

#[derive(Clone, Default)]
pub struct Kit {
    /// 0 si el panel no está andando.
    pub panel_port: u16,
    pub rtmp_port: u16,
    /// El estado del núcleo; nulo si no contesta.
    pub state: Value,
    /// Lo que dice el bot; nulo si no está corriendo.
    pub bot: Value,
}

impl Kit {
    pub fn url(&self, page: &str) -> String {
        format!("http://127.0.0.1:{}{page}", self.panel_port)
    }
    /// Cómo está el delay: qué ícono de la app lo muestra (assets/icono.py) y qué decir.
    pub fn delay(&self) -> Option<(usize, String)> {
        let n = |k: &str| self.state[k].as_f64().unwrap_or(0.);
        Some(match self.state["mode"].as_str()? {
            "filler" => (3, format!("Aplicando delay · faltan {:.0} s", n("filler_left"))),
            "live" => (2, "Delay apagado".into()),
            _ => (1, format!("Delay prendido · {:.0} s", n("delay"))),
        })
    }
    /// Por dónde recibe el video vertical, si hay algún destino prendido que lo quiera.
    pub fn vertical_port(&self) -> Option<u16> {
        let wants = |d: &Value| d["vertical"] == true && d["enabled"] == true;
        let port = self.state["vertical_port"].as_u64().unwrap_or(0) as u16;
        (port > 0 && self.state["destinations"].as_array()?.iter().any(wants)).then_some(port)
    }
    /// Los kbps de las otras calidades que hacen falta.
    pub fn qualities(&self, up: bool) -> Vec<u32> {
        let l = &self.state[if up { "calidades_vertical" } else { "calidades" }];
        l.as_array().into_iter().flatten().filter_map(|k| Some(k.as_u64()? as u32)).collect()
    }
    /// El núcleo está listo para recibir.
    pub fn ready(&self) -> bool {
        self.rtmp_port > 0
    }
}

fn panel_port() -> Option<u16> {
    let port = kit::read_json(&kit::dir().join("panel.json"))?["port"].as_u64()? as u16;
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(300)).ok()?;
    Some(port)
}

fn sizes(s: &Settings) -> Value {
    json!({ "resolution": format!("{}x{}", s.out_width, s.out_height), "fps": s.fps, "video_bitrate_kbps": s.stream.kbps })
}

/// Avisa al núcleo que se sale al aire, con qué medidas, o que se corta a propósito.
pub fn tell(sh: &Shared, on: bool) -> bool {
    let s = &sh.project().settings;
    let mut v = sizes(s);
    (v["on"], v["vertical"]) = (on.into(), s.vertical.on.then(|| sizes(&s.upright())).into());
    kit::call("nucleo", "POST", "/nucleo/estudio", &v).is_ok()
}

pub fn run(sh: &std::sync::Arc<Shared>) {
    let (mut told, mut scenes) = (Value::Null, Value::Null);
    while !sh.quit.load(Relaxed) {
        let p = sh.project();
        if !p.settings.kit.enabled {
            *sh.kit.lock() = Kit::default();
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let state = kit::call("nucleo", "GET", "/api/state", &Value::Null).unwrap_or_default();
        let rtmp_port = state["port"].as_u64().unwrap_or(0) as u16;
        *sh.kit.lock() = Kit { panel_port: panel_port().unwrap_or(0), rtmp_port, state, bot: kit::botcfg::bot_state().unwrap_or_default() };

        let on = sh.on_air.load(Relaxed) && p.settings.stream.via_kit;
        let s = &p.settings;
        let now = json!([on, sizes(s), s.vertical]);
        if rtmp_port == 0 {
            told = Value::Null; // cuando vuelva, se le cuenta de nuevo
        } else if now != told && tell(sh, on) {
            told = now;
        }
        // para cambiar el título y el juego según la escena
        let names: Vec<&str> = p.scenes.iter().map(|s| s.name.as_str()).collect();
        let now = json!({ "escena": p.scene(p.program).map_or("", |s| &s.name), "escenas": names, "en_vivo": sh.on_air.load(Relaxed), "pid": std::process::id() });
        if now != scenes && kit::write_json(&kit::dir().join("estudio.json"), &now).is_ok() {
            scenes = now;
        }
        std::thread::sleep(Duration::from_millis(700));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_how_the_delay_is() {
        let of = |state| Kit { state, ..Kit::default() }.delay();
        assert_eq!(of(Value::Null), None);
        assert_eq!(of(json!({ "mode": "live", "delay": 0 })), Some((2, "Delay apagado".into())));
        assert_eq!(of(json!({ "mode": "filler", "filler_left": 12 })), Some((3, "Aplicando delay · faltan 12 s".into())));
        assert_eq!(of(json!({ "mode": "delayed", "delay": 30.2 })), Some((1, "Delay prendido · 30 s".into())));
    }
}
