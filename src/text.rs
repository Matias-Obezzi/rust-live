//! Textos con DirectWrite: todas las letras de Windows, emojis a color y contorno.
use crate::gpu::{BGRA, Gpu, Tex};
use crate::model::{Align, TextCfg};
use crate::win::wide;
use std::cell::OnceCell;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::core::{Interface, PCWSTR, Result, w};
use windows_numerics::Vector2;

fn color([r, g, b, a]: [u8; 4]) -> D2D1_COLOR_F {
    let f = |v| v as f32 / 255.;
    D2D1_COLOR_F { r: f(r), g: f(g), b: f(b), a: f(a) }
}

#[derive(Default)]
pub struct Painter(OnceCell<(ID2D1Factory, IDWriteFactory)>);

impl Painter {
    pub fn draw(&self, gpu: &Gpu, t: &TextCfg, text: &str) -> Result<Tex> {
        if self.0.get().is_none() {
            let _ = unsafe { self.0.set((D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?, DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?)) };
        }
        let (d2d, dw) = self.0.get().unwrap();
        unsafe {
            let (font, chars) = (wide(&t.font), text.encode_utf16().collect::<Vec<_>>());
            let weight = if t.bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
            let style = if t.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL };
            let format = dw.CreateTextFormat(PCWSTR(font.as_ptr()), None, weight, style, DWRITE_FONT_STRETCH_NORMAL, t.size.clamp(4., 1000.), w!("es"))?;
            format.SetTextAlignment(match t.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            let layout = dw.CreateTextLayout(&chars, &format, if t.wrap > 0. { t.wrap } else { 16000. }, 16000.)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let width = if t.wrap > 0. { t.wrap } else { m.widthIncludingTrailingWhitespace.ceil() };
            layout.SetMaxWidth(width)?;
            let pad = t.outline.ceil() + 4.; // las itálicas y los contornos se salen de su caja
            let tex = gpu.texture((width + pad * 2.) as u32, (m.height.ceil() + pad * 2.) as u32, BGRA, None)?;

            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: BGRA, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.,
                dpiY: 96.,
                ..Default::default()
            };
            let rt = d2d.CreateDxgiSurfaceRenderTarget(&tex.tex.cast::<IDXGISurface>()?, &props)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.BeginDraw();
            rt.Clear(Some(&color(t.background)));
            let opts = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
            if t.outline > 0. {
                // el contorno es el texto repetido en círculo alrededor
                let b = rt.CreateSolidColorBrush(&color(t.outline_color), None)?;
                for i in 0..24 {
                    let (s, c) = (i as f32 * std::f32::consts::TAU / 24.).sin_cos();
                    rt.DrawTextLayout(Vector2 { X: pad + c * t.outline, Y: pad + s * t.outline }, &layout, &b, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
            }
            let b = rt.CreateSolidColorBrush(&color(t.color), None)?;
            rt.DrawTextLayout(Vector2 { X: pad, Y: pad }, &layout, &b, opts);
            rt.EndDraw(None, None)?;
            Ok(tex)
        }
    }
}

/// Las familias de letra instaladas.
pub fn fonts() -> Vec<String> {
    let list = || -> Result<Vec<String>> {
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut c = None;
            dw.GetSystemFontCollection(&mut c, false)?;
            let c = c.unwrap();
            let mut out: Vec<String> = (0..c.GetFontFamilyCount())
                .filter_map(|i| {
                    let (names, mut buf) = (c.GetFontFamily(i).ok()?.GetFamilyNames().ok()?, [0u16; 128]);
                    names.GetString(0, &mut buf).ok()?;
                    Some(String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0)?]))
                })
                .collect();
            out.sort();
            Ok(out)
        }
    };
    list().unwrap_or_default()
}
