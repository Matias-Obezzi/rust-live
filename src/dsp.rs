//! Filtros de audio. Trabajan en bloques de 10 ms, estéreo intercalado a 48 kHz.
use std::collections::VecDeque;
use crate::model::{AudioFx, Detector, Id};
use crate::vst::Vst;
use nnnoiseless::DenoiseState;

pub const RATE: f32 = 48000.;
pub const FRAMES: usize = 480; // 10 ms: lo que pide RNNoise
pub const BLOCK: usize = FRAMES * 2;

pub fn db(v: f32) -> f32 {
    10f32.powf(v / 20.)
}
pub fn to_db(v: f32) -> f32 {
    if v <= 1e-6 { -120. } else { 20. * v.log10() }
}
fn coef(ms: f32) -> f32 {
    (-1. / (RATE * ms.max(0.01) / 1000.)).exp()
}
fn peak(f: &[f32]) -> f32 {
    f[0].abs().max(f[1].abs())
}

#[derive(Default)]
struct Band {
    low: [f32; 4],
    high: [f32; 4],
    delay: [f32; 3],
}

/// Lo que cada filtro recuerda entre un bloque y el siguiente.
#[derive(Default)]
pub struct State {
    env: f32,
    gain_db: f32,
    level: f32,
    open: bool,
    held: f32,
    att: f32,
    eq: [Band; 2],
    rnn: Option<[Box<DenoiseState<'static>>; 2]>,
    pub vst: Option<Vst>,
}

impl State {
    pub fn process<'a>(&mut self, fx: &AudioFx, buf: &mut [f32], sidechain: impl Fn(Id) -> Option<&'a [f32]>) {
        match fx {
            AudioFx::Gain { db: g } => {
                let g = db(*g);
                buf.iter_mut().for_each(|s| *s *= g);
            }
            AudioFx::Invert => buf.iter_mut().for_each(|s| *s = -*s),
            AudioFx::NoiseGate { open, close, attack, hold, release } => self.gate(buf, db(*open), db(*close), *attack, *hold, *release),
            AudioFx::Compressor { ratio, threshold, attack, release, gain, sidechain: side } => {
                let key = if *side != 0 { sidechain(*side) } else { None };
                self.compress(buf, key, 1. - 1. / ratio.max(1.), *threshold, [*attack, *release], db(*gain));
            }
            AudioFx::Limiter { threshold, release } => self.compress(buf, None, 1., *threshold, [1., *release], 1.),
            AudioFx::Expander { ratio, threshold, attack, release, gain, detector } => {
                let slope = 1. - ratio.max(1.);
                self.expand(buf, *detector, [*attack, *release], db(*gain), |env| {
                    if env < *threshold { (slope * (threshold - env)).max(-60.) } else { 0. }
                });
            }
            AudioFx::Upward { ratio, threshold, attack, release, gain, detector, knee } => {
                let slope = 1. - ratio.clamp(0., 1.);
                self.expand(buf, *detector, [*attack, *release], db(*gain), |env| {
                    let d = threshold - env;
                    if env < -60. || d <= -knee / 2. {
                        0. // ni el silencio ni lo que ya está arriba del umbral se suben
                    } else if d < knee / 2. {
                        slope * (d + knee / 2.).powi(2) / (2. * knee.max(0.01))
                    } else {
                        slope * d
                    }
                });
            }
            AudioFx::Eq3 { low, mid, high } => self.equalize(buf, [db(*low), db(*mid), db(*high)]),
            AudioFx::NoiseSuppress => self.denoise(buf),
            AudioFx::Vst { path, state } => {
                if self.vst.as_ref().is_none_or(|v| v.path != *path) {
                    self.vst = (!path.is_empty() && !crate::safe::mode()).then(|| Vst::load(path, state));
                }
                if let Some(v) = &mut self.vst {
                    v.process(buf);
                }
            }
        }
    }

    fn gate(&mut self, buf: &mut [f32], open: f32, close: f32, attack: f32, hold: f32, release: f32) {
        let (up, down) = (1000. / (attack.max(1.) * RATE), 1000. / (release.max(1.) * RATE));
        for f in buf.chunks_exact_mut(2) {
            let p = peak(f);
            self.level = p.max(self.level - 1. / RATE);
            if p > open {
                self.open = true;
            }
            if self.level < close && self.open {
                self.open = false;
                self.held = 0.;
            }
            if self.open {
                self.att = (self.att + up).min(1.);
            } else {
                self.held += 1000. / RATE;
                if self.held > hold {
                    self.att = (self.att - down).max(0.);
                }
            }
            f[0] *= self.att;
            f[1] *= self.att;
        }
    }

    fn compress(&mut self, buf: &mut [f32], key: Option<&[f32]>, slope: f32, threshold: f32, [attack, release]: [f32; 2], out: f32) {
        let (a, r) = (coef(attack), coef(release));
        for (i, f) in buf.chunks_exact_mut(2).enumerate() {
            let p = key.map_or_else(|| peak(f), |k| peak(&k[i * 2..]));
            let c = if p > self.env { a } else { r };
            self.env = p + c * (self.env - p);
            let g = db((slope * (threshold - to_db(self.env))).min(0.)) * out;
            f[0] *= g;
            f[1] *= g;
        }
    }

    fn expand(&mut self, buf: &mut [f32], det: Detector, [attack, release]: [f32; 2], out: f32, curve: impl Fn(f32) -> f32) {
        let (a, r, window) = (coef(attack), coef(release), coef(20.));
        for f in buf.chunks_exact_mut(2) {
            let p = peak(f);
            let env = match det {
                Detector::Rms => {
                    self.env = window * self.env + (1. - window) * p * p;
                    self.env.sqrt()
                }
                Detector::Peak => {
                    self.env = p.max(self.env * window);
                    self.env
                }
            };
            let want = curve(to_db(env));
            let c = if want > self.gain_db { a } else { r };
            self.gain_db = want + c * (self.gain_db - want);
            let g = db(self.gain_db) * out;
            f[0] *= g;
            f[1] *= g;
        }
    }

    /// Dos pasabajos de 4 polos (800 Hz y 5 kHz); los medios son lo que sobra.
    fn equalize(&mut self, buf: &mut [f32], [low, mid, high]: [f32; 3]) {
        fn lowpass(poles: &mut [f32; 4], mut x: f32, hz: f32) -> f32 {
            for p in poles {
                *p += 2. * (std::f32::consts::PI * hz / RATE).sin() * (x - *p);
                x = *p;
            }
            x
        }
        for f in buf.chunks_exact_mut(2) {
            for (s, b) in f.iter_mut().zip(&mut self.eq) {
                let l = lowpass(&mut b.low, *s, 800.);
                let h = b.delay[2] - lowpass(&mut b.high, *s, 5000.);
                let m = b.delay[2] - h - l;
                b.delay = [*s, b.delay[0], b.delay[1]];
                *s = l * low + m * mid + h * high;
            }
        }
    }

    fn denoise(&mut self, buf: &mut [f32]) {
        let rnn = self.rnn.get_or_insert_with(|| [DenoiseState::new(), DenoiseState::new()]);
        let (mut input, mut output) = ([0f32; FRAMES], [0f32; FRAMES]);
        for (c, st) in rnn.iter_mut().enumerate() {
            for (d, s) in input.iter_mut().zip(buf.iter().skip(c).step_by(2)) {
                *d = s * 32768.;
            }
            st.process_frame(&mut output, &input);
            for (d, s) in buf.iter_mut().skip(c).step_by(2).zip(&output) {
                *d = s / 32768.;
            }
        }
    }
}

/// Hasta dónde llega la mezcla: -1 dB. El AAC se pasa un poco al reconstruir la onda, y necesita ese margen.
pub const CEILING: f32 = 0.891_25;
/// 5 ms: cuánto mira hacia adelante, y lo que se atrasa el audio.
const AHEAD: usize = 240;

/// El limitador del final. Varias fuentes juntas pasan del máximo aunque ninguna lo haga sola: baja el volumen antes de que
/// llegue el pico, en vez de cortarle la punta a la onda, que se oye como distorsión.
pub struct Limiter {
    late: VecDeque<[f32; 2]>,
    /// Los volúmenes de los últimos cuadros, y su suma: el promedio es una rampa que llega justo a tiempo.
    gains: VecDeque<f64>,
    sum: f64,
    /// Lo que hay que bajar por cada pico que sigue adelante, del más fuerte al último.
    peaks: VecDeque<(u64, f64)>,
    env: f64,
    n: u64,
}

impl Default for Limiter {
    fn default() -> Limiter {
        Limiter { late: vec![[0.; 2]; AHEAD - 1].into(), gains: vec![1.; AHEAD].into(), sum: AHEAD as f64, peaks: VecDeque::new(), env: 1., n: 0 }
    }
}

impl Limiter {
    pub fn process(&mut self, buf: &mut [f32]) {
        let back = 1. - (-1. / (0.08 * RATE as f64)).exp(); // vuelve en unos 80 ms
        for f in buf.chunks_exact_mut(2) {
            let need = (CEILING / f[0].abs().max(f[1].abs()).max(CEILING)) as f64;
            while self.peaks.back().is_some_and(|p| p.1 >= need) {
                self.peaks.pop_back();
            }
            self.peaks.push_back((self.n, need));
            if self.peaks[0].0 + AHEAD as u64 <= self.n {
                self.peaks.pop_front();
            }
            self.n += 1;
            let low = self.peaks[0].1;
            self.env = if low < self.env { low } else { self.env + (low - self.env) * back };
            if self.env > 0.9999 {
                self.env = low;
            }
            self.gains.push_back(self.env);
            self.sum += self.env - self.gains.pop_front().unwrap();
            self.late.push_back([f[0], f[1]]);
            let g = (self.sum / AHEAD as f64) as f32;
            *<&mut [f32; 2]>::try_from(f).unwrap() = self.late.pop_front().unwrap().map(|s| (s * g).clamp(-CEILING, CEILING));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(fx: AudioFx, hz: f32, amp: f32) -> f32 {
        let (mut st, mut last) = (State::default(), 0.);
        for b in 0..100 {
            let mut buf: Vec<f32> =
                (0..BLOCK).map(|i| amp * (2. * std::f32::consts::PI * hz * (b * FRAMES + i / 2) as f32 / RATE).sin()).collect();
            st.process(&fx, &mut buf, |_| None);
            last = buf.iter().fold(0f32, |m, s| m.max(s.abs()));
        }
        to_db(last)
    }
    fn near(a: f32, b: f32, tol: f32) {
        assert!((a - b).abs() < tol, "{a} dB, esperaba {b} dB");
    }

    #[test]
    fn gain_and_invert() {
        near(run(AudioFx::Gain { db: 6. }, 1000., 0.25), -6.04, 0.1);
        let mut b = vec![0.5, -0.25];
        State::default().process(&AudioFx::Invert, &mut b, |_| None);
        assert_eq!(b, [-0.5, 0.25]);
    }

    #[test]
    fn gate_mutes_quiet_and_passes_loud() {
        let g = AudioFx::NoiseGate { open: -26., close: -32., attack: 25., hold: 200., release: 150. };
        near(run(g.clone(), 1000., db(-50.)), -120., 1.);
        near(run(g, 1000., db(-10.)), -10., 0.2);
    }

    #[test]
    fn dynamics_follow_their_curves() {
        // -6 dB con umbral -18 y 4:1 -> -18 + 12/4 = -15
        near(run(AudioFx::Compressor { ratio: 4., threshold: -18., attack: 1., release: 500., gain: 0., sidechain: 0 }, 1000., db(-6.)), -15., 1.);
        near(run(AudioFx::Limiter { threshold: -12., release: 500. }, 1000., 1.), -12., 1.);
        // pico: -50 con umbral -40 y 2:1 -> -60
        let e = AudioFx::Expander { ratio: 2., threshold: -40., attack: 10., release: 50., gain: 0., detector: Detector::Peak };
        near(run(e, 1000., db(-50.)), -60., 1.);
        let u = AudioFx::Upward { ratio: 0.5, threshold: -20., attack: 10., release: 50., gain: 0., detector: Detector::Peak, knee: 10. };
        near(run(u.clone(), 1000., db(-40.)), -30., 1.);
        near(run(u, 1000., db(-5.)), -5., 0.3);
    }

    #[test]
    fn limiter_holds_the_mix_without_bending_it() {
        let wave = |v: f32, n: usize| -> Vec<f32> { (0..n).flat_map(|i| [(i as f32 * 0.0576).sin() * v; 2]).collect() }; // 440 Hz
        let run = |sig: &[f32]| {
            let (mut l, mut out) = (Limiter::default(), sig.to_vec());
            out.chunks_mut(BLOCK).for_each(|b| l.process(b));
            out
        };
        // lo que entra bien sale igual, 5 ms después
        let quiet = wave(0.85, 9600);
        assert_eq!(run(&quiet)[(AHEAD - 1) * 2..], quiet[..quiet.len() - (AHEAD - 1) * 2]);
        // de golpe al triple y de vuelta: nunca se pasa, y no hace falta cortar ninguna punta
        let mut sig = wave(0.3, 4800);
        sig.extend(wave(3., 9600));
        sig.extend(wave(0.3, 48000));
        let out = run(&sig);
        assert!(out.iter().all(|s| s.abs() <= CEILING));
        // la distorsión: lo que sobra al sacarle el seno puro, en la parte fuerte y ya estable
        let part: Vec<f32> = out[2 * 9600..2 * 14400].iter().step_by(2).copied().collect();
        let (mut a, mut b) = (0f64, 0f64);
        for (i, s) in part.iter().enumerate() {
            let w = i as f64 * 0.0576;
            (a, b) = (a + *s as f64 * w.sin(), b + *s as f64 * w.cos());
        }
        let (a, b) = (a * 2. / part.len() as f64, b * 2. / part.len() as f64);
        let rest = part.iter().enumerate().map(|(i, s)| (*s as f64 - a * (i as f64 * 0.0576).sin() - b * (i as f64 * 0.0576).cos()).powi(2)).sum::<f64>() / part.len() as f64;
        let thd = 10. * (rest / ((a * a + b * b) / 2.)).log10();
        println!("VER distorsion {thd:.1} dB, nivel {:.2}", (a * a + b * b).sqrt());
        assert!(thd < -30., "{thd}"); // cortando la punta da -7
        // y después vuelve a su volumen
        let end = out[out.len() - 9600..].iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((end - 0.3).abs() < 0.001, "{end}");
        let t = std::time::Instant::now();
        run(&wave(0.5, 480_000));
        println!("VER 10 s de audio en {:?}", t.elapsed());
    }

    #[test]
    fn sidechain_ducks() {
        let (mut st, key) = (State::default(), vec![1f32; BLOCK]);
        let fx = AudioFx::Compressor { ratio: 32., threshold: -30., attack: 1., release: 60., gain: 0., sidechain: 7 };
        let mut buf = vec![];
        for _ in 0..20 {
            buf = vec![0.1f32; BLOCK];
            st.process(&fx, &mut buf, |id| (id == 7).then_some(&key[..]));
        }
        assert!(buf[BLOCK - 1] < 0.01);
    }

    #[test]
    fn equalizer_touches_its_band() {
        near(run(AudioFx::Eq3 { low: -20., mid: 0., high: 0. }, 60., 0.5), -17.9, 0.5); // el resto se cuela por los medios, por el desfase: en OBS también
        near(run(AudioFx::Eq3 { low: 0., mid: 0., high: -20. }, 15000., 0.5), -26., 3.);
        near(run(AudioFx::Eq3 { low: 0., mid: 0., high: -20. }, 60., 0.5), -6., 0.5);
    }

    #[test]
    fn rnnoise_removes_noise() {
        let (mut st, mut seed, mut before, mut after) = (State::default(), 1u32, 0., 0.);
        let mut low = 0f32;
        for b in 0..300 {
            let mut buf: Vec<f32> = (0..BLOCK)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let white = seed as f32 / u32::MAX as f32 * 0.02 - 0.01;
                    low += 0.1 * (white - low); // como un ventilador: más graves que agudos
                    low
                })
                .collect();
            let energy = |b: &[f32]| b.iter().map(|s| s * s).sum::<f32>();
            let was = energy(&buf);
            st.process(&AudioFx::NoiseSuppress, &mut buf, |_| None);
            if b > 100 {
                before += was;
                after += energy(&buf);
            }
        }
        assert!(after < before / 30., "{after} de {before}");
    }
}
