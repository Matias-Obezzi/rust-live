//! Claves de las apps de Twitch y Kick y los logins de las cuatro cuentas, desde la web (/config).
use super::channel::fits;
use super::http::{self, Reply, unquote, form};
use super::net::{self, Fail, Net};
use super::{Res, bot_dir, botcfg, config, read_json, str_of, token, write_json};
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

pub const BOT_SCOPES: &str = "chat:read chat:edit moderator:manage:banned_users moderator:manage:chat_messages moderator:read:followers clips:edit moderator:read:chatters \
    moderator:read:blocked_terms moderator:read:chat_settings moderator:read:unban_requests moderator:read:warnings moderator:read:moderators moderator:read:vips";
const KICK_BACK: &str = "http://localhost:47614/callback";

struct Account {
    kind: &'static str,
    twitch: bool,
    file: &'static str,
    /// Dónde queda el nombre de la cuenta en la config: sale de con cuál se entra, no se escribe.
    field: &'static str,
    scopes: &'static str,
}

const ACCOUNTS: [Account; 4] = [
    Account { kind: "bot_twitch", twitch: true, file: "token.json", field: "bot", scopes: BOT_SCOPES },
    // tu cuenta, no la del bot: un moderador no puede cambiar el título por API
    Account { kind: "canal_twitch", twitch: true, file: "token-canal.json", field: "canal", scopes: "channel:manage:broadcast" },
    Account { kind: "bot_kick", twitch: false, file: "token-kick.json", field: "kick_bot", scopes: "user:read chat:write moderation:ban moderation:chat_message:manage" },
    Account { kind: "canal_kick", twitch: false, file: "token-canal-kick.json", field: "kick_canal_slug", scopes: "user:read channel:read channel:write" },
];

/// Cómo va cada login, para que la pantalla lo muestre.
static LOGINS: LazyLock<Mutex<HashMap<&'static str, Value>>> = LazyLock::new(Mutex::default);

/// Lo que muestra la pantalla. La clave secreta de Kick nunca sale: solo si está guardada.
pub fn read() -> Res<Value> {
    let c = config("bot/config.json")?;
    let mut all = json!({});
    for a in &ACCOUNTS {
        let s = read_json(&bot_dir().join(a.file));
        let mut v = json!({ "conectada": s.is_some(), "como": s.as_ref().map_or("", |s| str_of(s, "login")), "cuenta": str_of(&c, a.field) });
        for (k, x) in LOGINS.lock().get(a.kind).and_then(Value::as_object).into_iter().flatten() {
            v[k] = x.clone();
        }
        all[a.kind] = v;
    }
    let ids = json!({ "client_id": str_of(&c, "client_id"), "kick_client_id": str_of(&c, "kick_client_id") });
    Ok(json!({ "config": ids, "kick_secreto": !str_of(&c, "kick_client_secret").is_empty(), "cuentas": all }))
}

pub fn save(v: &Value) -> Res<()> {
    let text = |k| str_of(v, k).trim();
    let (id, kick, secret) = (text("client_id"), text("kick_client_id"), text("kick_client_secret"));
    if !fits(id, 0, 64, |c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
        return Err("El Client ID de Twitch: revisá lo que escribiste.".into());
    }
    if !fits(kick, 0, 64, |c| c.is_ascii_alphanumeric()) {
        return Err("El Client ID de Kick: revisá lo que escribiste.".into());
    }
    if !secret.is_empty() && !fits(secret, 8, 128, |c| c.is_ascii_alphanumeric()) {
        return Err("La clave secreta de Kick: revisá lo que pegaste.".into());
    }
    botcfg::change(|c| {
        if !secret.is_empty() {
            c["kick_client_secret"] = secret.into();
        }
        for a in &ACCOUNTS {
            // otra app: las sesiones viejas ya no corresponden y hay que conectar de nuevo
            if if a.twitch { str_of(c, "client_id") != id } else { str_of(c, "kick_client_id") != kick } {
                let _ = std::fs::remove_file(bot_dir().join(a.file));
            }
        }
        (c["client_id"], c["kick_client_id"]) = (id.into(), kick.into());
    })?;
    botcfg::restart(); // el bot lee la config al arrancar
    Ok(())
}

/// Arranca un login. Devuelve lo que la pantalla tiene que mostrar: el código y el link, o el link para abrir.
pub fn start(kind: &str) -> Res<Value> {
    let a = ACCOUNTS.iter().find(|a| a.kind == kind).ok_or("Pedido inválido.")?;
    let c = config("bot/config.json")?;
    if str_of(&c, if a.twitch { "client_id" } else { "kick_client_id" }).is_empty() {
        return Err("Primero completá y guardá el Client ID de arriba.".into());
    }
    if !a.twitch && str_of(&c, "kick_client_secret").is_empty() {
        return Err("Falta la clave secreta de Kick: pegala arriba y guardá.".into());
    }
    if a.twitch { twitch(a, c) } else { kick(a, c) }
}

/// Muestra `shown` y espera en otro hilo. `wait` devuelve la sesión, el nombre de la cuenta y qué más guardar en la config.
fn waiting(a: &'static Account, shown: Value, wait: impl FnOnce() -> Res<(Value, String, Value)> + Send + 'static) -> Value {
    LOGINS.lock().insert(a.kind, shown.clone());
    std::thread::spawn(move || {
        let r = crate::safe::catch(wait).unwrap_or_else(|| Err("Algo falló en el login. Probá de nuevo".into())).and_then(|(mut session, name, extra)| {
            botcfg::change(|c| {
                c[a.field] = name.as_str().into();
                for (k, v) in extra.as_object().into_iter().flatten() {
                    c[k] = v.clone();
                }
            })?;
            session["login"] = name.as_str().into();
            write_json(&bot_dir().join(a.file), &session)?;
            Ok(name)
        });
        let v = match r {
            Ok(name) => {
                botcfg::restart(); // toma la sesión y los nombres al arrancar
                json!({ "estado": "listo", "mensaje": format!("Conectada como {name}") })
            }
            Err(e) => json!({ "estado": "error", "mensaje": e }),
        };
        LOGINS.lock().insert(a.kind, v);
    });
    shown
}

/// Login por código: la pantalla muestra el link, que ya trae el código.
fn twitch(a: &'static Account, c: Value) -> Res<Value> {
    let id = str_of(&c, "client_id").to_string();
    let d = net::post_form("https://id.twitch.tv/oauth2/device", &[("client_id", &id), ("scopes", a.scopes)]).map_err(|e| match e {
        Fail::Http(code, _) => format!("Twitch rechazó el Client ID ({code}). Revisá que la app sea de tipo Público."),
        e => format!("No pude hablar con Twitch: {e}"),
    })?;
    let whose = if a.kind == "canal_twitch" { "tu cuenta" } else { "la cuenta del bot" };
    let shown = json!({ "estado": "esperando", "codigo": d["user_code"], "link": d["verification_uri"], "mensaje": format!("Abrí el link con la sesión iniciada en {whose} y aceptá") });
    Ok(waiting(a, shown, move || {
        let mut pause = d["interval"].as_f64().unwrap_or(5.);
        let end = Instant::now() + Duration::from_secs(d["expires_in"].as_u64().unwrap_or(1800));
        let t = loop {
            if Instant::now() > end {
                return Err("Pasó el tiempo y no llegó la autorización. Probá de nuevo".into());
            }
            std::thread::sleep(Duration::from_secs_f64(pause));
            let grant = "urn:ietf:params:oauth:grant-type:device_code";
            match net::post_form("https://id.twitch.tv/oauth2/token", &[("client_id", &id), ("scopes", a.scopes), ("device_code", str_of(&d, "device_code")), ("grant_type", grant)]) {
                Ok(t) => break t,
                Err(Fail::Http(_, b)) if b.contains("authorization_pending") => {}
                Err(Fail::Http(_, b)) if b.contains("slow_down") => pause += 5.,
                Err(Fail::Http(..)) => return Err("Twitch rechazó el login. Probá de nuevo".into()),
                Err(_) => {} // internet cortado un momento: sigue esperando
            }
        };
        let auth = format!("OAuth {}", str_of(&t, "access_token"));
        let v = net::fetch("GET", "https://id.twitch.tv/oauth2/validate", &[("Authorization", &auth)], None).map_err(|e| format!("No pude comprobar la cuenta: {e}"))?;
        let session = json!({ "access_token": t["access_token"], "refresh_token": t["refresh_token"], "user_id": v["user_id"] });
        Ok((session, str_of(&v, "login").to_string(), Value::Null))
    }))
}

/// Los números del canal que piden el chat y la API de Kick, a partir del nombre.
fn kick_channel(slug: &str) -> Res<Value> {
    let url = format!("https://kick.com/api/v2/channels/{}", http::quote(slug));
    net::fetch("GET", &url, &[("Accept", "application/json")], None)
        .ok()
        .filter(|d| d["id"].is_i64() && d["chatroom"]["id"].is_i64() && d["user_id"].is_i64())
        .map(|d| json!({ "kick_canal": d["id"], "kick_chatroom": d["chatroom"]["id"], "kick_broadcaster_id": d["user_id"] }))
        .ok_or(format!("No encontré el canal de Kick \"{slug}\". Revisá el nombre (el que va en kick.com/...)"))
}

/// Login con vuelta a esta PC: Kick no tiene login por código.
fn kick(a: &'static Account, c: Value) -> Res<Value> {
    let (verifier, state) = (token(48), token(16));
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let (id, secret) = (str_of(&c, "kick_client_id").to_string(), str_of(&c, "kick_client_secret").to_string());
    let link = format!(
        "https://id.kick.com/oauth/authorize?{}",
        form(&[("response_type", "code"), ("client_id", &id), ("redirect_uri", KICK_BACK), ("scope", a.scopes), ("state", &state), ("code_challenge", &challenge), ("code_challenge_method", "S256")])
    );
    let l = TcpListener::bind("127.0.0.1:47614").map_err(|_| "Ya hay otro login de Kick esperando: terminalo o esperá 5 minutos.")?;
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    let whose = if a.kind == "canal_kick" { "tu cuenta" } else { "la cuenta del bot" };
    let shown = json!({ "estado": "esperando", "link": link, "mensaje": format!("Se abrió Kick en otra pestaña: aceptá con la sesión iniciada en {whose}") });
    Ok(waiting(a, shown, move || {
        let got: Arc<Mutex<Option<String>>> = Arc::default();
        let end = Instant::now() + Duration::from_secs(300);
        while got.lock().is_none() && Instant::now() < end {
            let Ok((s, _)) = l.accept() else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            let (got, state) = (got.clone(), state.clone());
            std::thread::spawn(move || {
                let _ = s.set_nonblocking(false);
                let _ = http::answer(s, &|q| {
                    let field = |k: &str| q.query.split('&').find_map(|p| p.strip_prefix(k)).map(unquote);
                    if field("state=").as_ref() == Some(&state) {
                        *got.lock() = Some(field("code=").unwrap_or_default()); // cualquier otra visita a este puerto se ignora
                    }
                    Reply::text(200, "Listo. Volvé a Stream Kit: ya podés cerrar esta pestaña")
                });
            });
        }
        drop(l);
        let code = got.lock().take().filter(|c| !c.is_empty()).ok_or("No llegó la autorización de Kick. Probá de nuevo")?;
        kick_finish(a, &id, &secret, &code, &verifier).map_err(|e| match e {
            Fail::Http(code, _) => format!("Kick rechazó el login ({code}). Revisá el Client ID y la clave secreta"),
            e => format!("No pude terminar el login de Kick: {e}"),
        })
    }))
}

fn kick_finish(a: &Account, id: &str, secret: &str, code: &str, verifier: &str) -> Net<(Value, String, Value)> {
    let t = net::post_form(
        "https://id.kick.com/oauth/token",
        &[("grant_type", "authorization_code"), ("code", code), ("client_id", id), ("client_secret", secret), ("redirect_uri", KICK_BACK), ("code_verifier", verifier)],
    )?;
    // Kick da solo los permisos que tiene activados la app, sin avisar
    if let Some(given) = t["scope"].as_str() {
        let missing: Vec<&str> = a.scopes.split(' ').filter(|s| !given.split(' ').any(|g| g == *s)).collect();
        if !missing.is_empty() {
            return Err(format!("la app de Kick no tiene activados estos permisos: {}", missing.join(", ")).into());
        }
    }
    let auth = format!("Bearer {}", str_of(&t, "access_token"));
    let ask = |path: &str| net::fetch("GET", &format!("https://api.kick.com/public/v1/{path}"), &[("Authorization", &auth)], None);
    let u = ask("users")?["data"][0].clone();
    let name = u["name"].as_str().ok_or("no dijo qué cuenta es")?.to_string();
    let (mut who, mut extra) = (name.to_lowercase(), Value::Null);
    if a.kind == "canal_kick" {
        // su nombre en kick.com/... no siempre es el de la cuenta: _ pasa a -
        let slug = ask("channels").ok().and_then(|v| v["data"][0]["slug"].as_str().map(String::from));
        who = slug.unwrap_or(who.replace('_', "-"));
        extra = kick_channel(&who)?;
        if extra["kick_broadcaster_id"] != u["user_id"] {
            return Err(format!("no encontré el canal de {name}").into());
        }
    }
    Ok((json!({ "access_token": t["access_token"], "refresh_token": t["refresh_token"], "client_secret": secret }), who, extra))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_app_forgets_the_sessions_and_the_secret_stays_in() {
        let _alone = super::super::tests::ALONE.lock();
        save(&json!({ "client_id": "abc", "kick_client_id": "Kick1", "kick_client_secret": "secreto123" })).unwrap();
        for f in ["token.json", "token-kick.json"] {
            write_json(&bot_dir().join(f), &json!({ "access_token": "x", "login": "bot" })).unwrap();
        }
        save(&json!({ "client_id": "abc", "kick_client_id": "Kick2", "kick_client_secret": "" })).unwrap();
        let v = read().unwrap();
        assert_eq!((&v["cuentas"]["bot_twitch"]["conectada"], &v["cuentas"]["bot_kick"]["conectada"]), (&json!(true), &json!(false)));
        assert!(v["kick_secreto"] == true && !v.to_string().contains("secreto123"));
        assert!(save(&json!({ "client_id": "con espacio", "kick_client_id": "" })).is_err());
        assert!(start("otro").is_err());
        let _ = std::fs::remove_file(bot_dir().join("token.json"));
    }
}
