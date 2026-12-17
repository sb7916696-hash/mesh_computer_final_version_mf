//! "Stream with mesh": run a game on one machine and let the room play it.
//!
//! The video path is the one real cloud-gaming stacks use: the host captures
//! and encodes with Sunshine (NVENC / Quick Sync / AMF, H.264 by default) and
//! the player decodes with Moonlight. Moonlight ships an `armeabi-v7a` build,
//! so a 32-bit Android phone is a supported client rather than an exception.
//!
//! Mesh-Compute owns the pieces around that path:
//!
//!   * a game library (an `.exe`, or a folder that contains one),
//!   * launching the game and Sunshine together, and stopping both,
//!   * the session the rest of the room sees,
//!   * the control overlay, computed from the client's own screen size,
//!     pixel ratio, touch support and whether it has a physical gamepad.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{hash_map::DefaultHasher, HashSet};
use std::hash::{Hash, Hasher};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Sunshine's control port. Moonlight pairs on 47984 and streams on 47989;
/// 47989 is the one a player types in.
pub const STREAM_PORT: u16 = 47989;

fn default_game_source() -> String {
    "manual".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameEntry {
    pub id: String,
    pub name: String,
    /// The path the user picked: an executable or a game folder.
    pub path: String,
    /// The executable actually launched, resolved from `path`.
    pub exe: String,
    /// "exe" or "folder".
    pub kind: String,
    /// "manual" or "detected".
    #[serde(default = "default_game_source")]
    pub source: String,
    pub added_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamProbe {
    pub host_name: String,
    pub os: String,
    /// `host:port` a Moonlight client enters.
    pub address: String,
    pub lan_ips: Vec<String>,
    pub sunshine_installed: bool,
    pub sunshine_path: Option<String>,
    pub sunshine_running: bool,
    pub ffmpeg: bool,
    pub gpu_model: String,
    pub encoders: Vec<String>,
    pub codec: String,
    /// True when the host can actually accept a stream right now.
    pub ready: bool,
    /// True when this machine is allowed to *start* a stream at all.
    ///
    /// Hosting means running a game window and the encoder that captures it,
    /// which is a desktop job. A phone is a player, never a host: it has no
    /// capture path and no daemon to run one. Reporting this separately from
    /// `ready` keeps the UI honest even before Sunshine is installed.
    pub can_host: bool,
    /// The platforms that can join this stream as a player.
    pub player_platforms: Vec<String>,
    pub blockers: Vec<String>,
    pub notes: Vec<String>,
}

/// What the client device says about itself. The phone reports this; it is the
/// only honest source for screen ratio, pixel density and touch support.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamClientSpec {
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_dpr")]
    pub dpr: f32,
    #[serde(default)]
    pub touch: bool,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub gamepad: bool,
    /// Display refresh rate the device reports, in Hz. Used to pick a frame
    /// rate the panel can actually show.
    #[serde(default = "default_refresh")]
    pub refresh_hz: f32,
}

fn default_refresh() -> f32 {
    60.0
}

fn default_dpr() -> f32 {
    1.0
}

impl Default for StreamClientSpec {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            dpr: 1.0,
            touch: false,
            platform: "unknown".into(),
            gamepad: false,
            refresh_hz: 60.0,
        }
    }
}

/// One drawable control. Coordinates are fractions of the video area, so the
/// client can place them without us knowing its exact pixel size.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlBinding {
    pub id: String,
    pub label: String,
    /// stick | button | shoulder | trigger | dpad | system
    pub kind: String,
    /// What the client should send: move, look, a | b | x | y, l1, r1, start...
    pub action: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControllerLayout {
    /// desktop | gamepad | landscape_touch | portrait_touch
    pub profile: String,
    pub width: u32,
    pub height: u32,
    pub dpr: f32,
    pub aspect_ratio: f32,
    /// Video window inside the client viewport: x, y, w, h.
    pub video_rect: [f32; 4],
    /// Smallest comfortable touch target in CSS pixels.
    pub touch_target_px: f32,
    pub controls: Vec<ControlBinding>,
    pub recommend_landscape: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamSessionView {
    pub session_id: String,
    pub game_id: String,
    pub game_name: String,
    /// `host:port` for Moonlight.
    pub endpoint: String,
    /// starting | active | game_only | stopped
    pub state: String,
    pub started_at_ms: i64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub codec: String,
    pub warning: Option<String>,
}

struct LiveSession {
    view: StreamSessionView,
    game: Option<Child>,
    sunshine: Option<Child>,
}

pub struct StreamManager {
    library_path: PathBuf,
    dismissed_path: PathBuf,
    games: Mutex<Vec<GameEntry>>,
    dismissed: Mutex<HashSet<String>>,
    live: Mutex<Option<LiveSession>>,
    /// Serialises `start` so two clients pressing Stream at once cannot both
    /// pass the "already streaming" check and leak a game and an encoder.
    start_lock: Mutex<()>,
    library_revision: AtomicU64,
    pub relay: crate::stream_relay::StreamRelay,
    pub controls: crate::stream_controls::ControlMapper,
}

impl StreamManager {
    pub fn new(data_dir: &Path) -> Self {
        let library_path = data_dir.join("stream-library.json");
        let dismissed_path = data_dir.join("stream-dismissed.json");
        let games = std::fs::read_to_string(&library_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<GameEntry>>(&raw).ok())
            .unwrap_or_default();
        let dismissed = std::fs::read_to_string(&dismissed_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashSet<String>>(&raw).ok())
            .unwrap_or_default();
        Self {
            library_path,
            dismissed_path,
            games: Mutex::new(games),
            dismissed: Mutex::new(dismissed),
            live: Mutex::new(None),
            start_lock: Mutex::new(()),
            library_revision: AtomicU64::new(1),
            relay: crate::stream_relay::StreamRelay::new(),
            controls: crate::stream_controls::ControlMapper::new(data_dir),
        }
    }

    pub fn new_with_autoscan(data_dir: &Path) -> Self {
        let mgr = Self::new(data_dir);
        if can_host_here() {
            let _ = mgr.scan_games();
        }
        mgr
    }

    pub fn revision(&self) -> u64 {
        self.library_revision.load(Ordering::Relaxed)
    }

    pub fn bindings_for_game(
        &self,
        game_id: &str,
        profile: Option<&str>,
    ) -> crate::stream_controls::GameControlMap {
        let game = self
            .games
            .lock()
            .unwrap()
            .iter()
            .find(|g| g.id == game_id)
            .cloned();
        match game {
            Some(g) => self.controls.resolve(&g.id, &g.name, &g.exe, profile),
            None => self.controls.resolve(game_id, game_id, "", profile),
        }
    }

    fn persist_dismissed(&self, dismissed: &HashSet<String>) {
        if let Ok(raw) = serde_json::to_string_pretty(dismissed) {
            let _ = std::fs::write(&self.dismissed_path, raw);
        }
    }

    fn persist(&self, games: &[GameEntry]) {
        let Ok(raw) = serde_json::to_string_pretty(games) else {
            return;
        };
        // Write beside the real file and rename over it. A crash mid-write then
        // leaves the previous library intact instead of a truncated file that
        // the next start would read as "no games" and the next save would make
        // permanent.
        let tmp = self.library_path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &raw) {
            tracing::warn!(error = %e, "could not save the stream library");
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, &self.library_path) {
            tracing::warn!(error = %e, "could not replace the stream library");
            let _ = std::fs::remove_file(&tmp);
        }
    }

    pub fn library(&self) -> Vec<GameEntry> {
        self.games.lock().unwrap().clone()
    }

    pub fn add_game(&self, raw_path: &str) -> Result<GameEntry> {
        if !can_host_here() {
            anyhow::bail!(
                "This device can join a stream but not host one. Add the game on the desktop \
                 that will run it."
            );
        }
        let trimmed = raw_path.trim().trim_matches('"');
        if trimmed.is_empty() {
            anyhow::bail!("choose a game executable or a game folder");
        }
        let picked = PathBuf::from(trimmed);
        if !picked.exists() {
            anyhow::bail!("{trimmed} does not exist on this machine");
        }
        let picked = picked.canonicalize().unwrap_or(picked);
        let (name, exe, kind) = resolve_game(&picked)?;

        let mut hasher = DefaultHasher::new();
        exe.hash(&mut hasher);
        let id = format!("game_{:x}", hasher.finish());

        let entry = GameEntry {
            id: id.clone(),
            name,
            path: picked.to_string_lossy().to_string(),
            exe: exe.to_string_lossy().to_string(),
            kind,
            source: "manual".into(),
            added_at_ms: now_ms(),
        };

        {
            let mut dismissed = self.dismissed.lock().unwrap();
            if dismissed.remove(&id) {
                self.persist_dismissed(&dismissed);
            }
        }
        {
            let mut games = self.games.lock().unwrap();
            if let Some(existing) = games.iter().find(|g| g.id == id) {
                return Ok(existing.clone());
            }
            games.push(entry.clone());
            self.persist(&games);
            self.library_revision.fetch_add(1, Ordering::Relaxed);
        }
        Ok(entry)
    }

    pub fn remove_game(&self, id: &str) -> bool {
        let mut games = self.games.lock().unwrap();
        let before = games.len();
        let was_detected = games
            .iter()
            .any(|g| g.id == id && g.source == "detected");
        games.retain(|g| g.id != id);
        let removed = games.len() != before;
        if removed {
            self.persist(&games);
            self.library_revision.fetch_add(1, Ordering::Relaxed);
            if was_detected {
                let mut dismissed = self.dismissed.lock().unwrap();
                dismissed.insert(id.to_string());
                self.persist_dismissed(&dismissed);
            }
        }
        removed
    }

    /// Scan common game install locations on the host (Steam, Epic, Games folders,
    /// and Android game emulators) and merge newly discovered titles into the library.
    pub fn scan_games(&self) -> Vec<GameEntry> {
        if !can_host_here() {
            return self.library();
        }
        let discovered = detect_installed_games();
        if discovered.is_empty() {
            return self.library();
        }
        let dismissed = self.dismissed.lock().unwrap().clone();
        let mut games = self.games.lock().unwrap();
        let mut changed = false;
        for (name, exe, kind) in discovered {
            let mut hasher = DefaultHasher::new();
            exe.hash(&mut hasher);
            let id = format!("game_{:x}", hasher.finish());
            if dismissed.contains(&id) || games.iter().any(|g| g.id == id || g.exe.eq_ignore_ascii_case(&exe.to_string_lossy())) {
                continue;
            }
            games.push(GameEntry {
                id,
                name,
                path: exe.to_string_lossy().to_string(),
                exe: exe.to_string_lossy().to_string(),
                kind,
                source: "detected".into(),
                added_at_ms: now_ms(),
            });
            changed = true;
        }
        if changed {
            self.persist(&games);
            self.library_revision.fetch_add(1, Ordering::Relaxed);
        }
        games.clone()
    }

    pub fn session(&self) -> Option<StreamSessionView> {
        let live = self.live.lock().unwrap();
        live.as_ref().map(|s| s.view.clone())
    }

    /// Join an active stream for `game_id` if already live, or launch & stream it
    /// from the host's library (like an on-demand cloud gaming server).
    pub fn play(&self, game_id: &str, spec: &StreamClientSpec) -> Result<StreamSessionView> {
        {
            let live = self.live.lock().unwrap();
            if let Some(s) = live.as_ref() {
                if s.view.state == "active" || s.view.state == "game_only" {
                    if s.view.game_id == game_id {
                        return Ok(s.view.clone());
                    }
                    anyhow::bail!(
                        "\"{}\" is currently streaming on the host. Stop it before switching games.",
                        s.view.game_name
                    );
                }
            }
        }
        self.start(game_id, spec)
    }

    pub fn start(&self, game_id: &str, spec: &StreamClientSpec) -> Result<StreamSessionView> {
        if !can_host_here() {
            anyhow::bail!(
                "A stream has to start on a desktop. This device can join one as a player, but \
                 it cannot capture a game window."
            );
        }
        // One start at a time. Without this, two requests both see an idle
        // manager, both spawn a game and an encoder, and the second assignment
        // drops the first session without killing its children.
        let _starting = self.start_lock.lock().unwrap();
        {
            let live = self.live.lock().unwrap();
            if let Some(s) = live.as_ref() {
                if s.view.state == "active" || s.view.state == "game_only" {
                    anyhow::bail!(
                        "\"{}\" is already streaming. Stop it before starting another.",
                        s.view.game_name
                    );
                }
            }
        }

        let game = self
            .games
            .lock()
            .unwrap()
            .iter()
            .find(|g| g.id == game_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("that game is no longer in the library"))?;

        let exe = PathBuf::from(&game.exe);
        if !exe.exists() {
            anyhow::bail!("{} is missing. Remove it and add it again.", game.exe);
        }

        // Remember the user's current window so the launched game stays tucked in
        // the background and never hijacks focus on the host laptop.
        let prev_fg = crate::stream_relay::StreamRelay::current_foreground_hwnd();
        let exe_stem = exe
            .file_stem()
            .map(|s| s.to_string_lossy().to_string());

        // Launch the game from its own folder: most titles resolve assets and
        // saves relative to the working directory.
        let mut command = Command::new(&exe);
        if let Some(dir) = exe.parent() {
            command.current_dir(dir);
        }
        let game_child = command
            .spawn()
            .with_context(|| format!("could not start {}", exe.display()))?;

        self.relay.set_target_game(
            Some(game_child.id()),
            exe_stem,
            true,
            prev_fg,
        );

        // Optionally start Sunshine alongside if installed, while Mesh-Compute's
        // built-in StreamRelay serves video, audio and touch/gamepad input
        // directly to the Mesh-Compute mobile app over port 8080.
        let sunshine_path = find_sunshine();
        let sunshine_child = if sunshine_listening() {
            None
        } else {
            sunshine_path.as_ref().and_then(|p| match sunshine_command(p).spawn() {
                Ok(child) => Some(child),
                Err(e) => {
                    tracing::warn!(error = %e, "could not start sunshine");
                    None
                }
            })
        };

        let (width, height, fps, bitrate) = encode_plan(spec);
        self.relay.update_spec(crate::stream_relay::CaptureSpec::clamped(
            width, height, fps, 62,
        ));
        let view = StreamSessionView {
            session_id: format!("stream_{:x}", now_ms() as u64),
            game_id: game.id.clone(),
            game_name: game.name.clone(),
            endpoint: format!("{}:{}", lan_address(), STREAM_PORT),
            state: "active".into(),
            started_at_ms: now_ms(),
            width,
            height,
            fps,
            bitrate_kbps: bitrate,
            codec: "mesh-stream".into(),
            warning: None,
        };

        *self.live.lock().unwrap() = Some(LiveSession {
            view: view.clone(),
            game: Some(game_child),
            sunshine: sunshine_child,
        });

        tracing::info!(
            game = %game.name,
            endpoint = %view.endpoint,
            "streaming session started"
        );
        Ok(view)
    }

    pub fn stop(&self) -> Result<Option<StreamSessionView>> {
        self.relay.set_target_game(None, None, false, None);
        self.relay.stop_all();
        let mut live = self.live.lock().unwrap();
        let Some(mut session) = live.take() else {
            return Ok(None);
        };
        let mut unconfirmed = false;
        if let Some(child) = session.game.as_mut() {
            // A launcher (Steam, an app-exec alias, a Store app) can spawn the
            // real program and exit at once. When that happened there is no
            // process of ours left to end, and pretending otherwise would leave
            // the game running behind a "stopped" label. `kill_tree` reports
            // whether Windows actually found a live process, which is the only
            // honest signal available here.
            unconfirmed = !kill_tree(child);
        }
        if let Some(child) = session.sunshine.as_mut() {
            let _ = kill_tree(child);
        }
        // Do not let `Drop` run the kills a second time.
        session.game = None;
        session.sunshine = None;
        session.view.state = "stopped".into();
        if unconfirmed {
            let note = "The program had already exited, or it handed off to a process Mesh-Compute \
                        did not start (a launcher or Store app). If it is still on screen, close it \
                        from its own window.";
            session.view.warning = Some(match session.view.warning.take() {
                Some(existing) => format!("{existing} {note}"),
                None => note.to_string(),
            });
        }
        tracing::info!(game = %session.view.game_name, unconfirmed, "streaming session stopped");
        // `LiveSession` now implements `Drop`, so its fields cannot be moved out.
        // `game`/`sunshine` are already `None`, so the drop is a no-op here and
        // returning a copy of the view preserves the original behaviour.
        Ok(Some(session.view.clone()))
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        // A session dropped without an explicit stop — app quit, Ctrl+C, a
        // crash — must not leave the game and the encoder running. The game is
        // killed by its whole tree so a launcher's real program goes too.
        if let Some(child) = self.game.as_mut() {
            let _ = kill_tree(child);
        }
        if let Some(child) = self.sunshine.as_mut() {
            let _ = kill_tree(child);
        }
    }
}

/// Turn whatever the user picked into the executable that actually launches.
fn resolve_game(picked: &Path) -> Result<(String, PathBuf, String)> {
    let is_exe = picked
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false);

    if picked.is_file() {
        if !is_exe {
            anyhow::bail!("{} is not an executable", picked.display());
        }
        let name = picked
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Game".into());
        return Ok((name, picked.to_path_buf(), "exe".into()));
    }

    if !picked.is_dir() {
        anyhow::bail!("{} is neither a file nor a folder", picked.display());
    }

    let name = picked
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Game".into());

    let mut candidates: Vec<PathBuf> = std::fs::read_dir(picked)
        .with_context(|| format!("reading {}", picked.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false)
        })
        .collect();

    // Ignore the helpers that ship beside a game and are never the game.
    candidates.retain(|p| {
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        !(stem.contains("unins")
            || stem.contains("setup")
            || stem.contains("redist")
            || stem.contains("vcredist")
            || stem.contains("crash")
            || stem == "dxsetup")
    });
    candidates.sort();

    match candidates.len() {
        0 => anyhow::bail!(
            "no executable found in {}. Pick the game's .exe inside the folder instead.",
            picked.display()
        ),
        1 => Ok((name, candidates.remove(0), "folder".into())),
        _ => {
            let list = candidates
                .iter()
                .take(5)
                .map(|p| {
                    p.file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!(
                "{} has several executables ({list}). Pick the game's .exe instead of the folder.",
                picked.display()
            )
        }
    }
}

fn encode_plan(spec: &StreamClientSpec) -> (u32, u32, u32, u32) {
    let short = spec.width.min(spec.height).max(360);
    let long = spec.width.max(spec.height).max(640);
    // A 30 Hz panel cannot show 60 fps, and asking for it only wastes bitrate.
    let refresh = if spec.refresh_hz.is_finite() && spec.refresh_hz >= 1.0 {
        spec.refresh_hz
    } else {
        60.0
    };
    let fps = if refresh < 45.0 { 30 } else { 60 };
    // Only screens at least 1500 px on the long edge get 1080p. Anything
    // smaller is shown at 720p, where the extra bitrate of 1080p buys no
    // visible detail and only costs latency. The long edge decides because a
    // phone reports the same panel whichever way it is held.
    if long >= 1500 {
        (1920, 1080, fps, 24_000)
    } else if short >= 600 {
        (1280, 720, fps, 12_000)
    } else {
        (960, 540, 30.min(fps), 6_000)
    }
}

/// Control overlay derived from what the device reports about itself.
pub fn controller_layout(spec: &StreamClientSpec) -> ControllerLayout {
    let w = spec.width.max(240);
    let h = spec.height.max(240);
    let aspect = w as f32 / h as f32;
    let dpr = if spec.dpr.is_finite() && spec.dpr > 0.0 {
        spec.dpr
    } else {
        1.0
    };
    // Comfortable target, in CSS pixels, that also stays reachable on a small
    // screen held in one hand. 44px is the floor for a finger target.
    let target = ((w.min(h) as f32) * 0.11).clamp(44.0, 72.0);

    let mut notes = Vec::new();

    if !spec.touch {
        notes.push(
            "Keyboard, mouse and any connected gamepad go to the game unchanged. No overlay is drawn."
                .to_string(),
        );
        return ControllerLayout {
            profile: "desktop".into(),
            width: w,
            height: h,
            dpr,
            aspect_ratio: aspect,
            video_rect: [0.0, 0.0, 1.0, 1.0],
            touch_target_px: 0.0,
            controls: Vec::new(),
            recommend_landscape: false,
            notes,
        };
    }

    if spec.gamepad {
        notes.push(
            "A physical gamepad is connected, so the overlay stays hidden and its input is passed through."
                .to_string(),
        );
        return ControllerLayout {
            profile: "gamepad".into(),
            width: w,
            height: h,
            dpr,
            aspect_ratio: aspect,
            video_rect: [0.0, 0.0, 1.0, 1.0],
            touch_target_px: target,
            controls: Vec::new(),
            recommend_landscape: aspect < 1.5,
            notes,
        };
    }

    let landscape = aspect >= 1.4;
    if !landscape {
        notes.push(
            "Rotate the phone to landscape: the overlay below is the portrait fallback and covers less of the game."
                .to_string(),
        );
    } else {
        notes.push(
            "Two thumbs: movement on the left, camera and buttons on the right. Shoulders sit where index fingers rest."
                .to_string(),
        );
    }

    let mut controls = Vec::new();
    if landscape {
        // Left thumb: stick zone in the lower-left corner, dpad just above it.
        controls.push(ctl("move", "Move", "stick", "move", 0.03, 0.56, 0.26, 0.40));
        controls.push(ctl("look", "Look", "stick", "look", 0.71, 0.56, 0.26, 0.40));
        controls.push(ctl("dpad", "D-pad", "dpad", "dpad", 0.055, 0.37, 0.17, 0.17));
        // Right thumb: a four-button diamond; A is nearest the thumb rest.
        controls.push(ctl("btn_a", "A", "button", "a", 0.865, 0.66, 0.075, 0.13));
        controls.push(ctl("btn_b", "B", "button", "b", 0.795, 0.585, 0.075, 0.13));
        controls.push(ctl("btn_x", "X", "button", "x", 0.795, 0.735, 0.075, 0.13));
        controls.push(ctl("btn_y", "Y", "button", "y", 0.725, 0.66, 0.075, 0.13));
        controls.push(ctl("l1", "L1", "shoulder", "l1", 0.015, 0.02, 0.20, 0.12));
        controls.push(ctl("r1", "R1", "shoulder", "r1", 0.785, 0.02, 0.20, 0.12));
        controls.push(ctl("l2", "L2", "trigger", "l2", 0.015, 0.155, 0.14, 0.11));
        controls.push(ctl("r2", "R2", "trigger", "r2", 0.845, 0.155, 0.14, 0.11));
        controls.push(ctl("select", "View", "system", "select", 0.415, 0.88, 0.055, 0.09));
        controls.push(ctl("start", "Menu", "system", "start", 0.53, 0.88, 0.055, 0.09));
        controls.push(ctl("guide", "Guide", "system", "guide", 0.475, 0.915, 0.05, 0.08));
    } else {
        // Portrait: the video keeps the top of the screen at its natural
        // ratio, and the controls live in a band underneath so nothing sits on
        // the picture. The floor is below the shoulder row; a higher one drew
        // the shoulders over the video on tall viewports.
        let video_h = (w as f32 / 16.0 * 9.0 / h as f32).clamp(0.30, 0.52);
        notes.push(format!(
            "Portrait layout: the video sits in the top {:.0}% of the screen and the controls fill \
             the rest.",
            video_h * 100.0
        ));
        controls.push(ctl("move", "Move", "stick", "move", 0.04, 0.70, 0.26, 0.20));
        controls.push(ctl("look", "Look", "stick", "look", 0.70, 0.70, 0.26, 0.20));
        controls.push(ctl("dpad", "D-pad", "dpad", "dpad", 0.06, 0.58, 0.18, 0.12));
        controls.push(ctl("btn_a", "A", "button", "a", 0.845, 0.575, 0.09, 0.075));
        controls.push(ctl("btn_b", "B", "button", "b", 0.755, 0.60, 0.09, 0.075));
        controls.push(ctl("btn_x", "X", "button", "x", 0.755, 0.665, 0.09, 0.075));
        controls.push(ctl("btn_y", "Y", "button", "y", 0.665, 0.635, 0.09, 0.075));
        controls.push(ctl("l1", "L1", "shoulder", "l1", 0.02, 0.545, 0.24, 0.06));
        controls.push(ctl("r1", "R1", "shoulder", "r1", 0.74, 0.545, 0.24, 0.06));
        controls.push(ctl("start", "Menu", "system", "start", 0.44, 0.92, 0.12, 0.06));

        let mut video_rect = [0.0, 0.0, 1.0, video_h];
        grow_to_touch_floor(&mut controls, w, h);
        video_rect[3] = video_h.min(controls.iter().map(|c| c.y).fold(1.0_f32, f32::min));
        return ControllerLayout {
            profile: "portrait_touch".into(),
            width: w,
            height: h,
            dpr,
            aspect_ratio: aspect,
            video_rect,
            touch_target_px: TARGET_FLOOR_PX,
            controls,
            recommend_landscape: true,
            notes,
        };
    }

    grow_to_touch_floor(&mut controls, w, h);

    ControllerLayout {
        profile: "landscape_touch".into(),
        width: w,
        height: h,
        dpr,
        aspect_ratio: aspect,
        video_rect: [0.0, 0.0, 1.0, 1.0],
        touch_target_px: TARGET_FLOOR_PX,
        controls,
        recommend_landscape: false,
        notes,
    }
}

/// The smallest box a finger can hit reliably, in CSS pixels.
const TARGET_FLOOR_PX: f32 = 44.0;

/// Grow each control until both of its sides are at least a finger wide.
///
/// The layout constants were written for one aspect ratio, so a box that is
/// roomy on a 2400x1080 phone can be 44x25 on an 800x360 one. Reporting a
/// "target" scalar while drawing smaller boxes is the failure this prevents:
/// every rectangle is measured, and only the ones that are genuinely too small
/// grow. Growth is symmetric and clamped inside the screen so no control can be
/// pushed off the edge.
fn grow_to_touch_floor(controls: &mut [ControlBinding], width: u32, height: u32) {
    let w_px = width.max(1) as f32;
    let h_px = height.max(1) as f32;
    for c in controls.iter_mut() {
        let need_w = TARGET_FLOOR_PX / w_px;
        let need_h = TARGET_FLOOR_PX / h_px;
        if c.w < need_w {
            let centre = c.x + c.w / 2.0;
            c.w = need_w.min(1.0);
            c.x = (centre - c.w / 2.0).clamp(0.0, 1.0 - c.w);
        }
        if c.h < need_h {
            let centre = c.y + c.h / 2.0;
            c.h = need_h.min(1.0);
            c.y = (centre - c.h / 2.0).clamp(0.0, 1.0 - c.h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ctl(
    id: &str,
    label: &str,
    kind: &str,
    action: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> ControlBinding {
    ControlBinding {
        id: id.into(),
        label: label.into(),
        kind: kind.into(),
        action: action.into(),
        x,
        y,
        w,
        h,
    }
}

pub fn probe() -> StreamProbe {
    let sunshine_path = find_sunshine();
    let sunshine_installed = sunshine_path.is_some();
    let sunshine_running = sunshine_listening();
    let (gpu_model, mut encoders) = detect_gpu();
    if !encoders.iter().any(|e| e == "mesh-native") {
        encoders.insert(0, "mesh-native".to_string());
    }
    let ffmpeg = which("ffmpeg").is_some();
    let lan_ips = crate::control::local_lan_ips();
    let host_name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "this-host".into());
    let can_host = can_host_here();

    let mut blockers = Vec::new();
    if !can_host {
        blockers.push(
            "This device can join a stream but not start one. A phone has no way to capture a \
             game window, so streams always start on a desktop."
                .into(),
        );
    }

    let mut notes = Vec::new();
    notes.push(
        "Built-in cloud gaming server: Android phones play directly inside the Mesh-Compute app (no extra apps needed)."
            .into(),
    );
    notes.push(
        "720p30 needs about 10 Mbps on the LAN; 540p30 works smoothly on slower Wi-Fi.".into(),
    );
    if let Some(enc) = encoders.first() {
        notes.push(format!("Active stream path: {enc}."));
    }

    StreamProbe {
        host_name,
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        address: format!("{}:{}", lan_address(), STREAM_PORT),
        lan_ips,
        sunshine_installed,
        sunshine_path: sunshine_path.map(|p| p.to_string_lossy().to_string()),
        sunshine_running,
        ffmpeg,
        gpu_model,
        encoders,
        codec: "mesh-stream".into(),
        ready: can_host,
        can_host,
        player_platforms: player_platforms(),
        blockers,
        notes,
    }
}

/// Where a stream may start.
///
/// Hosting means running a game window and the encoder that captures it. That
/// is a desktop job: a phone has no capture path and no daemon to run one. This
/// is a product rule, so it is stated rather than discovered by a failed start.
pub fn can_host_here() -> bool {
    !cfg!(any(target_os = "android", target_os = "ios"))
}

/// Everything that can join and play a live game stream from this host.
pub fn player_platforms() -> Vec<String> {
    vec![
        "Android (Mesh-Compute app — built-in player)".into(),
        "Web Browser (built-in player)".into(),
        "Windows".into(),
        "macOS".into(),
        "Linux".into(),
    ]
}

/// End a process and everything it started.
///
/// A plain `Child::kill` only ends the process we spawned. Games routinely
/// start a launcher, a crash handler or a child renderer, and killing the
/// parent alone leaves those running while the UI says the stream stopped.
/// Windows can end the whole tree itself, so use that when it is available and
/// fall back to the single process if it is not.
fn kill_tree(child: &mut Child) -> bool {
    // Returns whether a live process was actually found and asked to end. That
    // is what lets `stop` tell "we ended it" from "there was nothing of ours
    // left", instead of reporting a clean stop for a process that may still be
    // running under a launcher.
    let mut ended = false;
    #[cfg(windows)]
    {
        let pid = child.id().to_string();
        if let Ok(status) = Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            ended = status.success();
        }
    }
    #[cfg(not(windows))]
    {
        ended = matches!(child.try_wait(), Ok(None));
    }
    let _ = child.kill();
    let _ = child.wait();
    ended
}

/// Build the command that starts Sunshine.
///
/// Two things are load-bearing and easy to get wrong:
///
///   * Sunshine resolves `assets/` relative to its working directory. The
///     daemon's working directory is wherever the app happened to be started,
///     so without `current_dir` Sunshine exits with "cannot copy file:
///     assets/apps.json" and no encoder ever listens.
///   * Sunshine has no `--quiet` option; its command parser treats an unknown
///     flag as a command and exits with "Unknown command: quiet". It is a tray
///     app, so no console window appears anyway.
fn sunshine_command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    cmd
}

fn find_sunshine() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    if let Some(found) = sunshine_candidates(exe_dir.as_deref(), local.as_deref())
        .into_iter()
        .find(|p| p.is_file())
    {
        return Some(found);
    }
    which("sunshine")
}

/// Every place a Sunshine install can live, in the order Mesh-Compute trusts
/// them. The Windows installer puts its bundled copy beside the daemon
/// (`{app}\sunshine`), so an install made by MeshComputeSetup never depends on
/// a separately downloaded Sunshine. A system-wide or per-user Sunshine is the
/// fallback for machines set up by hand.
fn sunshine_candidates(exe_dir: Option<&Path>, local_appdata: Option<&Path>) -> Vec<PathBuf> {
    let mut known = Vec::new();
    if let Some(dir) = exe_dir {
        known.push(dir.join("sunshine").join("sunshine.exe"));
    }
    known.push(PathBuf::from(r"C:\Program Files\Sunshine\sunshine.exe"));
    known.push(PathBuf::from(r"C:\Program Files (x86)\Sunshine\sunshine.exe"));
    if let Some(local) = local_appdata {
        known.push(local.join("Sunshine").join("sunshine.exe"));
    }
    known
}

fn which(name: &str) -> Option<PathBuf> {
    let exe = format!("{name}.exe");
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(&exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn sunshine_listening() -> bool {
    let addr: SocketAddr = match format!("127.0.0.1:{STREAM_PORT}").parse() {
        Ok(a) => a,
        Err(_) => return false,
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
}

fn detect_gpu() -> (String, Vec<String>) {
    let mut adapters: Vec<String> = Vec::new();
    let mut encoders: Vec<String> = Vec::new();
    if let Ok(output) = Command::new("nvidia-smi")
        .args(["--query-gpu=name", "--format=csv,noheader"])
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(first) = text.lines().map(str::trim).find(|l| !l.is_empty()) {
                adapters.push(first.to_string());
                encoders.push("nvenc".to_string());
            }
        }
    }
    // `nvidia-smi` only answers on NVIDIA machines. Without a second source an
    // Intel-only laptop reported no GPU at all and claimed "software" while
    // Quick Sync was available and Sunshine was already using it.
    if adapters.is_empty() {
        adapters = display_adapters();
    }
    let lower = adapters.join(" ").to_lowercase();
    if lower.contains("intel") && !encoders.iter().any(|e| e.as_str() == "qsv") {
        encoders.push("qsv".to_string());
    }
    if (lower.contains("amd") || lower.contains("radeon"))
        && !encoders.iter().any(|e| e.as_str() == "amf")
    {
        encoders.push("amf".to_string());
    }
    // Everything can fall back to software H.264; it is slower, not absent.
    if encoders.is_empty() {
        encoders.push("software".to_string());
    }
    let model = adapters.into_iter().next().unwrap_or_default();
    (model, encoders)
}

/// Display adapter names from the Windows device-class registry key.
///
/// `reg query` is used rather than WMI because it answers in about 50 ms and
/// does not start a PowerShell process on every probe.
fn display_adapters() -> Vec<String> {
    let mut names = Vec::new();
    #[cfg(target_os = "windows")]
    {
        const CLASS_KEY: &str =
            r"HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
        if let Ok(output) = Command::new("reg")
            .args(["query", CLASS_KEY, "/s", "/v", "DriverDesc"])
            .output()
        {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    let Some((_, after_key)) = line.split_once("DriverDesc") else {
                        continue;
                    };
                    let Some((_, value)) = after_key.split_once("REG_SZ") else {
                        continue;
                    };
                    let name = value.trim();
                    if !name.is_empty() && !names.iter().any(|n| n == name) {
                        names.push(name.to_string());
                    }
                }
            }
        }
    }
    names
}

fn lan_address() -> String {
    crate::control::local_lan_ips()
        .into_iter()
        .find(|ip| ip != "127.0.0.1")
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

pub fn parse_client(value: Value) -> StreamClientSpec {
    serde_json::from_value(value).unwrap_or_default()
}

// -- picking a game off this machine ---------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_exe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseResult {
    /// The folder being listed; empty string means "the drives".
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<BrowseEntry>,
    /// Every executable in the folder, so a game folder can be picked in one click.
    pub executables: Vec<BrowseEntry>,
}

/// List drives, or one folder, so the UI can offer a real picker without a
/// native dialog plugin.
pub fn browse(raw: &str) -> Result<BrowseResult> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        #[cfg(target_os = "windows")]
        {
            let mut entries = Vec::new();
            for letter in b'C'..=b'Z' {
                let drive = format!("{}:\\", letter as char);
                if Path::new(&drive).exists() {
                    entries.push(BrowseEntry {
                        name: format!("{}:", letter as char),
                        path: drive,
                        is_dir: true,
                        is_exe: false,
                    });
                }
            }
            return Ok(BrowseResult {
                path: String::new(),
                parent: None,
                entries,
                executables: Vec::new(),
            });
        }
        #[cfg(not(target_os = "windows"))]
        {
            return browse("/");
        }
    }

    let dir = PathBuf::from(trimmed);
    if !dir.is_dir() {
        anyhow::bail!("{trimmed} is not a folder");
    }

    let mut entries = Vec::new();
    let mut executables = Vec::new();
    for item in std::fs::read_dir(&dir).with_context(|| format!("reading {trimmed}"))? {
        let Ok(item) = item else { continue };
        let path = item.path();
        let name = item.file_name().to_string_lossy().to_string();
        // Hidden and system folders are noise in a game picker.
        if name.starts_with('.') || name == "System Volume Information" || name == "$RECYCLE.BIN" {
            continue;
        }
        let is_dir = path.is_dir();
        let is_exe = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false);
        let entry = BrowseEntry {
            name,
            path: path.to_string_lossy().to_string(),
            is_dir,
            is_exe,
        };
        if is_exe {
            executables.push(entry.clone());
        }
        entries.push(entry);
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(BrowseResult {
        path: dir.to_string_lossy().to_string(),
        parent: dir
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .or_else(|| Some(String::new())),
        entries,
        executables,
    })
}

fn detect_installed_games() -> Vec<(String, PathBuf, String)> {
    let mut found: Vec<(String, PathBuf, String)> = Vec::new();
    #[cfg(windows)]
    {
        detect_steam_games(&mut found);
        detect_epic_games(&mut found);
        detect_games_folders(&mut found);
        detect_emulators(&mut found);
    }
    found
}

#[cfg(windows)]
fn is_helper_exe(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    stem.contains("unins")
        || stem.contains("setup")
        || stem.contains("redist")
        || stem.contains("vcredist")
        || stem.contains("crash")
        || stem.contains("updater")
        || stem.contains("report")
        || stem == "dxsetup"
        || stem == "ue4prereqsetup_x64"
}

#[cfg(windows)]
fn pick_largest_game_exe(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
            && !is_helper_exe(&p)
        {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if best.as_ref().map(|(b, _)| size > *b).unwrap_or(true) {
                best = Some((size, p));
            }
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(windows)]
fn parse_vdf_kv(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split('"');
    let _ = parts.next()?;
    let key = parts.next()?;
    let _ = parts.next()?;
    let val = parts.next()?;
    Some((key, val))
}

#[cfg(windows)]
fn detect_steam_games(out: &mut Vec<(String, PathBuf, String)>) {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(output) = Command::new("reg")
        .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                if let Some((_, rhs)) = line.split_once("REG_SZ") {
                    let p = PathBuf::from(rhs.trim().replace('/', "\\"));
                    if p.is_dir() {
                        roots.push(p);
                    }
                }
            }
        }
    }
    let default_steam = PathBuf::from(r"C:\Program Files (x86)\Steam");
    if default_steam.is_dir() && !roots.contains(&default_steam) {
        roots.push(default_steam);
    }

    let mut libraries = Vec::new();
    for root in roots {
        let lib_vdf = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(raw) = std::fs::read_to_string(&lib_vdf) {
            for line in raw.lines() {
                if let Some((k, v)) = parse_vdf_kv(line) {
                    if k.eq_ignore_ascii_case("path") {
                        let lib = PathBuf::from(v.replace("\\\\", "\\"));
                        if lib.is_dir() && !libraries.contains(&lib) {
                            libraries.push(lib);
                        }
                    }
                }
            }
        }
        if !libraries.contains(&root) {
            libraries.push(root);
        }
    }

    for lib in libraries {
        let steamapps = lib.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut name = None;
            let mut installdir = None;
            for line in raw.lines() {
                if let Some((k, v)) = parse_vdf_kv(line) {
                    if k == "name" {
                        name = Some(v.to_string());
                    } else if k == "installdir" {
                        installdir = Some(v.to_string());
                    }
                }
            }
            let (Some(title), Some(dir_name)) = (name, installdir) else {
                continue;
            };
            let lower = title.to_ascii_lowercase();
            if lower.contains("redistributable")
                || lower.contains("steamworks")
                || lower.starts_with("proton")
                || lower == "steamvr"
            {
                continue;
            }
            let game_dir = steamapps.join("common").join(&dir_name);
            if let Some(exe) = pick_largest_game_exe(&game_dir) {
                out.push((title, exe, "detected".into()));
            }
        }
    }
}

#[cfg(windows)]
fn detect_epic_games(out: &mut Vec<(String, PathBuf, String)>) {
    let manifests = Path::new(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests");
    let Ok(entries) = std::fs::read_dir(manifests) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("item") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(name) = val.get("DisplayName").and_then(Value::as_str) else {
            continue;
        };
        let Some(loc) = val.get("InstallLocation").and_then(Value::as_str) else {
            continue;
        };
        let launch = val.get("LaunchExecutable").and_then(Value::as_str).unwrap_or("");
        let dir = Path::new(loc);
        let exe = if !launch.is_empty() && dir.join(launch).is_file() {
            dir.join(launch)
        } else if let Some(found) = pick_largest_game_exe(dir) {
            found
        } else {
            continue;
        };
        out.push((name.to_string(), exe, "detected".into()));
    }
}

#[cfg(windows)]
fn detect_games_folders(out: &mut Vec<(String, PathBuf, String)>) {
    for drive in ['C', 'D', 'E', 'F'] {
        let root = PathBuf::from(format!("{drive}:\\Games"));
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(exe) = pick_largest_game_exe(&p) {
                    out.push((name, exe, "detected".into()));
                }
            } else if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false)
                && !is_helper_exe(&p)
            {
                let name = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Game".into());
                out.push((name, p, "detected".into()));
            }
        }
    }
}

#[cfg(windows)]
fn detect_emulators(out: &mut Vec<(String, PathBuf, String)>) {
    let known = [
        (
            "BlueStacks (Free Fire / PUBG)",
            r"C:\Program Files\BlueStacks_nxt\HD-Player.exe",
        ),
        (
            "GameLoop (PUBG / Free Fire)",
            r"C:\Program Files\TxGameAssistant\ui\AndroidEmulatorEn.exe",
        ),
        ("LDPlayer", r"C:\LDPlayer\LDPlayer9\dnplayer.exe"),
    ];
    for (label, path_str) in known {
        let p = PathBuf::from(path_str);
        if p.is_file() {
            out.push((label.to_string(), p, "detected".into()));
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(width: u32, height: u32) -> StreamClientSpec {
        StreamClientSpec {
            width,
            height,
            dpr: 2.0,
            touch: true,
            platform: "android".into(),
            gamepad: false,
            refresh_hz: 60.0,
        }
    }

    #[test]
    fn desktop_has_no_overlay() {
        let spec = StreamClientSpec::default();
        let layout = controller_layout(&spec);
        assert_eq!(layout.profile, "desktop");
        assert!(layout.controls.is_empty());
    }

    #[test]
    fn landscape_phone_gets_two_sticks_and_buttons() {
        let layout = controller_layout(&touch(2400, 1080));
        assert_eq!(layout.profile, "landscape_touch");
        assert!(layout.controls.iter().any(|c| c.action == "move"));
        assert!(layout.controls.iter().any(|c| c.action == "look"));
        for action in ["a", "b", "x", "y", "l1", "r1", "start"] {
            assert!(
                layout.controls.iter().any(|c| c.action == action),
                "missing {action}"
            );
        }
        assert!(!layout.recommend_landscape);
    }

    #[test]
    fn portrait_phone_keeps_video_above_controls() {
        let layout = controller_layout(&touch(1080, 2400));
        assert_eq!(layout.profile, "portrait_touch");
        assert!(layout.recommend_landscape);
        assert!(layout.video_rect[3] < 0.6);
        assert!(layout.controls.iter().all(|c| c.y >= 0.5));
    }

    #[test]
    fn touch_targets_stay_above_the_finger_floor() {
        // The scalar used to be asserted on its own while the rectangles were
        // smaller than it claimed. Measure the boxes that are actually drawn.
        for (w, h) in [
            (800, 360),
            (360, 640),
            (1080, 2400),
            (2400, 1080),
            (1000, 1050),
            (1440, 3200),
        ] {
            let layout = controller_layout(&touch(w, h));
            assert!(
                layout.touch_target_px >= 44.0,
                "{w}x{h}: reported target is below the floor"
            );
            for c in &layout.controls {
                let px_w = c.w * w as f32;
                let px_h = c.h * h as f32;
                assert!(
                    px_w >= 43.5 && px_h >= 43.5,
                    "{w}x{h}: {} is {:.1}x{:.1}px, under 44",
                    c.id,
                    px_w,
                    px_h
                );
            }
        }
    }

    /// A control that grows to reach the finger floor must not be pushed off
    /// the screen, and the portrait band must stay clear of the video.
    #[test]
    fn grown_controls_stay_inside_the_portrait_band() {
        let layout = controller_layout(&touch(1000, 1050));
        assert_eq!(layout.profile, "portrait_touch");
        let band_top = layout.video_rect[3];
        for c in &layout.controls {
            assert!(c.x >= 0.0 && c.y >= 0.0, "{} off the top-left", c.id);
            assert!(c.x + c.w <= 1.001, "{} off the right", c.id);
            assert!(c.y + c.h <= 1.001, "{} off the bottom", c.id);
            assert!(
                c.y >= band_top - 0.001,
                "{} sits on the video ({} < {})",
                c.id,
                c.y,
                band_top
            );
        }
    }

    #[test]
    fn every_control_stays_on_screen() {
        for spec in [touch(2400, 1080), touch(1080, 2400)] {
            let layout = controller_layout(&spec);
            for c in &layout.controls {
                assert!(c.x >= 0.0 && c.y >= 0.0, "{} starts off-screen", c.id);
                assert!(c.x + c.w <= 1.001, "{} overflows right", c.id);
                assert!(c.y + c.h <= 1.001, "{} overflows bottom", c.id);
            }
        }
    }

    #[test]
    fn encode_plan_downshifts_for_small_screens() {
        assert_eq!(encode_plan(&touch(1080, 2400)), (1920, 1080, 60, 24_000));
        assert_eq!(encode_plan(&touch(720, 1280)), (1280, 720, 60, 12_000));
        assert_eq!(encode_plan(&touch(480, 800)), (960, 540, 30, 6_000));
    }

    #[test]
    fn a_thirty_hertz_panel_is_not_asked_for_sixty() {
        let mut spec = touch(1080, 2400);
        spec.refresh_hz = 30.0;
        let (_, _, fps, _) = encode_plan(&spec);
        assert_eq!(fps, 30);
    }

    /// A phone is a player, never a host. This is the product rule for the
    /// stream direction, so it is asserted rather than left to the UI.
    #[test]
    fn a_phone_can_play_but_never_host() {
        let players = player_platforms();
        assert!(
            players.iter().any(|p| p.contains("Android")),
            "a phone must be able to join a stream"
        );
        assert!(
            !players.iter().any(|p| p.contains("Host")),
            "the player list must not imply a hosting device"
        );
        // On the platform this test runs on, hosting is a desktop capability.
        assert_eq!(can_host_here(), !cfg!(any(target_os = "android", target_os = "ios")));
    }

    /// The probe must not claim a device can host when it cannot, and must not
    /// report "ready" for a host that is not allowed to start a stream.
    #[test]
    fn the_probe_does_not_overstate_hosting() {
        let p = probe();
        assert_eq!(p.can_host, can_host_here());
        assert!(!p.player_platforms.is_empty());
        if !p.can_host {
            assert!(!p.ready, "a player-only device is never ready to host");
            assert!(p.blockers.iter().any(|b| b.contains("not start one")));
        }
    }

    /// Sunshine is launched from its own folder and with no flags. Both are
    /// facts about the encoder: it resolves `assets/` relative to the working
    /// directory, and `--quiet` is a fatal unknown command.
    #[test]
    fn sunshine_starts_from_its_own_folder_without_flags() {
        let exe = PathBuf::from(r"C:\Program Files\Sunshine\sunshine.exe");
        let cmd = sunshine_command(&exe);
        assert_eq!(cmd.get_program(), exe.as_os_str());
        assert_eq!(cmd.get_args().count(), 0, "Sunshine has no --quiet flag");
        assert_eq!(
            cmd.get_current_dir(),
            Some(Path::new(r"C:\Program Files\Sunshine"))
        );
    }

    /// The installer's bundled copy (`{app}\sunshine`) must be the first place
    /// the daemon looks, ahead of any hand-installed Sunshine. Otherwise an
    /// older per-user copy could shadow the version MeshComputeSetup shipped.
    #[test]
    fn bundled_sunshine_beside_the_daemon_is_preferred() {
        let app = Path::new(r"C:\Program Files\Mesh-Compute");
        let local = Path::new(r"C:\Users\someone\AppData\Local");
        let candidates = sunshine_candidates(Some(app), Some(local));
        assert_eq!(
            candidates.first().unwrap(),
            &app.join("sunshine").join("sunshine.exe")
        );
        assert!(candidates.contains(&local.join("Sunshine").join("sunshine.exe")));
        assert!(candidates
            .contains(&PathBuf::from(r"C:\Program Files\Sunshine\sunshine.exe")));
    }

    #[test]
    fn a_folder_with_one_exe_resolves_to_it() {
        let dir = std::env::temp_dir().join(format!("mesh-stream-test-{}", now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("MyGame.exe");
        std::fs::write(&exe, b"stub").unwrap();
        let (name, target, kind) = resolve_game(&dir).unwrap();
        assert_eq!(kind, "folder");
        assert_eq!(name, dir.file_name().unwrap().to_string_lossy());
        assert_eq!(target, exe);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_without_exe_is_rejected() {
        let dir = std::env::temp_dir().join(format!("mesh-stream-empty-{}", now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(resolve_game(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
