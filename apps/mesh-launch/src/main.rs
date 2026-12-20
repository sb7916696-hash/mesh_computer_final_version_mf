//! Binary entrypoint for the `mesh-launch` IFEO proxy executable.

use std::ffi::OsString;
use std::process::ExitCode;

use mesh_launch::{parse_target_and_args, run_target, LauncherConfig};

fn main() -> ExitCode {
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    // Turning decide-before-start on or off. Windows never passes this: it
    // puts the full path of the program first.
    if raw_args.get(1).is_some_and(|a| a == "--ifeo") {
        return manage(&raw_args[2..]);
    }
    let (target, args) = match parse_target_and_args(&raw_args) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("mesh-launch: {err}");
            return ExitCode::from(2);
        }
    };

    let cfg = LauncherConfig::default();
    match run_target(&target, &args, &cfg) {
        Ok(outcome) => {
            let code = u8::try_from(outcome.exit_code).unwrap_or(1);
            ExitCode::from(code)
        }
        Err(err) => {
            eprintln!("mesh-launch failed to launch `{target}`: {err}");
            ExitCode::from(1)
        }
    }
}

/// Programs that may be routed through the shim.
const MANAGEABLE: &[&str] = &["python.exe", "node.exe", "ffmpeg.exe", "blender.exe"];

/// `--ifeo add|remove <exe>` or `--ifeo clear`. Needs administrator rights.
fn manage(args: &[OsString]) -> ExitCode {
    use mesh_winplat::ifeo::{
        clear_all_mesh_managed_ifeo, install_ifeo_entry, remove_ifeo_entry, IfeoRoot,
    };
    let root = IfeoRoot::production_hklm();
    let text: Vec<String> = args.iter().map(|a| a.to_string_lossy().to_ascii_lowercase()).collect();
    let exe = text.get(1).map(String::as_str).filter(|e| MANAGEABLE.contains(e));
    let done = match (text.first().map(String::as_str), exe) {
        (Some("clear"), _) => clear_all_mesh_managed_ifeo(&root).map(|_| ()),
        (Some("add"), Some(exe)) => {
            let Ok(me) = std::env::current_exe() else {
                return ExitCode::from(1);
            };
            install_ifeo_entry(&root, exe, &format!("\"{}\"", me.display()))
        }
        (Some("remove"), Some(exe)) => remove_ifeo_entry(&root, exe).map(|_| ()),
        _ => {
            eprintln!("usage: mesh-launch --ifeo add|remove <{}> | clear", MANAGEABLE.join("|"));
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mesh-launch: {error}");
            ExitCode::from(1)
        }
    }
}
