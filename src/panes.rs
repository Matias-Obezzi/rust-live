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
    /// Va en pestañas con el anterior de la lista.
    #[serde(default)]
    tab: bool,
    /// De su grupo, la pestaña que se ve.
    #[serde(default)]
    front: bool,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
struct Side {
    size: f32,
    slots: Vec<Slot>,
}

/// Izquierda, derecha y abajo.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Layout([Side; 3]);

/// Un lugar de la ventana: un panel, o varios en pestañas.
pub struct Spot {
    pub front: Pane,
    pub tabs: Vec<Pane>,
    pub rect: Rect,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Drop {
    /// En un lugar propio: el lado y la posición en su lista.
    At(usize, usize),
    /// En pestañas con ese.
    Join(Pane),
}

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
    pub spots: Vec<Spot>,
    pub bars: Vec<(Bar, Rect)>,
    pub center: Rect,
}

impl Default for Layout {
    fn default() -> Self {
        let side = |size, slots: &[(Pane, f32, bool)]| Side { size, slots: slots.iter().map(|&(pane, share, shown)| Slot { pane, share, shown, tab: false, front: false }).collect() };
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
    /// Los lugares de la lista que ocupa el grupo de ese.
    fn group(&self, (side, i): (usize, usize)) -> std::ops::Range<usize> {
        let slots = &self.0[side].slots;
        let from = (1..=i).rev().find(|k| !slots[*k].tab).unwrap_or(0);
        from..(i + 1..slots.len()).find(|k| !slots[*k].tab).unwrap_or(slots.len())
    }
    fn mates(&mut self, p: Pane) -> &mut [Slot] {
        let (s, i) = self.find(p);
        let group = self.group((s, i));
        &mut self.0[s].slots[group]
    }
    fn share(&self, p: Pane) -> f32 {
        let (s, i) = self.find(p);
        self.0[s].slots[i].share
    }

    pub fn shown(&self, p: Pane) -> bool {
        let (s, i) = self.find(p);
        self.0[s].slots[i].shown
    }
    /// Al mostrarlo pasa adelante en su grupo.
    pub fn show(&mut self, p: Pane, on: bool) {
        let (s, i) = self.find(p);
        self.0[s].slots[i].shown = on;
        if on {
            self.bring(p);
        }
    }
    pub fn bring(&mut self, p: Pane) {
        self.mates(p).iter_mut().for_each(|s| s.front = s.pane == p);
    }

    /// Si se está viendo: no alcanza con que esté prendido, puede estar atrás en su grupo.
    pub fn in_front(&self, p: Pane, kit: bool) -> bool {
        (0..3).any(|side| self.visible(side, kit).iter().any(|g| g.0 == p))
    }

    /// Los grupos que se ven: la pestaña de adelante, todas, y cuánto ocupa.
    fn visible(&self, side: usize, kit: bool) -> Vec<(Pane, Vec<Pane>, f32)> {
        let slots = &self.0[side].slots;
        let (mut out, mut i) = (vec![], 0);
        while i < slots.len() {
            let group = self.group((side, i));
            i = group.end;
            let on: Vec<_> = slots[group].iter().filter(|s| s.shown && (kit || !s.pane.needs_kit())).collect();
            if let Some(first) = on.first() {
                let front = on.iter().find(|s| s.front).unwrap_or(first).pane;
                out.push((front, on.iter().map(|s| s.pane).collect(), first.share));
            }
        }
        out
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
        let (mut spots, mut bars) = (vec![], vec![]);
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
            let groups = self.visible(side, kit);
            let total: f32 = groups.iter().map(|g| g.2).sum();
            let flat = side == BOTTOM;
            let room = (if flat { row.width() } else { row.height() }) - GAP * (groups.len() as f32 - 1.);
            let mut at = row.min;
            for (i, (front, tabs, share)) in groups.iter().enumerate() {
                let long = share / total * room;
                let rect = Rect::from_min_size(at, if flat { vec2(long, row.height()) } else { vec2(row.width(), long) });
                spots.push(Spot { front: *front, tabs: tabs.clone(), rect });
                let next = if flat { vec2(long + GAP, 0.) } else { vec2(0., long + GAP) };
                if let Some(n) = groups.get(i + 1) {
                    let bar = if flat { Rect::from_min_size(rect.right_top(), vec2(GAP, row.height())) } else { Rect::from_min_size(rect.left_bottom(), vec2(row.width(), GAP)) };
                    bars.push((Bar::Between(*front, n.0), bar));
                }
                at += next;
            }
        }
        Placed { spots, bars, center }
    }

    /// Lleva una barra hasta donde está el puntero.
    pub fn pull(&mut self, bar: Bar, at: Pos2, area: Rect, kit: bool) {
        match bar {
            Bar::Side(s) => {
                self.0[s].size = [at.x - area.left(), area.right() - at.x, area.bottom() - at.y][s] - GAP / 2.;
                self.0[s].size = self.sizes(area, kit)[s];
            }
            Bar::Between(a, b) => {
                let placed = self.arrange(area, kit).spots;
                let rect = |p| placed.iter().find(|x| x.front == p).map(|x| x.rect);
                let (Some(ra), Some(rb)) = (rect(a), rect(b)) else { return };
                let (from, to, at, low) = if bar.flat(self) { (ra.top(), rb.bottom(), at.y, 60.) } else { (ra.left(), rb.right(), at.x, 110.) };
                let room = to - from - GAP;
                let low = f32::min(low, room / 2.);
                let part = (at - from - GAP / 2.).clamp(low, room - low) / room;
                let both = self.share(a) + self.share(b);
                self.mates(a).iter_mut().for_each(|s| s.share = both * part);
                self.mates(b).iter_mut().for_each(|s| s.share = both * (1. - part));
            }
        }
    }

    /// Dónde caería un panel soltado ahí, y qué parte marcar. En el medio de otro, en pestañas con él; cerca del borde, al lado.
    pub fn target(&self, placed: &Placed, moving: Pane, at: Pos2) -> Option<(Drop, Rect)> {
        if let Some(Spot { front, tabs, rect: r }) = placed.spots.iter().find(|s| s.rect.expand(GAP / 2.).contains(at)) {
            let (side, i) = self.find(*front);
            let part = if side == BOTTOM { (at.x - r.left()) / r.width() } else { (at.y - r.top()) / r.height() };
            if (0.3..0.7).contains(&part) {
                return (!tabs.contains(&moving)).then_some((Drop::Join(*front), *r));
            }
            let (after, group) = (part > 0.5, self.group((side, i)));
            let half = match (side == BOTTOM, after) {
                (true, false) => r.split_left_right_at_fraction(0.5).0,
                (true, true) => r.split_left_right_at_fraction(0.5).1,
                (false, false) => r.split_top_bottom_at_fraction(0.5).0,
                (false, true) => r.split_top_bottom_at_fraction(0.5).1,
            };
            // solo en su lugar no hay a dónde ir; si estaba en pestañas, se separa
            return (tabs[..] != [moving]).then_some((Drop::At(side, if after { group.end } else { group.start }), half));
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
        Some((Drop::At(side, self.0[side].slots.len()), hint))
    }

    pub fn place(&mut self, pane: Pane, to: Drop) {
        if to == Drop::Join(pane) {
            return;
        }
        let (old, at) = self.find(pane);
        let alone = self.group((old, at)).len() == 1;
        let mut slot = self.0[old].slots.remove(at);
        if let (false, Some(next)) = (slot.tab, self.0[old].slots.get_mut(at)) {
            next.tab = false; // era el primero de su grupo: ahora lo es el que sigue
        }
        let (side, i) = match to {
            Drop::Join(p) => {
                slot.share = self.share(p);
                let (side, i) = self.find(p);
                (side, self.group((side, i)).end)
            }
            Drop::At(side, i) => {
                let i = i - (old == side && at < i) as usize;
                if old != side || !alone {
                    let others: Vec<f32> = self.visible(side, true).iter().map(|g| g.2).collect();
                    slot.share = if others.is_empty() { 1. } else { others.iter().sum::<f32>() / others.len() as f32 };
                }
                (side, i)
            }
        };
        (slot.tab, slot.shown) = (matches!(to, Drop::Join(_)), true);
        self.0[side].slots.insert(i, slot);
        self.bring(pane);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { min: pos2(0., 40.), max: pos2(1400., 860.) };

    fn rect(l: &Layout, p: Pane) -> Rect {
        l.arrange(AREA, true).spots.iter().find(|x| x.front == p).unwrap().rect
    }

    #[test]
    fn panes_move_and_resize_without_overlapping() {
        let mut l = Layout::default();
        // abajo a la derecha, debajo del chat
        let chat = rect(&l, Pane::Chat);
        let (to, _) = l.target(&l.arrange(AREA, true), Pane::Mixer, chat.center_bottom() - vec2(0., 5.)).unwrap();
        l.place(Pane::Mixer, to);
        assert!(rect(&l, Pane::Mixer).top() > rect(&l, Pane::Chat).bottom() && rect(&l, Pane::Mixer).left() == chat.left());
        // a un lado que estaba vacío
        l.place(Pane::Scenes, Drop::At(LEFT, 0));
        assert_eq!(rect(&l, Pane::Scenes).left(), 0.);
        // dentro de su misma fila, al final
        l.place(Pane::Sources, Drop::At(BOTTOM, 3));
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
        for (i, a) in p.spots.iter().enumerate() {
            assert!(AREA.expand(0.1).contains_rect(a.rect) && !p.center.intersects(a.rect), "{:?}", a.front);
            assert!(p.spots[i + 1..].iter().all(|b| !a.rect.intersects(b.rect)), "{:?}", a.front);
        }
        assert!(l.sound());
        // sin las plataformas no queda el hueco
        assert!(l.arrange(AREA, false).spots.iter().all(|p| !p.front.needs_kit()));
        // un archivo roto no deja la ventana sin paneles
        l.0[BOTTOM].slots.pop();
        assert!(!l.sound());
    }

    #[test]
    fn panes_group_in_tabs() {
        use Pane::*;
        let mut l = Layout::default();
        let tabs = |l: &Layout, kit| l.arrange(AREA, kit).spots.into_iter().map(|s| (s.front, s.tabs)).collect::<Vec<_>>();
        // en el medio de otro: pestañas, con el recién llegado adelante
        let (to, _) = l.target(&l.arrange(AREA, true), Mixer, rect(&l, Scenes).center()).unwrap();
        assert_eq!(to, Drop::Join(Scenes));
        l.place(Mixer, to);
        l.place(Chat, Drop::Join(Mixer));
        assert_eq!(tabs(&l, true), [(Chat, vec![Scenes, Mixer, Chat]), (Sources, vec![Sources]), (Platforms, vec![Platforms]), (Controls, vec![Controls])]);
        l.bring(Mixer);
        assert_eq!(tabs(&l, true)[0].0, Mixer);
        // el ancho es del grupo, sin importar cuál se ve
        let edge = rect(&l, Sources).right() - 120.;
        l.pull(Bar::Between(Mixer, Sources), pos2(edge - 4., 800.), AREA, true);
        let wide = rect(&l, Mixer).width();
        l.bring(Scenes);
        assert!((rect(&l, Scenes).width() - wide).abs() < 0.1);
        // esconder el primero, o apagar las plataformas, no desarma el grupo
        l.show(Scenes, false);
        assert_eq!((&tabs(&l, true)[0].1, &tabs(&l, false)[0].1), (&vec![Mixer, Chat], &vec![Mixer]));
        l.show(Scenes, true);
        assert_eq!(tabs(&l, true)[0].0, Scenes);
        // sacar el primero: los demás siguen juntos, y no se pegan al de al lado
        let r = rect(&l, Scenes);
        assert!(l.target(&l.arrange(AREA, true), Scenes, r.center()).is_none());
        let (to, _) = l.target(&l.arrange(AREA, true), Scenes, r.right_center() - vec2(5., 0.)).unwrap();
        l.place(Scenes, to);
        assert_eq!(tabs(&l, true)[..3], [(Mixer, vec![Mixer, Chat]), (Scenes, vec![Scenes]), (Sources, vec![Sources])]);
        assert!(l.sound());
        // el orden guardado por la versión sin pestañas sigue sirviendo
        let mut old = serde_json::to_value(Layout::default()).unwrap();
        for s in old.as_array_mut().unwrap().iter_mut().flat_map(|s| s["slots"].as_array_mut().unwrap()) {
            s.as_object_mut().unwrap().retain(|k, _| k != "tab" && k != "front");
        }
        assert_eq!(serde_json::from_value::<Layout>(old).unwrap(), Layout::default());
    }
}
