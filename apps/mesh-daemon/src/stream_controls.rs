//! Universal deterministic game control mapping engine.
//!
//! Maps every PC game (Resident Evil 6, GTA, PUBG/Free Fire, Elden Ring, FIFA,
//! Tekken, Racing, 2D platformers, etc.) onto a standardized 16-button +
//! dual-stick PPSSPP-style mobile layout with zero AI dependency and full
//! per-game custom remapping.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PspButtonBinding {
    pub id: String,
    pub psp_label: String,
    pub action_label: String,
    /// `"MOUSE_LEFT"`, `"MOUSE_RIGHT"`, `"WHEEL_UP"`, `"WHEEL_DOWN"`, or key name (`"W"`, `"SPACE"`, etc.)
    pub binding: String,
    #[serde(default)]
    pub allow_drag_aim: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StickBinding {
    pub up: String,
    pub down: String,
    pub left: String,
    pub right: String,
    pub sprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameControlMap {
    pub game_id: String,
    pub profile_id: String,
    pub profile_label: String,
    pub detection_reason: String,
    pub right_stick_mode: String, // "mouse_look" | "keys" | "mouse_abs"
    pub left_stick: StickBinding,
    pub buttons: Vec<PspButtonBinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlProfileSummary {
    pub id: String,
    pub label: String,
}

pub struct ControlMapper {
    bindings_path: PathBuf,
    custom: Mutex<HashMap<String, GameControlMap>>,
}

impl ControlMapper {
    pub fn new(data_dir: &Path) -> Self {
        let bindings_path = data_dir.join("stream-bindings.json");
        let custom = std::fs::read_to_string(&bindings_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashMap<String, GameControlMap>>(&raw).ok())
            .unwrap_or_default();
        Self {
            bindings_path,
            custom: Mutex::new(custom),
        }
    }

    pub fn resolve(
        &self,
        game_id: &str,
        game_name: &str,
        exe_path: &str,
        requested_profile: Option<&str>,
    ) -> GameControlMap {
        if let Some(profile_id) = requested_profile.filter(|p| !p.trim().is_empty() && *p != "auto")
        {
            return build_profile(
                game_id,
                profile_id,
                format!("Selected profile '{profile_id}'"),
            );
        }

        if let Some(saved) = self.custom.lock().unwrap().get(game_id).cloned() {
            return saved;
        }

        let (profile_id, reason) = detect_game_profile(game_name, exe_path);
        build_profile(game_id, profile_id, reason)
    }

    pub fn save_custom(&self, map: GameControlMap) -> GameControlMap {
        let mut guard = self.custom.lock().unwrap();
        guard.insert(map.game_id.clone(), map.clone());
        if let Ok(raw) = serde_json::to_string_pretty(&*guard) {
            let tmp = self.bindings_path.with_extension("json.tmp");
            if std::fs::write(&tmp, &raw).is_ok() {
                if std::fs::rename(&tmp, &self.bindings_path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
        }
        map
    }

    pub fn clear_custom(&self, game_id: &str) {
        let mut guard = self.custom.lock().unwrap();
        if guard.remove(game_id).is_some() {
            if let Ok(raw) = serde_json::to_string_pretty(&*guard) {
                let _ = std::fs::write(&self.bindings_path, raw);
            }
        }
    }
}

pub fn available_profiles() -> Vec<ControlProfileSummary> {
    vec![
        ControlProfileSummary {
            id: "tps_survival_action".into(),
            label: "Action TPS (RE6 / Dead Space / Tomb Raider)".into(),
        },
        ControlProfileSummary {
            id: "fps_battle_royale".into(),
            label: "Shooter / BR (PUBG / Free Fire / FPS)".into(),
        },
        ControlProfileSummary {
            id: "open_world_action".into(),
            label: "Open World (GTA / RDR / Cyberpunk)".into(),
        },
        ControlProfileSummary {
            id: "souls_rpg".into(),
            label: "Action RPG (Elden Ring / Dark Souls / Witcher)".into(),
        },
        ControlProfileSummary {
            id: "fighting_arcade".into(),
            label: "Fighting / Arcade (Tekken / Street Fighter / MK)".into(),
        },
        ControlProfileSummary {
            id: "racing_sports".into(),
            label: "Racing / Sports (Forza / NFS / FIFA / FC)".into(),
        },
        ControlProfileSummary {
            id: "platformer_2d".into(),
            label: "2D / Indie (Hollow Knight / Hades / Cuphead)".into(),
        },
        ControlProfileSummary {
            id: "mouse_keyboard".into(),
            label: "Desktop / Strategy (Touch Mouse + Keys)".into(),
        },
    ]
}

/// Deterministic multi-signal game genre classifier (name, executable, folder DLLs/configs).
pub fn detect_game_profile(game_name: &str, exe_path: &str) -> (&'static str, String) {
    let exe = Path::new(exe_path);
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let folder = exe
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let combined = format!("{} {} {}", game_name.to_lowercase(), stem, folder);

    if matches_any(
        &combined,
        &[
            "resident evil",
            "biohazard",
            "bh6",
            "re6",
            "re5",
            "re4",
            "re3",
            "re2",
            "re7",
            "re8",
            "village",
            "dead space",
            "alan wake",
            "tomb raider",
            "max payne",
            "gears",
            "hitman",
            "metal gear",
            "mgs",
            "sniper",
            "last of us",
            "uncharted",
            "evil within",
            "control",
            "quantum break",
            "remnant",
            "warframe",
            "helldivers",
        ],
    ) {
        return (
            "tps_survival_action",
            format!("Matched third-person action/survival signature for '{game_name}'"),
        );
    }

    if matches_any(
        &combined,
        &[
            "pubg",
            "tslgame",
            "free fire",
            "freefire",
            "bluestacks",
            "hd-player",
            "gameloop",
            "androidemulator",
            "ldplayer",
            "dnplayer",
            "valorant",
            "counter-strike",
            "cs2",
            "csgo",
            "apex",
            "call of duty",
            "cod",
            "warzone",
            "fortnite",
            "battlefield",
            "overwatch",
            "halo",
            "doom",
            "far cry",
            "crysis",
            "metro",
            "stalker",
            "titanfall",
            "left 4 dead",
            "payday",
            "rainbow six",
            "destiny",
            "borderlands",
        ],
    ) {
        return (
            "fps_battle_royale",
            format!("Matched shooter / battle-royale signature for '{game_name}'"),
        );
    }

    if matches_any(
        &combined,
        &[
            "gta",
            "grand theft",
            "red dead",
            "rdr2",
            "cyberpunk",
            "watch dogs",
            "watch_dogs",
            "saints row",
            "mafia",
            "just cause",
            "sleeping dogs",
            "yakuza",
            "like a dragon",
            "minecraft",
            "palworld",
            "rust",
            "ark",
            "subnautica",
            "no man's sky",
        ],
    ) {
        return (
            "open_world_action",
            format!("Matched open-world action signature for '{game_name}'"),
        );
    }

    if matches_any(
        &combined,
        &[
            "elden ring",
            "dark souls",
            "sekiro",
            "lies of p",
            "bloodborne",
            "nioh",
            "witcher",
            "skyrim",
            "oblivion",
            "fallout",
            "hogwarts",
            "monster hunter",
            "god of war",
            "devil may cry",
            "dmc",
            "bayonetta",
            "nier",
            "black myth",
            "wukong",
            "assassin",
            "valhalla",
            "odyssey",
            "ghost of tsushima",
            "spider-man",
            "batman",
            "arkham",
            "dragons dogma",
        ],
    ) {
        return (
            "souls_rpg",
            format!("Matched action-RPG / melee signature for '{game_name}'"),
        );
    }

    if matches_any(
        &combined,
        &[
            "tekken",
            "street fighter",
            "sf6",
            "mortal kombat",
            "mk1",
            "mk11",
            "guilty gear",
            "dragon ball",
            "dbfz",
            "king of fighters",
            "kof",
            "injustice",
            "brawlhalla",
            "multiversus",
            "blazblue",
            "skullgirls",
        ],
    ) {
        return (
            "fighting_arcade",
            format!("Matched fighting / arcade signature for '{game_name}'"),
        );
    }

    if matches_any(
        &combined,
        &[
            "forza",
            "need for speed",
            "nfs",
            "f1 ",
            "f1_",
            "assetto",
            "dirt",
            "rally",
            "the crew",
            "burnout",
            "rocket league",
            "fifa",
            "fc 24",
            "fc 25",
            "fc24",
            "fc25",
            "efootball",
            "pes",
            "nba 2k",
            "madden",
            "trackmania",
            "wrc",
        ],
    ) {
        return (
            "racing_sports",
            format!("Matched racing / sports signature for '{game_name}'"),
        );
    }

    if matches_any(
        &combined,
        &[
            "hollow knight",
            "celeste",
            "ori ",
            "hades",
            "dead cells",
            "cuphead",
            "terraria",
            "stardew",
            "shovel knight",
            "rayman",
            "sonic",
            "limbo",
            "inside",
            "blasphemous",
            "katana zero",
            "risk of rain",
        ],
    ) {
        return (
            "platformer_2d",
            format!("Matched 2D platformer / indie signature for '{game_name}'"),
        );
    }

    if matches_any(
        &combined,
        &[
            "notepad",
            "mspaint",
            "calc",
            "explorer",
            "chrome",
            "msedge",
            "firefox",
            "civilization",
            "cities",
            "sim",
            "age of empires",
            "starcraft",
            "dota",
            "league of legends",
            "factorio",
            "rimworld",
        ],
    ) {
        return (
            "mouse_keyboard",
            format!("Matched desktop / strategy pointer signature for '{game_name}'"),
        );
    }

    // Folder DLL & engine inspection fallback: games shipping XInput / Steam /
    // Unreal / Unity DLLs get full dual-stick Action TPS bindings by default.
    if let Some(dir) = exe.parent() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let fname = entry.file_name().to_string_lossy().to_lowercase();
                if fname.contains("xinput")
                    || fname.contains("steam_api")
                    || fname.contains("unityplayer")
                    || fname.contains("d3d")
                    || fname.contains("physx")
                {
                    return (
                        "tps_survival_action",
                        format!("Detected game engine/controller runtime ({fname}) in folder"),
                    );
                }
            }
        }
    }

    (
        "tps_survival_action",
        "Default universal 16-button + dual-stick PC game layout".into(),
    )
}

fn matches_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn btn(
    id: &str,
    psp_label: &str,
    action_label: &str,
    binding: &str,
    allow_drag_aim: bool,
) -> PspButtonBinding {
    PspButtonBinding {
        id: id.into(),
        psp_label: psp_label.into(),
        action_label: action_label.into(),
        binding: binding.into(),
        allow_drag_aim,
    }
}

fn wasd_stick(sprint: &str) -> StickBinding {
    StickBinding {
        up: "W".into(),
        down: "S".into(),
        left: "A".into(),
        right: "D".into(),
        sprint: sprint.into(),
    }
}

pub fn build_profile(game_id: &str, profile_id: &str, reason: String) -> GameControlMap {
    match profile_id {
        "fps_battle_royale" => GameControlMap {
            game_id: game_id.into(),
            profile_id: "fps_battle_royale".into(),
            profile_label: "Shooter / BR (PUBG / Free Fire / FPS)".into(),
            detection_reason: reason,
            right_stick_mode: "mouse_look".into(),
            left_stick: wasd_stick("SHIFT"),
            buttons: vec![
                btn("l1", "L1", "Lean L", "Q", false),
                btn("l2", "L2", "Scope", "MOUSE_RIGHT", true),
                btn("r1", "R1", "Lean R", "E", false),
                btn("r2", "R2", "Fire", "MOUSE_LEFT", true),
                btn("l3", "L3", "Prone", "Z", false),
                btn("r3", "R3", "Grenade", "G", false),
                btn("dpad_up", "▲", "Wpn 1", "1", false),
                btn("dpad_down", "▼", "Heal", "4", false),
                btn("dpad_left", "◀", "Wpn 2", "2", false),
                btn("dpad_right", "▶", "Pistol", "3", false),
                btn("btn_y", "△", "Loot", "F", false),
                btn("btn_x", "□", "Reload", "R", false),
                btn("btn_a", "✕", "Jump", "SPACE", false),
                btn("btn_b", "○", "Crouch", "C", false),
                btn("btn_select", "SEL", "Bag", "TAB", false),
                btn("btn_start", "START", "Menu", "ESC", false),
            ],
        },
        "open_world_action" => GameControlMap {
            game_id: game_id.into(),
            profile_id: "open_world_action".into(),
            profile_label: "Open World (GTA / RDR / Cyberpunk)".into(),
            detection_reason: reason,
            right_stick_mode: "mouse_look".into(),
            left_stick: wasd_stick("SHIFT"),
            buttons: vec![
                btn("l1", "L1", "Wheel", "TAB", false),
                btn("l2", "L2", "Aim", "MOUSE_RIGHT", true),
                btn("r1", "R1", "Cover", "Q", false),
                btn("r2", "R2", "Fire", "MOUSE_LEFT", true),
                btn("l3", "L3", "Sprint", "SHIFT", false),
                btn("r3", "R3", "Cam", "V", false),
                btn("dpad_up", "▲", "Phone", "UP", false),
                btn("dpad_down", "▼", "Down", "DOWN", false),
                btn("dpad_left", "◀", "Prev", "WHEEL_UP", false),
                btn("dpad_right", "▶", "Next", "WHEEL_DOWN", false),
                btn("btn_y", "△", "Vehicle", "F", false),
                btn("btn_x", "□", "Reload", "R", false),
                btn("btn_a", "✕", "Jump", "SPACE", false),
                btn("btn_b", "○", "Use", "E", false),
                btn("btn_select", "SEL", "Map", "M", false),
                btn("btn_start", "START", "Menu", "ESC", false),
            ],
        },
        "souls_rpg" => GameControlMap {
            game_id: game_id.into(),
            profile_id: "souls_rpg".into(),
            profile_label: "Action RPG (Elden Ring / Dark Souls)".into(),
            detection_reason: reason,
            right_stick_mode: "mouse_look".into(),
            left_stick: wasd_stick("SHIFT"),
            buttons: vec![
                btn("l1", "L1", "Guard", "MOUSE_RIGHT", false),
                btn("l2", "L2", "Skill", "CTRL", false),
                btn("r1", "R1", "Attack", "MOUSE_LEFT", true),
                btn("r2", "R2", "Heavy", "H", false),
                btn("l3", "L3", "Crouch", "X", false),
                btn("r3", "R3", "Lock", "Q", false),
                btn("dpad_up", "▲", "Spell", "UP", false),
                btn("dpad_down", "▼", "Item", "DOWN", false),
                btn("dpad_left", "◀", "L-Hand", "LEFT", false),
                btn("dpad_right", "▶", "R-Hand", "RIGHT", false),
                btn("btn_y", "△", "2-Hand", "F", false),
                btn("btn_x", "□", "Flask", "R", false),
                btn("btn_a", "✕", "Use", "E", false),
                btn("btn_b", "○", "Dodge", "SPACE", false),
                btn("btn_select", "SEL", "Map", "G", false),
                btn("btn_start", "START", "Menu", "ESC", false),
            ],
        },
        "fighting_arcade" => GameControlMap {
            game_id: game_id.into(),
            profile_id: "fighting_arcade".into(),
            profile_label: "Fighting / Arcade (Tekken / SF / MK)".into(),
            detection_reason: reason,
            right_stick_mode: "keys".into(),
            left_stick: StickBinding {
                up: "W".into(),
                down: "S".into(),
                left: "A".into(),
                right: "D".into(),
                sprint: "".into(),
            },
            buttons: vec![
                btn("l1", "L1", "Grab", "O", false),
                btn("l2", "L2", "Guard", "SPACE", false),
                btn("r1", "R1", "Special", "L", false),
                btn("r2", "R2", "Rage", "ENTER", false),
                btn("l3", "L3", "Tag", "Y", false),
                btn("r3", "R3", "Assist", "H", false),
                btn("dpad_up", "▲", "Up", "W", false),
                btn("dpad_down", "▼", "Down", "S", false),
                btn("dpad_left", "◀", "Left", "A", false),
                btn("dpad_right", "▶", "Right", "D", false),
                btn("btn_y", "△", "LP/2", "I", false),
                btn("btn_x", "□", "RP/1", "U", false),
                btn("btn_a", "✕", "LK/3", "J", false),
                btn("btn_b", "○", "RK/4", "K", false),
                btn("btn_select", "SEL", "Retry", "BACKSPACE", false),
                btn("btn_start", "START", "Pause", "ESC", false),
            ],
        },
        "racing_sports" => GameControlMap {
            game_id: game_id.into(),
            profile_id: "racing_sports".into(),
            profile_label: "Racing / Sports (Forza / NFS / FIFA)".into(),
            detection_reason: reason,
            right_stick_mode: "keys".into(),
            left_stick: wasd_stick(""),
            buttons: vec![
                btn("l1", "L1", "Shift-", "Q", false),
                btn("l2", "L2", "Brake", "S", false),
                btn("r1", "R1", "Shift+", "E", false),
                btn("r2", "R2", "Gas", "W", false),
                btn("l3", "L3", "Horn", "H", false),
                btn("r3", "R3", "LookBk", "C", false),
                btn("dpad_up", "▲", "Up", "UP", false),
                btn("dpad_down", "▼", "Down", "DOWN", false),
                btn("dpad_left", "◀", "Left", "LEFT", false),
                btn("dpad_right", "▶", "Right", "RIGHT", false),
                btn("btn_y", "△", "Cam", "V", false),
                btn("btn_x", "□", "Reset", "R", false),
                btn("btn_a", "✕", "Handbrk", "SPACE", false),
                btn("btn_b", "○", "Nitro", "SHIFT", false),
                btn("btn_select", "SEL", "Map", "TAB", false),
                btn("btn_start", "START", "Pause", "ESC", false),
            ],
        },
        "platformer_2d" => GameControlMap {
            game_id: game_id.into(),
            profile_id: "platformer_2d".into(),
            profile_label: "2D / Indie (Hollow Knight / Hades)".into(),
            detection_reason: reason,
            right_stick_mode: "keys".into(),
            left_stick: wasd_stick(""),
            buttons: vec![
                btn("l1", "L1", "Map", "TAB", false),
                btn("l2", "L2", "Focus", "SHIFT", false),
                btn("r1", "R1", "Skill", "Q", false),
                btn("r2", "R2", "Cast", "MOUSE_LEFT", false),
                btn("l3", "L3", "Walk", "CTRL", false),
                btn("r3", "R3", "Zoom", "V", false),
                btn("dpad_up", "▲", "Up", "UP", false),
                btn("dpad_down", "▼", "Down", "DOWN", false),
                btn("dpad_left", "◀", "Left", "LEFT", false),
                btn("dpad_right", "▶", "Right", "RIGHT", false),
                btn("btn_y", "△", "Heal", "E", false),
                btn("btn_x", "□", "Attack", "J", false),
                btn("btn_a", "✕", "Jump", "SPACE", false),
                btn("btn_b", "○", "Dash", "K", false),
                btn("btn_select", "SEL", "Inv", "I", false),
                btn("btn_start", "START", "Pause", "ESC", false),
            ],
        },
        "mouse_keyboard" => GameControlMap {
            game_id: game_id.into(),
            profile_id: "mouse_keyboard".into(),
            profile_label: "Desktop / Strategy (Touch Mouse + Keys)".into(),
            detection_reason: reason,
            right_stick_mode: "mouse_abs".into(),
            left_stick: wasd_stick("SHIFT"),
            buttons: vec![
                btn("l1", "L1", "Ctrl", "CTRL", false),
                btn("l2", "L2", "R-Click", "MOUSE_RIGHT", false),
                btn("r1", "R1", "Shift", "SHIFT", false),
                btn("r2", "R2", "Click", "MOUSE_LEFT", false),
                btn("l3", "L3", "Tab", "TAB", false),
                btn("r3", "R3", "Enter", "ENTER", false),
                btn("dpad_up", "▲", "Up", "UP", false),
                btn("dpad_down", "▼", "Down", "DOWN", false),
                btn("dpad_left", "◀", "Left", "LEFT", false),
                btn("dpad_right", "▶", "Right", "RIGHT", false),
                btn("btn_y", "△", "E", "E", false),
                btn("btn_x", "□", "R", "R", false),
                btn("btn_a", "✕", "Space", "SPACE", false),
                btn("btn_b", "○", "Back", "BACKSPACE", false),
                btn("btn_select", "SEL", "Tab", "TAB", false),
                btn("btn_start", "START", "Esc", "ESC", false),
            ],
        },
        _ => GameControlMap {
            game_id: game_id.into(),
            profile_id: "tps_survival_action".into(),
            profile_label: "Action TPS (RE6 / Dead Space / Tomb Raider)".into(),
            detection_reason: reason,
            right_stick_mode: "mouse_look".into(),
            left_stick: wasd_stick("SHIFT"),
            buttons: vec![
                btn("l1", "L1", "Q-Shot", "Q", false),
                btn("l2", "L2", "Aim", "MOUSE_RIGHT", true),
                btn("r1", "R1", "Partner", "E", false),
                btn("r2", "R2", "Shoot", "MOUSE_LEFT", true),
                btn("l3", "L3", "Sprint", "SHIFT", false),
                btn("r3", "R3", "Zoom", "V", false),
                btn("dpad_up", "▲", "Wpn -", "WHEEL_UP", false),
                btn("dpad_down", "▼", "Wpn +", "WHEEL_DOWN", false),
                btn("dpad_left", "◀", "Heal", "H", false),
                btn("dpad_right", "▶", "Throw", "G", false),
                btn("btn_y", "△", "Action", "F", false),
                btn("btn_x", "□", "Reload", "R", false),
                btn("btn_a", "✕", "Dash", "SPACE", false),
                btn("btn_b", "○", "Crouch", "C", false),
                btn("btn_select", "SEL", "Select", "M", false),
                btn("btn_start", "START", "Start", "ESC", false),
            ],
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_resident_evil_6_with_full_16_button_ppsspp_mapping() {
        let (profile, _) = detect_game_profile("Resident Evil 6", r"C:\Games\RE6\BH6.exe");
        assert_eq!(profile, "tps_survival_action");
        let map = build_profile("g1", profile, "test".into());
        assert_eq!(map.buttons.len(), 16);
        assert!(map.buttons.iter().any(|b| b.id == "l2" && b.binding == "MOUSE_RIGHT"));
        assert!(map.buttons.iter().any(|b| b.id == "r2" && b.binding == "MOUSE_LEFT"));
        assert!(map.buttons.iter().any(|b| b.id == "btn_y" && b.binding == "F"));
        assert!(map.buttons.iter().any(|b| b.id == "btn_x" && b.binding == "R"));
        assert!(map.buttons.iter().any(|b| b.id == "dpad_left" && b.binding == "H"));
    }

    #[test]
    fn detects_other_genres_deterministically() {
        assert_eq!(detect_game_profile("PUBG", r"D:\Steam\TslGame.exe").0, "fps_battle_royale");
        assert_eq!(detect_game_profile("Grand Theft Auto V", r"D:\Games\GTA5.exe").0, "open_world_action");
        assert_eq!(detect_game_profile("ELDEN RING", r"D:\Games\eldenring.exe").0, "souls_rpg");
        assert_eq!(detect_game_profile("TEKKEN 8", r"D:\Games\Polaris.exe").0, "fighting_arcade");
        assert_eq!(detect_game_profile("Forza Horizon 5", r"D:\Games\ForzaHorizon5.exe").0, "racing_sports");
        assert_eq!(detect_game_profile("Hollow Knight", r"D:\Games\hollow_knight.exe").0, "platformer_2d");
    }
}
