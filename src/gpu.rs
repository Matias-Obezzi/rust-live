//! Direct3D 11: texturas, sombreadores y una sola forma de dibujar (un rectángulo con un sombreador).
use crate::model::Blend;
use std::collections::HashMap;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR, Result};

pub const RGBA: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
pub const BGRA: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
pub const HDR: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

const SHADERS: &str = include_str!("shaders.hlsl");
const PIXEL: &[&str] = &[
    "ps_copy", "ps_opaque", "ps_border", "ps_solid", "ps_wrap", "ps_scale", "ps_nv12", "ps_yuyv", "ps_premul", "ps_y", "ps_uv", "ps_color", "ps_lut", "ps_mask", "ps_chroma",
    "ps_colorkey", "ps_lumakey", "ps_sharpen", "ps_blur", "ps_tonemap", "ps_fade", "ps_swipe", "ps_slide", "ps_fadecolor", "ps_wipe", "ps_stinger",
];

pub type Srv = ID3D11ShaderResourceView;

#[derive(Clone)]
pub struct Tex {
    pub tex: ID3D11Texture2D,
    pub srv: Srv,
    pub rtv: Option<ID3D11RenderTargetView>,
    pub w: u32,
    pub h: u32,
}

impl Tex {
    pub fn size(&self) -> (f32, f32) {
        (self.w as f32, self.h as f32)
    }
}

/// Un cuadro para el codificador de la placa: sus dos planos, en una sola textura.
pub struct Nv12 {
    pub tex: ID3D11Texture2D,
    pub planes: [ID3D11RenderTargetView; 2],
    pub w: u32,
    pub h: u32,
}

pub struct Gpu {
    pub dev: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: HashMap<&'static str, ID3D11PixelShader>,
    cb: ID3D11Buffer,
    samplers: [Option<ID3D11SamplerState>; 3],
    raster: ID3D11RasterizerState,
    blends: Vec<(Blend, ID3D11BlendState)>,
}

/// Todo el destino, con la textura entera.
pub const FULL: [[f32; 4]; 4] = [[-1., 1., 0., 0.], [1., 1., 1., 0.], [-1., -1., 0., 1.], [1., -1., 1., 1.]];

/// Todo el destino, mostrando solo una parte de la textura (o de más, si se pasa de 0 a 1).
pub fn region([l, t, r, b]: [f32; 4]) -> [[f32; 4]; 4] {
    [[-1., 1., l, t], [1., 1., r, t], [-1., -1., l, b], [1., -1., r, b]]
}

impl Gpu {
    pub fn new() -> Result<Gpu> {
        let (mut dev, mut ctx) = (None, None);
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        unsafe {
            D3D11CreateDevice(
                None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, Some(&levels), D3D11_SDK_VERSION, Some(&mut dev),
                None, Some(&mut ctx),
            )?;
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            // la captura de Windows usa el mismo dispositivo desde otros hilos
            let _ = ctx.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);

            let mut vs = None;
            dev.CreateVertexShader(&compile("vs", "vs_5_0")?, None, Some(&mut vs))?;
            let mut ps = HashMap::new();
            for name in PIXEL {
                let mut p = None;
                dev.CreatePixelShader(&compile(name, "ps_5_0")?, None, Some(&mut p))?;
                ps.insert(*name, p.unwrap());
            }
            let mut cb = None;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: 128,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            dev.CreateBuffer(&desc, None, Some(&mut cb))?;
            let sampler = |filter, mode| {
                let d = D3D11_SAMPLER_DESC { Filter: filter, AddressU: mode, AddressV: mode, AddressW: mode, MaxLOD: f32::MAX, ..Default::default() };
                let mut s = None;
                dev.CreateSamplerState(&d, Some(&mut s)).map(|_| s)
            };
            let samplers = [
                sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_TEXTURE_ADDRESS_CLAMP)?,
                sampler(D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_TEXTURE_ADDRESS_CLAMP)?,
                sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_TEXTURE_ADDRESS_WRAP)?,
            ];
            let mut raster = None;
            let d = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() };
            dev.CreateRasterizerState(&d, Some(&mut raster))?;
            let blends = Blend::ALL.iter().map(|b| Ok((*b, blend_state(&dev, *b)?))).collect::<Result<_>>()?;
            Ok(Gpu { dev, ctx, vs: vs.unwrap(), ps, cb: cb.unwrap(), samplers, raster: raster.unwrap(), blends })
        }
    }

    pub fn texture(&self, w: u32, h: u32, format: DXGI_FORMAT, pixels: Option<(&[u8], u32)>) -> Result<Tex> {
        self.create(w, h, format, pixels, D3D11_RESOURCE_MISC_FLAG(0))
    }

    /// Textura que también puede leer el dispositivo de la interfaz, con su handle.
    pub fn shared(&self, w: u32, h: u32) -> Result<(Tex, isize)> {
        let t = self.create(w, h, BGRA, None, D3D11_RESOURCE_MISC_SHARED)?;
        let handle = unsafe { t.tex.cast::<IDXGIResource>()?.GetSharedHandle()? };
        Ok((t, handle.0 as isize))
    }

    pub fn open_shared(&self, handle: isize) -> Result<Srv> {
        unsafe {
            let mut t: Option<ID3D11Texture2D> = None;
            self.dev.OpenSharedResource(HANDLE(handle as _), &mut t)?;
            self.srv(&t.unwrap())
        }
    }

    fn create(&self, w: u32, h: u32, format: DXGI_FORMAT, pixels: Option<(&[u8], u32)>, misc: D3D11_RESOURCE_MISC_FLAG) -> Result<Tex> {
        let (w, h) = (w.clamp(1, 16384), h.clamp(1, 16384));
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: misc.0 as u32,
        };
        let init = pixels.map(|(p, pitch)| {
            assert!(p.len() >= (pitch * h) as usize);
            D3D11_SUBRESOURCE_DATA { pSysMem: p.as_ptr().cast(), SysMemPitch: pitch, SysMemSlicePitch: 0 }
        });
        unsafe {
            let (mut tex, mut rtv) = (None, None);
            self.dev.CreateTexture2D(&desc, init.as_ref().map(|i| i as *const _), Some(&mut tex))?;
            let tex = tex.unwrap();
            self.dev.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            Ok(Tex { srv: self.srv(&tex)?, tex, rtv, w, h })
        }
    }

    pub fn nv12(&self, w: u32, h: u32) -> Result<Nv12> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        unsafe {
            let mut tex = None;
            self.dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            let plane = |format| {
                let d = D3D11_RENDER_TARGET_VIEW_DESC { Format: format, ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
                let mut v = None;
                self.dev.CreateRenderTargetView(&tex, Some(&d), Some(&mut v)).map(|_| v.unwrap())
            };
            Ok(Nv12 { planes: [plane(DXGI_FORMAT_R8_UNORM)?, plane(DXGI_FORMAT_R8G8_UNORM)?], tex, w, h })
        }
    }

    pub fn nvidia(&self) -> bool {
        let desc = self.dev.cast::<IDXGIDevice>().and_then(|d| unsafe { d.GetAdapter()?.GetDesc() });
        desc.is_ok_and(|d| d.VendorId == 0x10DE)
    }

    pub fn srv(&self, tex: &ID3D11Texture2D) -> Result<Srv> {
        let mut srv = None;
        unsafe { self.dev.CreateShaderResourceView(tex, None, Some(&mut srv))? };
        Ok(srv.unwrap())
    }

    /// Cubo de color de un LUT, RGB en coma flotante.
    pub fn cube(&self, n: u32, rgba: &[[f32; 4]]) -> Result<Srv> {
        assert!(rgba.len() >= (n * n * n) as usize);
        let desc = D3D11_TEXTURE3D_DESC {
            Width: n,
            Height: n,
            Depth: n,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: rgba.as_ptr().cast(), SysMemPitch: n * 16, SysMemSlicePitch: n * n * 16 };
        unsafe {
            let (mut t, mut srv) = (None, None);
            self.dev.CreateTexture3D(&desc, Some(&init), Some(&mut t))?;
            self.dev.CreateShaderResourceView(&t.unwrap(), None, Some(&mut srv))?;
            Ok(srv.unwrap())
        }
    }

    pub fn upload(&self, t: &Tex, pixels: &[u8], pitch: u32) {
        assert!(pixels.len() >= (pitch * t.h) as usize);
        unsafe { self.ctx.UpdateSubresource(&t.tex, 0, None, pixels.as_ptr().cast(), pitch, 0) };
    }

    pub fn clear(&self, t: &Tex, c: [f32; 4]) {
        unsafe { self.ctx.ClearRenderTargetView(t.rtv.as_ref().unwrap(), &c) };
    }

    /// Dibuja un rectángulo sobre `dst`. Las entradas vacías son ranuras que el sombreador no usa.
    pub fn draw(&self, dst: &Tex, ps: &str, inputs: &[Option<Srv>], params: &[[f32; 4]], quad: &[[f32; 4]; 4], blend: Option<Blend>) {
        self.draw_to(dst.rtv.as_ref().unwrap(), [0., 0., dst.w as f32, dst.h as f32], ps, inputs, params, quad, blend);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_to(
        &self, rtv: &ID3D11RenderTargetView, [x, y, w, h]: [f32; 4], ps: &str, inputs: &[Option<Srv>], params: &[[f32; 4]], quad: &[[f32; 4]; 4],
        blend: Option<Blend>,
    ) {
        let mut cb = [[0f32; 4]; 8];
        cb[..4].copy_from_slice(quad);
        cb[4..4 + params.len()].copy_from_slice(params);
        let mut srvs: [Option<Srv>; 4] = Default::default();
        srvs[..inputs.len()].clone_from_slice(inputs);
        let state = blend.map(|b| &self.blends.iter().find(|(k, _)| *k == b).unwrap().1);
        unsafe {
            let c = &self.ctx;
            c.UpdateSubresource(&self.cb, 0, None, cb.as_ptr().cast(), 0, 0);
            c.PSSetShaderResources(0, Some(&[None, None, None, None])); // por si el destino estaba puesto como entrada
            c.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            c.OMSetBlendState(state, None, u32::MAX);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: 0., MaxDepth: 1. }]));
            c.RSSetState(&self.raster);
            c.IASetInputLayout(None);
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            c.VSSetShader(&self.vs, None);
            c.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            c.PSSetShader(&self.ps[ps], None);
            c.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            c.PSSetSamplers(0, Some(&self.samplers));
            c.PSSetShaderResources(0, Some(&srvs));
            c.Draw(4, 0);
            c.PSSetShaderResources(0, Some(&[None, None, None, None]));
            c.OMSetRenderTargets(None, None);
        }
    }

    /// Textura para leer desde el procesador.
    pub fn staging(&self, w: u32, h: u32, format: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut t = None;
        unsafe { self.dev.CreateTexture2D(&desc, None, Some(&mut t))? };
        Ok(t.unwrap())
    }

    /// Agrega a `out` las filas de una textura de lectura. Espera a que la placa termine de copiarla.
    pub fn read(&self, t: &ID3D11Texture2D, row: usize, rows: usize, out: &mut Vec<u8>) -> Result<()> {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(t, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            for y in 0..rows {
                out.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), row));
            }
            self.ctx.Unmap(t, 0);
        }
        Ok(())
    }

    /// Una textura RGBA o BGRA entera en memoria, tal cual su formato. Para capturas de pantalla y pruebas.
    pub fn download(&self, t: &Tex) -> Result<Vec<u8>> {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { t.tex.GetDesc(&mut d) };
        let s = self.staging(t.w, t.h, d.Format)?;
        unsafe { self.ctx.CopyResource(&s, &t.tex) };
        let mut out = vec![];
        self.read(&s, t.w as usize * 4, t.h as usize, &mut out)?;
        Ok(out)
    }
}

fn compile(entry: &str, target: &str) -> Result<Vec<u8>> {
    let (entry, target) = (format!("{entry}\0"), format!("{target}\0"));
    let (mut code, mut errors) = (None, None);
    unsafe {
        let r = D3DCompile(
            SHADERS.as_ptr().cast(), SHADERS.len(), PCSTR::null(), None, None, PCSTR(entry.as_ptr()), PCSTR(target.as_ptr()), D3DCOMPILE_OPTIMIZATION_LEVEL3, 0,
            &mut code, Some(&mut errors),
        );
        let bytes = |b: &ID3DBlob| std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec();
        if let Err(e) = r {
            let text = errors.map(|b| String::from_utf8_lossy(&bytes(&b)).into_owned()).unwrap_or_default();
            crate::log(&format!("Sombreador {entry}: {text}"));
            return Err(e);
        }
        Ok(bytes(&code.unwrap()))
    }
}

/// Mezclas con alfa premultiplicado.
fn blend_state(dev: &ID3D11Device, b: Blend) -> Result<ID3D11BlendState> {
    use Blend::*;
    let (src, dst, op) = match b {
        Normal => (D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_OP_ADD),
        Additive => (D3D11_BLEND_ONE, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD),
        Subtract => (D3D11_BLEND_ONE, D3D11_BLEND_ONE, D3D11_BLEND_OP_REV_SUBTRACT),
        Screen => (D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_COLOR, D3D11_BLEND_OP_ADD),
        Multiply => (D3D11_BLEND_DEST_COLOR, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_OP_ADD),
        Lighten => (D3D11_BLEND_ONE, D3D11_BLEND_ONE, D3D11_BLEND_OP_MAX),
        Darken => (D3D11_BLEND_ONE, D3D11_BLEND_ONE, D3D11_BLEND_OP_MIN),
    };
    let mut d = D3D11_BLEND_DESC::default();
    d.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: src,
        DestBlend: dst,
        BlendOp: op,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut s = None;
    unsafe { dev.CreateBlendState(&d, Some(&mut s))? };
    Ok(s.unwrap())
}
