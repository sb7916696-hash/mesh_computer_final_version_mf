//! What the user lets Mesh move: the kinds known to be safe, or everything.
//!
//! "Everything" does not guess which programs can run elsewhere. It tries, with
//! the original paused here, and learns from what happens (see `app_rules`): a
//! program that fails elsewhere carries on here and is left alone for longer
//! each time, one that is slower there stays while this laptop is idle.

use std::path::Path;

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, System};

const FILE: &str = "moving.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Moving {
    /// Any program a person starts, not only the kinds known to be safe.
    pub everything: bool,
    /// Also while this laptop has room to run it.
    pub when_idle: bool,
}

impl Default for Moving {
    fn default() -> Self {
        Self { everything: true, when_idle: false }
    }
}

impl Moving {
    pub fn load(data_dir: &Path) -> Self {
        std::fs::read(data_dir.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(self, data_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        std::fs::write(data_dir.join(FILE), serde_json::to_vec(&self)?)
    }
}

/// Whether a person typed or opened this program, looking past launchers that
/// only start the real one (`py`, and the packaged `python`).
pub(crate) fn by_person(sys: &System, pid: Pid) -> bool {
    let mut child = sys.process(pid);
    for _ in 0..4 {
        let Some(parent) = child.and_then(|c| c.parent()).and_then(|p| sys.process(p)) else {
            return false;
        };
        let name = parent.name().to_string_lossy();
        if crate::auto_offload::started_by_person(&name) {
            return true;
        }
        let launcher = name.eq_ignore_ascii_case("py.exe")
            || parent.exe().is_some_and(crate::auto_offload::is_packaged);
        if !launcher {
            return false;
        }
        child = Some(parent);
    }
    false
}

/// Commands that belong to an editor or assistant, or that change what is
/// installed on this laptop.
const BELONGS_HERE: &[&str] = &[
    ".gemini", "mcp", "vscode", "antigravity", "npm-cli.js", "npx-cli.js", "yarn.js", "pnpm.cjs", "corepack",
    r"\mesh-tasks\",
];

/// Setup programs change the laptop they run on, so they run where they were
/// started.
const SETUP_WORDS: &[&str] = &["setup", "install", "unins", "update", "patch"];

/// Whether a console program may be tried elsewhere in "everything" mode.
pub(crate) fn anything(exe: &Path, args: &[String]) -> bool {
    let name = exe.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let lower: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
    let interpreter = name.starts_with("python") || ["node", "ruby", "irb", "deno", "bun", "jshell"].contains(&&*name);
    let package_tool = lower.windows(2).any(|w| w[0] == "-m" && ["pip", "venv", "ensurepip", "virtualenv"].contains(&&*w[1]));
    // These change what is installed or published, or sign in.
    let keeps_house = ["cargo", "dotnet", "go"].contains(&&*name)
        && lower.iter().find(|a| !a.starts_with(['-', '+'])).is_some_and(|a| {
            ["install", "uninstall", "login", "logout", "owner", "yank", "update", "tool", "workload", "nuget", "dev-certs"].contains(&&**a) || (name == "cargo" && a == "publish")
        });
    // A build folder that was set up here names this laptop's folders in full.
    let set_up_here = name == "ninja" || (name == "cmake" && lower.first().is_some_and(|a| a == "--build" || a == "--install"));
    !crate::guest::stays(exe)
        && !keeps_house
        && !set_up_here
        && !SETUP_WORDS.iter().any(|word| name.contains(word))
        // With nothing to run it is a prompt to type code at, which only
        // behaves like one in its own terminal.
        && !(interpreter && args.is_empty())
        && !package_tool
        && !crate::auto_offload::holds_a_pipe(args)
        && !lower.iter().any(|a| {
            let a = a.replace('/', "\\");
            BELONGS_HERE.iter().any(|word| a.contains(word))
        })
}

/// Programs with a window that hold an account, a call or sound: opened on
/// another laptop they would be signed out or silent.
const PERSONAL_WINDOWS: &[&str] = &[
    "discord", "slack", "teams", "ms-teams", "whatsapp", "telegram", "signal", "spotify", "vlc", "steam",
    "epicgameslauncher", "onedrive", "dropbox", "googledrivefs", "outlook", "thunderbird", "zoom", "obs64",
    "firefox", "brave", "opera", "vivaldi", "keepass", "bitwarden", "1password",
];

/// Whether a program with a window may be opened elsewhere without being
/// chosen by name. Only one already known to be heavy is worth it.
pub(crate) fn heavy_window(exe: &Path, app: &crate::app_rules::AppRecord) -> bool {
    let name = exe.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    app.runs > 0
        && app.peak_memory_bytes >= 512 * 1024 * 1024
        && app.peak_cpu_percent >= 50.0
        && !PERSONAL_WINDOWS.contains(&&*name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_is_remembered() {
        let dir = std::env::temp_dir().join(format!("mesh-moving-{}", uuid::Uuid::new_v4().simple()));
        assert_eq!(Moving::load(&dir), Moving::default());
        let wish = Moving { everything: false, when_idle: true };
        wish.save(&dir).unwrap();
        assert_eq!(Moving::load(&dir), wish);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn everything_covers_programs_nobody_listed() {
        let can = |exe: &str, args: &[&str]| {
            anything(Path::new(exe), &args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        assert!(can(r"D:\tools\crunch.exe", &[]), "without arguments too");
        assert!(can(r"C:\py\python.exe", &["-c", "print(1)"]));
        assert!(can(r"C:\py\python.exe", &["-m", "http.server"]), "servers are reached through their port");
        assert!(can(r"C:\node\node.exe", &["server.js"]));
        assert!(!can(r"C:\py\python.exe", &[]));
        assert!(!can(r"C:\py\python.exe", &["-m", "pip", "install", "x"]));
        assert!(!can(r"C:\Git\cmd\git.exe", &["push"]));
        assert!(!can(r"C:\Windows\System32\where.exe", &["x"]));
        assert!(!can(r"D:\Downloads\AppSetup.exe", &[]));
        assert!(!can(r"C:\node\node.exe", &[r"C:\Program Files\nodejs\node_modules\npm\bin\npm-cli.js", "ci"]));
        assert!(!can(r"C:\x\tool.exe", &["--stdio"]));
        assert!(can(r"C:\cargo\bin\cargo.exe", &["build", "--release"]));
        assert!(!can(r"C:\cargo\bin\cargo.exe", &["install", "x"]));
        assert!(can(r"C:\cmake\cmake.exe", &["-B", "build"]));
        assert!(!can(r"C:\cmake\cmake.exe", &["--build", "build"]));
    }
}
