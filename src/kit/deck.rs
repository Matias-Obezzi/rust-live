//! Los botones para una botonera: Stream Deck (Elgato) o StreamDock (Mirabox). Es el mismo plugin en las dos. Cada tecla muestra
//! cómo está lo suyo (al aire, silenciado, los segundos de delay) y al tocarla lo cambia.
use super::{DECK, Res, botcfg, call, channel, scenes, str_of, write_json};
use crate::win::{self, Process};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PLUGIN: &str = "com.rust-live.toggle.sdPlugin";
/// Como se llamaba antes: igual que el de Stream Kit, y se pisaban.
const OLD: &str = "com.streamdelay.toggle.sdPlugin";
/// Nombre, carpeta de la app en %APPDATA%, subcarpeta de plugins y programa.
const APPS: [(&str, &str, &str, &str); 2] =
    [("StreamDock", "HotSpot/StreamDock", "plugins", "StreamDock.exe"), ("Stream Deck", "Elgato/StreamDeck", "Plugins", "StreamDeck.exe")];

fn base(folder: &str) -> Option<PathBuf> {
    Some(Path::new(&std::env::var_os("APPDATA")?).join(folder)).filter(|p| p.is_dir())
}

/// Las botoneras instaladas en esta PC y si ya tienen el botón.
pub fn apps() -> Value {
    APPS.iter().filter_map(|(name, folder, sub, _)| Some(json!({ "nombre": name, "instalado": base(folder)?.join(sub).join(PLUGIN).is_dir() }))).collect()
}

/// Cierra y vuelve a abrir la app de la botonera, para que cargue el plugin. Si no estaba abierta, no la abre.
fn restart(exe: &str) -> bool {
    use std::os::windows::process::CommandExt;
    let Some(pid) = win::root_pid(exe) else { return false };
    let Some((path, p)) = win::path_of(pid).zip(Process::open(pid)) else { return false };
    p.kill();
    p.wait(Duration::from_secs(10));
    // fuera del grupo de procesos de esta parte: si no, se cerraría con ella
    std::process::Command::new(&path).current_dir(Path::new(&path).parent().unwrap_or(Path::new("."))).creation_flags(win::BREAKAWAY).spawn().is_ok()
}

/// Deja el plugin en `plugins`, con la dirección del panel y su clave.
fn copy(plugins: &Path, elgato: bool, port: u16, token: &str) -> Res<()> {
    let fail = |e: std::io::Error| format!("No se pudo copiar el botón: {e}");
    std::fs::create_dir_all(plugins).map_err(fail)?;
    DECK.extract(plugins).map_err(fail)?;
    let to = plugins.join(PLUGIN);
    std::fs::write(to.join("config.js"), format!("const BRIDGE = 'http://127.0.0.1:{port}', TOKEN = '{token}';\n")).map_err(fail)?;
    if elgato {
        // Elgato pide estos datos en el manifiesto; StreamDock usa el original
        let p = to.join("manifest.json");
        let mut m = super::read_json(&p).ok_or("El manifiesto del botón está roto.")?;
        m["SDKVersion"] = 2.into();
        m["UUID"] = PLUGIN.trim_end_matches(".sdPlugin").into();
        m["Software"] = json!({ "MinimumVersion": "5.0" });
        m["OS"] = json!([{ "Platform": "windows", "MinimumVersion": "10" }]);
        write_json(&p, &m)?;
    }
    // solo si lo puso Rust Live: el de Stream Kit se queda
    let old = plugins.join(OLD);
    if super::read_json(&old.join("manifest.json")).is_some_and(|m| m["Author"] == "Rust Live") {
        let _ = std::fs::remove_dir_all(old);
    }
    Ok(())
}

/// En cada botonera instalada. Devuelve qué hizo en cada una.
pub fn install(port: u16, token: &str) -> Res<Value> {
    let mut done = vec![];
    for (name, folder, sub, exe) in APPS {
        let Some(b) = base(folder) else { continue };
        copy(&b.join(sub), name == "Stream Deck", port, token)?;
        done.push(json!({ "nombre": name, "reiniciada": restart(exe) }));
    }
    Ok(done.into())
}

/// Lo que necesitan las teclas y sus opciones. Lo que no contesta queda nulo: la tecla lo dice.
pub fn everything() -> Value {
    let core = call("nucleo", "GET", "/api/state", &Value::Null).unwrap_or_default();
    json!({
        "estudio": call("mando", "POST", "/botonera", &json!({})).unwrap_or_default(),
        "delay": if core.is_null() { Value::Null } else { json!({ "mode": core["mode"], "delay": core["delay"], "filler_left": core["filler_left"] }) },
        "plataformas": core["destinations"].as_array().into_iter().flatten()
            .map(|d| json!({ "id": d["id"], "nombre": d["name"], "activa": d["enabled"], "estado": d["state"] })).collect::<Vec<_>>(),
        "presets": channel::presets().iter().map(|p| p["nombre"].clone()).collect::<Vec<_>>(),
    })
}

pub fn press(v: &Value) -> Res<Value> {
    let studio = |path: &str, v: &Value| call("mando", "POST", path, v);
    match str_of(v, "que") {
        "estudio" => studio("/boton", v),
        "paso" => studio("/accion", v), // deshacer y rehacer
        "plataforma" => call("nucleo", "POST", "/api/destinations/enable", &json!({ "id": v["id"], "enabled": v["activa"] })),
        "preset" => {
            let r = scenes::place(str_of(v, "nombre"))?;
            let bad = r.as_object().into_iter().flatten().find_map(|(_, x)| x["error"].as_str());
            bad.map_or(Ok(json!({})), |e| Err(e.into()))
        }
        "bot" => {
            botcfg::restart();
            Ok(json!({}))
        }
        _ => Err("No conozco esa acción.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plugin_lands_with_its_address_and_key() {
        let d = super::super::dir().join("botonera");
        copy(&d, true, 8081, "clave").unwrap();
        copy(&d, true, 8082, "clave2").unwrap(); // instalar de nuevo lo actualiza
        let p = d.join(PLUGIN);
        assert_eq!(std::fs::read_to_string(p.join("config.js")).unwrap(), "const BRIDGE = 'http://127.0.0.1:8082', TOKEN = 'clave2';\n");
        assert!(p.join("index.html").exists() && super::super::read_json(&p.join("manifest.json")).unwrap()["SDKVersion"] == 2);
    }

    #[test]
    fn only_our_old_plugin_goes_away() {
        let d = super::super::dir().join("botonera-vieja");
        for (author, stays) in [("Stream Kit", true), ("Rust Live", false)] {
            std::fs::create_dir_all(d.join(OLD)).unwrap();
            write_json(&d.join(OLD).join("manifest.json"), &json!({ "Author": author })).unwrap();
            copy(&d, false, 8081, "clave").unwrap();
            assert_eq!(d.join(OLD).exists(), stays, "{author}");
        }
    }
}
