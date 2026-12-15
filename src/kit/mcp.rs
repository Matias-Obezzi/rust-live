//! MCP para agentes de IA: ver y cambiar el estudio (escenas, fuentes, filtros, ajustes), lo que sale en vivo y las pantallas. Cada pedido es
//! un POST con un mensaje JSON-RPC a http://127.0.0.1:8080/mcp. Las herramientas y sus textos están en mcp.json.
use super::{Res, VERSION, botcfg, call, channel, scenes, screens, str_of};
use serde_json::{Value, json};
use std::sync::LazyLock;

/// La primera es la que se usa si el cliente pide otra.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

static TEXTS: LazyLock<Value> = LazyLock::new(|| {
    let mut v: Value = serde_json::from_str(include_str!("mcp.json")).expect("mcp.json");
    let save = v["herramientas"].as_array_mut().unwrap().iter_mut().find(|t| t["name"] == "guardar_pantalla").unwrap();
    save["inputSchema"]["properties"]["pantalla"]["properties"]["piezas"]["items"]["properties"]["tipo"]["enum"] = screens::kinds().into();
    v
});

/// Corre una herramienta. El error es algo que el agente tiene que corregir.
fn run(name: &str, args: &Value, port: u16) -> Res<Value> {
    let link = |p: &Value| format!("http://127.0.0.1:{port}/pantalla/{}", str_of(p, "id"));
    let with_link = |mut p: Value| {
        p["link"] = link(&p).into();
        p
    };
    Ok(match name {
        "ver_piezas" => json!({ "formatos": { "horizontal": { "ancho": 1920, "alto": 1080 }, "vertical": { "ancho": 1080, "alto": 1920 } }, "piezas": *screens::SCHEMA }),
        "listar_pantallas" => screens::all()
            .iter()
            .map(|p| json!({ "id": p["id"], "nombre": p["nombre"], "formato": p["formato"], "piezas": p["piezas"].as_array().map_or(0, Vec::len), "link": link(p) }))
            .collect(),
        "ver_pantalla" => with_link(screens::all().into_iter().find(|p| p["id"] == args["id"]).ok_or("No hay una pantalla con ese id. listar_pantallas dice cuáles hay.")?),
        "guardar_pantalla" => with_link(screens::save(&args["pantalla"])?),
        "borrar_pantalla" => {
            screens::delete(str_of(args, "id"))?;
            json!({ "borrada": args["id"] })
        }
        "ver_textos" => screens::texts(),
        "guardar_textos" => screens::save_texts(&args["textos"])?,
        "ver_temas" => screens::themes().into(),
        "guardar_temas" => screens::save_themes(&args["temas"])?,
        "datos_en_vivo" => screens::live_data(),
        "ver_estudio" => studio("ver", args)?,
        "ver_opciones" => studio("opciones", args)?,
        "cambiar_estudio" => studio("cambiar", args)?,
        "accion_estudio" => studio("accion", args)?,
        "captura" => studio("captura", args)?,
        "ver_estado" => json!({
            "estudio": studio("estado", args).unwrap_or_else(|e| json!({ "error": e })),
            "emision": core("GET", "/api/state", &Value::Null).unwrap_or_else(|e| json!({ "error": e })),
            "bot": botcfg::state()["bot"],
        }),
        "ver_transmision" => {
            let s = core("GET", "/api/state", &Value::Null)?;
            json!({ "delay": s["filler"], "videos": s["files"], "destinos": s["destinations"], "prioridad": s["prioridad"],
                    "bot": botcfg::state()["config"], "presets": channel::presets(), "escenas": scenes::read()["reglas"] })
        }
        "cambiar_transmision" => change(str_of(args, "que"), &args["datos"])?,
        "ver_canal" => channel::read(),
        "buscar_categoria" => channel::search(str_of(args, "texto")),
        _ => return Err("No existe esa herramienta.".into()),
    })
}

fn studio(path: &str, args: &Value) -> Res<Value> {
    let body = if args.is_null() { json!({}) } else { args.clone() };
    call("mando", "POST", &format!("/{path}"), &body).map_err(|e| if e.starts_with("no contesta") { format!("El estudio {e}") } else { e })
}

fn core(method: &str, path: &str, body: &Value) -> Res<Value> {
    call("nucleo", method, path, body).map_err(|e| if e.starts_with("no contesta") { format!("El núcleo de transmisión {e}") } else { e })
}

/// Las cuentas y los logins no están: son de la persona.
fn change(what: &str, data: &Value) -> Res<Value> {
    if !data.is_object() {
        return Err("datos tiene que ser un objeto.".into());
    }
    match what {
        "delay" => core("POST", "/api/settings", data).map(|_| json!({ "listo": false, "aviso": "El video se está preparando: en unos segundos ver_transmision muestra lo nuevo." })),
        "prioridad" => core("POST", "/api/destinations/prioridad", data),
        "destino_agregar" => core("POST", "/api/destinations/add", data),
        "destino_cambiar" => core("POST", "/api/destinations/update", data),
        "destino_prender" => core("POST", "/api/destinations/enable", data),
        "destino_bitrate" => core("POST", "/api/destinations/bitrate", data),
        "destino_borrar" => core("POST", "/api/destinations/delete", data),
        "bot" => {
            // lo que no viene queda como está
            let mut all = botcfg::state()["config"].clone();
            for (k, v) in data.as_object().unwrap() {
                *all.get_mut(k).ok_or(format!("El bot no tiene «{k}»."))? = v.clone();
            }
            botcfg::save(&all).map(|c| json!({ "cambio": c }))
        }
        "titulo" => channel::save(data),
        "preset" => channel::save_preset(data).map(|_| channel::presets().into()),
        "preset_borrar" => channel::delete_preset(str_of(data, "nombre")).map(|_| channel::presets().into()),
        "escenas" => scenes::save(data).map(|_| scenes::read()["reglas"].clone()),
        _ => Err("No conozco ese «que».".into()),
    }
}

/// Un mensaje JSON-RPC. `None` si era una notificación: no lleva respuesta.
pub fn answer(m: &Value, port: u16) -> Option<Value> {
    let method = m["method"].as_str().filter(|_| m["jsonrpc"] == "2.0");
    let Some(method) = method else { return Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32600, "message": "Pedido inválido." } })) };
    let id = m.get("id")?;
    let ok = |r: Value| Some(json!({ "jsonrpc": "2.0", "id": id, "result": r }));
    let bad = |code: i32, text: String| Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": text } }));
    let p = &m["params"];
    match method {
        "initialize" => {
            let version = VERSIONS.iter().find(|v| p["protocolVersion"] == **v).unwrap_or(&VERSIONS[0]);
            ok(json!({ "protocolVersion": version, "capabilities": { "tools": {} }, "serverInfo": { "name": "rust-obs", "title": "Rust Live", "version": VERSION },
                "instructions": format!("{} Guía completa, con cada pieza y sus opciones: http://127.0.0.1:{port}/llms.txt", str_of(&TEXTS, "instrucciones")) }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({ "tools": TEXTS["herramientas"] })),
        "tools/call" => {
            let (name, args) = (str_of(p, "name"), &p["arguments"]);
            if !TEXTS["herramientas"].as_array().unwrap().iter().any(|t| t["name"] == name) {
                return bad(-32602, format!("No existe la herramienta {name}."));
            }
            if !args.is_null() && !args.is_object() {
                return bad(-32602, "Los argumentos van como un objeto.".into());
            }
            ok(match run(name, args, port) {
                Ok(r) if r["jpeg"].is_string() => json!({ "content": [{ "type": "image", "data": r["jpeg"], "mimeType": "image/jpeg" }] }),
                Ok(r) => json!({ "content": [{ "type": "text", "text": r.to_string() }] }),
                Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
            })
        }
        _ => bad(-32601, format!("No conozco el método {method}.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_makes_a_screen() {
        let _alone = super::super::tests::ALONE.lock();
        let ask = |method: &str, params: Value| answer(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }), 8080).unwrap();
        assert_eq!(ask("initialize", json!({ "protocolVersion": "2025-03-26" }))["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(ask("initialize", json!({ "protocolVersion": "1" }))["result"]["protocolVersion"], "2025-06-18");
        assert!(answer(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }), 8080).is_none());
        assert_eq!(answer(&json!([]), 8080).unwrap()["error"]["code"], -32600);
        assert_eq!(ask("otro", json!({}))["error"]["code"], -32601);
        assert_eq!(ask("tools/list", json!({}))["result"]["tools"].as_array().unwrap().len(), 20);
        let call = |name: &str, args: Value| {
            let r = ask("tools/call", json!({ "name": name, "arguments": args }))["result"].clone();
            (r["isError"] == true, str_of(&r["content"][0], "text").to_string())
        };
        assert!(call("cambiar_estudio", json!({ "cambios": [] })).1.contains("El estudio no contesta"));
        assert!(call("cambiar_transmision", json!({ "que": "bot", "datos": { "clave": 1 } })).1.contains("no tiene «clave»"));
        let (failed, text) = call("guardar_pantalla", json!({ "pantalla": { "nombre": "MCP", "piezas": [{ "tipo": "chat", "x": 0, "y": 0, "w": 400, "h": 300 }] } }));
        assert!(!failed, "{text}");
        let p: Value = serde_json::from_str(&text).unwrap();
        assert!(str_of(&p, "link").ends_with(str_of(&p, "id")));
        assert!(call("ver_pantalla", json!({ "id": "nada" })).0);
        assert!(!call("borrar_pantalla", json!({ "id": p["id"] })).0);
        assert!(call("borrar_pantalla", json!({ "id": p["id"] })).0);
    }
}
