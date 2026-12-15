//! Que una parte que falla no arrastre a las demás: hilos que vuelven a arrancar solos.
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// Se abrió después de caerse varias veces seguidas: sin plugins ni páginas web, que son código de otros.
pub fn mode() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::args().any(|a| a == "--seguro"))
}

/// Cuánto esperar antes de volver a arrancar algo que se cayó: 1 s si venía andando bien, si no el doble cada vez.
pub fn next_wait(lasted: Duration, last: Duration) -> Duration {
    if lasted >= Duration::from_secs(60) { Duration::from_secs(1) } else { (last * 2).clamp(Duration::from_secs(1), Duration::from_secs(60)) }
}

/// Corre `f` en su hilo hasta que termine bien. Si se cae, queda en el log (panic hook) y vuelve a arrancar.
pub fn keep(name: &'static str, f: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let mut wait = Duration::ZERO;
        loop {
            let start = Instant::now();
            if catch(&f).is_some() {
                return;
            }
            wait = next_wait(start.elapsed(), wait);
            crate::log(&format!("{name}: se cayó y vuelve a arrancar en {} s.", wait.as_secs()));
            std::thread::sleep(wait);
        }
    });
}

/// `None` si se cayó.
pub fn catch<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).ok()
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    #[test]
    fn waits_longer_each_time_and_forgives() {
        let s = Duration::from_secs;
        let mut w = s(0);
        let all: Vec<u64> = (0..8).map(|_| { w = next_wait(s(3), w); w.as_secs() }).collect();
        assert_eq!(all, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(next_wait(s(61), s(60)), s(1));
    }

    #[test]
    fn a_thread_that_panics_comes_back() {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        keep("prueba", || assert!(RUNS.fetch_add(1, SeqCst) > 0));
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(RUNS.load(SeqCst), 2);
    }
}
