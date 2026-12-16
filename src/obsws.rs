//! Servidor compatible con obs-websocket 5: por acá funcionan los botones de
//! Stream Deck y otras apps hechas para OBS.
use crate::model::*;
use crate::{Cmd, Shared, dsp};
use base64::{Engine, prelude::BASE64_STANDARD as B64};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use tungstenite::handshake::server::{Request, Response};
use tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
use tungstenite::{Message, WebSocket, accept_hdr};

/// Puerto y contraseña. Si OBS está instalado se usan los suyos, así lo que ya se conectaba a OBS se conecta acá.
pub fn config() -> (u16, String) {
    let read = |p: PathBuf| -> Option<(u16, String)> {
        let c: Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
        let password = if c["auth_required"].as_bool()? { c["server_password"].as_str()? } else { "" };
        Some((c["server_port"].as_u64()? as u16, password.to_string()))
    };
    let file = data_dir().join("websocket.json");
    if let Some(c) = read(file.clone()) {
        return c;
    }
    let obs = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("obs-studio/plugin_config/obs-websocket/config.json");
    let (port, password) = read(obs).filter(|c| !c.1.is_empty()).unwrap_or_else(|| (4455, random(16)));
    let _ = std::fs::write(file, json!({ "server_port": port, "auth_required": true, "server_password": password }).to_string());
    (port, password)
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut v = vec![0u8; n];
    assert!(unsafe { BCryptGenRandom(None, &mut v, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok(), "Windows no da números al azar");
    v
}

pub fn random(bytes: usize) -> String {
    B64.encode(random_bytes(bytes))
}

fn auth(password: &str, salt: &str, challenge: &str) -> String {
    let secret = B64.encode(Sha256::digest(format!("{password}{salt}")));
    B64.encode(Sha256::digest(format!("{secret}{challenge}")))
}

pub fn run(sh: &Arc<Shared>) {
    let (port, password) = config();
    let mut told = false;
    while !sh.quit.load(Relaxed) {
        let l = match TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => l,
            Err(_) => {
                if !told {
                    crate::log(&format!("El puerto {port} de obs-websocket está ocupado (¿OBS abierto?): se reintenta."));
                    told = true;
                }
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        for c in l.incoming().flatten() {
            let (sh, password) = (sh.clone(), password.clone());
            std::thread::spawn(move || client(c, &sh, &password));
        }
    }
}

/// Lo que se compara para avisar los cambios.
#[derive(PartialEq, Clone, Default)]
struct Seen {
    program: Id,
    preview: Id,
    studio: bool,
    scenes: Vec<(Id, String)>,
    stream: bool,
    record: bool,
    paused: bool,
    replay: bool,
    saved: Option<PathBuf>,
    mutes: Vec<(Id, bool)>,
}

impl Seen {
    fn now(sh: &Shared) -> Seen {
        let p = sh.project();
        let o = sh.outputs.lock();
        Seen {
            program: p.program,
            preview: p.preview,
            studio: p.studio,
            scenes: p.scenes.iter().map(|s| (s.id, s.name.clone())).collect(),
            stream: o.stream.is_some(),
            record: o.record.is_some(),
            paused: o.paused,
            replay: o.replay.is_some(),
            saved: o.saved.clone(),
            mutes: p.sources.iter().filter(|s| s.kind.has_audio()).map(|s| (s.id, s.audio.muted)).collect(),
        }
    }
}

type Ws = WebSocket<TcpStream>;

#[allow(clippy::result_large_err)]
fn client(c: TcpStream, sh: &Shared, password: &str) -> Option<()> {
    c.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut ws = accept_hdr(c, |req: &Request, mut res: Response| {
        // hay clientes que piden el subprotocolo y cortan si no se lo confirman
        if req.headers().get("Sec-WebSocket-Protocol").is_some_and(|p| p.to_str().unwrap_or("").contains("obswebsocket.json")) {
            res.headers_mut().insert("Sec-WebSocket-Protocol", "obswebsocket.json".parse().unwrap());
        }
        Ok(res)
    })
    .ok()?;
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(50))).ok()?;
    let send = |ws: &mut Ws, op: u8, d: Value| ws.send(Message::text(json!({ "op": op, "d": d }).to_string())).ok();
    let (salt, challenge) = (random(32), random(32));
    let mut hello = json!({ "obsWebSocketVersion": "5.5.0", "rpcVersion": 1 });
    if !password.is_empty() {
        hello["authentication"] = json!({ "challenge": challenge, "salt": salt });
    }
    send(&mut ws, 0, hello)?;

    let (mut ready, mut events) = (false, 0u64);
    let mut seen = Seen::now(sh);
    while !sh.quit.load(Relaxed) {
        match ws.read() {
            Ok(Message::Text(t)) => {
                let m: Value = serde_json::from_str(&t).unwrap_or_default();
                let d = &m["d"];
                match m["op"].as_u64() {
                    Some(1) => {
                        if !password.is_empty() && d["authentication"].as_str() != Some(&auth(password, &salt, &challenge)) {
                            let _ = ws.close(Some(CloseFrame { code: CloseCode::from(4009), reason: "Authentication failed.".into() }));
                            let _ = ws.flush();
                            return None;
                        }
                        // sin pedir nada: todos los eventos menos los de mucho volumen
                        (ready, events) = (true, d["eventSubscriptions"].as_u64().unwrap_or(0x7FF));
                        send(&mut ws, 2, json!({ "negotiatedRpcVersion": 1 }))?;
                    }
                    Some(3) if ready => {
                        events = d["eventSubscriptions"].as_u64().unwrap_or(events);
                        send(&mut ws, 2, json!({ "negotiatedRpcVersion": 1 }))?;
                    }
                    Some(6) if ready => {
                        let r = answer(sh, d);
                        send(&mut ws, 7, r)?;
                    }
                    Some(8) if ready => {
                        let results: Vec<Value> = d["requests"].as_array().into_iter().flatten().map(|r| answer(sh, r)).collect();
                        send(&mut ws, 9, json!({ "requestId": d["requestId"], "results": results }))?;
                    }
                    _ => {
                        let _ = ws.close(Some(CloseFrame { code: CloseCode::from(4007), reason: "Not identified.".into() }));
                        return None;
                    }
                }
            }
            Ok(Message::Close(_)) => return None,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return None,
        }
        if ready {
            let now = Seen::now(sh);
            for (intent, kind, data) in changes(sh, &seen, &now) {
                if events & intent != 0 {
                    send(&mut ws, 5, json!({ "eventType": kind, "eventIntent": intent, "eventData": data }))?;
                }
            }
            seen = now;
        }
    }
    None
}

fn uuid(id: Id) -> String {
    format!("00000000-0000-4000-8000-{id:012x}")
}

fn changes(sh: &Shared, a: &Seen, b: &Seen) -> Vec<(u64, &'static str, Value)> {
    let mut out = vec![];
    if a == b {
        return out;
    }
    let p = sh.project();
    let name = |id: Id| p.scene(id).map_or("", |s| &s.name).to_string();
    let scene = |id: Id| json!({ "sceneName": name(id), "sceneUuid": uuid(id) });
    const SCENES: u64 = 1 << 2;
    const INPUTS: u64 = 1 << 3;
    const OUTPUTS: u64 = 1 << 6;
    const UI: u64 = 1 << 10;
    if a.scenes != b.scenes {
        out.push((SCENES, "SceneListChanged", json!({ "scenes": scene_list(&p) })));
    }
    if a.program != b.program {
        out.push((SCENES, "CurrentProgramSceneChanged", scene(b.program)));
    }
    if b.studio && (a.preview != b.preview || !a.studio) {
        out.push((SCENES, "CurrentPreviewSceneChanged", scene(b.preview)));
    }
    if a.studio != b.studio {
        out.push((UI, "StudioModeStateChanged", json!({ "studioModeEnabled": b.studio })));
    }
    let state = |on| if on { "OBS_WEBSOCKET_OUTPUT_STARTED" } else { "OBS_WEBSOCKET_OUTPUT_STOPPED" };
    for (was, is, kind) in [(a.stream, b.stream, "StreamStateChanged"), (a.record, b.record, "RecordStateChanged"), (a.replay, b.replay, "ReplayBufferStateChanged")] {
        if was != is {
            out.push((OUTPUTS, kind, json!({ "outputActive": is, "outputState": state(is), "outputPath": null })));
        }
    }
    if let Some(path) = b.saved.as_ref().filter(|_| a.saved != b.saved) {
        out.push((OUTPUTS, "ReplayBufferSaved", json!({ "savedReplayPath": path.to_string_lossy() })));
    }
    if a.paused != b.paused && b.record {
        let s = if b.paused { "OBS_WEBSOCKET_OUTPUT_PAUSED" } else { "OBS_WEBSOCKET_OUTPUT_RESUMED" };
        out.push((OUTPUTS, "RecordStateChanged", json!({ "outputActive": !b.paused, "outputState": s, "outputPath": null })));
    }
    for m in b.mutes.iter().filter(|m| a.mutes.iter().any(|o| o.0 == m.0 && o.1 != m.1)) {
        let name = p.source(m.0).map_or("", |s| &s.name);
        out.push((INPUTS, "InputMuteStateChanged", json!({ "inputName": name, "inputUuid": uuid(m.0), "inputMuted": m.1 })));
    }
    out
}

/// OBS las da de abajo para arriba.
fn scene_list(p: &Project) -> Vec<Value> {
    p.scenes.iter().rev().enumerate().map(|(i, s)| json!({ "sceneIndex": i, "sceneName": s.name, "sceneUuid": uuid(s.id) })).collect()
}

fn answer(sh: &Shared, d: &Value) -> Value {
    let kind = d["requestType"].as_str().unwrap_or("");
    let result = request(sh, kind, &d["requestData"]);
    if result.is_ok() && !kind.starts_with("Get") {
        // que el próximo pedido ya vea el cambio
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        sh.send(Cmd::Done(tx));
        let _ = rx.recv_timeout(Duration::from_millis(500));
        // quien corta una grabación suele abrirla enseguida: que ya esté entera
        let limit = Instant::now() + Duration::from_secs(8);
        while kind == "StopRecord" && !sh.outputs.lock().settled() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let (status, data) = match result {
        Ok(v) => (json!({ "result": true, "code": 100 }), v),
        Err((code, comment)) => (json!({ "result": false, "code": code, "comment": comment }), Value::Null),
    };
    let mut r = json!({ "requestType": kind, "requestId": d["requestId"], "requestStatus": status });
    if !data.is_null() {
        r["responseData"] = data;
    }
    r
}

fn timecode(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}.{:03}", s / 3600, s / 60 % 60, s % 60, d.subsec_millis())
}

fn request(sh: &Shared, kind: &str, d: &Value) -> Result<Value, (u32, String)> {
    let p = sh.project();
    let missing = |what: &str| (600, format!("No encuentro {what}."));
    let scene = |name: &str, id: &str| {
        let s = p.scenes.iter().find(|s| d[name].as_str() == Some(&s.name) || d[id].as_str() == Some(&uuid(s.id)));
        s.ok_or_else(|| missing("esa escena"))
    };
    let input = || {
        let s = p.sources.iter().find(|s| d["inputName"].as_str() == Some(&s.name) || d["inputUuid"].as_str() == Some(&uuid(s.id)));
        s.ok_or_else(|| missing("esa fuente"))
    };
    let outputs = || {
        let o = sh.outputs.lock();
        (o.stream.as_ref().map(|o| o.time()), o.record.as_ref().map(|o| o.time()), o.replay.is_some(), o.paused)
    };
    let act = |a: Action| {
        sh.send(Cmd::Do(a));
        Ok(Value::Null)
    };
    // arrancar algo que ya está andando, o cortar lo que no, es un error en el protocolo
    let switch = |on: bool, want: bool, a: Action| match (on, want) {
        (true, true) => Err((500, "Ya está en marcha.".to_string())),
        (false, false) => Err((501, "No está en marcha.".to_string())),
        _ => act(a),
    };
    let now = |id: Id, key: &str| {
        let n = p.scene(id).map_or("", |s| &s.name);
        let mut v = json!({ "sceneName": n, "sceneUuid": uuid(id) });
        v[format!("{key}Name")] = n.into();
        v[format!("{key}Uuid")] = uuid(id).into();
        v
    };
    let status = |since: Option<Duration>| {
        let d = since.unwrap_or_default();
        json!({ "outputActive": since.is_some(), "outputTimecode": timecode(d), "outputDuration": d.as_millis() as u64 })
    };
    match kind {
        "GetVersion" => Ok(json!({
            "obsVersion": "31.0.0", "obsWebSocketVersion": "5.5.0", "rpcVersion": 1, "platform": "windows", "platformDescription": "Rust Live",
            "supportedImageFormats": ["png"], "availableRequests": REQUESTS,
        })),
        "GetStats" => {
            let s = sh.stats.lock().clone();
            Ok(json!({
                "cpuUsage": s.cpu, "memoryUsage": s.memory, "activeFps": s.fps, "averageFrameRenderTime": s.render_ms, "renderSkippedFrames": s.lagged,
                "renderTotalFrames": 0, "outputSkippedFrames": 0, "outputTotalFrames": 0, "availableDiskSpace": 0,
                "webSocketSessionIncomingMessages": 0, "webSocketSessionOutgoingMessages": 0,
            }))
        }
        "GetSceneList" => {
            let mut v = now(p.program, "currentProgramScene");
            let prev = p.studio.then(|| p.scene(p.preview)).flatten();
            v["currentPreviewSceneName"] = prev.map(|s| s.name.clone()).into();
            v["currentPreviewSceneUuid"] = prev.map(|s| uuid(s.id)).into();
            v["scenes"] = scene_list(&p).into();
            Ok(v)
        }
        "GetGroupList" => Ok(json!({ "groups": [] })),
        "GetCurrentProgramScene" => Ok(now(p.program, "currentProgramScene")),
        "SetCurrentProgramScene" => act(Action::Scene(scene("sceneName", "sceneUuid")?.id)),
        "GetCurrentPreviewScene" if p.studio => Ok(now(p.preview, "currentPreviewScene")),
        "SetCurrentPreviewScene" if p.studio => {
            sh.send(Cmd::Preview(scene("sceneName", "sceneUuid")?.id));
            Ok(Value::Null)
        }
        "GetCurrentPreviewScene" | "SetCurrentPreviewScene" => Err((506, "El modo estudio está apagado.".into())),
        "GetStudioModeEnabled" => Ok(json!({ "studioModeEnabled": p.studio })),
        "SetStudioModeEnabled" => {
            if d["studioModeEnabled"].as_bool().is_some_and(|on| on != p.studio) { act(Action::ToggleStudio) } else { Ok(Value::Null) }
        }
        "TriggerStudioModeTransition" => act(Action::Transition),

        "GetStreamStatus" => {
            let mut v = status(outputs().0);
            let s = sh.outputs.lock().stream.as_ref().map(|o| o.stats.lock().clone()).unwrap_or_default();
            for (k, n) in [("outputSkippedFrames", s.skipped), ("outputTotalFrames", 0), ("outputBytes", s.bytes), ("outputCongestion", 0)] {
                v[k] = n.into();
            }
            v["outputReconnecting"] = false.into();
            Ok(v)
        }
        "StartStream" => switch(outputs().0.is_some(), true, Action::ToggleStream),
        "StopStream" => switch(outputs().0.is_some(), false, Action::ToggleStream),
        "ToggleStream" => act(Action::ToggleStream).map(|_| json!({ "outputActive": outputs().0.is_none() })),
        "GetRecordStatus" => {
            let mut v = status(outputs().1);
            v["outputPaused"] = outputs().3.into();
            v["outputBytes"] = 0.into();
            Ok(v)
        }
        "StartRecord" => switch(outputs().1.is_some(), true, Action::ToggleRecord),
        "StopRecord" => {
            let path = sh.outputs.lock().record.as_ref().map(|r| r.path.to_string_lossy().into_owned());
            switch(path.is_some(), false, Action::ToggleRecord).map(|_| json!({ "outputPath": path }))
        }
        "ToggleRecord" => act(Action::ToggleRecord).map(|_| json!({ "outputActive": outputs().1.is_none() })),
        "PauseRecord" => switch(outputs().3, true, Action::TogglePause),
        "ResumeRecord" => switch(outputs().3, false, Action::TogglePause),
        "ToggleRecordPause" => act(Action::TogglePause).map(|_| json!({ "outputPaused": !outputs().3 })),
        "GetRecordDirectory" => Ok(json!({ "recordDirectory": p.settings.record.dir })),
        "GetReplayBufferStatus" => Ok(json!({ "outputActive": outputs().2 })),
        "StartReplayBuffer" => switch(outputs().2, true, Action::ToggleReplay),
        "StopReplayBuffer" => switch(outputs().2, false, Action::ToggleReplay),
        "ToggleReplayBuffer" => act(Action::ToggleReplay).map(|_| json!({ "outputActive": !outputs().2 })),
        "SaveReplayBuffer" if !outputs().2 => Err((501, "El buffer de repetición está apagado.".into())),
        "SaveReplayBuffer" => act(Action::SaveReplay),

        "GetInputList" => Ok(json!({ "inputs": p.sources.iter().filter(|s| !matches!(s.kind, Kind::Scene { .. })).map(|s| json!({
            "inputName": s.name, "inputUuid": uuid(s.id), "inputKind": s.kind.label(), "unversionedInputKind": s.kind.label(),
        })).collect::<Vec<_>>() })),
        "GetInputMute" => Ok(json!({ "inputMuted": input()?.audio.muted })),
        "SetInputMute" => {
            let (s, on) = (input()?, d["inputMuted"].as_bool().ok_or((300, "Falta inputMuted.".to_string()))?);
            if s.audio.muted != on { act(Action::ToggleMute(s.id)) } else { Ok(Value::Null) }
        }
        "ToggleInputMute" => {
            let s = input()?;
            act(Action::ToggleMute(s.id)).map(|_| json!({ "inputMuted": !s.audio.muted }))
        }
        "GetInputVolume" => {
            let db = input()?.audio.db;
            Ok(json!({ "inputVolumeDb": db, "inputVolumeMul": dsp::db(db) }))
        }
        "SetInputVolume" => {
            let db = d["inputVolumeDb"].as_f64().map(|v| v as f32).or(d["inputVolumeMul"].as_f64().map(|v| dsp::to_db(v as f32)));
            sh.send(Cmd::Volume(input()?.id, db.ok_or((300, "Falta el volumen.".to_string()))?.clamp(-100., 26.)));
            Ok(Value::Null)
        }
        "TriggerMediaInputAction" => {
            let id = input()?.id;
            sh.restart.lock().push(id);
            Ok(Value::Null)
        }

        "GetSceneItemList" => {
            let s = scene("sceneName", "sceneUuid")?;
            let n = s.items.len();
            Ok(json!({ "sceneItems": s.items.iter().enumerate().rev().map(|(i, it)| json!({
                "sceneItemId": it.id, "sceneItemIndex": n - 1 - i, "sceneItemEnabled": it.visible, "sceneItemLocked": it.locked,
                "sourceName": p.source(it.source).map_or("", |s| &s.name), "sourceUuid": uuid(it.source),
                "sourceType": "OBS_SOURCE_TYPE_INPUT", "inputKind": p.source(it.source).map(|s| s.kind.label()), "isGroup": null,
            })).collect::<Vec<_>>() }))
        }
        "GetSceneItemId" => {
            let name = d["sourceName"].as_str();
            let it = scene("sceneName", "sceneUuid")?.items.iter().find(|i| p.source(i.source).map(|s| s.name.as_str()) == name);
            Ok(json!({ "sceneItemId": it.ok_or_else(|| missing("esa fuente"))?.id }))
        }
        "GetSceneItemEnabled" | "SetSceneItemEnabled" => {
            let s = scene("sceneName", "sceneUuid")?;
            let it = s.items.iter().find(|i| d["sceneItemId"].as_u64() == Some(i.id)).ok_or_else(|| missing("ese ítem"))?;
            if kind.starts_with("Get") {
                return Ok(json!({ "sceneItemEnabled": it.visible }));
            }
            if d["sceneItemEnabled"].as_bool().is_some_and(|on| on != it.visible) { act(Action::ToggleItem(s.id, it.id)) } else { Ok(Value::Null) }
        }
        "SaveSourceScreenshot" => {
            let path = d["imageFilePath"].as_str().ok_or((300, "Falta imageFilePath.".to_string()))?;
            *sh.screenshot.lock() = Some(path.into());
            Ok(Value::Null)
        }
        "GetSourceScreenshot" => {
            // shortcut: solo lo que sale al aire y en PNG; agregar fuentes sueltas si alguna app las pide
            if d["sourceName"].as_str() != p.scene(p.program).map(|s| s.name.as_str()) || d["imageFormat"].as_str() != Some("png") {
                return Err((600, "Solo se puede capturar la escena al aire, en png.".into()));
            }
            let path = std::env::temp_dir().join(format!("rust-live-{}.png", u64::from_le_bytes(random_bytes(8).try_into().unwrap())));
            *sh.screenshot.lock() = Some(path.clone());
            let limit = Instant::now() + Duration::from_secs(5);
            while !path.exists() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(20));
            }
            let png = std::fs::read(&path).map_err(|_| (702, "La captura no salió.".to_string()))?;
            let _ = std::fs::remove_file(&path);
            Ok(json!({ "imageData": format!("data:image/png;base64,{}", B64.encode(png)) }))
        }
        "GetProfileParameter" => {
            // lo único que otras apps miran: cuánto guarda la repetición
            let seconds = (d["parameterName"] == "RecRBTime").then(|| p.settings.replay_seconds.to_string());
            Ok(json!({ "parameterValue": seconds, "defaultParameterValue": null }))
        }
        "GetVideoSettings" => {
            let s = &p.settings;
            Ok(json!({
                "fpsNumerator": s.fps, "fpsDenominator": 1, "baseWidth": s.width, "baseHeight": s.height, "outputWidth": s.out_width, "outputHeight": s.out_height,
            }))
        }
        "Sleep" => Ok(Value::Null),
        _ => Err((204, format!("{kind} no está disponible."))),
    }
}

const REQUESTS: &[&str] = &[
    "GetVersion", "GetStats", "GetSceneList", "GetGroupList", "GetCurrentProgramScene", "SetCurrentProgramScene", "GetCurrentPreviewScene",
    "SetCurrentPreviewScene", "GetStudioModeEnabled", "SetStudioModeEnabled", "TriggerStudioModeTransition", "GetStreamStatus", "StartStream", "StopStream",
    "ToggleStream", "GetRecordStatus", "StartRecord", "StopRecord", "ToggleRecord", "PauseRecord", "ResumeRecord", "ToggleRecordPause", "GetRecordDirectory",
    "GetReplayBufferStatus", "StartReplayBuffer", "StopReplayBuffer", "ToggleReplayBuffer", "SaveReplayBuffer", "GetInputList", "GetInputMute",
    "SetInputMute", "ToggleInputMute", "GetInputVolume", "SetInputVolume", "TriggerMediaInputAction", "GetSceneItemList", "GetSceneItemId",
    "GetSceneItemEnabled", "SetSceneItemEnabled", "SaveSourceScreenshot", "GetSourceScreenshot", "GetProfileParameter",
    "GetVideoSettings", "Sleep",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_matches_the_protocol() {
        // el ejemplo de la documentación de obs-websocket
        let a = auth("supersecretpassword", "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=", "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY=");
        assert_eq!(a, "1Ct943GAT+6YQUUX47Ia/ncufilbe6+oD6lY+5kaCu4=");
    }

    #[test]
    fn answers_like_obs() {
        let mut p = Project::default();
        p.scenes.push(Scene { id: 9, name: "Juego".into(), ..Default::default() });
        let (sh, rx) = Shared::new(p);
        let v = answer(&sh, &json!({ "requestType": "GetSceneList", "requestId": "a" }));
        assert_eq!((v["responseData"]["currentProgramSceneName"].as_str(), v["responseData"]["scenes"][0]["sceneName"].as_str()), (Some("Escena"), Some("Juego")));
        let v = answer(&sh, &json!({ "requestType": "SetCurrentProgramScene", "requestId": "b", "requestData": { "sceneName": "Juego" } }));
        assert_eq!(v["requestStatus"]["result"], true);
        assert!(matches!(rx.try_recv(), Ok(Cmd::Do(Action::Scene(9)))));
        assert_eq!(answer(&sh, &json!({ "requestType": "StopStream" }))["requestStatus"]["code"], 501);
        assert_eq!(answer(&sh, &json!({ "requestType": "Inventado" }))["requestStatus"]["code"], 204);
    }

    /// Lo que le pide Valoranchi a OBS para sacar sus clips.
    #[test]
    fn tells_about_a_saved_replay() {
        let (sh, _rx) = Shared::new(Project::default());
        let v = answer(&sh, &json!({ "requestType": "GetProfileParameter", "requestData": { "parameterCategory": "AdvOut", "parameterName": "RecRBTime" } }));
        assert_eq!(v["responseData"]["parameterValue"], "30");
        let before = Seen::now(&sh);
        sh.outputs.lock().saved = Some("C:/clips/a.mp4".into());
        let events = changes(&sh, &before, &Seen::now(&sh));
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].1, &events[0].2["savedReplayPath"]), ("ReplayBufferSaved", &json!("C:/clips/a.mp4")));
    }
}
