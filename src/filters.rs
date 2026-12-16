//! Filtros de video. Cada uno toma una textura y devuelve otra.
use crate::gpu::{FULL, Gpu, RGBA, Srv, Tex, region};
use crate::model::*;
use std::collections::VecDeque;
use windows::core::Result;

/// Lo que cada filtro guarda entre cuadros.
#[derive(Default)]
pub struct FxState {
    target: Option<Tex>,
    /// El desenfoque a medio hacer.
    half: Option<Tex>,
    offset: [f32; 2],
    ring: VecDeque<Tex>,
    lut: Option<(String, Option<(u32, Srv)>)>,
    mask: Option<(String, Option<Tex>)>,
}

fn rgb(c: [u8; 3]) -> [f32; 4] {
    [c[0] as f32 / 255., c[1] as f32 / 255., c[2] as f32 / 255., 1.]
}

fn key(k: KeyColor, custom: [u8; 3]) -> [f32; 4] {
    rgb(match k {
        KeyColor::Green => [0, 255, 0],
        KeyColor::Blue => [0, 0, 255],
        KeyColor::Magenta => [255, 0, 255],
        KeyColor::Red => [255, 0, 0],
        KeyColor::Custom => custom,
    })
}

/// Cuánto tienen que medir los retardos para no llenar la memoria de la placa.
pub const MAX_DELAY_MS: u32 = 500;

impl FxState {
    fn target(&mut self, gpu: &Gpu, w: u32, h: u32) -> Result<Tex> {
        if self.target.as_ref().is_none_or(|t| (t.w, t.h) != (w.max(1), h.max(1))) {
            self.target = Some(gpu.texture(w, h, RGBA, None)?);
        }
        Ok(self.target.clone().unwrap())
    }

    pub fn apply(&mut self, gpu: &Gpu, fx: &VideoFx, src: &Tex, dt: f32, fps: u32) -> Result<Tex> {
        let one = [Some(src.srv.clone())];
        let full = |st: &mut Self, ps: &str, inputs: &[Option<Srv>], p: &[[f32; 4]]| -> Result<Tex> {
            let t = st.target(gpu, src.w, src.h)?;
            gpu.draw(&t, ps, inputs, p, &FULL, None);
            Ok(t)
        };
        match fx {
            VideoFx::ColorCorrection { gamma, contrast, brightness, saturation, hue, opacity, mul, add } => full(
                self, "ps_color", &one,
                &[[*gamma, *contrast, *brightness, *opacity], [*saturation, *hue, 0., 0.], rgb(*mul), rgb(*add)],
            ),
            VideoFx::Lut { path, amount } => {
                if self.lut.as_ref().is_none_or(|l| l.0 != *path) {
                    let cube = load_lut(path).and_then(|(n, c)| gpu.cube(n, &c).ok().map(|s| (n, s)));
                    self.lut = Some((path.clone(), cube));
                }
                let Some((_, Some((n, cube)))) = self.lut.clone() else { return Ok(src.clone()) };
                full(self, "ps_lut", &[one[0].clone(), None, None, Some(cube)], &[[*amount, n as f32, 0., 0.]])
            }
            VideoFx::Mask { kind, path, color, opacity, stretch } => {
                if self.mask.as_ref().is_none_or(|m| m.0 != *path) {
                    self.mask = Some((path.clone(), load_image(gpu, path).ok()));
                }
                let Some((_, Some(m))) = self.mask.clone() else { return Ok(src.clone()) };
                let (mut sx, mut sy) = (1., 1.);
                if !stretch {
                    // entera adentro de la fuente, sin deformarla
                    let k = (src.w as f32 / m.w as f32).min(src.h as f32 / m.h as f32);
                    (sx, sy) = (src.w as f32 / (m.w as f32 * k), src.h as f32 / (m.h as f32 * k));
                }
                full(self, "ps_mask", &[one[0].clone(), Some(m.srv)], &[[*kind as u32 as f32, *opacity, sx, sy], rgb(*color)])
            }
            VideoFx::Crop { relative, l, t, r, b } => {
                let (sw, sh) = (src.w as i32, src.h as i32);
                let (w, h) = if *relative { (sw - l - r, sh - t - b) } else { (*r, *b) };
                let (w, h) = (w.clamp(1, 16384), h.clamp(1, 16384));
                let out = self.target(gpu, w as u32, h as u32)?;
                let uv = [*l as f32 / sw as f32, *t as f32 / sh as f32, (l + w) as f32 / sw as f32, (t + h) as f32 / sh as f32];
                gpu.draw(&out, "ps_border", &one, &[], &region(uv), None);
                Ok(out)
            }
            VideoFx::Scroll { x, y, looped, w, h } => {
                let (w, h) = (if *w > 0 { *w } else { src.w }, if *h > 0 { *h } else { src.h });
                let size = [src.w as f32, src.h as f32];
                for (o, (v, s)) in self.offset.iter_mut().zip([*x, *y].iter().zip(size)) {
                    *o += v * dt / s;
                    *o = if *looped { o.rem_euclid(1.) } else { o.clamp(-1., 1.) };
                }
                let [ox, oy] = self.offset;
                let out = self.target(gpu, w, h)?;
                let uv = [ox, oy, ox + w as f32 / size[0], oy + h as f32 / size[1]];
                gpu.draw(&out, if *looped { "ps_wrap" } else { "ps_border" }, &one, &[], &region(uv), None);
                Ok(out)
            }
            VideoFx::ChromaKey { key: k, color, similarity, smoothness, spill, opacity, contrast, brightness, gamma } => full(
                self, "ps_chroma", &one,
                &[[similarity / 1000., smoothness / 1000., spill / 1000., *opacity], [*contrast, *brightness, *gamma, 0.], key(*k, *color)],
            ),
            VideoFx::ColorKey { key: k, color, similarity, smoothness, opacity, contrast, brightness, gamma } => full(
                self, "ps_colorkey", &one,
                &[[similarity / 1000., smoothness / 1000., 0., *opacity], [*contrast, *brightness, *gamma, 0.], key(*k, *color)],
            ),
            VideoFx::LumaKey { max, max_smooth, min, min_smooth } => full(self, "ps_lumakey", &one, &[[*min, *min_smooth, *max, *max_smooth]]),
            VideoFx::Sharpen { amount } => full(self, "ps_sharpen", &one, &[[*amount, 0., 0., 0.]]),
            VideoFx::Blur(b) => {
                let step = |x, y| [[x, y, b.radius, 0.], [b.shape as u32 as f32, b.size / 100., b.soft / 100., b.invert as u32 as f32], [b.x / 100., b.y / 100., 0., 0.]];
                // primero a lo ancho y después a lo alto: se ve igual que en las dos a la vez y cuesta mucho menos
                let half = match self.half.take().filter(|t| (t.w, t.h) == (src.w, src.h)) {
                    Some(t) => t,
                    None => gpu.texture(src.w, src.h, RGBA, None)?,
                };
                gpu.draw(&half, "ps_blur", &one, &step(1. / src.w as f32, 0.), &FULL, None);
                let out = full(self, "ps_blur", &[Some(half.srv.clone())], &step(0., 1. / src.h as f32));
                self.half = Some(half);
                out
            }
            VideoFx::Scale { w, h, scaling, undistort } => {
                let out = self.target(gpu, *w, *h)?;
                let ratio = (out.w as f32 / out.h as f32) / (src.w as f32 / src.h as f32);
                gpu.draw(&out, "ps_scale", &one, &[[*scaling as u32 as f32, if *undistort { ratio } else { 0. }, 0., 0.]], &FULL, None);
                Ok(out)
            }
            VideoFx::RenderDelay { ms } | VideoFx::VideoDelay { ms } => {
                let frames = ((*ms).min(MAX_DELAY_MS) * fps / 1000) as usize;
                if self.ring.front().is_some_and(|t| (t.w, t.h) != (src.w, src.h)) {
                    self.ring.clear();
                }
                // se reusa la textura más vieja en vez de pedir una por cuadro
                let mut spare = None;
                while self.ring.len() > frames {
                    spare = self.ring.pop_front();
                }
                let t = if let Some(t) = spare { t } else { gpu.texture(src.w, src.h, RGBA, None)? };
                gpu.draw(&t, "ps_copy", &one, &[], &FULL, None);
                self.ring.push_back(t);
                Ok(self.ring.front().unwrap().clone())
            }
            // lo hace el motor al capturar: acá la imagen ya es SDR
            VideoFx::HdrTonemap { .. } => Ok(src.clone()),
        }
    }
}

pub fn load_image(gpu: &Gpu, path: &str) -> std::result::Result<Tex, String> {
    let mut img = image::open(path).map_err(|e| format!("{path}: {e}"))?.into_rgba8();
    for p in img.pixels_mut() {
        let a = p.0[3] as u32;
        p.0[..3].iter_mut().for_each(|c| *c = (*c as u32 * a / 255) as u8);
    }
    gpu.texture(img.width(), img.height(), RGBA, Some((&img, img.width() * 4))).map_err(|e| e.to_string())
}

/// Lee un LUT: un .cube, o una imagen como las de OBS (un cubo de 64 en 512×512, u otro cubo en una tira o cuadrado).
pub fn load_lut(path: &str) -> Option<(u32, Vec<[f32; 4]>)> {
    if path.to_lowercase().ends_with(".cube") {
        return parse_cube(&std::fs::read_to_string(path).ok()?);
    }
    let img = image::open(path).ok()?.into_rgba32f();
    let n = ((img.width() * img.height()) as f64).cbrt().round() as u32;
    if n < 2 || n * n * n != img.width() * img.height() || !img.width().is_multiple_of(n) {
        return None;
    }
    let cols = img.width() / n;
    let mut out = Vec::with_capacity((n * n * n) as usize);
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                out.push(img.get_pixel(b % cols * n + r, b / cols * n + g).0);
            }
        }
    }
    Some((n, out))
}

fn parse_cube(text: &str) -> Option<(u32, Vec<[f32; 4]>)> {
    let (mut n, mut out) = (0, vec![]);
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("LUT_3D_SIZE") {
            n = v.trim().parse().ok().filter(|n| (2..=256).contains(n))?;
        } else if line.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
            let v: Vec<f32> = line.split_whitespace().filter_map(|v| v.parse().ok()).collect();
            out.push([*v.first()?, *v.get(1)?, *v.get(2)?, 1.]);
        }
    }
    (n > 0 && out.len() == (n * n * n) as usize).then_some((n, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const GRAY: [u8; 4] = [128, 128, 128, 255];
    const RED: [u8; 4] = [200, 0, 0, 255];

    /// Aplica un filtro a cuatro franjas verticales de color y devuelve el color del medio de cada una.
    fn run(fx: VideoFx) -> Vec<[u8; 4]> {
        let gpu = Gpu::new().unwrap();
        let bars = [GREEN, GRAY, RED, [0, 0, 0, 0]];
        let px: Vec<u8> = (0..64 * 16).flat_map(|i| bars[i % 64 / 16]).collect();
        let src = gpu.texture(64, 16, RGBA, Some((&px, 256))).unwrap();
        let out = FxState::default().apply(&gpu, &fx, &src, 0.01, 60).unwrap();
        let data = gpu.download(&out).unwrap();
        let at = |x: u32| data[((out.h / 2 * out.w + x) * 4) as usize..][..4].try_into().unwrap();
        (0..4).map(|b| at(out.w * (2 * b + 1) / 8)).collect()
    }
    fn near(a: [u8; 4], b: [u8; 4]) {
        assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 4), "{a:?}, esperaba {b:?}");
    }

    #[test]
    fn defaults_keep_the_picture() {
        for fx in VideoFx::all() {
            if matches!(fx, VideoFx::ChromaKey { .. } | VideoFx::ColorKey { .. } | VideoFx::Scroll { .. } | VideoFx::Blur(_)) {
                continue;
            }
            let out = run(fx.clone());
            for (got, want) in out.iter().zip([GREEN, GRAY, RED, [0; 4]]) {
                assert!(got.iter().zip(want).all(|(x, y)| x.abs_diff(y) <= 4), "{}: {got:?}, esperaba {want:?}", fx.label());
            }
        }
    }

    #[test]
    fn keys_remove_their_color() {
        let chroma = run(VideoFx::all().into_iter().find(|f| matches!(f, VideoFx::ChromaKey { .. })).unwrap());
        assert_eq!(chroma[0], [0; 4]);
        near(chroma[2], RED);
        let color = run(VideoFx::all().into_iter().find(|f| matches!(f, VideoFx::ColorKey { .. })).unwrap());
        assert_eq!(color[0], [0; 4]);
        near(color[1], GRAY);
        near(color[2], RED);
        let luma = run(VideoFx::LumaKey { max: 1., max_smooth: 0., min: 0.3, min_smooth: 0. });
        assert_eq!(luma[2], [0; 4]);
        near(luma[1], GRAY);
    }

    #[test]
    fn blurs_without_losing_light() {
        for (got, want) in run(VideoFx::Blur(Blur { radius: 0., ..Default::default() })).into_iter().zip([GREEN, GRAY, RED, [0; 4]]) {
            near(got, want);
        }
        let soft = run(VideoFx::Blur(Blur { radius: 30., ..Default::default() }));
        assert!(soft[1][1] > soft[1][2] + 10, "el gris no tomó nada del verde: {:?}", soft[1]);
        assert!(soft[3][3] > 10 && soft[3][3] < 245, "el borde no se suavizó: {:?}", soft[3]);
        assert!(soft[0][3] >= 250, "el borde de la imagen quedó transparente: {:?}", soft[0]);
    }

    #[test]
    fn blur_shapes_choose_where() {
        let with = |shape, invert| run(VideoFx::Blur(Blur { radius: 30., shape, invert, size: 60., soft: 0., ..Default::default() }));
        for shape in [BlurShape::Oval, BlurShape::Rect, BlurShape::Columns] {
            let out = with(shape, false);
            near(out[1], GRAY); // adentro
            assert!(out[3][3] > 10, "{shape:?} no desenfocó afuera: {:?}", out[3]);
            let out = with(shape, true);
            near(out[3], [0; 4]);
            assert!(out[1][1] > out[1][2] + 10, "{shape:?} al revés no desenfocó adentro: {:?}", out[1]);
        }
        assert!(with(BlurShape::Circle, false)[3][3] > 10);
        near(with(BlurShape::Rows, false)[3], [0; 4]);
        // los que se guardaron antes de tener forma
        assert_eq!(serde_json::from_str::<VideoFx>(r#"{"Blur":{"radius":20.0}}"#).unwrap(), VideoFx::Blur(Blur { radius: 20., ..Default::default() }));
    }

    #[test]
    fn corrects_color() {
        let cc = |saturation, hue, opacity, add| VideoFx::ColorCorrection {
            gamma: 0., contrast: 0., brightness: 0., saturation, hue, opacity, mul: [255; 3], add,
        };
        near(run(cc(-1., 0., 1., [0; 3]))[2], [43, 43, 43, 255]);
        near(run(cc(0., 120., 1., [0; 3]))[2], [0, 200, 0, 255]);
        near(run(cc(0., 0., 0.5, [0; 3]))[1], [64, 64, 64, 128]);
        near(run(cc(0., 0., 1., [0, 0, 50]))[1], [128, 128, 178, 255]);
    }

    #[test]
    fn crops_scrolls_and_scales() {
        near(run(VideoFx::Crop { relative: true, l: 32, t: 0, r: 16, b: 0 })[1], RED);
        near(run(VideoFx::Crop { relative: true, l: -64, t: 0, r: 0, b: 0 })[0], [0; 4]); // acolchado transparente
        let moved = run(VideoFx::Scroll { x: 1600., y: 0., looped: true, w: 0, h: 0 }); // 16 px en 10 ms
        near(moved[0], GRAY);
        near(moved[3], GREEN);
        for s in Scaling::ALL {
            let out = run(VideoFx::Scale { w: 32, h: 8, scaling: *s, undistort: false });
            near(out[1], GRAY);
        }
    }

    #[test]
    fn reads_cubes_and_applies_luts() {
        let (n, c) = parse_cube("TITLE \"x\"\nLUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n").unwrap();
        assert_eq!((n, c[1]), (2, [0., 1., 1., 1.]));
        let dir = std::env::temp_dir().join("rust-obs-prueba.cube");
        std::fs::write(&dir, "LUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n").unwrap();
        let out = run(VideoFx::Lut { path: dir.to_string_lossy().into(), amount: 1. }); // negativo
        near(out[0], [255, 0, 255, 255]);
        near(out[2], [55, 255, 255, 255]);
    }

    #[test]
    fn masks_with_an_image() {
        let p = std::env::temp_dir().join("rust-obs-mascara.png");
        image::RgbaImage::from_fn(64, 16, |x, _| image::Rgba(if x < 32 { [255; 4] } else { [0, 0, 0, 255] })).save(&p).unwrap();
        let out = run(VideoFx::Mask { kind: MaskType::AlphaColor, path: p.to_string_lossy().into(), color: [255; 3], opacity: 1., stretch: true });
        near(out[1], GRAY);
        assert_eq!(out[2], [0; 4]);
    }

    #[test]
    fn delays_by_whole_frames() {
        let gpu = Gpu::new().unwrap();
        let (mut st, fx) = (FxState::default(), VideoFx::RenderDelay { ms: 50 }); // 3 cuadros a 60
        let mut seen = vec![];
        for i in 1..=8u8 {
            let src = gpu.texture(4, 4, RGBA, Some((&[i * 10; 64], 16))).unwrap();
            let out = st.apply(&gpu, &fx, &src, 0.016, 60).unwrap();
            seen.push(gpu.download(&out).unwrap()[0] / 10);
        }
        assert_eq!(seen[4..], [2, 3, 4, 5]);
    }
}
