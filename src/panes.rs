//! Dónde va cada panel del estudio: en una fila a la izquierda, a la derecha o abajo de la vista previa.
//! Se guarda aparte del proyecto, para que deshacer un cambio en las escenas no mueva los paneles.
use crate::{kit, model::data_dir};
use egui::{Pos2, Rect, pos2, vec2};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Pane {
    Scenes,
    Sources,
    Mixer,
    Platforms,
    Controls,
    Chat,
    Usage,
}

impl Pane {
    pub fn label(self) -> &'static str {
        match self {
            Pane::Scenes => "Escenas",
            Pane::Sources => "Fuentes",
            Pane::Mixer => "Mezclador",
            Pane::Platforms => "Plataformas",
            Pane::Controls => "Controles",
            Pane::Chat => "Chat",
            Pane::Usage => "Consumo",
        }
    }
    /// No existe si las plataformas, el delay, el bot y el chat están apagados.
    pub fn needs_kit(self) -> bool {
        matches!(self, Pane::Platforms | Pane::Chat | Pane::Usage)
    }
}

const LEFT: usize = 0;
const RIGHT: usize = 1;
const BOTTOM: usize = 2;
pub const GAP: f32 = 8.;

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct Slot {
    pane: Pane,
    /// Cuánto ocupa, en proporción a los demás de su fila.
    share: f32,
    shown: bool,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct Side {
    size: f32,
    slots: Vec<Slot>,
}

/// Izquierda, derecha y abajo.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Layout([Side; 3]);

/// Las barras que cambian el tamaño: la de un lado entero, o la que separa dos paneles.
#[derive(Clone, Copy, PartialEq, Hash, Debug)]
pub enum Bar {
    Side(usize),
    Between(Pane, Pane),
}

impl Bar {
    /// Se arrastra para arriba y abajo.
    pub fn flat(self, layout: &Layout) -> bool {
        match self {
            Bar::Side(s) => s == BOTTOM,
            Bar::Between(a, _) => layout.find(a).0 != BOTTOM,
        }
    }
}

pub struct Placed {
    pub panes: Vec<(Pane, Rect)>,
    pub bars: Vec<(Bar, Rect)>,
    pub center: Rect,
}

impl Default for Layout {
    fn default() -> Self {
        let side = |size, slots: &[(Pane, f32, bool)]| Side { size, slots: slots.iter().map(|&(pane, share, shown)| Slot { pane, share, shown }).collect() };
        use Pane::*;
        Layout([
            side(260., &[]),
            side(320., &[(Chat, 0.5, true), (Usage, 0.5, false)]),
            side(270., &[(Scenes, 0.16, true), (Sources, 0.22, true), (Mixer, 0.29, true), (Platforms, 0.17, true), (Controls, 0.16, true)]),
        ])
    }
}

fn file() -> PathBuf {
    data_dir().join("paneles.json")
}

impl Layout {
    pub fn load() -> Layout {
        kit::read_json(&file()).and_then(|v| serde_json::from_value::<Layout>(v).ok()).filter(Layout::sound).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        kit::write_json(&file(), &serde_json::to_value(self).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    }

    /// Cada panel está una vez y las medidas sirven: si no, vale el orden de fábrica.
    fn sound(&self) -> bool {
        let all = |l: &Layout| l.0.iter().flat_map(|s| &s.slots).map(|s| s.pane).collect::<Vec<_>>();
        let (mine, want) = (all(self), all(&Layout::default()));
        mine.len() == want.len()
            && want.iter().all(|p| mine.contains(p))
            && self.0.iter().all(|s| s.size.is_finite() && s.slots.iter().all(|s| s.share.is_finite() && s.share > 0.))
    }

    fn find(&self, p: Pane) -> (usize, usize) {
        (0..3).find_map(|s| Some((s, self.0[s].slots.iter().position(|x| x.pane == p)?))).unwrap() // están todos: ver `sound`
    }
    fn slot(&mut self, p: Pane) -> &mut Slot {
        let (s, i) = self.find(p);
        &mut self.0[s].slots[i]
    }
    pub fn shown(&mut self, p: Pane) -> &mut bool {
        &mut self.slot(p).shown
    }

    fn visible(&self, side: usize, kit: bool) -> Vec<&Slot> {
        self.0[side].slots.iter().filter(|s| s.shown && (kit || !s.pane.needs_kit())).collect()
    }

    /// Lo que mide cada lado en esta ventana: siempre queda lugar para la vista previa.
    fn sizes(&self, area: Rect, kit: bool) -> [f32; 3] {
        let on = [LEFT, RIGHT, BOTTOM].map(|s| !self.visible(s, kit).is_empty());
        let sides = (on[LEFT] as u8 + on[RIGHT] as u8).max(1) as f32;
        let wide = ((area.width() - 320.) / sides).max(180.);
        let tall = (area.height() - 160.).max(120.);
        let size = |s: usize, low, high| if on[s] { self.0[s].size.clamp(low, high) } else { 0. };
        [size(LEFT, 180., wide), size(RIGHT, 180., wide), size(BOTTOM, 120., tall)]
    }

    pub fn arrange(&self, area: Rect, kit: bool) -> Placed {
        let [l, r, b] = self.sizes(area, kit);
        let (mut center, mut rows) = (area, [Rect::NOTHING; 3]);
        let (mut panes, mut bars) = (vec![], vec![]);
        if l > 0. {
            rows[LEFT] = Rect::from_min_size(area.min, vec2(l, area.height()));
            center.min.x += l + GAP;
            bars.push((Bar::Side(LEFT), Rect::from_min_max(rows[LEFT].right_top(), pos2(center.left(), area.bottom()))));
        }
        if r > 0. {
            rows[RIGHT] = Rect::from_min_max(pos2(area.right() - r, area.top()), area.max);
            center.max.x -= r + GAP;
            bars.push((Bar::Side(RIGHT), Rect::from_min_max(pos2(center.right(), area.top()), rows[RIGHT].left_bottom())));
        }
        if b > 0. {
            rows[BOTTOM] = Rect::from_min_max(pos2(center.left(), area.bottom() - b), center.max);
            center.max.y -= b + GAP;
            bars.push((Bar::Side(BOTTOM), Rect::from_min_max(center.left_bottom(), rows[BOTTOM].right_top())));
        }
        for (side, row) in rows.into_iter().enumerate() {
            let slots = self.visible(side, kit);
            let total: f32 = slots.iter().map(|s| s.share).sum();
            let flat = side == BOTTOM;
            let room = (if flat { row.width() } else { row.height() }) - GAP * (slots.len() as f32 - 1.);
            let mut at = row.min;
            for (i, s) in slots.iter().enumerate() {
                let long = s.share / total * room;
                let rect = Rect::from_min_size(at, if flat { vec2(long, row.height()) } else { vec2(row.width(), long) });
                panes.push((s.pane, rect));
                let next = if flat { vec2(long + GAP, 0.) } else { vec2(0., long + GAP) };
                if let Some(n) = slots.get(i + 1) {
                    let bar = if flat { Rect::from_min_size(rect.right_top(), vec2(GAP, row.height())) } else { Rect::from_min_size(rect.left_bottom(), vec2(row.width(), GAP)) };
                    bars.push((Bar::Between(s.pane, n.pane), bar));
                }
                at += next;
            }
        }
        Placed { panes, bars, center }
    }

    /// Lleva una barra hasta donde está el puntero.
    pub fn pull(&mut self, bar: Bar, at: Pos2, area: Rect, kit: bool) {
        match bar {
            Bar::Side(s) => {
                self.0[s].size = [at.x - area.left(), area.right() - at.x, area.bottom() - at.y][s] - GAP / 2.;
                self.0[s].size = self.sizes(area, kit)[s];
            }
            Bar::Between(a, b) => {
                let placed = self.arrange(area, kit).panes;
                let rect = |p| placed.iter().find(|x| x.0 == p).map(|x| x.1);
                let (Some(ra), Some(rb)) = (rect(a), rect(b)) else { return };
                let (from, to, at, low) = if bar.flat(self) { (ra.top(), rb.bottom(), at.y, 60.) } else { (ra.left(), rb.right(), at.x, 110.) };
                let room = to - from - GAP;
                let low = f32::min(low, room / 2.);
                let part = (at - from - GAP / 2.).clamp(low, room - low) / room;
                let both = self.slot(a).share + self.slot(b).share;
                (self.slot(a).share, self.slot(b).share) = (both * part, both * (1. - part));
            }
        }
    }

    /// Dónde caería un panel soltado ahí: el lado, el lugar en la fila y qué parte marcar.
    pub fn target(&self, placed: &Placed, moving: Pane, at: Pos2) -> Option<(usize, usize, Rect)> {
        if let Some(&(pane, r)) = placed.panes.iter().find(|p| p.1.expand(GAP / 2.).contains(at)) {
            let (side, i) = self.find(pane);
            let after = if side == BOTTOM { at.x > r.center().x } else { at.y > r.center().y };
            let half = match (side == BOTTOM, after) {
                (true, false) => r.split_left_right_at_fraction(0.5).0,
                (true, true) => r.split_left_right_at_fraction(0.5).1,
                (false, false) => r.split_top_bottom_at_fraction(0.5).0,
                (false, true) => r.split_top_bottom_at_fraction(0.5).1,
            };
            return (pane != moving).then_some((side, i + after as usize, half));
        }
        let c = placed.center;
        if !c.contains(at) {
            return None;
        }
        let (x, y) = ((at.x - c.left()) / c.width(), (at.y - c.top()) / c.height());
        let (side, hint) = match () {
            _ if x < 0.3 => (LEFT, c.split_left_right_at_fraction(0.3).0),
            _ if x > 0.7 => (RIGHT, c.split_left_right_at_fraction(0.7).1),
            _ if y > 0.5 => (BOTTOM, c.split_top_bottom_at_fraction(0.6).1),
            _ => return None, // en el medio de la vista previa: se arrepintió
        };
        Some((side, self.0[side].slots.len(), hint))
    }

    pub fn place(&mut self, pane: Pane, side: usize, mut i: usize) {
        let (old, at) = self.find(pane);
        let mut slot = self.0[old].slots.remove(at);
        if old == side {
            i -= (at < i) as usize;
        } else {
            let others: Vec<f32> = self.0[side].slots.iter().filter(|s| s.shown).map(|s| s.share).collect();
            slot.share = if others.is_empty() { 1. } else { others.iter().sum::<f32>() / others.len() as f32 };
        }
        slot.shown = true;
        self.0[side].slots.insert(i, slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { min: pos2(0., 40.), max: pos2(1400., 860.) };

    fn rect(l: &Layout, p: Pane) -> Rect {
        l.arrange(AREA, true).panes.iter().find(|x| x.0 == p).unwrap().1
    }

    #[test]
    fn panes_move_and_resize_without_overlapping() {
        let mut l = Layout::default();
        // abajo a la derecha, debajo del chat
        let chat = rect(&l, Pane::Chat);
        let (side, i, _) = l.target(&l.arrange(AREA, true), Pane::Mixer, chat.center_bottom() - vec2(0., 5.)).unwrap();
        l.place(Pane::Mixer, side, i);
        assert!(rect(&l, Pane::Mixer).top() > rect(&l, Pane::Chat).bottom() && rect(&l, Pane::Mixer).left() == chat.left());
        // a un lado que estaba vacío
        l.place(Pane::Scenes, LEFT, 0);
        assert_eq!(rect(&l, Pane::Scenes).left(), 0.);
        // dentro de su misma fila, al final
        l.place(Pane::Sources, BOTTOM, 3);
        assert!(rect(&l, Pane::Sources).left() > rect(&l, Pane::Controls).left());
        // las barras quedan donde está el puntero
        l.pull(Bar::Side(LEFT), pos2(304., 300.), AREA, true);
        assert_eq!(rect(&l, Pane::Scenes).width(), 300.);
        let edge = rect(&l, Pane::Platforms).left() + 180.;
        l.pull(Bar::Between(Pane::Platforms, Pane::Controls), pos2(edge + 4., 800.), AREA, true);
        assert!((rect(&l, Pane::Platforms).right() - edge).abs() < 0.1);
        l.pull(Bar::Side(BOTTOM), pos2(500., -900.), AREA, true);

        let p = l.arrange(AREA, true);
        assert!(p.center.height() > 100. && p.center.width() > 300.);
        for (i, a) in p.panes.iter().enumerate() {
            assert!(AREA.expand(0.1).contains_rect(a.1) && !p.center.intersects(a.1), "{a:?}");
            assert!(p.panes[i + 1..].iter().all(|b| !a.1.intersects(b.1)), "{a:?}");
        }
        assert!(l.sound());
        // sin las plataformas no queda el hueco
        assert!(l.arrange(AREA, false).panes.iter().all(|p| !p.0.needs_kit()));
        // un archivo roto no deja la ventana sin paneles
        l.0[BOTTOM].slots.pop();
        assert!(!l.sound());
    }
}
