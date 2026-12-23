//! Mesure du lancement (`MC_BENCH=1`, et `T0` = heure du clic en secondes, posée par le
//! lanceur). La page est « utilisable » quand elle a reçu l'état et demande la liste des
//! réunions ; on note alors le temps, puis la mémoire (PSS) de l'appli et de ses processus
//! WebKit, et on quitte.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static DONE: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    std::env::var_os("MC_BENCH").is_some()
}

fn since_t0() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
    let t0: f64 = std::env::var("T0").ok().and_then(|v| v.parse().ok()).unwrap_or(now);
    now - t0
}

/// Mémoire (PSS, Mo) de ce processus et de tous ses descendants, par nom de programme.
#[cfg(target_os = "linux")]
fn memory() -> BTreeMap<String, u64> {
    use std::fs;

    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        if let Some(ppid) = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1)) {
            children.entry(ppid.parse().unwrap_or(0)).or_default().push(pid);
        }
    }
    let mut out = BTreeMap::new();
    let mut todo = vec![std::process::id()];
    while let Some(pid) = todo.pop() {
        todo.extend(children.get(&pid).cloned().unwrap_or_default());
        let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
        let pss = fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
            .ok()
            .and_then(|s| {
                s.lines().find(|l| l.starts_with("Pss:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            })
            .unwrap_or(0);
        *out.entry(comm).or_default() += pss / 1024;
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn memory() -> BTreeMap<String, u64> {
    BTreeMap::new()
}

/// Appelé à chaque commande de la page : la première demande de la liste des réunions marque
/// le moment où la page est utilisable.
pub fn on_command(cmd: &str, app: &tauri::AppHandle) {
    if !enabled() || cmd != "meetings" || DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let usable = since_t0();
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500)); // la page se stabilise
        let mem = memory();
        let total: u64 = mem.values().sum();
        println!("BENCH usable={usable:.3} total_mo={total} {mem:?}");
        app.exit(0);
    });
}
