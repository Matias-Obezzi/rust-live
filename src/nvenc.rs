//! NVENC directo: el cuadro pasa de la textura al codificador sin salir de la placa. Sale ya comprimido: en MPEG-TS para ffmpeg, que
//! graba, o en FLV para transmitir. En los dos cada cuadro lleva su tiempo.
use crate::gpu::Nv12;
use crate::kit::flv::Tag;
use mini_nvcodec::guids::*;
use mini_nvcodec::nvenc_sys::*;
use mini_nvcodec::{NvencApi, try_init_nvenc};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use parking_lot::Mutex;
use std::io::{self, Write};
use std::mem::zeroed;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::SyncSender;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::core::Interface;

/// El motor dibuja en una NVIDIA, y el codificador no se negó a abrir. Si no, codifica ffmpeg como siempre.
pub static HERE: AtomicBool = AtomicBool::new(false);

pub fn ready() -> bool {
    HERE.load(Relaxed) && try_init_nvenc().is_some()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rate {
    Cbr(u32),
    Quality(u32),
}

#[derive(Clone, Copy, PartialEq)]
pub struct Config {
    pub hevc: bool,
    pub rate: Rate,
    pub fps: u32,
}

const B_FRAMES: u32 = 2;
/// Cuadros que la placa puede tener en camino antes de esperarla.
const AHEAD: usize = 4;

type Res<T> = Result<T, String>;

/// Una salida que recibe el video. Cada una lleva su reloj: puede sumarse, pausar e irse sin que las otras se enteren.
pub struct Sink {
    wrap: Mutex<Wrap>,
    /// Para transmitir en otra calidad, además de la principal.
    pub extra: bool,
    tx: SyncSender<Res<Vec<u8>>>,
}

pub type Sinks = Arc<Vec<Arc<Sink>>>;

impl Sink {
    pub fn new(hevc: bool, tx: SyncSender<Res<Vec<u8>>>) -> Arc<Sink> {
        Arc::new(Sink { wrap: Mutex::new(Wrap::Ts(Ts::new(hevc))), extra: false, tx })
    }
    /// Para transmitir. `kbps`: 0 si es el video principal. `from`: en qué cuadro de la transmisión empieza.
    pub fn live(kbps: u32, from: u64, tx: SyncSender<Res<Vec<u8>>>) -> Arc<Sink> {
        let f = Flv { kbps, clock: Clock { n: from as i64, base: 0 }, config: vec![] };
        Arc::new(Sink { wrap: Mutex::new(Wrap::Flv(f)), extra: kbps > 0, tx })
    }
    /// El codificador se rompió: no va a llegar más nada. Sin una calidad de más, la transmisión sigue.
    pub fn fail(&self, e: &str) {
        if !self.extra {
            let _ = self.tx.send(Err(e.into()));
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // que no se quede esperando más de esta calidad
        if let Wrap::Flv(Flv { kbps: k @ 1.., .. }) = self.wrap.get_mut() {
            let _ = self.tx.send(Ok(Tag::new(9, 0, &[]).of(*k).bytes(0)));
        }
    }
}

/// Si son las mismas salidas.
pub fn same(a: &Sinks, b: &Sinks) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| Arc::ptr_eq(a, b))
}

struct Input {
    reg: NV_ENC_REGISTERED_PTR,
    mapped: NV_ENC_INPUT_PTR,
    uses: u32,
    /// Mientras esté registrada no se puede reusar su dirección.
    _tex: ID3D11Texture2D,
}

pub struct Session {
    api: &'static NvencApi,
    enc: *mut c_void,
    cfg: Config,
    inputs: HashMap<usize, Input>,
    free: Vec<NV_ENC_OUTPUT_PTR>,
    /// Lo que se mandó y todavía no se escribió. La placa no suelta los primeros hasta tener los cuadros B.
    pending: VecDeque<(NV_ENC_OUTPUT_PTR, Arc<Nv12>, Sinks)>,
    /// Para quién era el último cuadro.
    last: Option<Sinks>,
    ready: usize,
    sent: u32,
    _dev: ID3D11Device,
}

impl Session {
    pub fn open(t: &Nv12, cfg: Config) -> Res<Session> {
        let api = try_init_nvenc().ok_or("falta el controlador de NVIDIA")?;
        let v = api.created_with;
        unsafe {
            let dev = t.tex.GetDevice().map_err(|e| e.to_string())?;
            let mut p: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = zeroed();
            p.version = v.open_encode_session_ex_params_ver();
            p.deviceType = NV_ENC_DEVICE_TYPE::DIRECTX;
            p.device = dev.as_raw();
            p.apiVersion = v.nvencapi_version();
            let mut enc = null_mut();
            let opened = (api.nvEncOpenEncodeSessionEx)(&mut p, &mut enc);
            // aunque falle puede dejar algo abierto: de ahí en más lo cierra Drop
            let s = Session {
                api, enc, cfg, inputs: HashMap::new(), free: vec![], pending: VecDeque::new(), last: None, ready: 0, sent: 0, _dev: dev,
            };
            s.check("abrir", opened)?;

            let codec = if cfg.hevc { NV_ENC_CODEC_HEVC_GUID } else { NV_ENC_CODEC_H264_GUID };
            let (preset, tune) = (NV_ENC_PRESET_P5_GUID, NV_ENC_TUNING_INFO::HIGH_QUALITY);
            let mut base: NV_ENC_PRESET_CONFIG = zeroed();
            base.version = v.preset_config_ver();
            base.presetCfg.version = v.config_ver();
            s.check("preajuste", (api.nvEncGetEncodePresetConfigEx)(enc, codec, preset, tune, &mut base))?;

            let mut c = base.presetCfg;
            c.version = v.config_ver();
            c.gopLength = cfg.fps * 2;
            c.frameIntervalP = B_FRAMES as i32 + 1;
            let rc = &mut c.rcParams;
            rc.multiPass = NV_ENC_MULTI_PASS::DISABLED;
            match cfg.rate {
                Rate::Cbr(k) => {
                    rc.rateControlMode = NV_ENC_PARAMS_RC_MODE::CBR;
                    (rc.averageBitRate, rc.maxBitRate, rc.vbvBufferSize) = (k * 1000, k * 1000, k * 2000);
                }
                Rate::Quality(q) => {
                    rc.rateControlMode = NV_ENC_PARAMS_RC_MODE::VBR;
                    (rc.averageBitRate, rc.maxBitRate, rc.vbvBufferSize) = (0, 0, 0);
                    rc.targetQuality = q.clamp(1, 51) as u8;
                }
            }
            // BT.709 limitado, escrito en el video
            let color = |u: &mut NV_ENC_CONFIG_H264_VUI_PARAMETERS| {
                (u.videoSignalTypePresentFlag, u.colourDescriptionPresentFlag, u.videoFullRangeFlag) = (1, 1, 0);
                u.videoFormat = NV_ENC_VUI_VIDEO_FORMAT(5); // sin especificar
                u.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES::BT709;
                u.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC::BT709;
                u.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS::BT709;
            };
            // la repetición se corta en pedazos, y cada uno tiene que abrirse solo: el encabezado va en cada cuadro clave
            let cbr = matches!(cfg.rate, Rate::Cbr(_)) as u32;
            if cfg.hevc {
                c.profileGUID = NV_ENC_HEVC_PROFILE_MAIN_GUID;
                let h = &mut c.encodeCodecConfig.hevcConfig;
                h.idrPeriod = cfg.fps * 2;
                h.set_repeatSPSPPS(1 - cbr);
                color(&mut h.hevcVUIParameters);
            } else {
                c.profileGUID = NV_ENC_H264_PROFILE_HIGH_GUID;
                let h = &mut c.encodeCodecConfig.h264Config;
                h.idrPeriod = cfg.fps * 2;
                h.set_repeatSPSPPS(1 - cbr);
                h.set_outputBufferingPeriodSEI(cbr);
                h.set_outputPictureTimingSEI(cbr);
                color(&mut h.h264VUIParameters);
            }

            let mut i: NV_ENC_INITIALIZE_PARAMS = zeroed();
            i.version = v.initialize_params_ver();
            (i.encodeGUID, i.presetGUID, i.tuningInfo) = (codec, preset, tune);
            (i.encodeWidth, i.encodeHeight, i.darWidth, i.darHeight) = (t.w, t.h, t.w, t.h);
            (i.frameRateNum, i.frameRateDen, i.enablePTD) = (cfg.fps, 1, 1);
            i.encodeConfig = &mut c;
            s.check("configurar", (api.nvEncInitializeEncoder)(enc, &mut i))?;
            Ok(s)
        }
    }

    fn check(&self, what: &str, r: NVENCSTATUS) -> Res<()> {
        if r == NVENCSTATUS::SUCCESS { Ok(()) } else { Err(format!("NVENC no pudo {what} (error {})", r.0)) }
    }

    /// Codifica el cuadro para esas salidas, y entrega los que ya estén listos.
    pub fn push(&mut self, t: &Arc<Nv12>, to: &Sinks) -> Res<()> {
        let (api, enc, v) = (self.api, self.enc, self.api.created_with);
        unsafe {
            let key = t.tex.as_raw() as usize;
            if !self.inputs.contains_key(&key) {
                let mut r: NV_ENC_REGISTER_RESOURCE = zeroed();
                r.version = v.register_resource_ver();
                r.resourceType = NV_ENC_INPUT_RESOURCE_TYPE::DIRECTX;
                (r.width, r.height, r.resourceToRegister) = (t.w, t.h, t.tex.as_raw());
                r.bufferFormat = NV_ENC_BUFFER_FORMAT::NV12;
                r.bufferUsage = NV_ENC_BUFFER_USAGE::INPUT_IMAGE;
                self.check("usar la textura", (api.nvEncRegisterResource)(enc, &mut r))?;
                self.inputs.insert(key, Input { reg: r.registeredResource, mapped: null_mut(), uses: 0, _tex: t.tex.clone() });
            }
            let bits = match self.free.pop() {
                Some(b) => b,
                None => {
                    let mut b: NV_ENC_CREATE_BITSTREAM_BUFFER = zeroed();
                    b.version = v.create_bitstream_buffer_ver();
                    self.check("reservar memoria", (api.nvEncCreateBitstreamBuffer)(enc, &mut b))?;
                    b.bitstreamBuffer
                }
            };
            // un cuadro repetido usa la misma textura varias veces
            if self.inputs[&key].uses == 0 {
                let mut m: NV_ENC_MAP_INPUT_RESOURCE = zeroed();
                m.version = v.map_input_resource_ver();
                m.registeredResource = self.inputs[&key].reg;
                self.check("leer la textura", (api.nvEncMapInputResource)(enc, &mut m))?;
                self.inputs.get_mut(&key).unwrap().mapped = m.mappedResource;
            }
            let i = self.inputs.get_mut(&key).unwrap();
            i.uses += 1;
            let mut p: NV_ENC_PIC_PARAMS = zeroed();
            p.version = v.pic_params_ver();
            (p.inputWidth, p.inputHeight, p.inputPitch) = (t.w, t.h, t.w);
            (p.frameIdx, p.inputTimeStamp, p.inputDuration) = (self.sent, self.sent as u64, 1);
            (p.inputBuffer, p.outputBitstream) = (i.mapped, bits);
            p.bufferFmt = NV_ENC_BUFFER_FORMAT::NV12;
            p.pictureStruct = NV_ENC_PIC_STRUCT::FRAME;
            // alguna entró o salió: se corta acá con un cuadro clave. Lo de antes ya no depende de lo que sigue, ni al revés
            if !self.last.as_ref().is_some_and(|l| same(l, to)) {
                p.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
                self.last = Some(to.clone());
            }
            self.sent += 1;
            self.pending.push_back((bits, t.clone(), to.clone()));
            match (api.nvEncEncodePicture)(enc, &mut p) {
                NVENCSTATUS::SUCCESS => self.ready = self.pending.len(),
                NVENCSTATUS::ERR_NEED_MORE_INPUT => {}
                r => return self.check("codificar", r),
            }
        }
        while self.ready > AHEAD {
            self.take()?;
        }
        Ok(())
    }

    /// Entrega el cuadro más viejo. Si la placa no terminó, la espera.
    fn take(&mut self) -> Res<()> {
        let Some((bits, t, to)) = self.pending.pop_front() else { return Ok(()) };
        self.ready -= 1;
        self.free.push(bits);
        unsafe {
            let mut l: NV_ENC_LOCK_BITSTREAM = zeroed();
            l.version = self.api.created_with.lock_bitstream_ver();
            l.outputBitstream = bits;
            self.check("entregar el cuadro", (self.api.nvEncLockBitstream)(self.enc, &mut l))?;
            let data = std::slice::from_raw_parts(l.bitstreamBufferPtr as *const u8, l.bitstreamSizeInBytes as usize);
            for s in to.iter() {
                let mut out = Vec::with_capacity(data.len() + data.len() / 32 + 1024);
                let (shown, key) = (l.outputTimeStamp, l.pictureType == NV_ENC_PIC_TYPE::IDR);
                match &mut *s.wrap.lock() {
                    Wrap::Ts(w) => _ = w.frame(&mut out, data, shown, key, self.cfg.fps),
                    Wrap::Flv(w) => w.frame(&mut out, data, shown, key, self.cfg.fps),
                }
                let _ = s.tx.send(Ok(out)); // si esa salida se cayó, las otras siguen
            }
            let _ = (self.api.nvEncUnlockBitstream)(self.enc, bits);
            self.release(&t);
        }
        Ok(())
    }

    fn release(&mut self, t: &Nv12) {
        let Some(i) = self.inputs.get_mut(&(t.tex.as_raw() as usize)) else { return };
        i.uses -= 1;
        if i.uses == 0 {
            let _ = unsafe { (self.api.nvEncUnmapInputResource)(self.enc, i.mapped) };
        }
    }

    /// Saca los últimos cuadros, que esperaban a otros que ya no vienen.
    pub fn finish(mut self) -> Res<()> {
        unsafe {
            let mut p: NV_ENC_PIC_PARAMS = zeroed();
            p.version = self.api.created_with.pic_params_ver();
            p.encodePicFlags = NV_ENC_PIC_FLAG_EOS;
            self.check("terminar", (self.api.nvEncEncodePicture)(self.enc, &mut p))?;
        }
        self.ready = self.pending.len();
        while self.ready > 0 {
            self.take()?;
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.enc.is_null() {
            return;
        }
        unsafe {
            while let Some((bits, t, _)) = self.pending.pop_front() {
                self.release(&t);
                self.free.push(bits);
            }
            for i in self.inputs.values() {
                let _ = (self.api.nvEncUnregisterResource)(self.enc, i.reg);
            }
            for b in &self.free {
                let _ = (self.api.nvEncDestroyBitstreamBuffer)(self.enc, *b);
            }
            let _ = (self.api.nvEncDestroyEncoder)(self.enc);
        }
    }
}

enum Wrap {
    Ts(Ts),
    Flv(Flv),
}

#[derive(Default)]
struct Clock {
    /// Cuadros escritos, que es también el orden en que se decodifican.
    n: i64,
    /// En qué cuadro del codificador empezó a contar esta salida, sin las pausas.
    base: i64,
}

impl Clock {
    /// Cuándo se muestra y cuándo se decodifica, en cuadros. `shown`: qué número de cuadro es en pantalla. Con cuadros B no salen en
    /// ese orden.
    fn tick(&mut self, shown: u64, key: bool) -> (u64, u64) {
        // al llegar un cuadro clave ya salieron todos los de antes: ahí los dos relojes se emparejan
        if key {
            self.base = shown as i64 - self.n;
        }
        self.n += 1;
        ((shown as i64 - self.base) as u64 + B_FRAMES as u64, self.n as u64 - 1)
    }
}

/// Lo que ffmpeg le agrega al principio al AAC, en ms.
const PRIMING: u64 = 1024 / 48;

/// Cuánto se corre el video y cuánto el audio, en ms, para que salgan juntos: uno espera a los cuadros B y el otro al codificador.
pub fn shift(fps: u32) -> (i64, i64) {
    let late = B_FRAMES as u64 * 1000 / fps as u64;
    (PRIMING.saturating_sub(late) as i64, late.saturating_sub(PRIMING) as i64)
}

/// H.264 en FLV, como va por RTMP.
struct Flv {
    kbps: u32,
    clock: Clock,
    config: Vec<u8>,
}

impl Flv {
    fn frame(&mut self, out: &mut Vec<u8>, data: &[u8], shown: u64, key: bool, fps: u32) {
        let (pts, dts) = self.clock.tick(shown, key);
        let ms = |n: u64| (n * 1000 / fps as u64) as i64 + shift(fps).0;
        let (mut sps, mut pps, mut body) = (&data[..0], &data[..0], vec![if key { 0x17 } else { 0x27 }, 1]);
        body.extend(&(ms(pts) as u32 - ms(dts) as u32).to_be_bytes()[1..]);
        for n in nals(data) {
            match n[0] & 31 {
                7 => sps = n,
                8 => pps = n,
                9 => {}
                _ => {
                    body.extend((n.len() as u32).to_be_bytes());
                    body.extend_from_slice(n);
                }
            }
        }
        if sps.len() > 3 && !pps.is_empty() {
            let mut c = vec![0x17, 0, 0, 0, 0, 1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
            c.extend((sps.len() as u16).to_be_bytes());
            c.extend_from_slice(sps);
            c.push(1);
            c.extend((pps.len() as u16).to_be_bytes());
            c.extend_from_slice(pps);
            if sps[1] == 100 {
                c.extend([0xFD, 0xF8, 0xF8, 0]); // 4:2:0 de 8 bits
            }
            if c != self.config {
                out.extend(Tag::new(9, ms(dts), &c).of(self.kbps).bytes(ms(dts)));
                self.config = c;
            }
        }
        out.extend(Tag::new(9, ms(dts), &body).of(self.kbps).bytes(ms(dts)));
    }
}

/// Las partes de un cuadro, separadas por 00 00 01.
fn nals(d: &[u8]) -> Vec<&[u8]> {
    let mut marks = vec![];
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i + 2] > 1 {
            i += 3;
        } else if d[i..i + 3] == [0, 0, 1] {
            marks.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends = marks.iter().skip(1).copied().chain([d.len()]);
    marks.iter().zip(ends).map(|(a, b)| &d[a + 3..b]).map(|n| &n[..n.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1)]).filter(|n| !n.is_empty()).collect()
}

const PMT: u16 = 0x1000;
const VIDEO: u16 = 0x100;

/// MPEG-TS con un solo video: lo justo para que ffmpeg sepa cuándo va cada cuadro.
struct Ts {
    hevc: bool,
    clock: Clock,
    /// Contador de paquetes de cada canal: tablas y video.
    count: [u8; 2],
    buf: Vec<u8>,
}

impl Ts {
    fn new(hevc: bool) -> Ts {
        Ts { hevc, clock: Clock::default(), count: [0; 2], buf: vec![] }
    }

    fn frame(&mut self, out: &mut impl Write, data: &[u8], shown: u64, key: bool, fps: u32) -> io::Result<()> {
        let at = |n: u64| (n * 90_000 / fps as u64) & 0x1_FFFF_FFFF;
        let (pts, dts) = self.clock.tick(shown, key);
        let (pts, dts) = (at(pts), at(dts));
        self.buf.clear();
        if key {
            self.tables();
        }
        let stamp = |mark: u8, t: u64| [mark << 4 | (t >> 29) as u8 & 0x0E | 1, (t >> 22) as u8, (t >> 14) as u8 | 1, (t >> 7) as u8, (t << 1) as u8 | 1];
        let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0xC0, 10];
        pes.extend(stamp(3, pts));
        pes.extend(stamp(1, dts));
        let mut rest = [&pes[..], data];
        let mut first = true;
        while rest.iter().any(|r| !r.is_empty()) {
            // el primero lleva el reloj; el último se rellena hasta los 188
            let clock = if first { 8 } else { 0 };
            let extra = 184usize.saturating_sub(rest[0].len() + rest[1].len()).max(clock);
            let c = self.count[1];
            self.count[1] = (c + 1) & 15;
            let field = if extra > 0 { 0x30 } else { 0x10 };
            self.buf.extend([0x47, (first as u8) << 6 | (VIDEO >> 8) as u8, VIDEO as u8, field | c]);
            if extra > 0 {
                let start = self.buf.len();
                self.buf.push(extra as u8 - 1);
                if first {
                    self.buf.push(0x10 | (key as u8) << 6);
                    self.buf.extend([(dts >> 25) as u8, (dts >> 17) as u8, (dts >> 9) as u8, (dts >> 1) as u8, (dts as u8) << 7 | 0x7E, 0]);
                } else if extra > 1 {
                    self.buf.push(0);
                }
                self.buf.resize(start + extra, 0xFF);
            }
            let mut room = 184 - extra;
            for r in &mut rest {
                let (now, later) = r.split_at(room.min(r.len()));
                self.buf.extend_from_slice(now);
                room -= now.len();
                *r = later;
            }
            first = false;
        }
        out.write_all(&self.buf)
    }

    fn tables(&mut self) {
        let [p, v] = [PMT, VIDEO].map(|n| [0xE0 | (n >> 8) as u8, n as u8]);
        let kind = if self.hevc { 0x24 } else { 0x1B };
        self.table(0, &[0x00, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, p[0], p[1]]);
        self.table(PMT, &[0x02, 0xB0, 18, 0, 1, 0xC1, 0, 0, v[0], v[1], 0xF0, 0, kind, v[0], v[1], 0xF0, 0]);
        self.count[0] = (self.count[0] + 1) & 15;
    }

    fn table(&mut self, pid: u16, body: &[u8]) {
        let start = self.buf.len();
        self.buf.extend([0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10 | self.count[0], 0]);
        self.buf.extend_from_slice(body);
        self.buf.extend(crc(body).to_be_bytes());
        self.buf.resize(start + 188, 0xFF);
    }
}

fn crc(data: &[u8]) -> u32 {
    data.iter().fold(!0, |c, b| (0..8).fold(c ^ (*b as u32) << 24, |c, _| if c >> 31 != 0 { c << 1 ^ 0x04C1_1DB7 } else { c << 1 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_becomes_tags() {
        assert_eq!(nals(b"\0\0\0\x01\x09\x10\0\0\0\x01\x65ab\0c\0\0\x01\x41d\0"), [&b"\x09\x10"[..], b"\x65ab\0c", b"\x41d"]);
        let mut f = Flv { kbps: 2500, clock: Clock { n: 120, base: 0 }, config: vec![] };
        let mut out = vec![];
        f.frame(&mut out, b"\0\0\0\x01\x67\x64\0\x2a.\0\0\x01\x68p\0\0\x01\x65k", 0, true, 60);
        f.frame(&mut out, b"\0\0\x01\x41b", 3, false, 60);
        let t: Vec<Tag> = crate::kit::flv::Reader::bare(&out[..]).collect();
        use crate::kit::flv::Part::*;
        assert_eq!(t.iter().map(|t| (t.ts, t.kbps, t.kind())).collect::<Vec<_>>(), [(2000, 2500, Header), (2000, 2500, Key), (2016, 2500, Frame)]);
        assert!(t[1].data[..] == *b"\x17\x01\0\0\x21\0\0\0\x02\x65k" && t[2].data[4] == 67); // se muestra 4 cuadros después
        assert_eq!([shift(60), shift(120)], [(0, 12), (5, 0)]);
    }

    #[test]
    fn packets_are_whole_and_carry_their_time() {
        assert_eq!(crc(b"123456789"), 0x0376_E6E7);
        // todos los tamaños alrededor de un paquete justo: es donde falla el relleno
        for len in (1..600).chain([100_000]) {
            let (mut ts, mut out) = (Ts::new(false), vec![]);
            let data: Vec<u8> = (0..len).map(|i| i as u8).collect();
            ts.frame(&mut out, &data, 0, true, 60).unwrap();
            ts.frame(&mut out, &data, 3, false, 60).unwrap();
            assert_eq!(out.len() % 188, 0);
            let (mut pes, mut last) = (vec![], None);
            for p in out.chunks_exact(188).filter(|p| p[1] & 0x1F == 1) {
                assert_eq!(p[0], 0x47);
                assert!(last.is_none_or(|l: u8| (l + 1) & 15 == p[3] & 15), "se saltea un paquete");
                last = Some(p[3] & 15);
                if p[1] & 0x40 != 0 {
                    pes.push(vec![]);
                }
                let skip = if p[3] & 0x20 != 0 { p[4] as usize + 1 } else { 0 };
                pes.last_mut().unwrap().extend_from_slice(&p[4 + skip..]);
            }
            let time = |b: &[u8]| (b[0] as u64 >> 1 & 7) << 30 | (b[1] as u64) << 22 | (b[2] as u64 >> 1) << 15 | (b[3] as u64) << 7 | b[4] as u64 >> 1;
            let got: Vec<_> = pes.iter().map(|p| (time(&p[9..]), time(&p[14..]))).collect();
            assert_eq!(got, [(3000, 0), (7500, 1500)]);
            assert!(pes.iter().all(|p| p[19..] == data[..]), "{len}");
        }
    }

    #[test]
    fn every_frame_comes_out_in_order() {
        let g = crate::gpu::Gpu::new().unwrap();
        if !g.nvidia() || try_init_nvenc().is_none() {
            return eprintln!("sin NVIDIA: no se prueba");
        }
        let pool: Vec<_> = (0..12).map(|_| Arc::new(g.nv12(320, 180).unwrap())).collect();
        for (hevc, rate) in [(false, Rate::Cbr(2000)), (false, Rate::Quality(20)), (true, Rate::Quality(20))] {
            let mut s = Session::open(&pool[0], Config { hevc, rate, fps: 60 }).unwrap();
            // la segunda entra tarde, pausa, vuelve y se va antes
            let late = |n: i32| (37..61).contains(&n) || (80..113).contains(&n);
            let (sinks, outs): (Vec<_>, Vec<_>) = (0..2).map(|_| std::sync::mpsc::sync_channel(1000)).map(|(tx, rx)| (Sink::new(hevc, tx), rx)).unzip();
            let (one, both) = (Arc::new(sinks[..1].to_vec()), Arc::new(sinks));
            let mut n = 0;
            while n < 150 {
                let t = pool.iter().find(|t| Arc::strong_count(t) == 1).expect("no devuelve las texturas");
                unsafe {
                    g.ctx.ClearRenderTargetView(&t.planes[0], &[(40 + n) as f32 / 255., 0., 0., 0.]);
                    g.ctx.ClearRenderTargetView(&t.planes[1], &[0.5, 0.5, 0., 0.]);
                }
                // uno de cada diez dura dos, como cuando el motor se atrasa
                for _ in 0..1 + (n % 10 == 0) as u32 {
                    s.push(t, if late(n) { &both } else { &one }).unwrap();
                    n += 1;
                }
            }
            s.finish().unwrap();
            drop((one, both));
            for (who, out) in outs.into_iter().enumerate() {
                let out: Vec<u8> = out.into_iter().flat_map(|b| b.unwrap()).collect();
                let path = crate::model::data_dir().join(format!("nvenc-{hevc}-{}-{who}.ts", rate == Rate::Quality(20)));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, &out).unwrap();
                // a velocidad fija: un hueco o un salto en el reloj agregaría o sacaría cuadros
                let r = crate::output::tool("ffmpeg").args(["-v", "error", "-i"]).arg(&path).args(["-fps_mode", "cfr", "-r", "60", "-f", "rawvideo", "-pix_fmt", "nv12", "-"]).output().unwrap();
                let _ = std::fs::remove_file(&path);
                assert!(r.stderr.is_empty(), "{}", String::from_utf8_lossy(&r.stderr));
                let luma: Vec<i32> = r.stdout.chunks_exact(320 * 180 * 3 / 2).map(|f| f[320 * 90 + 160] as i32).collect();
                let want: Vec<i32> = (0..n).filter(|i| who == 0 || late(*i)).collect();
                assert_eq!(luma.len(), want.len(), "{hevc} {rate:?} salida {who}");
                for (i, y) in want.iter().zip(&luma) {
                    assert!((y - 40 - i).abs() <= 3, "{hevc} {rate:?}, salida {who}: el cuadro {i} salió con {y}");
                }
            }
        }
    }
}
