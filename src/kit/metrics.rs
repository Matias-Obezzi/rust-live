//! Cuánto consume cada parte: CPU, memoria y lo que manda por la red. Lo muestra /metricas.
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::*;

fn secs(f: FILETIME) -> f64 {
    ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7 // de a 100 ns
}

/// Segundos de CPU que usó desde que arrancó y memoria en uso.
fn process(pid: u32) -> Option<(f64, usize)> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let [mut a, mut b, mut kernel, mut user] = [FILETIME::default(); 4];
        let ok = GetProcessTimes(h, &mut a, &mut b, &mut kernel, &mut user).is_ok();
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        let _ = GetProcessMemoryInfo(h, &mut m, size_of_val(&m) as u32);
        let _ = CloseHandle(h);
        (ok && b.dwHighDateTime == 0).then(|| (secs(kernel) + secs(user), m.WorkingSetSize))
    }
}

/// De un valor que crece, cuánto por segundo desde la vez anterior; la primera vez, nada.
fn rate(before: &mut HashMap<String, (Instant, f64)>, key: String, v: f64) -> Option<f64> {
    let (t, old) = before.insert(key, (Instant::now(), v))?;
    let dt = t.elapsed().as_secs_f64();
    (dt > 0. && v >= old).then(|| (v - old) / dt)
}

fn round1(v: f64) -> f64 {
    (v * 10.).round() / 10.
}

/// `parts`: [nombre, detalle, pid, bytes mandados o nulo].
pub fn measure(parts: &[Value]) -> Value {
    static BEFORE: Mutex<Option<HashMap<String, (Instant, f64)>>> = Mutex::new(None);
    let mut guard = BEFORE.lock();
    let before = guard.get_or_insert_default();
    let cores = std::thread::available_parallelism().map_or(1, |c| c.get());
    let (mut rows, mut cpu, mut ram) = (vec![], None, 0);
    for p in parts {
        let Some((pid, (used, mem))) = p[2].as_u64().and_then(|pid| Some((pid, process(pid as u32)?))) else { continue };
        // como el Administrador de tareas: % de toda la PC
        let c = rate(before, format!("cpu {pid}"), used).map(|r| round1(r / cores as f64 * 100.));
        let k = p[3].as_f64().and_then(|b| rate(before, format!("red {}", p[0]), b)).map(|r| (r * 8. / 1000.).round() as i64);
        ram += mem;
        if let Some(c) = c {
            cpu = Some(round1(cpu.unwrap_or(0.) + c));
        }
        rows.push(json!({ "nombre": p[0], "detalle": p[1], "pid": pid, "ram": mem, "cpu": c, "kbps": k }));
    }
    let (mut idle, mut kernel, mut user) = Default::default();
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe {
        let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
        let _ = GlobalMemoryStatusEx(&mut m);
    }
    let idle = rate(before, "ocio".into(), secs(idle));
    let all = rate(before, "total".into(), secs(kernel) + secs(user)).filter(|t| *t > 0.);
    let pc = idle.zip(all).map(|(i, t)| round1((1. - i / t).max(0.) * 100.));
    json!({ "partes": rows, "total": { "cpu": cpu, "ram": ram }, "pc": { "cpu": pc, "ram": m.ullTotalPhys - m.ullAvailPhys, "ram_total": m.ullTotalPhys }, "nucleos": cores })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_this_process_the_second_time() {
        let parts = [json!(["Yo", "", std::process::id(), 1000]), json!(["Nadie", "", null, null])];
        let v = measure(&parts);
        assert!(v["partes"].as_array().unwrap().len() == 1 && v["partes"][0]["cpu"].is_null());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let v = measure(&parts);
        assert!(v["partes"][0]["cpu"].is_number() && v["partes"][0]["kbps"] == 0 && v["pc"]["ram_total"].as_u64() > Some(0));
    }
}
