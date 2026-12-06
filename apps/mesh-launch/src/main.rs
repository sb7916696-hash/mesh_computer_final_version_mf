//! Binary entrypoint for the `mesh-launch` IFEO proxy executable.

use std::ffi::OsString;
use std::process::ExitCode;

use mesh_launch::{parse_target_and_args, run_target, LauncherConfig};

fn main() -> ExitCode {
    let raw_args: Vec<OsString> = std::env::args_os().collect();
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
