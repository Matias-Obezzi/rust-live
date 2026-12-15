//! Plataforma principal: si se atrasa o salta, las demás bajan al piso; si anda bien un rato, vuelven a lo suyo. Cada
//! cambio reconecta a esa plataforma (unos segundos de corte), por eso va de un solo salto y no de a poco.
//! Si con las demás en el piso la principal sigue mal, el problema es su conexión: las demás vuelven y no se insiste.
//! Salvo que otra también se atrase: entonces es la subida, que no da para todas, y las demás quedan en el piso.
use std::collections::HashMap;

/// kbps: lo menos que se les deja a las otras plataformas si no se configuró otro piso.
pub const FLOOR: u32 = 2500;
/// Segundos de la principal andando bien antes de devolverles bitrate a las demás.
const WAIT: f64 = 180.;

#[derive(Clone, Default)]
pub struct Link {
    pub id: String,
    pub name: String,
    pub running: bool,
    /// kbps con los que está transmitiendo (0: lo que manda OBS) y los que eligió la persona.
    pub bitrate: u32,
    pub wanted: u32,
    /// Bytes en la cola, sin mandar.
    pub pending: u64,
    pub drops: u32,
}

pub struct Priority {
    /// kbps que se les bajó a las demás.
    pub cut: HashMap<String, u32>,
    bad: u32,
    good_since: Option<f64>,
    changed: f64,
    raised: f64,
    lowered: f64,
    wait: f64,
    pub no_help: bool,
    pub full: bool,
    others: HashMap<String, u32>,
    main_drops: u32,
    jumped: f64,
}

impl Default for Priority {
    fn default() -> Self {
        let never = f64::MIN / 2.;
        Priority {
            cut: HashMap::new(),
            bad: 0,
            good_since: None,
            changed: never,
            raised: never,
            lowered: never,
            wait: WAIT,
            no_help: false,
            full: false,
            others: HashMap::new(),
            main_drops: 0,
            jumped: never,
        }
    }
}

impl Priority {
    /// Una vez por segundo. Devuelve lo que hay que anotar si cambió `cut`: hay que reacomodar los destinos.
    pub fn step(&mut self, now: f64, main: &str, floor: u32, input: u32, links: &[Link]) -> Option<String> {
        let others: Vec<&Link> = links.iter().filter(|l| l.id != main && l.running).collect();
        let Some(p) = links.iter().find(|l| l.id == main && l.running).filter(|_| !others.is_empty()) else {
            (self.bad, self.good_since) = (0, None);
            if links.iter().any(|l| l.running) {
                return None;
            }
            // terminó el stream: vuelve lo configurado
            (self.wait, self.no_help, self.full) = (WAIT, false, false);
            return (!std::mem::take(&mut self.cut).is_empty()).then(|| "Terminó el stream: las demás vuelven a su bitrate.".into());
        };
        let jump = p.drops > self.main_drops;
        self.main_drops = p.drops;
        if jump {
            self.jumped = now; // cuenta aunque el último cambio sea reciente: se aplica apenas se pueda
        }
        let late = p.pending as f64 / (input.max(1) as f64 * 125.);
        self.bad = if late > 2. || jump { self.bad + 1 } else { 0 };
        self.good_since = if late < 0.5 && !jump { self.good_since.or(Some(now)) } else { None };
        let other = others.iter().find(|o| o.drops > self.others.get(&o.id).copied().unwrap_or(o.drops)).map(|o| o.name.clone());
        self.others = others.iter().map(|o| (o.id.clone(), o.drops)).collect();
        if let Some(other) = other
            && self.good_since.is_none()
            && !self.full
        {
            (self.full, self.no_help) = (true, false);
            crate::log(&format!("{other} también se atrasa: la subida no da para todas. Las demás quedan en el piso aunque {} siga mal.", p.name));
        }
        if (self.bad >= 3 || now - self.jumped < 30.) && now - self.changed > 20. && !self.no_help {
            let real = |k: u32| if k == 0 { input } else { k };
            let cuts: Vec<(&Link, u32)> = others.iter().map(|o| (*o, floor.min(real(o.wanted)))).filter(|(o, k)| *k < real(o.bitrate)).collect();
            (self.changed, self.bad, self.jumped) = (now, 0, f64::MIN / 2.); // aunque ya estén en el piso: no reintentar cada segundo
            if !cuts.is_empty() {
                if now - self.raised < 120. {
                    self.wait = (self.wait * 2.).min(1800.); // subirlo la hizo andar mal: la próxima subida espera el doble
                }
                self.lowered = now;
                let text: Vec<String> = cuts.iter().map(|(o, k)| format!("{} a {k} kbps", o.name)).collect();
                self.cut.extend(cuts.into_iter().map(|(o, k)| (o.id.clone(), k)));
                return Some(format!("La principal se atrasa: {}", text.join(", ")));
            }
            if !self.cut.is_empty() && now - self.lowered > 60. && !self.full {
                (self.cut, self.no_help) = (HashMap::new(), true);
                return Some(format!("Con las demás en el piso, {} sigue mal: el problema es su conexión, no la subida. Las demás vuelven a su bitrate.", p.name));
            }
        } else if self.good_since.is_some_and(|g| now - g > self.wait) && now - self.changed > self.wait {
            (self.no_help, self.full) = (false, false); // la principal se arregló: si vuelve a fallar, se prueba bajar de nuevo
            if !std::mem::take(&mut self.cut).is_empty() {
                (self.changed, self.raised) = (now, now);
                return Some("La principal anda bien: las demás vuelven a su bitrate.".into());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_the_others_and_gives_it_back() {
        let l = |id: &str, b| Link { id: id.into(), name: id.into(), running: true, bitrate: b, wanted: b, ..Default::default() };
        let mut s = (Priority::default(), [l("p", 0), l("k", 0), l("y", 2000)], vec![]);
        fn run(s: &mut (Priority, [Link; 3], Vec<u32>), from: u32, to: u32) {
            for t in from..to {
                if s.0.step(t as f64, "p", 2500, 6000, &s.1).is_some() {
                    s.2.push(s.0.cut.get("k").copied().unwrap_or(0));
                    assert!(!s.0.cut.contains_key("y")); // YouTube ya está debajo del piso
                    s.1[1].bitrate = *s.2.last().unwrap();
                }
            }
        }
        run(&mut s, 100, 110);
        assert!(s.2.is_empty());
        s.1[0].pending = 3 * 6000 * 125; // 3 s atrasada
        run(&mut s, 200, 203);
        assert_eq!(s.2, [2500]);
        s.1[0].pending = 0;
        run(&mut s, 300, 301);
        run(&mut s, 400, 401);
        assert_eq!(s.2.len(), 1); // todavía no pasaron 3 min bien
        run(&mut s, 481, 482);
        assert_eq!(s.2, [2500, 0]);
        s.1[0].drops = 1; // saltó enseguida después de subir: se baja y la próxima espera el doble
        run(&mut s, 490, 491);
        run(&mut s, 505, 506);
        assert!(s.2 == [2500, 0, 2500] && s.0.wait == 360.);
        for t in 506..600 {
            s.1[0].drops += 1; // sigue saltando con Kick en el piso: no es la subida
            run(&mut s, t, t + 1);
        }
        assert!(s.2 == [2500, 0, 2500, 0] && s.0.no_help);
        for t in 600..700 {
            s.1[0].drops += 1;
            run(&mut s, t, t + 1);
        }
        assert_eq!(s.2.len(), 4); // no insiste
        run(&mut s, 700, 1100);
        assert!(!s.0.no_help && s.2.len() == 4);
        for t in 1100..1500 {
            s.1[0].drops += 1; // vuelve a fallar; con Kick de vuelta, Kick también salta: es la subida
            s.1[1].drops += (t == 1200) as u32;
            run(&mut s, t, t + 1);
        }
        assert!(s.2[4..] == [2500, 0, 2500] && s.0.full, "{:?}", s.2);
        run(&mut s, 1500, 1900);
        assert!(s.2.last() == Some(&0) && !s.0.full);
        s.1.iter_mut().for_each(|l| l.running = false);
        run(&mut s, 2000, 2001);
        assert_eq!(s.0.wait, WAIT); // la próxima transmisión arranca de cero
    }
}
