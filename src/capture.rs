//! Captura de pantallas, ventanas y navegadores con Windows Graphics Capture: todo queda en la placa de video.
use crate::gpu::{BGRA, Gpu, HDR, Tex};
use crate::win;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::{Interface, Result, factory};

pub struct Capture {
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    window: Option<HWND>,
    /// Sin los bordes ni la barra de título.
    client: bool,
    pub hdr: bool,
    pub tex: Option<Tex>,
}

pub fn screen_item(handle: isize) -> Result<GraphicsCaptureItem> {
    unsafe { factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForMonitor(HMONITOR(handle as _)) }
}

pub fn window_item(h: HWND) -> Result<GraphicsCaptureItem> {
    unsafe { factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForWindow(h) }
}

fn format(hdr: bool) -> DirectXPixelFormat {
    if hdr { DirectXPixelFormat::R16G16B16A16Float } else { DirectXPixelFormat::B8G8R8A8UIntNormalized }
}

impl Capture {
    pub fn new(gpu: &Gpu, item: GraphicsCaptureItem, cursor: bool, hdr: bool, window: Option<(HWND, bool)>) -> Result<Capture> {
        let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&gpu.dev.cast::<IDXGIDevice>()?)?.cast()? };
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format(hdr), 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // según la versión de Windows estas opciones pueden no estar: se captura igual
        let _ = session.SetIsCursorCaptureEnabled(cursor);
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: 10_000 });
        session.StartCapture()?;
        let (window, client) = window.map_or((None, false), |(h, c)| (Some(h), c));
        Ok(Capture { device, pool, session, size, window, client, hdr, tex: None })
    }

    /// Si la ventana que captura sigue abierta.
    pub fn still_open(&self) -> bool {
        self.window.is_none_or(|h| unsafe { IsWindow(Some(h)).as_bool() })
    }

    /// Trae el último cuadro, si hay uno nuevo.
    pub fn poll(&mut self, gpu: &Gpu) -> Result<()> {
        let mut last = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            last = Some(f);
        }
        let Some(frame) = last else { return Ok(()) };
        let size = frame.ContentSize()?;
        let src: ID3D11Texture2D = unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut d) };
        let (w, h) = ((size.Width.max(1) as u32).min(d.Width), (size.Height.max(1) as u32).min(d.Height));
        let [x, y, cw, ch] = self.window.filter(|_| self.client).and_then(win::client_area).map_or([0, 0, w, h], |[x, y, cw, ch]| {
            let (x, y) = ((x as u32).min(w - 1), (y as u32).min(h - 1));
            [x, y, (cw as u32).min(w - x), (ch as u32).min(h - y)]
        });
        if self.tex.as_ref().is_none_or(|t| (t.w, t.h) != (cw, ch)) {
            self.tex = Some(gpu.texture(cw, ch, if self.hdr { HDR } else { BGRA }, None)?);
        }
        let region = D3D11_BOX { left: x, top: y, front: 0, right: x + cw, bottom: y + ch, back: 1 };
        unsafe { gpu.ctx.CopySubresourceRegion(&self.tex.as_ref().unwrap().tex, 0, 0, 0, 0, &src, 0, Some(&region)) };
        drop(frame);
        if size != self.size && size.Width > 0 && size.Height > 0 {
            self.size = size;
            self.pool.Recreate(&self.device, format(self.hdr), 2, size)?;
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
