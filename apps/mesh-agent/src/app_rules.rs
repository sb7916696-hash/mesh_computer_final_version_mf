//! What the mesh remembers about each program on this device: how heavy it has
//! been, and whether the user lets it be moved.
//!
//! A program's memory use is tiny at the moment it starts, which is the only
//! moment it can be moved. Remembering the peak from earlier runs is what lets
//! the watcher act at launch instead of after the laptop is already stuck.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Programs lighter than this are not worth remembering.
const REMEMBER_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppRule {
    /// Move only the kinds of job the mesh knows are safe to move.
    #[default]
    Auto,
    /// The user says this command-line program may also be moved.
    Allow,
    /// As `Allow`, and even while this laptop has room for it.
    Always,
    /// Never touch this program.
    Never,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRecord {
    pub name: String,
    pub rule: AppRule,
    pub peak_memory_bytes: u64,
    pub peak_cpu_percent: f32,
    pub last_seen_ms: i64,
    /// Completed runs and how long they took on average.
    pub runs: u32,
    pub avg_duration_s: f64,
    /// Runs another laptop finished, and how long those took on average.
    pub moved_runs: u32,
    pub avg_moved_s: f64,
    /// Moves that failed since the last one that worked.
    pub failed_moves: u32,
    pub last_failed_ms: i64,
}

impl AppRecord {
    /// After two failures in a row a program is left here, for a day, then two
    /// days, and so on, in case what stopped it has changed.
    pub fn resting(&self, now_ms: i64) -> bool {
        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        self.failed_moves >= 2 && now_ms - self.last_failed_ms < DAY_MS * i64::from(self.failed_moves.min(31) - 1)
    }

    /// Whether moving it from an idle laptop is likely to save time. Unknown
    /// programs are given a chance; that is how they become known.
    pub fn worth_it_when_idle(&self) -> bool {
        let short = self.runs > 0 && self.avg_duration_s < 5.0;
        let slower = self.runs > 0 && self.moved_runs > 0 && self.avg_moved_s > self.avg_duration_s * 1.25;
        !short && !slower
    }
}

#[derive(Debug)]
pub struct AppBook {
    path: PathBuf,
    apps: Mutex<(HashMap<String, AppRecord>, bool)>,
}

impl AppBook {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("apps.json");
        let list: Vec<AppRecord> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let apps = list.into_iter().map(|a| (a.name.clone(), a)).collect();
        Self {
            path,
            apps: Mutex::new((apps, false)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (HashMap<String, AppRecord>, bool)> {
        self.apps.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn rule(&self, name: &str) -> AppRule {
        self.lock()
            .0
            .get(&name.to_ascii_lowercase())
            .map(|a| a.rule)
            .unwrap_or_default()
    }

    /// The most memory this program has been seen to use, or zero.
    pub fn expected_memory(&self, name: &str) -> u64 {
        self.lock()
            .0
            .get(&name.to_ascii_lowercase())
            .map_or(0, |a| a.peak_memory_bytes)
    }

    pub fn observe(&self, name: &str, memory: u64, cpu: f32, now_ms: i64) {
        let name = name.to_ascii_lowercase();
        let mut guard = self.lock();
        let (apps, dirty) = &mut *guard;
        if !apps.contains_key(&name) && memory < REMEMBER_BYTES && cpu < 20.0 {
            return;
        }
        let record = apps.entry(name.clone()).or_insert_with(|| AppRecord {
            name,
            ..Default::default()
        });
        record.last_seen_ms = now_ms;
        if memory > record.peak_memory_bytes {
            record.peak_memory_bytes = memory;
            *dirty = true;
        }
        if cpu > record.peak_cpu_percent {
            record.peak_cpu_percent = cpu;
            *dirty = true;
        }
    }

    /// A remembered program ended after `seconds`.
    pub fn finished(&self, name: &str, seconds: f64) {
        let mut guard = self.lock();
        let (apps, dirty) = &mut *guard;
        if let Some(app) = apps.get_mut(&name.to_ascii_lowercase()) {
            app.runs += 1;
            app.avg_duration_s += (seconds - app.avg_duration_s) / f64::from(app.runs);
            *dirty = true;
        }
    }

    /// A move ended after `seconds`; `worked` if the other laptop finished it.
    pub fn moved(&self, name: &str, worked: bool, seconds: f64, now_ms: i64) {
        let name = name.to_ascii_lowercase();
        let mut guard = self.lock();
        let (apps, dirty) = &mut *guard;
        let app = apps.entry(name.clone()).or_insert_with(|| AppRecord { name, last_seen_ms: now_ms, ..Default::default() });
        if worked {
            app.failed_moves = 0;
            app.moved_runs += 1;
            app.avg_moved_s += (seconds - app.avg_moved_s) / f64::from(app.moved_runs);
        } else {
            app.failed_moves += 1;
            app.last_failed_ms = now_ms;
        }
        *dirty = true;
    }

    pub fn get(&self, name: &str) -> Option<AppRecord> {
        self.lock().0.get(&name.to_ascii_lowercase()).cloned()
    }

    pub fn set_rule(&self, name: &str, rule: AppRule) -> std::io::Result<()> {
        let name = name.trim().to_ascii_lowercase();
        {
            let mut guard = self.lock();
            let (apps, dirty) = &mut *guard;
            apps.entry(name.clone())
                .or_insert_with(|| AppRecord {
                    name,
                    ..Default::default()
                })
                .rule = rule;
            *dirty = true;
        }
        self.save()
    }

    /// Heaviest first.
    pub fn list(&self) -> Vec<AppRecord> {
        let mut list: Vec<AppRecord> = self.lock().0.values().cloned().collect();
        list.sort_by(|a, b| b.peak_memory_bytes.cmp(&a.peak_memory_bytes));
        list
    }

    pub fn save(&self) -> std::io::Result<()> {
        let mut guard = self.lock();
        if !guard.1 {
            return Ok(());
        }
        let list: Vec<&AppRecord> = guard.0.values().collect();
        let bytes = serde_json::to_vec_pretty(&list)?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, bytes)?;
        guard.1 = false;
        Ok(())
    }
}

/// Whether the executable is a command-line program, read from its PE header.
/// A program with windows may hold unsaved work, so it is never moved.
pub fn is_console_program(path: &Path) -> bool {
    let mut head = vec![0u8; 4096];
    let Ok(read) = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) else {
        return false;
    };
    head.truncate(read);
    let word = |at: usize| head.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    if head.get(..2) != Some(b"MZ") {
        return false;
    }
    let (Some(low), Some(high)) = (word(0x3c), word(0x3e)) else {
        return false;
    };
    let pe = (u32::from(high) << 16 | u32::from(low)) as usize;
    if pe > head.len() || head.get(pe..pe + 4) != Some(b"PE\0\0") {
        return false;
    }
    // Signature (4) + COFF header (20) + Subsystem at optional header offset 68.
    word(pe + 92) == Some(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heavy_program_is_remembered_with_its_rule() {
        let dir = std::env::temp_dir().join(format!("mesh-apps-{}", uuid::Uuid::new_v4().simple()));
        let book = AppBook::load(&dir);
        book.observe("tiny.exe", 1024, 1.0, 1);
        book.observe("Heavy.exe", 900 * 1024 * 1024, 80.0, 2);
        book.set_rule("heavy.exe", AppRule::Never).expect("save");

        let again = AppBook::load(&dir);
        assert_eq!(again.rule("HEAVY.EXE"), AppRule::Never);
        assert_eq!(again.expected_memory("heavy.exe"), 900 * 1024 * 1024);
        assert_eq!(again.list().len(), 1, "light programs are not recorded");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn moves_that_fail_or_waste_time_are_learned_from() {
        let dir = std::env::temp_dir().join(format!("mesh-apps-{}", uuid::Uuid::new_v4().simple()));
        let book = AppBook::load(&dir);
        const DAY: i64 = 24 * 60 * 60 * 1000;
        book.moved("a.exe", false, 1.0, 0);
        assert!(!book.get("a.exe").unwrap().resting(1), "one failure may be bad luck");
        book.moved("a.exe", false, 1.0, 0);
        assert!(book.get("a.exe").unwrap().resting(1));
        assert!(!book.get("a.exe").unwrap().resting(DAY + 1), "tried again later");
        book.moved("a.exe", false, 1.0, DAY);
        assert!(book.get("a.exe").unwrap().resting(2 * DAY + 1), "and left longer each time");
        book.moved("a.exe", true, 10.0, 3 * DAY);
        assert!(!book.get("a.exe").unwrap().resting(3 * DAY));

        let app = |here: f64, there: f64| AppRecord { runs: 1, avg_duration_s: here, moved_runs: 1, avg_moved_s: there, ..Default::default() };
        assert!(AppRecord::default().worth_it_when_idle());
        assert!(app(30.0, 20.0).worth_it_when_idle());
        assert!(!app(30.0, 60.0).worth_it_when_idle());
        assert!(!app(2.0, 1.0).worth_it_when_idle());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(windows)]
    fn command_line_and_window_programs_are_told_apart() {
        let system = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"));
        assert!(is_console_program(&system.join("System32").join("where.exe")));
        assert!(!is_console_program(&system.join("System32").join("notepad.exe")));
    }
}
