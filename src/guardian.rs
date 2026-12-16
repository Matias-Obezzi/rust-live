//! Proceso guardián: abre el estudio y las partes de lo que sale en vivo, cada una en su proceso, y levanta la que se caiga. Casi no
//! hace nada, así no tiene de qué caerse; si igual se cae, el estudio abre otro, que adopta lo que sigue andando.
use crate::kit::{self, read_json, write_json};
use crate::win::{self, Process};
use crate::{log, safe};
use serde_json::{Value, json};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Código de salida de una parte que pide volver a arrancar ya mismo: no es una caída.
pub const AGAIN: i32 = 3;

struct Part {
    /// Con qué opción arranca, y su nombre en `servicios.json`.
    arg: &'static str,
    key: &'static str,
    proc: Option<Process>,
    since: Instant,
    wait: Duration,
    next: Instant,
    restarts: u32,
    failed: String,
    /// Caídas seguidas al poco de arrancar.
    quick: u32,
    crashed: bool,
}

impl Part {
    fn new(arg: &'static str, key: &'static str) -> Part {
        let now = Instant::now();
        Part { arg, key, proc: None, since: now, wait: Duration::ZERO, next: now, restarts: 0, failed: String::new(), quick: 0, crashed: false }
    }

    fn start(&mut self) {
        let mut args = vec![self.arg];
        if self.crashed {
            args.push("--recuperado");
        }
        if self.quick >= 3 {
            args.push("--seguro");
        }
        self.since = Instant::now();
        match spawn(&args, 0) {
            Some(p) => self.proc = Some(p),
            None => self.next = Instant::now() + Duration::from_secs(5),
        }
    }

    /// Si terminó, con qué código.
    fn ended(&mut self) -> Option<u32> {
        let code = self.proc.as_ref()?.exit_code()?;
        self.proc = None;
        if code == AGAIN as u32 {
            (self.crashed, self.next) = (false, Instant::now());
            return Some(code);
        }
        let lasted = self.since.elapsed();
        self.wait = safe::next_wait(lasted, self.wait);
        self.quick = if lasted < Duration::from_secs(60) { self.quick + 1 } else { 1 };
        (self.next, self.restarts, self.failed, self.crashed) = (Instant::now() + self.wait, self.restarts + 1, moment(code), true);
        Some(code)
    }

    fn close(&mut self, name: &str) {
        let Some(p) = self.proc.take() else { return };
        let _ = kit::ask(name, "POST", "/salir", b"", 2);
        if !p.wait(Duration::from_secs(4)) {
            p.kill();
        }
        self.crashed = false;
    }
}

/// "15/12 10:20, código 0x1".
fn moment(code: u32) -> String {
    let s = crate::output::stamp();
    format!("{}/{} {}:{}, código {code:#x}", &s[8..10], &s[5..7], &s[11..13], &s[14..16])
}

fn spawn(args: &[&str], flags: u32) -> Option<Process> {
    let exe = std::env::current_exe().ok()?;
    match Command::new(exe).args(args).stdin(Stdio::null()).creation_flags(flags).spawn() {
        Ok(c) => Process::open(c.id()),
        Err(e) => {
            log(&format!("No se pudo arrancar {}: {e}", args[0]));
            None
        }
    }
}

/// Si el proyecto justo no se puede leer, queda como estaba.
fn kit_enabled() -> Option<bool> {
    read_json(&crate::model::data_dir().join("proyecto.json"))?["settings"]["kit"]["enabled"].as_bool()
}

/// El proceso principal. `adopt`: el estudio que ya está abierto (el guardián anterior se cayó).
pub fn main(adopt: Option<u32>) {
    if !win::only_instance() {
        return;
    }
    if adopt.is_none() {
        kit::move_home(&crate::model::data_dir());
    }
    let notes = kit::dir().join("servicios.json");
    let mut studio = Part::new("--estudio", "estudio");
    let mut parts = [Part::new("--nucleo", "delay"), Part::new("--panel", "web"), Part::new("--bot", "bot")];
    let names = ["nucleo", "panel", "bot"];
    if let Some(pid) = adopt {
        log("El guardián anterior se cayó: este sigue con lo que está abierto.");
        studio.proc = Process::mine(pid);
        let old = read_json(&notes).unwrap_or_default();
        for p in &mut parts {
            p.proc = old[p.key]["pid"].as_u64().and_then(|pid| Process::mine(pid as u32));
            p.failed = old[p.key]["ultimo_fallo"].as_str().unwrap_or("").into();
            p.restarts = old[p.key]["reinicios"].as_u64().unwrap_or(0) as u32;
        }
    }
    let (mut on, mut looked, mut written) = (kit_enabled().unwrap_or(true), Instant::now(), Value::Null);
    loop {
        if studio.proc.is_none() && Instant::now() >= studio.next {
            studio.start();
        }
        match studio.ended() {
            Some(0) => break,
            Some(c) if c != AGAIN as u32 => {
                log(&format!("El estudio se cerró solo (código {c:#x}). Vuelve en {} s.", studio.wait.as_secs()));
                if studio.quick >= 6 {
                    let text = "Rust Live se cierra apenas abre, incluso en modo seguro. El detalle está en rust-obs.log.\n\n¿Probar de nuevo?";
                    if !win::ask_retry(text) {
                        break;
                    }
                    studio.quick = 0;
                }
            }
            _ => {}
        }
        if looked.elapsed() > Duration::from_secs(2) {
            (on, looked) = (kit_enabled().unwrap_or(on), Instant::now());
        }
        for (p, name) in parts.iter_mut().zip(names) {
            if !on {
                p.close(name);
                continue;
            }
            if p.proc.is_none() && Instant::now() >= p.next {
                p.start();
            }
            if let Some(c) = p.ended()
                && c != AGAIN as u32
            {
                log(&format!("{name}: se cerró solo (código {c:#x}). Vuelve en {} s.", p.wait.as_secs()));
                if name == "bot" {
                    let _ = std::fs::remove_file(kit::bot_dir().join("estado.json")); // si no, figura conectado
                }
            }
        }
        let mut now = json!({ "pid": std::process::id() });
        for p in parts.iter().chain([&studio]) {
            let pid = p.proc.as_ref().map(|p| p.pid);
            now[p.key] = json!({ "corriendo": pid.is_some(), "pid": pid, "reinicios": p.restarts, "ultimo_fallo": p.failed, "version": kit::VERSION });
        }
        if now != written && write_json(&notes, &now).is_ok() {
            written = now;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    for (p, name) in parts.iter_mut().zip(names) {
        p.close(name);
    }
    let _ = std::fs::remove_file(&notes);
}

/// Lo corre el estudio: si el guardián se cayó, abre otro. Fuera del grupo de procesos del estudio: si no, se iría con él.
pub fn watch() {
    let mut missing = 0;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        missing = if win::guardian_alive() { 0 } else { missing + 1 };
        if missing == 3 {
            log("El guardián se cayó: se abre otro.");
            let me = std::process::id().to_string();
            let args = ["--adoptar", &me];
            if spawn(&args, win::BREAKAWAY).is_none() {
                spawn(&args, 0);
            }
            missing = -5; // tiempo de arrancar
        }
    }
}

/// Lo que hace el hilo principal de las otras partes: quedarse. Sin guardián por un minuto, no queda nada que servir.
pub fn stay() {
    let mut missing = 0;
    while missing < 60 {
        std::thread::sleep(Duration::from_secs(1));
        missing = if win::guardian_alive() { 0 } else { missing + 1 };
    }
    log("No hay guardián: se cierra.");
    win::exit_now(0);
}
