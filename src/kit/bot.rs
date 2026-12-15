//! El bot: mensajes cada X minutos mientras hay stream, comandos y ban a los bots de publicidad, en Twitch y Kick. Cada conexión
//! corre por su lado: si una se corta o falla, reintenta sola y las otras siguen.
use super::channel::{self, api_with, cap};
use super::http::{Reply, form};
use super::net::{Fail, Net, Ws, date};
use super::{Res, bot_dir, config, now, read_json, str_of, write_json};
use crate::{guardian, safe};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

/// Cómo va cada conexión.
struct Link {
    active: AtomicBool,
    state: Mutex<&'static str>,
}

impl Link {
    fn new() -> Link {
        Link { active: AtomicBool::new(false), state: Mutex::new("sin conectar") }
    }
    fn on(&self) -> bool {
        self.active.load(SeqCst)
    }
    fn set(&self, s: &'static str) {
        *self.state.lock() = s;
    }
    /// Reintentar no lo arregla: hay que conectar la cuenta de nuevo.
    fn expire(&self) {
        self.active.store(false, SeqCst);
        self.set("vencida");
    }
}

#[derive(Default)]
struct Events {
    list: VecDeque<Value>,
    last: i64,
    dirty: bool,
    /// Follows, subs, bits y kicks con su hora: las metas de las pantallas cuentan los del stream.
    support: VecDeque<Value>,
    support_dirty: bool,
    /// Plataforma → quién escribió y cuándo. Aparte de `list`, que solo guarda los últimos.
    wrote: HashMap<String, HashMap<String, f64>>,
}

/// Lo que se sabe del vivo de cada plataforma.
#[derive(Default)]
struct Watch {
    /// `None` sin stream; sin clave si no se pudo ver.
    viewers: HashMap<&'static str, Option<i64>>,
    start: HashMap<&'static str, Option<f64>>,
    followers: HashMap<&'static str, i64>,
    misses: HashMap<&'static str, u32>,
}

struct Bot {
    cfg: Value,
    me: String,
    channel: String,
    kick_me: String,
    kick_channel: String,
    twitch: Link,
    /// Los follows de Twitch no pasan por el chat: van por EventSub.
    follows: Link,
    /// Quién borra y banea en Twitch: también por EventSub (channel.moderate).
    moderation: Link,
    kick: Link,
    ids: Mutex<HashMap<String, String>>,
    events: Mutex<Events>,
    watch: Mutex<Watch>,
    /// Borrados y bans que ya salieron: el mismo puede avisarse por dos lados.
    seen: Mutex<HashMap<[String; 3], Instant>>,
    /// Seguir, dejar y volver a seguir no repite la alerta. El sí o no: si ya se leyó la lista de los que estaban.
    followers: Mutex<(HashSet<String>, bool)>,
    /// Lo último que dijo el bot en Kick: Kick se lo devuelve por el chat.
    said: Mutex<VecDeque<String>>,
}

const KINDS: [&str; 6] = ["follow", "sub", "resub", "regalo", "bits", "kicks"];
/// Lo que pide channel.moderate: leer o manejar cada cosa.
const RULING_SCOPES: [&str; 8] = ["blocked_terms", "chat_settings", "unban_requests", "banned_users", "chat_messages", "warnings", "moderators", "vips"];
/// Si dos mensajes tocan a la vez, no salen pegados: el segundo espera.
const TIMER_GAP: Duration = Duration::from_secs(60);
/// Cada tanto hay que mirar los mensajes automáticos y la señal aunque el chat esté callado.
const TICK: u64 = 10;

fn token(platform: &str) -> PathBuf {
    bot_dir().join(if platform == "twitch" { "token.json" } else { "token-kick.json" }) // no compartir: con esto se escribe y banea en el canal
}

/// A bot.log, que la web lee para mostrar el último problema.
fn note(level: &str, text: &str) {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock();
    let p = bot_dir().join("bot.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 200_000) {
        let _ = std::fs::rename(&p, bot_dir().join("bot.log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let t = crate::output::stamp();
        let _ = writeln!(f, "{}{} {level} {}", &t[..10], t[10..].replace('-', ":"), text.replace('\n', " "));
    }
}

// ------------------------------------------------------------------ leer el chat

#[derive(Default, Clone, Debug)]
struct Msg {
    user: String,
    text: String,
    id: String,
    /// Como lo da la plataforma: texto en Twitch, número en Kick.
    uid: Value,
    first: bool,
    /// Mods, VIP y subs: a ellos no se los banea.
    immune: bool,
    /// Vos y los mods: pueden usar !clip, !titulo y !juego.
    rules: bool,
    name: String,
    color: String,
    bits: i64,
    emotes: String,
}

fn is_immune(badge: &str) -> bool {
    ["broadcaster", "moderator", "vip", "subscriber"].contains(&badge)
}
fn is_boss(badge: &str) -> bool {
    ["broadcaster", "moderator"].contains(&badge)
}

/// Sin signos, mayúsculas ni letras disfrazadas (cirílicas, números), que es como los spammers esquivan los filtros.
fn plain(text: &str) -> String {
    let same = |c: char| match "асеорхуіѕј013457@$".chars().position(|x| x == c) {
        Some(i) => "aceopxyisjoieastas".as_bytes()[i] as char,
        None => c,
    };
    let t: String = text.nfkd().flat_map(char::to_lowercase).map(same).filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c.is_whitespace()).collect();
    // las letras sueltas se juntan (s t r e a m), pero los espacios entre palabras quedan: "buen stream, boo" no es spam
    let (mut out, mut single) = (String::new(), false);
    for w in t.split_whitespace() {
        if !out.is_empty() && !(single && w.len() == 1) {
            out.push(' ');
        }
        out += w;
        single = w.len() == 1;
    }
    out
}

fn tags(s: &str) -> HashMap<&str, &str> {
    s.split(';').filter_map(|t| t.split_once('=')).collect()
}

/// `a`, o `b` si falta o está vacío.
fn or<'a>(a: Option<&&'a str>, b: &'a str) -> &'a str {
    a.copied().filter(|s| !s.is_empty()).unwrap_or(b)
}

fn parse(line: &str) -> Option<Msg> {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^@(\S+) :(\w+)!\S+ PRIVMSG #\w+ :(.*)").unwrap());
    let m = R.captures(line)?;
    let t = tags(m.get(1)?.as_str());
    let badges: Vec<&str> = t.get("badges").unwrap_or(&"").split(',').map(|b| b.split('/').next().unwrap_or("")).collect();
    let is_mod = t.get("mod") == Some(&"1");
    Some(Msg {
        user: m[2].to_lowercase(),
        text: m[3].into(),
        id: or(t.get("id"), "").into(),
        uid: or(t.get("user-id"), "").into(),
        first: t.get("first-msg") == Some(&"1"),
        immune: is_mod || badges.iter().any(|b| is_immune(b)),
        rules: is_mod || badges.iter().any(|b| is_boss(b)),
        name: or(t.get("display-name"), &m[2]).into(),
        color: or(t.get("color"), "").into(),
        bits: t.get("bits").and_then(|b| b.parse().ok()).unwrap_or(0),
        emotes: or(t.get("emotes"), "").into(), // dónde hay emotes en el texto: id:inicio-fin,.../otro_id:...
    })
}

/// Subs, regalos y raids de Twitch: llegan al chat como USERNOTICE.
fn parse_notice(line: &str) -> Option<Value> {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^@(\S+) :tmi\.twitch\.tv USERNOTICE #\w+(?: :(.*))?$").unwrap());
    let m = R.captures(line)?;
    let t = tags(m.get(1)?.as_str());
    let who = or(t.get("display-name"), or(t.get("login"), ""));
    let n = |k: &str| t.get(k).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let level = match *t.get("msg-param-sub-plan").unwrap_or(&"") {
        "1000" => "1",
        "2000" => "2",
        "3000" => "3",
        "Prime" => "Prime",
        _ => "",
    };
    Some(match *t.get("msg-id")? {
        "sub" => json!({ "tipo": "sub", "usuario": who, "nivel": level }),
        "resub" => json!({ "tipo": "resub", "usuario": who, "cantidad": n("msg-param-cumulative-months"), "mensaje": m.get(2).map_or("", |t| t.as_str()), "emotes": or(t.get("emotes"), "") }),
        "submysterygift" => json!({ "tipo": "regalo", "usuario": who, "cantidad": n("msg-param-mass-gift-count") }),
        // las de un regalo grupal ya salieron en su submysterygift
        "subgift" if or(t.get("msg-param-community-gift-id"), "").is_empty() => json!({ "tipo": "regalo", "usuario": who, "cantidad": 1 }),
        "raid" => json!({ "tipo": "raid", "usuario": or(t.get("msg-param-displayName"), who), "cantidad": n("msg-param-viewerCount") }),
        _ => return None,
    })
}

/// Algo que hizo un moderador.
#[derive(Default, Clone, Debug, PartialEq)]
struct Ruling {
    action: &'static str,
    by: String,
    user: String,
    mid: Option<String>,
    uid: Value,
    minutes: Option<i64>,
}

fn minutes(seconds: f64) -> Option<i64> {
    Some(((seconds / 60.).round() as i64).max(1))
}

/// Twitch, sin el permiso de saber quién: CLEARMSG (un mensaje) y CLEARCHAT (ban o timeout de alguien). El chat entero borrado
/// (CLEARCHAT sin nadie) no se marca.
fn parse_removed(line: &str) -> Option<Ruling> {
    static R: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^@(\S+) :tmi\.twitch\.tv (CLEARMSG|CLEARCHAT) #\w+ :(\S+)").unwrap());
    let m = R.captures(line)?;
    let t = tags(m.get(1)?.as_str());
    if &m[2] == "CLEARMSG" {
        return Some(Ruling { action: "borrar", user: or(t.get("login"), "").into(), mid: t.get("target-msg-id").map(|s| s.to_string()), ..Default::default() });
    }
    let secs = t.get("ban-duration").and_then(|s| s.parse::<f64>().ok()).filter(|s| *s > 0.);
    Some(Ruling {
        action: if secs.is_some() { "timeout" } else { "banear" },
        user: m[3].into(),
        uid: t.get("target-user-id").map_or(Value::Null, |u| (*u).into()),
        minutes: secs.and_then(minutes),
        ..Default::default()
    })
}

/// channel.moderate de EventSub: el moderador y lo que hizo, si fue borrar, banear o desbanear.
fn parse_ruling(ev: &Value, now: f64) -> Option<Ruling> {
    let name = |v: &Value, k: &str| v[format!("{k}_name")].as_str().or(v[format!("{k}_login")].as_str()).unwrap_or("").to_string();
    let what = str_of(ev, "action");
    let d = Some(&ev[what]).filter(|d| d.is_object())?;
    let mut r = Ruling { by: name(ev, "moderator_user"), user: name(d, "user"), uid: d["user_id"].clone(), ..Default::default() };
    r.action = match what {
        "delete" => {
            r.mid = d["message_id"].as_str().map(String::from);
            "borrar"
        }
        "timeout" => {
            r.minutes = minutes(date(str_of(d, "expires_at"))? - now);
            "timeout"
        }
        "ban" => "banear",
        "unban" | "untimeout" => "desbanear",
        _ => return None,
    };
    Some(r)
}

fn parse_kick(e: &Value) -> Option<Msg> {
    if !str_of(e, "event").contains("ChatMessageEvent") {
        return None;
    }
    let d: Value = serde_json::from_str(e["data"].as_str()?).ok()?;
    let s = &d["sender"];
    let badges: Vec<&str> = s["identity"]["badges"].as_array().into_iter().flatten().map(|b| str_of(b, "type")).collect();
    let slug = s["slug"].as_str()?;
    // Kick no avisa cuál es el primer mensaje de alguien: acá no se borran links, solo se banean las frases
    Some(Msg {
        user: slug.to_lowercase(),
        text: d["content"].as_str()?.into(),
        id: d["id"].as_str()?.into(),
        uid: s["id"].clone(),
        immune: badges.iter().any(|b| is_immune(b)),
        rules: badges.iter().any(|b| is_boss(b)),
        name: s["username"].as_str().filter(|n| !n.is_empty()).unwrap_or(slug).into(),
        color: str_of(&s["identity"], "color").into(),
        ..Default::default()
    })
}

fn inner(e: &Value) -> Option<Value> {
    serde_json::from_str::<Value>(e["data"].as_str().unwrap_or("{}")).ok().filter(Value::is_object)
}

/// Un número que puede venir como texto.
fn int(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_str()?.parse().ok()).unwrap_or(0)
}

/// Subs, regalos, raids y kicks de Kick. Los follows no llegan por acá: Kick solo los avisa por webhook.
fn kick_notice(e: &Value) -> Option<Value> {
    let d = inner(e)?;
    let a = match str_of(e, "event") {
        "App\\Events\\SubscriptionEvent" => {
            let months = int(&d["months"]).max(1);
            json!({ "tipo": if months > 1 { "resub" } else { "sub" }, "usuario": d["username"], "cantidad": months })
        }
        "App\\Events\\GiftedSubscriptionsEvent" => json!({ "tipo": "regalo", "usuario": d["gifter_username"], "cantidad": d["gifted_usernames"].as_array().map_or(1, |l| l.len().max(1)) }),
        "App\\Events\\StreamHostEvent" => json!({ "tipo": "raid", "usuario": d["host_username"], "cantidad": int(&d["number_viewers"]) }),
        "KicksGifted" => json!({ "tipo": "kicks", "usuario": d["sender"]["username"], "cantidad": int(&d["gift"]["amount"]), "mensaje": str_of(&d, "message") }),
        _ => return None,
    };
    (!str_of(&a, "usuario").is_empty()).then_some(a)
}

/// Mensajes borrados, bans y timeouts de Kick. Kick esconde quién fue (dice "moderator", con id 0), salvo su moderación automática.
fn kick_ruling(e: &Value) -> Option<Ruling> {
    let d = inner(e)?;
    let who = |v: &Value| if int(&v["id"]) == 0 { String::new() } else { str_of(v, "username").to_string() };
    let name = str_of(e, "event");
    if name == "App\\Events\\MessageDeletedEvent" {
        let by = if d["aiModerated"] == true { "la moderación automática de Kick" } else { "" };
        return Some(Ruling { action: "borrar", mid: Some(d["message"]["id"].as_str()?.into()), by: by.into(), ..Default::default() });
    }
    let u = &d["user"];
    if int(&u["id"]) == 0 {
        return None;
    }
    let user = u["username"].as_str().or(u["slug"].as_str()).unwrap_or("").to_string();
    let r = Ruling { user, uid: u["id"].clone(), ..Default::default() };
    match name {
        "App\\Events\\UserBannedEvent" => {
            let minutes = Some(int(&d["duration"])).filter(|m| *m > 0 && d["permanent"] != true);
            Some(Ruling { action: if minutes.is_some() { "timeout" } else { "banear" }, minutes, by: who(&d["banned_by"]), ..r })
        }
        "App\\Events\\UserUnbannedEvent" => Some(Ruling { action: "desbanear", by: who(&d["unbanned_by"]), ..r }),
        _ => None,
    }
}

/// La conexión al chat de Twitch puede quedar abierta sin traer nada.
#[derive(Debug, PartialEq)]
enum Health {
    Fine,
    Ping,
    Dead(&'static str),
}

/// `quiet`: hace cuánto no llega nada. `unanswered`: hace cuánto habló el bot sin que Twitch lo confirme.
fn health(quiet: Duration, unanswered: Option<Duration>) -> Health {
    match quiet.as_secs() {
        _ if unanswered.is_some_and(|u| u.as_secs() > 20) => Health::Dead("Twitch no confirmó el último mensaje del bot"),
        q if q > 90 => Health::Dead("sin señal de Twitch"),
        q if q > 60 => Health::Ping,
        _ => Health::Fine,
    }
}

// ------------------------------------------------------------------ decidir y hacer

#[derive(Debug, PartialEq)]
enum Act {
    Ban,
    Delete,
    Clip,
    /// Título (si no, el juego) y el valor nuevo.
    Channel(bool, String),
    Say(String),
}

type Uses = HashMap<String, Instant>;

impl Bot {
    fn new(cfg: Value) -> Arc<Bot> {
        let name = |k: &str| str_of(&cfg, k).to_lowercase();
        Arc::new(Bot {
            me: name("bot"),
            channel: name("canal"),
            kick_me: name("kick_bot").replace('_', "-"), // en el chat viene el de la dirección, que cambia _ por -
            kick_channel: name("kick_canal_slug"),
            cfg,
            twitch: Link::new(),
            follows: Link::new(),
            moderation: Link::new(),
            kick: Link::new(),
            ids: Mutex::default(),
            events: Mutex::default(),
            watch: Mutex::default(),
            seen: Mutex::default(),
            followers: Mutex::default(),
            said: Mutex::default(),
        })
    }

    /// Lo que dijo el propio bot, para no contestarse. Con una cuenta aparte, todo lo de esa cuenta. Con la tuya, solo lo que
    /// mandó él: lo demás lo escribiste vos y tus comandos tienen que andar. Twitch no le devuelve al bot lo que dice.
    fn is_me(&self, m: &Msg) -> bool {
        (m.user == self.me && self.me != self.channel) || (m.user == self.kick_me && (self.kick_me != self.kick_channel || self.said.lock().contains(&m.text)))
    }

    /// Nunca repite texto del chat en la respuesta.
    fn decide(&self, m: &Msg, now: Instant, uses: &mut Uses) -> Option<Act> {
        static LINK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)https?://|www\.|\b[\w-]+\.(?:com|net|org|gg|tv|ru|xyz|top|link|shop|store|site|online|me|io|ly)\b").unwrap());
        if self.is_me(m) {
            return None;
        }
        if !m.immune {
            let list = |k: &str| -> Vec<String> { self.cfg[k].as_array().into_iter().flatten().filter_map(|f| f.as_str()).map(plain).filter(|f| !f.is_empty()).collect() };
            let clean = list("no_banear").iter().fold(plain(&m.text), |t, ok| t.replace(ok, ""));
            if list("banear_frases").iter().any(|f| clean.contains(f)) {
                return Some(Act::Ban);
            }
            if m.first && LINK.is_match(&m.text) {
                return Some(Act::Delete); // un link como primer mensaje se borra sin ban: puede ser un espectador real
            }
        }
        let (word, rest) = m.text.trim().split_once(char::is_whitespace).unwrap_or((m.text.trim(), ""));
        let word = word.to_lowercase();
        let mut free = |key: &str, wait: u64| {
            let ok = uses.get(key).is_none_or(|t| now.duration_since(*t).as_secs_f64() >= wait as f64);
            if ok {
                uses.insert(key.into(), now);
            }
            ok
        };
        let commands = &self.cfg["comandos"];
        match word.as_str() {
            // un clip es de Twitch aunque se pida desde Kick
            "!clip" => (m.rules && free("!clip", 30)).then_some(Act::Clip),
            // cambia Twitch y Kick a la vez, con tu cuenta, desde cualquiera de los dos chats
            "!titulo" | "!título" => (m.rules && free("titulo", 10)).then(|| Act::Channel(true, rest.trim().into())),
            "!juego" | "!categoria" | "!categoría" => (m.rules && free("juego", 10)).then(|| Act::Channel(false, rest.trim().into())),
            "!comandos" => {
                let all: Vec<&str> = commands.as_object().into_iter().flatten().map(|(k, _)| k.as_str()).collect();
                free(&word, self.cfg["espera_lista_comandos"].as_u64().unwrap_or(15)).then(|| Act::Say(format!("Comandos: {}", all.join(" "))))
            }
            _ => {
                let c = commands.get(&word)?;
                let text = c["respuesta"].as_str()?;
                free(&word, c["espera"].as_u64().unwrap_or(15)).then(|| Act::Say(text.into()))
            }
        }
    }

    /// Suma algo al chat de la web. El id crece siempre, aunque el bot se reinicie: así la web pide solo lo nuevo.
    fn emit(&self, platform: &str, mut e: Value) {
        let ev = &mut *self.events.lock();
        let t = (now() * 10.).round() / 10.;
        ev.last = (ev.last + 1).max((now() * 1e6) as i64);
        (e["plataforma"], e["id"], e["t"]) = (platform.into(), ev.last.into(), t.into());
        let kind = str_of(&e, "tipo");
        if kind == "chat" {
            ev.wrote.entry(platform.into()).or_default().insert(str_of(&e, "usuario").into(), t);
        }
        if KINDS.contains(&kind) {
            ev.support.push_back(json!({ "t": t, "tipo": kind, "plataforma": platform, "usuario": e["usuario"], "cantidad": e["cantidad"] }));
            ev.support_dirty = true;
            while ev.support.len() > 5000 {
                ev.support.pop_front();
            }
        }
        ev.list.push_back(e);
        while ev.list.len() > 300 {
            ev.list.pop_front();
        }
        ev.dirty = true;
    }

    fn key(platform: &str, r: &Ruling) -> [String; 3] {
        let group = if r.action == "timeout" { "banear" } else { r.action };
        let uid = r.uid.as_str().map_or_else(|| r.uid.to_string(), String::from);
        [platform.into(), group.into(), if r.action == "borrar" { r.mid.clone().unwrap_or_default() } else { uid }]
    }

    /// `true` si es nuevo (y queda anotado por un minuto).
    fn mark(&self, key: [String; 3]) -> bool {
        let mut seen = self.seen.lock();
        seen.retain(|_, t| t.elapsed() < Duration::from_secs(60));
        seen.insert(key, Instant::now()).is_none()
    }

    /// Un mensaje borrado o alguien baneado, con quién lo hizo. Si lo hizo Rust Live, la plataforma lo vuelve a avisar: sale una
    /// sola vez, con el aviso de acá.
    fn ruled(&self, platform: &str, r: Ruling) {
        if self.mark(Bot::key(platform, &r)) {
            self.show_ruling(platform, r);
        }
    }

    fn show_ruling(&self, platform: &str, mut r: Ruling) {
        if let Some(mid) = r.mid.as_ref().filter(|_| r.user.is_empty()) {
            // Kick no dice de quién era el mensaje: se busca en el chat
            r.user = self.events.lock().list.iter().rev().find(|e| e["mid"] == **mid).map_or("", |e| str_of(e, "usuario")).into();
        }
        self.emit(platform, json!({ "tipo": "moderado", "accion": r.action, "usuario": r.user, "uid": r.uid, "mid": r.mid, "minutos": r.minutes, "por": r.by }));
    }

    /// Borra, banea o desbanea. Se anota antes de pedirlo: el aviso de la plataforma puede llegar antes que la respuesta.
    fn rule(&self, platform: &str, r: Ruling, why: &str) -> Net<()> {
        let key = Bot::key(platform, &r);
        self.mark(key.clone());
        let done = if platform == "twitch" { self.rule_twitch(&r, why) } else { self.rule_kick(&r, why) };
        match done {
            Ok(()) => {
                note("INFO", &format!("{} a {} en {}", r.action, r.user, cap(platform)));
                self.show_ruling(platform, r);
                Ok(())
            }
            Err(e) => {
                self.seen.lock().remove(&key);
                note("ERROR", &format!("no pude {} a {} en {}: {e}", r.action, r.user, cap(platform)));
                Err(e)
            }
        }
    }

    fn rule_twitch(&self, r: &Ruling, why: &str) -> Net<()> {
        let (room, me) = self.ids()?;
        let base = form(&[("broadcaster_id", &room), ("moderator_id", &me)]);
        let uid = r.uid.as_str().unwrap_or("");
        match r.action {
            "borrar" => self.helix("DELETE", &format!("moderation/chat?{base}&{}", form(&[("message_id", r.mid.as_deref().unwrap_or(""))])), None)?,
            "desbanear" => self.helix("DELETE", &format!("moderation/bans?{base}&{}", form(&[("user_id", uid)])), None)?,
            _ => {
                let mut ban = json!({ "user_id": uid, "reason": why });
                if let Some(m) = r.minutes {
                    ban["duration"] = (m * 60).into(); // Twitch lo pide en segundos
                }
                self.helix("POST", &format!("moderation/bans?{base}"), Some(&json!({ "data": ban })))?
            }
        };
        Ok(())
    }

    fn rule_kick(&self, r: &Ruling, why: &str) -> Net<()> {
        let mut v = json!({ "broadcaster_user_id": self.cfg["kick_broadcaster_id"], "user_id": int(&r.uid) });
        match r.action {
            "borrar" => self.kick_api("DELETE", &format!("chat/{}", super::http::quote(r.mid.as_deref().unwrap_or(""))), None)?,
            "desbanear" => self.kick_api("DELETE", "moderation/bans", Some(&v))?,
            _ => {
                v["reason"] = why.into();
                if let Some(m) = r.minutes {
                    v["duration"] = m.into();
                }
                self.kick_api("POST", "moderation/bans", Some(&v))?
            }
        };
        Ok(())
    }

    /// Una acción de la vista de chat, ya revisada por la web.
    fn order(&self, o: &Value) -> Res<()> {
        let platform = str_of(o, "plataforma");
        let action = ["borrar", "timeout", "banear", "desbanear"].into_iter().find(|a| *a == str_of(o, "accion")).ok_or("Pedido inválido.")?;
        let r = Ruling {
            action,
            by: "Rust Live".into(),
            user: str_of(o, "usuario").into(),
            mid: o["mid"].as_str().map(String::from),
            uid: o["uid"].clone(),
            minutes: o["minutos"].as_i64(),
        };
        self.rule(platform, r, "Desde el chat de Rust Live").map_err(|e| {
            let name = cap(platform);
            let (code, text) = match e {
                Fail::Http(code, text) => (code, text),
                Fail::Expired | Fail::Missing => return format!("El bot no tiene una sesión que ande en {name}: conectala de nuevo en Ajustes → Plataformas"),
                Fail::Io(e) => return format!("No pude hablar con {name}: {e}"),
            };
            let said = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["message"].as_str().map(String::from)).unwrap_or_default();
            let why = match code {
                401 | 403 if platform == "kick" && action == "borrar" => {
                    "falta el permiso de borrar mensajes: activalo en la app de Kick y volvé a conectar el bot de Kick en Ajustes → Plataformas".into()
                }
                401 | 403 => format!("el bot no es moderador o venció su sesión. En tu chat: /mod {}", if platform == "twitch" { &self.me } else { &self.kick_me }),
                _ => said,
            };
            format!("{name} respondió {code}{}", if why.is_empty() { why } else { format!(": {why}") })
        })
    }

    /// Hace lo que se decidió. `say` escribe en el chat de donde vino.
    fn act(&self, platform: &str, m: &Msg, a: Act, say: &mut dyn FnMut(&str) -> Net<()>) -> Net<()> {
        match a {
            Act::Say(t) => say(&t),
            Act::Clip => say(&self.clip()),
            Act::Channel(title, value) => {
                let t = channel::from_chat(title, &value);
                note("INFO", &format!("{} pidió cambiar {}: {t}", m.user, if title { "el título" } else { "el juego" }));
                say(&t)
            }
            Act::Ban | Act::Delete => {
                let action = if a == Act::Ban { "banear" } else { "borrar" };
                let r = Ruling { action, by: "el bot".into(), user: m.name.clone(), mid: (a == Act::Delete).then(|| m.id.clone()), uid: m.uid.clone(), minutes: None };
                let _ = self.rule(platform, r, "Spam de viewbots (Rust Live)"); // ya quedó en el log
                Ok(())
            }
        }
    }

    /// Clip de Twitch de lo último que salió (con el delay activo, de lo atrasado).
    fn clip(&self) -> String {
        let r = || -> Net<Option<String>> {
            if !self.scopes()?.contains("clips:edit") {
                return Ok(None);
            }
            let v = self.helix("POST", &format!("clips?broadcaster_id={}", self.ids()?.0), None)?;
            Ok(Some(v["data"][0]["id"].as_str().ok_or("respuesta sin clip")?.into()))
        };
        match r() {
            Ok(Some(id)) => {
                note("INFO", &format!("clip {id}"));
                format!("Clip: https://clips.twitch.tv/{id}")
            }
            Ok(None) => {
                note("WARNING", "!clip necesita conectar de nuevo la cuenta de Twitch del bot (Ajustes → Plataformas): le falta el permiso de clips");
                "No pude clipear: el bot necesita el login de nuevo".into()
            }
            Err(e) => {
                note("WARNING", &format!("no pude crear el clip: {e}"));
                if matches!(e, Fail::Http(404, _)) { "No pude clipear: el stream no está en vivo en Twitch" } else { "No pude clipear, probá de nuevo en un rato" }.into()
            }
        }
    }

    // -------------------------------------------------------------- las plataformas

    /// Si la plataforma rechazó la sesión, se apaga solo esa: reiniciar no lo arregla, y la otra sigue.
    fn dead(&self, platform: &str, e: &Fail) {
        if matches!(e, Fail::Expired) {
            if platform == "twitch" { &self.twitch } else { &self.kick }.expire();
            note("ERROR", &format!("{} rechazó la sesión del bot: volvé a conectarla en Ajustes → Plataformas", cap(platform)));
        }
    }

    fn renew(&self, platform: &str) -> Net<()> {
        let t = read_json(&token(platform)).ok_or(Fail::Missing)?;
        channel::refresh(platform, &token(platform), str_of(&t, "access_token")).inspect_err(|e| self.dead(platform, e))
    }

    fn request(&self, platform: &str, method: &str, path: &str, body: Option<&Value>) -> Net<Value> {
        api_with(platform, &token(platform), method, path, body).inspect_err(|e| self.dead(platform, e))
    }
    fn helix(&self, method: &str, path: &str, body: Option<&Value>) -> Net<Value> {
        self.request("twitch", method, path, body)
    }
    fn kick_api(&self, method: &str, path: &str, body: Option<&Value>) -> Net<Value> {
        self.request("kick", method, &format!("v1/{path}"), body)
    }

    /// Los ids del canal y del bot en Twitch.
    fn ids(&self) -> Net<(String, String)> {
        if self.channel.is_empty() {
            return Err("falta conectar tu cuenta de Twitch en Ajustes → Plataformas".into());
        }
        if !self.ids.lock().contains_key(&self.channel) {
            let v = self.helix("GET", &format!("users?{}", form(&[("login", &self.me), ("login", &self.channel)])), None)?;
            let all = v["data"].as_array().into_iter().flatten();
            *self.ids.lock() = all.map(|u| (str_of(u, "login").to_string(), str_of(u, "id").to_string())).collect();
        }
        let ids = self.ids.lock();
        let get = |n: &str| ids.get(n).cloned().ok_or(Fail::Io(format!("Twitch no conoce la cuenta {n}")));
        Ok((get(&self.channel)?, get(&self.me)?))
    }

    /// Los permisos que dio la cuenta del bot en Twitch.
    fn scopes(&self) -> Net<HashSet<String>> {
        let ask = || {
            let t = read_json(&token("twitch")).ok_or(Fail::Missing)?;
            super::net::fetch("GET", "https://id.twitch.tv/oauth2/validate", &[("Authorization", &format!("OAuth {}", str_of(&t, "access_token")))], None)
        };
        let v = match ask() {
            Err(Fail::Http(401, _)) => {
                self.renew("twitch")?;
                ask()?
            }
            r => r?,
        };
        Ok(v["scopes"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect())
    }

    /// La lista del vivo de cada plataforma: vacía sin stream.
    fn live(&self, platform: &str) -> Net<Vec<Value>> {
        let v = if platform == "twitch" {
            self.helix("GET", &format!("streams?user_id={}", self.ids()?.0), None)?
        } else {
            self.kick_api("GET", &format!("livestreams?broadcaster_user_id={}", self.cfg["kick_broadcaster_id"]), None)?
        };
        Ok(v["data"].as_array().ok_or("respuesta rara")?.clone())
    }

    /// Los mensajes automáticos. Cada plataforma lleva los suyos y mira su propio vivo.
    fn timers(&self, platform: &str, t: &mut Timers, say: &mut dyn FnMut(&str) -> Net<()>) -> Net<()> {
        if t.last.is_some_and(|l| l.elapsed() < TIMER_GAP) {
            return Ok(());
        }
        let all = self.cfg["timers"].as_array().map_or(&[][..], |v| v);
        for (next, timer) in t.next.iter_mut().zip(all) {
            if Instant::now() >= *next {
                *next = Instant::now() + every(timer);
                match self.live(platform) {
                    Ok(l) if !l.is_empty() => {
                        t.last = Some(Instant::now());
                        return say(str_of(timer, "texto"));
                    }
                    Ok(_) => {}
                    Err(e) => note("WARNING", &format!("no pude ver si hay stream en {}: {e}", cap(platform))), // sin saberlo, mejor callarse
                }
                return Ok(());
            }
        }
        Ok(())
    }

    /// El chat de Twitch.
    fn twitch_chat(&self, timers: &mut Timers) -> Net<()> {
        static ANSWER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:@\S+ )?:tmi\.twitch\.tv (?:USERSTATE|NOTICE) #").unwrap());
        self.renew("twitch")?;
        self.ids()?;
        let t = read_json(&token("twitch")).ok_or(Fail::Missing)?;
        let mut ws = Ws::connect("wss://irc-ws.chat.twitch.tv/", None, TICK)?;
        for l in ["CAP REQ :twitch.tv/tags twitch.tv/commands".into(), format!("PASS oauth:{}", str_of(&t, "access_token")), format!("NICK {}", self.me), format!("JOIN #{}", self.channel)] {
            ws.send(l + "\r\n")?;
        }
        let (mut uses, mut heard, mut spoke) = (Uses::new(), Instant::now(), None::<Instant>);
        while self.twitch.on() {
            let got = ws.read()?;
            if got.is_some() {
                heard = Instant::now();
            }
            // Twitch no le devuelve al bot lo que dice: se suma a mano a la web. `spoke` lo baja el USERSTATE (o el NOTICE) que contesta
            let mut say = |text: &str| -> Net<()> {
                ws.send(format!("PRIVMSG #{} :{text}\r\n", self.channel))?;
                spoke.get_or_insert_with(Instant::now);
                self.emit("twitch", json!({ "tipo": "chat", "usuario": self.me, "color": "", "texto": text }));
                Ok(())
            };
            let (mut pong, mut answered) = (None, false);
            for l in got.iter().flat_map(|t| t.split("\r\n")) {
                if let Some(rest) = l.strip_prefix("PING") {
                    pong = Some(format!("PONG{rest}\r\n"));
                } else if l.contains(" ROOMSTATE #") {
                    self.twitch.set("conectado"); // Twitch confirma que entró al canal
                    note("INFO", &format!("conectado a #{}", self.channel));
                } else if l.starts_with(":tmi.twitch.tv RECONNECT") || l.contains("Login authentication failed") {
                    return Err(l.chars().take(80).collect::<String>().into());
                } else if ANSWER.is_match(l) {
                    answered = true;
                } else if let Some(m) = parse(l) {
                    self.emit("twitch", json!({ "tipo": "chat", "usuario": m.name, "color": m.color, "texto": m.text, "mid": m.id, "uid": m.uid, "emotes": m.emotes }));
                    if m.bits > 0 {
                        self.emit("twitch", json!({ "tipo": "bits", "usuario": m.name, "cantidad": m.bits, "mensaje": m.text, "emotes": m.emotes }));
                    }
                    if let Some(a) = self.decide(&m, Instant::now(), &mut uses) {
                        self.act("twitch", &m, a, &mut say)?;
                    }
                } else if let Some(a) = parse_notice(l) {
                    self.emit("twitch", a);
                } else if !self.moderation.on()
                    && let Some(r) = parse_removed(l)
                {
                    self.ruled("twitch", r); // con EventSub llega con el nombre de quién
                }
            }
            self.timers("twitch", timers, &mut say)?;
            if answered {
                spoke = None;
            }
            if let Some(p) = pong {
                ws.send(p)?;
            }
            match health(heard.elapsed(), spoke.map(|s| s.elapsed())) {
                Health::Ping => ws.send("PING :streamkit\r\n".into())?, // contesta enseguida; si no, se reconecta
                Health::Dead(why) => return Err(why.into()),
                Health::Fine => {}
            }
        }
        Ok(())
    }

    /// Twitch no avisa por EventSub los follows de cuentas que marca como spam, pero igual las suma a la lista de seguidores. La
    /// primera vuelta solo anota a los que ya estaban; después avisa a los nuevos de los últimos 10 minutos.
    fn check_followers(&self, list: &[Value], now: f64) {
        for f in list.iter().rev() {
            let mut known = self.followers.lock();
            // si alguien deja de seguir, entra a la lista uno viejo: por la fecha no sale como nuevo
            if known.0.insert(str_of(f, "user_id").into()) && known.1 && date(str_of(f, "followed_at")).is_some_and(|t| now - t < 600.) {
                note("INFO", &format!("follow que Twitch no avisó: {}", str_of(f, "user_name")));
                self.emit("twitch", json!({ "tipo": "follow", "usuario": f["user_name"] }));
            }
        }
        self.followers.lock().1 = true;
    }

    /// Follows y moderación de Twitch por EventSub: cada uno necesita sus permisos.
    fn eventsub(&self) -> Net<()> {
        let has = self.scopes()?;
        let wants = [has.contains("moderator:read:followers"), RULING_SCOPES.iter().all(|p| ["read", "manage"].iter().any(|k| has.contains(&format!("moderator:{k}:{p}"))))];
        for (what, link, want) in [("los follows", &self.follows, wants[0]), ("quién borra y banea", &self.moderation, wants[1])] {
            if !want {
                if *link.state.lock() != "falta permiso" {
                    note("WARNING", &format!("para {what} de Twitch, conectá de nuevo la cuenta del bot (Ajustes → Plataformas): le falta un permiso"));
                }
                link.set("falta permiso");
            }
        }
        if !wants[0] && !wants[1] {
            return Ok(()); // se vuelve a mirar cada 5 minutos: después del login arranca solo
        }
        let r = self.eventsub_session(wants);
        self.moderation.active.store(false, SeqCst); // sin EventSub, los borrados vuelven a salir por el chat, sin saber quién
        r
    }

    fn eventsub_session(&self, wants: [bool; 2]) -> Net<()> {
        let (room, me) = self.ids()?;
        let mut ws = Ws::connect("wss://eventsub.wss.twitch.tv/ws", None, 5)?;
        let (mut limit, mut heard, mut next) = (30, Instant::now(), Instant::now());
        while self.follows.on() {
            if wants[0] && Instant::now() >= next {
                next = Instant::now() + Duration::from_secs(60);
                match self.helix("GET", &format!("channels/followers?broadcaster_id={room}&first=20"), None) {
                    Ok(v) => self.check_followers(v["data"].as_array().map_or(&[][..], |l| l), now()),
                    Err(e) => note("WARNING", &format!("no pude leer la lista de seguidores: {e}")), // no corta EventSub
                }
            }
            let Some(text) = ws.read()? else {
                if heard.elapsed() > Duration::from_secs(limit) {
                    return Err("sin señal de EventSub".into());
                }
                continue;
            };
            heard = Instant::now();
            let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
            let p = &m["payload"];
            match (str_of(&m["metadata"], "message_type"), str_of(&p["subscription"], "type")) {
                ("session_welcome", _) => {
                    limit = p["session"]["keepalive_timeout_seconds"].as_u64().unwrap_or(20) + 10;
                    let subscribe = |kind: &str| {
                        let v = json!({ "type": kind, "version": "2", "condition": { "broadcaster_user_id": room, "moderator_user_id": me },
                            "transport": { "method": "websocket", "session_id": p["session"]["id"] } });
                        self.helix("POST", "eventsub/subscriptions", Some(&v))
                    };
                    // hay 10 segundos para suscribirse
                    if wants[0] {
                        subscribe("channel.follow")?;
                        self.follows.set("conectado");
                        note("INFO", "escuchando los follows de Twitch");
                    }
                    if wants[1] {
                        match subscribe("channel.moderate") {
                            Ok(_) => {
                                self.moderation.active.store(true, SeqCst);
                                self.moderation.set("conectado");
                                note("INFO", "escuchando quién borra y banea en Twitch");
                            }
                            Err(e) => {
                                self.moderation.set("error"); // que no se lleve puestos a los follows
                                note("ERROR", &format!("no pude escuchar quién borra y banea en Twitch: {e}"));
                            }
                        }
                    }
                }
                ("notification", "channel.moderate") => {
                    if let Some(r) = parse_ruling(&p["event"], now()) {
                        self.ruled("twitch", r);
                    }
                }
                ("notification", "channel.follow") => {
                    if self.followers.lock().0.insert(str_of(&p["event"], "user_id").into()) {
                        self.emit("twitch", json!({ "tipo": "follow", "usuario": p["event"]["user_name"] }));
                    }
                }
                // shortcut: reconecta de cero en vez de usar reconnect_url; se pueden perder unos segundos
                (kind @ ("session_reconnect" | "revocation"), _) => return Err(format!("EventSub pidió {kind}").into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// El chat de Kick. Su API oficial solo avisa por webhooks a una dirección pública: se lee del websocket de Pusher que usa su
    /// web. Si Kick cambia la clave, se cambia en config.json.
    fn kick_chat(&self, timers: &mut Timers) -> Net<()> {
        let c = &self.cfg;
        let url = format!("wss://ws-{}.pusher.com/app/{}?protocol=7&client=js&version=8.4.0&flash=false", str_of(c, "kick_pusher_cluster"), str_of(c, "kick_pusher_clave"));
        let mut ws = Ws::connect(&url, Some("https://kick.com"), TICK)?;
        // los subs y raids van a la sala del chat; los kicks, al canal (kick_canal es el id interno del canal)
        let mut rooms = vec![format!("chatrooms.{}.v2", c["kick_chatroom"])];
        if int(&c["kick_canal"]) > 0 {
            rooms.extend([format!("channel.{}", c["kick_canal"]), format!("channel_{}", c["kick_canal"])]);
        }
        let (mut recent, mut unused) = (VecDeque::new(), HashSet::new()); // el mismo aviso puede llegar por dos canales
        let (mut uses, mut heard) = (Uses::new(), Instant::now());
        let mut say = |t: &str| -> Net<()> {
            self.kick_say(t);
            Ok(())
        };
        while self.kick.on() {
            let got = ws.read()?;
            if got.is_some() {
                heard = Instant::now();
            }
            if let Some(e) = got.and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
                match str_of(&e, "event") {
                    "pusher:connection_established" => {
                        for r in &rooms {
                            ws.send(json!({ "event": "pusher:subscribe", "data": { "auth": "", "channel": r } }).to_string())?;
                        }
                    }
                    "pusher_internal:subscription_succeeded" => {
                        if str_of(&e, "channel") == rooms[0] {
                            self.kick.set("conectado");
                            note("INFO", "conectado al chat de Kick");
                        }
                    }
                    "pusher:ping" => ws.send(json!({ "event": "pusher:pong", "data": {} }).to_string())?,
                    "pusher:error" => return Err(format!("Pusher: {}", e["data"]).into()), // 4001: Kick cambió la clave
                    name => {
                        if let Some(m) = parse_kick(&e) {
                            self.emit("kick", json!({ "tipo": "chat", "usuario": m.name, "color": m.color, "texto": m.text, "mid": m.id, "uid": m.uid }));
                            if let Some(a) = self.decide(&m, Instant::now(), &mut uses) {
                                self.act("kick", &m, a, &mut say)?;
                            }
                        } else {
                            let key = (name.to_string(), e["data"].to_string());
                            if !recent.contains(&key) {
                                recent.push_back(key);
                                if recent.len() > 20 {
                                    recent.pop_front();
                                }
                                if let Some(a) = kick_notice(&e) {
                                    self.emit("kick", a);
                                } else if let Some(r) = kick_ruling(&e) {
                                    self.ruled("kick", r);
                                } else if unused.insert(name.to_string()) {
                                    // para saber qué más manda Kick, una vez por conexión
                                    note("INFO", &format!("evento de Kick sin usar: {name} {}", str_of(&e, "data").chars().take(300).collect::<String>()));
                                }
                            }
                        }
                    }
                }
            }
            if heard.elapsed() > Duration::from_secs(180) {
                return Err("sin señal de Pusher".into()); // da señal cada 2 minutos
            }
            self.timers("kick", timers, &mut say)?;
        }
        Ok(())
    }

    fn kick_say(&self, text: &str) {
        {
            let mut said = self.said.lock();
            said.push_back(text.into());
            if said.len() > 30 {
                said.pop_front();
            }
        }
        let v = json!({ "type": "user", "broadcaster_user_id": self.cfg["kick_broadcaster_id"], "content": text });
        if let Err(e) = self.kick_api("POST", "chat", Some(&v)) {
            note("ERROR", &format!("no pude hablar en Kick: {e}"));
        }
    }

    // -------------------------------------------------------------- espectadores

    /// `list`: la de la API (vacía sin stream) o `None` si la consulta falló. Twitch a veces contesta vacío o falla una vuelta en
    /// pleno vivo: el número se mantiene hasta la segunda seguida.
    fn note_viewers(&self, platform: &'static str, list: Option<&[Value]>) {
        let w = &mut *self.watch.lock();
        if let Some(d) = list.and_then(|l| l.first()) {
            w.misses.insert(platform, 0);
            w.viewers.insert(platform, d["viewer_count"].as_i64());
            w.start.insert(platform, Some(date(str_of(d, "started_at")).unwrap_or(0.)));
            return;
        }
        let misses = w.misses.entry(platform).or_default();
        *misses += 1;
        if *misses < 2 && w.viewers.get(platform).is_some_and(|v| v.is_some()) {
            return;
        }
        if list.is_none() {
            w.viewers.remove(platform); // sin sesión todavía o sin internet: no se muestra
        } else {
            w.viewers.insert(platform, None);
            w.start.insert(platform, None);
        }
    }

    fn count(&self) {
        let mut round = 0;
        loop {
            // cambian despacio: cada 2 minutos, o hasta tener el primero
            if round % 4 == 0 || !self.watch.lock().followers.contains_key("twitch") {
                if let Some(n) = self.ids().and_then(|(room, _)| self.helix("GET", &format!("channels/followers?broadcaster_id={room}&first=1"), None)).ok().and_then(|v| v["total"].as_i64()) {
                    self.watch.lock().followers.insert("twitch", n);
                }
                if !self.kick_channel.is_empty() {
                    // la API oficial de Kick no da los seguidores: la pública de la web sí
                    let url = format!("https://kick.com/api/v2/channels/{}", super::http::quote(&self.kick_channel));
                    if let Some(n) = super::net::fetch("GET", &url, &[("Accept", "application/json")], None).ok().and_then(|v| v["followers_count"].as_i64()) {
                        self.watch.lock().followers.insert("kick", n);
                    }
                }
            }
            round += 1;
            for p in channel::BOTH {
                self.note_viewers(p, self.live(p).ok().as_deref());
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    /// Para la vista de chat: en Twitch, quién está en el chat; Kick no lo da. En las dos, quién escribió en este stream.
    fn who(&self) -> Value {
        let on: Vec<(&str, f64)> = {
            let w = self.watch.lock();
            channel::BOTH.into_iter().filter(|p| w.viewers.get(p).is_some_and(|v| v.is_some())).map(|p| (p, w.start.get(p).copied().flatten().unwrap_or(0.))).collect()
        };
        let mut r = json!({});
        for (p, since) in on {
            r[p] = if p == "twitch" { self.chatters().unwrap_or_else(|e| json!({ "error": format!("No pude preguntarle a Twitch: {e}") })) } else { json!({}) };
            let ev = self.events.lock();
            let names = ev.wrote.get(p).into_iter().flatten().filter(|(u, t)| !u.is_empty() && **t >= since).map(|(u, _)| u.clone()).collect();
            r[p]["escribieron"] = json!(sorted(names));
        }
        r
    }

    fn chatters(&self) -> Net<Value> {
        if !self.scopes()?.contains("moderator:read:chatters") {
            return Ok(json!({ "error": "Falta un permiso: volvé a conectar la cuenta de Twitch del bot en Ajustes → Plataformas" }));
        }
        let (room, me) = self.ids()?;
        let (mut names, mut total, mut cursor) = (vec![], 0, String::new());
        for _ in 0..5 {
            // hasta 5000 nombres: más no entran en la vista
            let d = self.helix("GET", &format!("chat/chatters?{}", form(&[("broadcaster_id", &room), ("moderator_id", &me), ("first", "1000"), ("after", &cursor)])), None)?;
            names.extend(d["data"].as_array().into_iter().flatten().map(|c| str_of(c, "user_name").to_string()));
            total = d["total"].as_i64().unwrap_or(names.len() as i64);
            cursor = str_of(&d["pagination"], "cursor").into();
            if cursor.is_empty() {
                break;
            }
        }
        Ok(json!({ "usuarios": sorted(names), "total": total }))
    }

    // -------------------------------------------------------------- lo que lee la web

    fn load(&self) {
        let list = |f: &str| read_json(&bot_dir().join(f)).and_then(|v| v.as_array().cloned()).unwrap_or_default();
        let ev = &mut *self.events.lock();
        ev.support = list("apoyos.json").into_iter().filter(Value::is_object).collect();
        ev.list = list("eventos.json").into_iter().filter(Value::is_object).collect();
        ev.last = ev.list.back().map_or(0, |e| int(&e["id"]));
        for e in ev.list.iter().filter(|e| e["tipo"] == "chat") {
            // quién escribió en este stream sigue aunque el bot se reinicie
            ev.wrote.entry(str_of(e, "plataforma").into()).or_default().insert(str_of(e, "usuario").into(), e["t"].as_f64().unwrap_or(0.));
        }
    }

    fn publish_events(&self) {
        let (list, support) = {
            let ev = &mut *self.events.lock();
            let l = std::mem::take(&mut ev.dirty).then(|| ev.list.iter().cloned().collect::<Vec<_>>());
            (l, std::mem::take(&mut ev.support_dirty).then(|| ev.support.iter().cloned().collect::<Vec<_>>()))
        };
        if list.is_some_and(|l| write_json(&bot_dir().join("eventos.json"), &l.into()).is_err()) {
            self.events.lock().dirty = true; // sale en la próxima vuelta
        }
        if support.is_some_and(|l| write_json(&bot_dir().join("apoyos.json"), &l.into()).is_err()) {
            self.events.lock().support_dirty = true;
        }
    }

    fn publish_state(&self) {
        let state = |l: &Link| *l.state.lock();
        let w = self.watch.lock();
        let map = |m: Vec<(&str, Value)>| m.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<Map<_, _>>();
        let v = json!({
            "actualizado": now(), "twitch": state(&self.twitch), "kick": state(&self.kick), "follows": state(&self.follows), "moderacion": state(&self.moderation),
            "viewers": map(w.viewers.iter().map(|(k, v)| (*k, json!(v))).collect()),
            "inicio": map(w.start.iter().map(|(k, v)| (*k, json!(v))).collect()),
            "seguidores": map(w.followers.iter().map(|(k, v)| (*k, json!(v))).collect()),
            // para los emotes de BTTV, FFZ y 7TV
            "ids": { "twitch": self.ids.lock().get(&self.channel), "kick": self.cfg["kick_broadcaster_id"] },
        });
        drop(w);
        let _ = write_json(&bot_dir().join("estado.json"), &v);
    }
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort_by_key(|n| n.to_lowercase());
    names
}

struct Timers {
    next: Vec<Instant>,
    last: Option<Instant>,
}

fn every(timer: &Value) -> Duration {
    Duration::from_secs(timer["minutos"].as_u64().unwrap_or(15).max(1) * 60)
}

/// Una conexión, en su hilo: si se corta, falla o se cae, vuelve a intentar cada vez más espaciado. Nunca se muere sola.
fn keep(bot: &Arc<Bot>, link: fn(&Bot) -> &Link, name: &'static str, run: fn(&Bot, &mut Timers) -> Net<()>) {
    let b = bot.clone();
    link(&b).active.store(true, SeqCst);
    link(&b).set("conectando");
    std::thread::spawn(move || {
        let next = b.cfg["timers"].as_array().into_iter().flatten().map(|t| Instant::now() + every(t)).collect();
        let (mut timers, mut wait) = (Timers { next, last: None }, 5);
        while link(&b).on() {
            let start = Instant::now();
            let r = safe::catch(|| run(&b, &mut timers)).unwrap_or_else(|| Err("error interno: quedó en el log".into()));
            if let Err(e) = r {
                note("WARNING", &format!("{name}, conexión cortada: {e}"));
                if link(&b).on() {
                    link(&b).set("reconectando");
                }
            }
            wait = if start.elapsed() > Duration::from_secs(60) { 5 } else { (wait * 2).min(300) };
            if link(&b).on() {
                std::thread::sleep(Duration::from_secs(wait));
            }
        }
    });
}

pub fn main() {
    let bot = loop {
        match config("bot/config.json") {
            Ok(c) => break Bot::new(c),
            Err(e) => {
                note("ERROR", &e);
                std::thread::sleep(Duration::from_secs(10)); // hasta que se arregle el archivo
            }
        }
    };
    bot.load();
    let b = bot.clone();
    safe::keep("Las órdenes del bot", move || {
        let b = b.clone();
        let r = super::listen("bot", move |q| match (q.method.as_str(), q.path.as_str()) {
            ("POST", "/reiniciar") => {
                note("INFO", "reinicio pedido");
                super::leave_soon(guardian::AGAIN);
                Reply::json(json!({}))
            }
            ("POST", "/salir") => Reply::json(json!({})),
            ("POST", "/accion") => match q.json() {
                Ok(o) => b.order(&o).map(|_| json!({})).into(),
                Err(e) => e,
            },
            ("GET", "/quienes") => Reply::json(b.who()),
            _ => Reply::empty(404),
        });
        r.expect("no se pudo abrir el puerto del bot"); // `keep` lo vuelve a intentar
    });
    let b = bot.clone();
    safe::keep("Los espectadores", move || b.count());
    if token("twitch").exists() {
        keep(&bot, |b| &b.twitch, "Chat de Twitch", Bot::twitch_chat);
        keep(&bot, |b| &b.follows, "Follows de Twitch", |b, _| b.eventsub());
    }
    if token("kick").exists() {
        keep(&bot, |b| &b.kick, "Chat de Kick", Bot::kick_chat);
    }
    safe::keep("El estado del bot", move || {
        loop {
            bot.publish_state();
            for _ in 0..20 {
                // el chat sale a la web en un cuarto de segundo; el estado, cada 5
                bot.publish_events();
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    });
    guardian::stay();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot() -> Arc<Bot> {
        let mut c: Value = serde_json::from_str(include_str!("../../stream-kit/recursos/ejemplos/bot/config.json")).unwrap();
        (c["bot"], c["canal"], c["kick_bot"], c["kick_canal_slug"]) = ("tubot".into(), "tucanal".into(), "tubot".into(), "tucanal".into());
        Bot::new(c)
    }
    fn msg(user: &str, text: &str) -> Msg {
        Msg { user: user.into(), name: user.into(), text: text.into(), id: "m1".into(), uid: "7".into(), ..Default::default() }
    }

    #[test]
    fn spam_is_banned_and_people_are_not() {
        let b = bot();
        let says = |m: Msg| b.decide(&m, Instant::now(), &mut Uses::new());
        for spam in ["Best viewers on streamboo .com", "s t r e a m b o o", "ѕtrеаmbоо", "STREAMB00", "Stream.boo com", "wanna become famous?", "best v1ewers on"] {
            assert_eq!(says(msg("x", spam)), Some(Act::Ban), "{spam}");
        }
        for fine in ["buen stream, boo", "uso streamboost hace años", "hola!", "", "!noexiste"] {
            assert_eq!(says(msg("x", fine)), None, "{fine}");
        }
        assert_eq!(says(Msg { immune: true, ..msg("x", "streamboo") }), None);
        assert_eq!(says(msg("tubot", "streamboo")), None);
        assert_eq!(says(Msg { first: true, ..msg("x", "entrá a algo.com") }), Some(Act::Delete));
        assert_eq!(says(msg("x", "entrá a algo.com")), None);
    }

    #[test]
    fn commands_wait_their_turn() {
        let (b, mut uses, t) = (bot(), Uses::new(), Instant::now());
        let after = |s| t + Duration::from_secs(s);
        let redes = Some(Act::Say("Todas mis redes en https://ejemplo.com".into()));
        assert_eq!(b.decide(&msg("x", "!REDES por favor"), t, &mut uses), redes);
        assert_eq!(b.decide(&msg("x", "!redes"), after(5), &mut uses), None);
        assert_eq!(b.decide(&msg("x", "!redes"), after(16), &mut uses), redes);
        assert_eq!(b.decide(&msg("x", "!comandos"), t, &mut uses), Some(Act::Say("Comandos: !redes !reglas".into())));
        let boss = |text| Msg { rules: true, immune: true, ..msg("mod", text) };
        assert_eq!(b.decide(&msg("x", "!clip"), t, &mut uses), None);
        assert_eq!(b.decide(&boss("!clip"), t, &mut uses), Some(Act::Clip));
        assert_eq!(b.decide(&boss("!clip"), after(29), &mut uses), None);
        assert_eq!(b.decide(&msg("x", "!titulo robado"), t, &mut uses), None);
        assert_eq!(b.decide(&boss("!título  Noche de ranked "), t, &mut uses), Some(Act::Channel(true, "Noche de ranked".into())));
        assert_eq!(b.decide(&boss("!categoria valorant"), t, &mut uses), Some(Act::Channel(false, "valorant".into())));
        assert_eq!(b.decide(&boss("!juego valorant"), after(1), &mut uses), None);
    }

    #[test]
    fn reads_twitch_lines() {
        let m = parse("@badges=moderator/1,subscriber/12;bits=100;color=#FF0000;display-name=Ana;emotes=25:0-4;first-msg=0;id=abc;mod=1;user-id=42 :ana!ana@ana.tmi.twitch.tv PRIVMSG #tucanal :Kappa hola").unwrap();
        assert_eq!((m.user.as_str(), m.text.as_str(), m.bits, m.immune, m.rules, m.emotes.as_str()), ("ana", "Kappa hola", 100, true, true, "25:0-4"));
        assert!(!parse("@badges=;id=1;user-id=2 :x!x@x PRIVMSG #c :hola").unwrap().immune);
        assert!(parse(":tmi.twitch.tv 001 tubot :Welcome").is_none());
        let n = |tags: &str, text: &str| parse_notice(&format!("@login=ana;display-name=Ana;{tags} :tmi.twitch.tv USERNOTICE #tucanal{text}"));
        assert_eq!(n("msg-id=sub;msg-param-sub-plan=Prime", ""), Some(json!({ "tipo": "sub", "usuario": "Ana", "nivel": "Prime" })));
        assert_eq!(n("msg-id=resub;msg-param-cumulative-months=7", " :gracias").unwrap()["mensaje"], "gracias");
        assert_eq!(n("msg-id=submysterygift;msg-param-mass-gift-count=5", "").unwrap()["cantidad"], 5);
        assert_eq!(n("msg-id=subgift;msg-param-community-gift-id=9", ""), None);
        assert_eq!(n("msg-id=raid;msg-param-viewerCount=30;msg-param-displayName=Beto", ""), Some(json!({ "tipo": "raid", "usuario": "Beto", "cantidad": 30 })));
    }

    #[test]
    fn a_ruling_shows_once() {
        let b = bot();
        b.emit("kick", json!({ "tipo": "chat", "usuario": "Troll", "texto": "x", "mid": "m-1" }));
        let gone = kick_ruling(&json!({ "event": "App\\Events\\MessageDeletedEvent", "data": "{\"message\":{\"id\":\"m-1\"},\"aiModerated\":true}" })).unwrap();
        b.ruled("kick", gone.clone());
        b.ruled("kick", gone);
        let ev = b.events.lock();
        assert_eq!(ev.list.len(), 2);
        assert_eq!((str_of(&ev.list[1], "usuario"), str_of(&ev.list[1], "por")), ("Troll", "la moderación automática de Kick"));
        assert!(int(&ev.list[1]["id"]) > int(&ev.list[0]["id"]));
    }

    #[test]
    fn reads_rulings() {
        let r = parse_removed("@ban-duration=600;target-user-id=8 :tmi.twitch.tv CLEARCHAT #tucanal :troll").unwrap();
        assert_eq!((r.action, r.minutes, r.uid), ("timeout", Some(10), json!("8")));
        assert_eq!(parse_removed("@target-user-id=8 :tmi.twitch.tv CLEARCHAT #tucanal :troll").unwrap().action, "banear");
        assert!(parse_removed("@room-id=1 :tmi.twitch.tv CLEARCHAT #tucanal").is_none());
        let ev = json!({ "action": "timeout", "moderator_user_name": "ModAna", "timeout": { "user_id": "8", "user_name": "Troll", "expires_at": "2026-11-15T01:10:00Z" } });
        let r = parse_ruling(&ev, 1794704400.).unwrap();
        assert_eq!((r.action, r.minutes, r.by.as_str()), ("timeout", Some(10), "ModAna"));
        assert!(parse_ruling(&json!({ "action": "slow", "slow": { "wait_time_seconds": 5 } }), 0.).is_none());
        let k = |name: &str, d: Value| kick_ruling(&json!({ "event": format!("App\\Events\\{name}"), "data": d.to_string() }));
        let r = k("UserBannedEvent", json!({ "user": { "id": 5, "username": "Troll" }, "banned_by": { "id": 0, "username": "moderator" }, "permanent": false, "duration": 5 })).unwrap();
        assert_eq!((r.action, r.minutes, r.by.as_str()), ("timeout", Some(5), ""));
        assert_eq!(k("UserBannedEvent", json!({ "user": { "id": 5 }, "permanent": true, "duration": 5 })).unwrap().action, "banear");
    }

    #[test]
    fn reads_kick_chat_and_support() {
        let d = json!({ "id": "a-1", "content": "hola", "sender": { "id": 9, "slug": "ana-x", "username": "Ana_X", "identity": { "color": "#fff", "badges": [{ "type": "moderator" }] } } });
        let m = parse_kick(&json!({ "event": "App\\Events\\ChatMessageEvent", "data": d.to_string() })).unwrap();
        assert_eq!((m.user.as_str(), m.name.as_str(), m.rules, m.uid), ("ana-x", "Ana_X", true, json!(9)));
        let n = |name: &str, d: Value| kick_notice(&json!({ "event": name, "data": d.to_string() }));
        assert_eq!(n("App\\Events\\SubscriptionEvent", json!({ "username": "Ana", "months": 3 })).unwrap()["tipo"], "resub");
        assert_eq!(n("App\\Events\\GiftedSubscriptionsEvent", json!({ "gifter_username": "Ana", "gifted_usernames": ["a", "b"] })).unwrap()["cantidad"], 2);
        assert_eq!(n("KicksGifted", json!({ "sender": { "username": "Ana" }, "gift": { "amount": 50 } })).unwrap()["cantidad"], 50);
        assert_eq!(n("KicksGifted", json!({})), None);
        assert_eq!(kick_notice(&json!({ "event": "KicksGifted", "data": "roto" })), None);
    }

    #[test]
    fn viewers_survive_one_empty_answer() {
        let b = bot();
        let live = [json!({ "viewer_count": 12, "started_at": "2026-11-23T20:00:00Z" })];
        let now = |b: &Bot, p| b.watch.lock().viewers.get(p).copied();
        b.note_viewers("twitch", Some(&live));
        b.note_viewers("twitch", Some(&[]));
        assert_eq!(now(&b, "twitch"), Some(Some(12)));
        b.note_viewers("twitch", None);
        assert_eq!(now(&b, "twitch"), None);
        b.note_viewers("twitch", Some(&live));
        b.note_viewers("twitch", Some(&[]));
        b.note_viewers("twitch", Some(&[]));
        assert_eq!(now(&b, "twitch"), Some(None));
        b.note_viewers("kick", None);
        assert_eq!(now(&b, "kick"), None);
    }

    #[test]
    fn only_new_followers_are_announced() {
        let b = bot();
        let f = |id: &str, at: &str| json!({ "user_id": id, "user_name": id, "followed_at": at });
        b.check_followers(&[f("1", "2026-11-15T00:59:00Z")], 1794704400.);
        assert_eq!(b.events.lock().list.len(), 0);
        b.check_followers(&[f("3", "2026-11-15T01:00:00Z"), f("1", "2026-11-15T00:59:00Z"), f("2", "2020-01-01T00:00:00Z")], 1794704410.);
        assert_eq!(b.events.lock().list.iter().map(|e| str_of(e, "usuario").to_string()).collect::<Vec<_>>(), ["3"]);
        assert_eq!(b.events.lock().support.len(), 1);
    }

    #[test]
    fn a_quiet_chat_is_pinged_then_dropped() {
        let s = Duration::from_secs;
        assert_eq!(health(s(10), None), Health::Fine);
        assert_eq!(health(s(70), None), Health::Ping);
        assert!(matches!(health(s(95), None), Health::Dead(_)));
        assert!(matches!(health(s(1), Some(s(25))), Health::Dead(_)));
    }
}
