//! Las cuentas de editar con el mouse en la vista previa. Todo en píxeles del lienzo.
use crate::model::*;

/// Las manijas: de qué lado está cada una (-1, 0 o 1 en cada eje).
pub const HANDLES: [(f32, f32); 8] = [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.), (0., -1.), (0., 1.), (-1., 0.), (1., 0.)];

/// El recuadro de un ítem: su contenido, o la caja de límites si tiene.
pub fn outline(it: &Item, size: (f32, f32)) -> Placed {
    let p = it.place(size);
    match it.bounds {
        Bounds::None => Placed { hw: p.hw.abs(), hh: p.hh.abs(), ..p },
        _ => Placed { hw: it.bw.max(1.) / 2., hh: it.bh.max(1.) / 2., ..p },
    }
}

/// Un punto medido desde el centro del recuadro, en el lienzo.
pub fn to_canvas(p: &Placed, x: f32, y: f32) -> [f32; 2] {
    let (s, c) = p.rot.to_radians().sin_cos();
    [p.cx + x * c - y * s, p.cy + x * s + y * c]
}

fn to_local(rot: f32, dx: f32, dy: f32) -> (f32, f32) {
    let (s, c) = rot.to_radians().sin_cos();
    (dx * c + dy * s, dy * c - dx * s)
}

fn cropped(it: &Item, (w, h): (f32, f32)) -> (f32, f32) {
    ((w - it.crop[0] - it.crop[2]).max(1.), (h - it.crop[1] - it.crop[3]).max(1.))
}

/// Cambia el tamaño del recuadro dejando quieto el lado de enfrente de la manija.
fn set_box(it: &mut Item, size: (f32, f32), old: &Placed, (hx, hy): (f32, f32), w: f32, h: f32) {
    let (cw, ch) = cropped(it, size);
    if it.bounds == Bounds::None {
        (it.sx, it.sy) = (w / cw * it.sx.signum(), h / ch * it.sy.signum());
    } else {
        (it.bw, it.bh) = (w, h);
    }
    let [cx, cy] = to_canvas(old, hx * (w / 2. - old.hw), hy * (h / 2. - old.hh));
    (it.x, it.y) = (cx - w / 2., cy - h / 2.);
}

/// Las esquinas mantienen la proporción, salvo con `free`.
pub fn resize(orig: &Item, size: (f32, f32), handle: (f32, f32), [dx, dy]: [f32; 2], free: bool) -> Item {
    let (mut it, old) = (orig.clone(), outline(orig, size));
    let (lx, ly) = to_local(it.rot, dx, dy);
    let (w0, h0) = (old.hw * 2., old.hh * 2.);
    let (mut w, mut h) = ((w0 + lx * handle.0).max(4.), (h0 + ly * handle.1).max(4.));
    if handle.0 != 0. && handle.1 != 0. && !free {
        let k = (w * w0 + h * h0) / (w0 * w0 + h0 * h0);
        (w, h) = (w0 * k, h0 * k);
    }
    set_box(&mut it, size, &old, handle, w, h);
    it
}

/// Arrastrar una manija con Alt: recorta ese lado en vez de achicar.
pub fn crop(orig: &Item, size: (f32, f32), handle: (f32, f32), [dx, dy]: [f32; 2]) -> Item {
    let (mut it, old) = (orig.clone(), outline(orig, size));
    let (lx, ly) = to_local(it.rot, dx, dy);
    let (cw, ch) = cropped(&it, size);
    let shown = it.place(size);
    for (axis, side, out, scale, full, flip) in
        [(0, handle.0, lx * handle.0, shown.hw * 2. / cw, size.0, it.sx < 0.), (1, handle.1, ly * handle.1, shown.hh * 2. / ch, size.1, it.sy < 0.)]
    {
        if side != 0. {
            let near = if (side < 0.) != flip { axis } else { axis + 2 };
            let far = (near + 2) % 4;
            it.crop[near] = (it.crop[near] - out / scale.abs()).clamp(0., (full - it.crop[far] - 1.).max(0.)).round();
        }
    }
    if it.bounds == Bounds::None {
        let (cw, ch) = cropped(&it, size);
        let (w, h) = (cw * it.sx.abs(), ch * it.sy.abs());
        set_box(&mut it, size, &old, handle, w, h);
    }
    it
}

/// Gira para que la manija de arriba apunte al mouse; se engancha cada 45 grados salvo con `free`.
pub fn rotate(orig: &Item, size: (f32, f32), [x, y]: [f32; 2], free: bool) -> Item {
    let p = outline(orig, size);
    let mut a = ((y - p.cy).atan2(x - p.cx).to_degrees() + 90.).rem_euclid(360.);
    let near = (a / 45.).round() * 45.;
    if !free && (a - near).abs() < 4. {
        a = near;
    }
    Item { rot: a.rem_euclid(360.), ..orig.clone() }
}

/// Izquierda, arriba, derecha, abajo de lo que ocupa, aunque esté girado.
pub fn extent(it: &Item, size: (f32, f32)) -> [f32; 4] {
    outline(it, size).corners().iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |[l, t, r, b], [x, y]| [l.min(*x), t.min(*y), r.max(*x), b.max(*y)])
}

/// Lo que falta correrse para alinearse con el lienzo o con otros ítems, si algo queda a menos de `reach`.
pub fn snap([l, t, r, b]: [f32; 4], canvas: (f32, f32), others: &[[f32; 4]], reach: f32) -> [f32; 2] {
    let best = |mine: [f32; 3], targets: Vec<f32>| {
        let gaps = mine.iter().flat_map(|m| targets.iter().map(move |t| t - m));
        gaps.min_by(|a, b| a.abs().total_cmp(&b.abs())).filter(|g| g.abs() <= reach).unwrap_or(0.)
    };
    let lines = |size: f32, i: usize| [0., size / 2., size].into_iter().chain(others.iter().flat_map(|o| [o[i], o[i + 2]])).collect();
    [best([l, (l + r) / 2., r], lines(canvas.0, 0)), best([t, (t + b) / 2., b], lines(canvas.1, 1))]
}

/// Lo agranda o achica para que entre justo en el lienzo, centrado.
pub fn fit(it: &mut Item, size: (f32, f32), canvas: (f32, f32), stretch: bool) {
    let (cw, ch) = cropped(it, size);
    let (kx, ky) = (canvas.0 / cw, canvas.1 / ch);
    let k = kx.min(ky);
    (it.sx, it.sy) = if stretch { (kx * it.sx.signum(), ky * it.sy.signum()) } else { (k * it.sx.signum(), k * it.sy.signum()) };
    (it.rot, it.bounds) = (0., Bounds::None);
    center(it, size, canvas);
}

/// OBS ubica y gira una fuente desde un punto suyo (una esquina, el centro); acá es la esquina de arriba y el giro es desde el centro.
pub fn unanchor(it: &mut Item, size: (f32, f32)) {
    let Some([ax, ay]) = it.anchor.take() else { return };
    let (w, h) = match it.bounds {
        Bounds::None => {
            let (w, h) = cropped(it, size);
            (w * it.sx, h * it.sy) // con signo: espejada, crece para el otro lado
        }
        _ => (it.bw, it.bh),
    };
    let (dx, dy) = ((0.5 - ax) * w, (0.5 - ay) * h);
    let (s, c) = it.rot.to_radians().sin_cos();
    let (cx, cy) = (it.x + dx * c - dy * s, it.y + dx * s + dy * c);
    (it.x, it.y) = (cx - w.abs() / 2., cy - h.abs() / 2.);
}

pub fn center(it: &mut Item, size: (f32, f32), canvas: (f32, f32)) {
    let p = outline(it, size);
    (it.x, it.y) = (canvas.0 / 2. - p.hw, canvas.1 / 2. - p.hh);
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIZE: (f32, f32) = (200., 100.);

    fn close(a: [f32; 2], b: [f32; 2]) {
        assert!((a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01, "{a:?} {b:?}");
    }

    #[test]
    fn the_opposite_corner_stays_put() {
        for rot in [0., 30., 90., 200.] {
            for bounds in [Bounds::None, Bounds::Inner] {
                let it = Item { x: 50., y: 40., rot, bounds, bw: 120., bh: 90., sx: -1.5, ..Default::default() };
                for (hx, hy) in HANDLES {
                    let before = outline(&it, SIZE);
                    for after in [resize(&it, SIZE, (hx, hy), [13., 21.], true), resize(&it, SIZE, (hx, hy), [13., 21.], false)] {
                        let after = outline(&after, SIZE);
                        close(to_canvas(&before, -hx * before.hw, -hy * before.hh), to_canvas(&after, -hx * after.hw, -hy * after.hh));
                    }
                }
            }
        }
        // sin girar, la esquina libre sigue al mouse
        let it = resize(&Item::default(), SIZE, (1., 1.), [100., 100.], true);
        assert_eq!((it.x, it.y, it.sx, it.sy), (0., 0., 1.5, 2.));
        let it = resize(&Item::default(), SIZE, (1., 1.), [200., 100.], false);
        assert_eq!((it.sx, it.sy), (2., 2.));
    }

    #[test]
    fn cropping_follows_the_side() {
        let it = crop(&Item { sx: 2., sy: 2., ..Default::default() }, SIZE, (-1., 0.), [40., 0.]);
        assert_eq!((it.crop, it.x), ([20., 0., 0., 0.], 40.));
        // espejado, el borde izquierdo en pantalla es el derecho de la fuente
        let it = crop(&Item { sx: -1., ..Default::default() }, SIZE, (-1., 0.), [40., 0.]);
        assert_eq!((it.crop, it.x), ([0., 0., 40., 0.], 40.));
    }

    #[test]
    fn snaps_fits_and_rotates() {
        assert_eq!(snap([6., 300., 106., 400.], (1920., 1080.), &[], 10.), [-6., 0.]);
        assert_eq!(snap([300., 300., 400., 400.], (1920., 1080.), &[[405., 0., 500., 296.]], 10.), [5., -4.]);
        let mut it = Item::default();
        fit(&mut it, SIZE, (1920., 1080.), false);
        assert_eq!(extent(&it, SIZE).map(f32::round), [0., 60., 1920., 1020.]);
        assert_eq!(rotate(&Item::default(), SIZE, [500., 51.], false).rot, 90.);
    }
}
