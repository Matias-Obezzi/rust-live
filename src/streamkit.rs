//! Lo que el estudio sabe de Stream Kit: sigue el estado del núcleo y le cuenta qué está pasando acá.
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
}

impl Kit {
    pub fn url(&self, page: &str) -> String {
        format!("http://127.0.0.1:{}{page}", self.panel_port)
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

/// Avisa al núcleo que se sale al aire, con qué medidas, o que se corta a propósito.
pub fn tell(sh: &Shared, on: bool) -> bool {
    let s = &sh.project().settings;
    let size = format!("{}x{}", s.out_width, s.out_height);
    let v = json!({ "on": on, "resolution": size, "fps": s.fps, "video_bitrate_kbps": s.stream.kbps });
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
        *sh.kit.lock() = Kit { panel_port: panel_port().unwrap_or(0), rtmp_port, state };

        let on = sh.on_air.load(Relaxed) && p.settings.stream.via_kit;
        let s = &p.settings;
        let now = json!([on, s.out_width, s.out_height, s.fps, s.stream.kbps]);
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
