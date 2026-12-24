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
    screen: Option<isize>,
    /// Si la pantalla está en HDR, los nits del blanco común: la imagen viene en luz y hay que pasarla a color común. Pedirla
    /// directo en color común quema todo lo que pase de 80 nits.
    pub white: Option<f32>,
    pub tex: Option<Tex>,
    fps: u32,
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
    pub fn new(gpu: &Gpu, item: GraphicsCaptureItem, cursor: bool, screen: Option<isize>, window: Option<(HWND, bool)>) -> Result<Capture> {
        let white = window.map_or(screen, |w| win::screen_of(w.0)).and_then(win::hdr_white);
        let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&gpu.dev.cast::<IDXGIDevice>()?)?.cast()? };
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format(white.is_some()), 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // según la versión de Windows estas opciones pueden no estar: se captura igual
        let _ = session.SetIsCursorCaptureEnabled(cursor);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        let (window, client) = window.map_or((None, false), |(h, c)| (Some(h), c));
        Ok(Capture { device, pool, session, size, window, client, screen, white, tex: None, fps: 0 })
    }

    /// Pide a Windows el doble de los cuadros que se usan: así llegan todos con cualquier frecuencia de pantalla, y no se copian los
    /// 240 de un juego.
    pub fn pace(&mut self, fps: u32) {
        if self.fps != fps {
            self.fps = fps;
            let _ = self.session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: 5_000_000 / fps.max(1) as i64 });
        }
    }

    /// Si la ventana que captura sigue abierta. También hay que abrirla de nuevo si pasó a una pantalla con HDR, o al revés.
    pub fn still_open(&mut self) -> bool {
        if self.window.is_some_and(|h| unsafe { !IsWindow(Some(h)).as_bool() }) {
            return false;
        }
        let Some(screen) = self.window.map_or(self.screen, win::screen_of) else { return true };
        let was = std::mem::replace(&mut self.white, win::hdr_white(screen));
        was.is_some() == self.white.is_some()
    }

    /// Trae el último cuadro. Devuelve si hubo uno nuevo.
    pub fn poll(&mut self, gpu: &Gpu) -> Result<bool> {
        let mut last = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            last = Some(f);
        }
        let Some(frame) = last else { return Ok(false) };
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
            self.tex = Some(gpu.texture(cw, ch, if self.white.is_some() { HDR } else { BGRA }, None)?);
        }
        let region = D3D11_BOX { left: x, top: y, front: 0, right: x + cw, bottom: y + ch, back: 1 };
        unsafe { gpu.ctx.CopySubresourceRegion(&self.tex.as_ref().unwrap().tex, 0, 0, 0, 0, &src, 0, Some(&region)) };
        drop(frame);
        if size != self.size && size.Width > 0 && size.Height > 0 {
            self.size = size;
            self.pool.Recreate(&self.device, format(self.white.is_some()), 2, size)?;
        }
        Ok(true)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    /// Una ventana de un color, atrás de todo, capturada y pasada a color común. En la pantalla con HDR tiene que dar lo mismo.
    #[test]
    #[ignore = "abre ventanas en cada pantalla"]
    fn colors_survive_hdr() {
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let gpu = Gpu::new().unwrap();
        for s in win::screens() {
            for want in [[255u8, 255, 255], [200, 60, 120], [128, 128, 128]] {
                let h = unsafe {
                    let style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
                    let h = CreateWindowExW(style, w!("STATIC"), w!("prueba de color"), WS_POPUP, 0, 0, 64, 64, None, None, None, None).unwrap();
                    SetWindowPos(h, Some(HWND_BOTTOM), s.rect.left + 100, s.rect.top + 100, 200, 200, SWP_NOACTIVATE | SWP_SHOWWINDOW).unwrap();
                    h
                };
                let mut c = Capture::new(&gpu, window_item(h).unwrap(), false, None, Some((h, true))).unwrap();
                c.pace(60);
                let mut frames = 0;
                let mut got = [0u8; 4];
                for _ in 0..40 {
                    unsafe {
                        let dc = GetDC(Some(h));
                        let b = CreateSolidBrush(COLORREF(u32::from_le_bytes([want[0], want[1], want[2], 0])));
                        FillRect(dc, &windows::Win32::Foundation::RECT { left: 0, top: 0, right: 200, bottom: 200 }, b);
                        let _ = DeleteObject(b.into());
                        ReleaseDC(Some(h), dc);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(16));
                    assert!(c.still_open());
                    frames += c.poll(&gpu).unwrap() as u32;
                }
                if let Some(t) = &c.tex {
                    let out = gpu.texture(t.w, t.h, crate::gpu::RGBA, None).unwrap();
                    let (ps, p) = c.white.map_or(("ps_copy", [0.; 4]), |w| ("ps_tonemap", [2., w, 0., 0.]));
                    gpu.draw(&out, ps, &[Some(t.srv.clone())], &[p], &crate::gpu::FULL, None);
                    let px = gpu.download(&out).unwrap();
                    got = px[(out.h / 2 * out.w + out.w / 2) as usize * 4..][..4].try_into().unwrap();
                }
                unsafe { DestroyWindow(h).unwrap() };
                println!("{} ({frames} cuadros de 40) blanco {:?}: {want:?} -> {got:?}", s.id, c.white);
                assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3), "{}: {got:?}, esperaba {want:?}", s.id);
            }
        }
    }
}
