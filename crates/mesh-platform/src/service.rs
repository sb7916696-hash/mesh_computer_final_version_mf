//! Native service / login-agent lifecycle.
//!
//! Owned by the platform workstream. Each platform keeps its own mechanism:
//! Windows service or logon scheduled task, Linux systemd unit, macOS launchd
//! agent. The API is deliberately small so the agent binary does not need
//! `#[cfg]` branches in its main loop.
//!
//! Every platform implementation is written as an ordinary function and
//! selected at run time on [`std::env::consts::OS`]. That keeps the Linux and
//! macOS paths type-checked even when the crate is built on Windows, where they
//! are never called.
//!
//! Nothing here is installed silently with elevated rights: when a system-scope
//! command is refused for lack of privileges, the returned
//! [`ServiceError::Command`] contains the command the operator must run
//! themselves, with the resolved program path.

use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::notify::xml_escape;

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("unsupported on this platform: {0}")]
    Unsupported(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("service command failed: {0}")]
    Command(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    /// Runs in the user session; can show notifications.
    UserAgent,
    /// Runs without a logged-in user; cannot show notifications.
    SystemService,
}

#[derive(Debug, Clone)]
pub struct ServiceSpec {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub kind: ServiceKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceStatus {
    Installed { running: bool },
    NotInstalled,
}

/// Install (or update) the agent's service definition.
pub fn install(spec: &ServiceSpec) -> Result<(), ServiceError> {
    match std::env::consts::OS {
        "windows" => windows_install(spec),
        "linux" => linux_install(spec),
        "macos" => macos_install(spec),
        other => Err(ServiceError::Unsupported(other.to_string())),
    }
}

pub fn uninstall(name: &str) -> Result<(), ServiceError> {
    match std::env::consts::OS {
        "windows" => windows_uninstall(name),
        "linux" => linux_uninstall(name),
        "macos" => macos_uninstall(name),
        other => Err(ServiceError::Unsupported(other.to_string())),
    }
}

pub fn status(name: &str) -> Result<ServiceStatus, ServiceError> {
    match std::env::consts::OS {
        "windows" => windows_status(name),
        "linux" => linux_status(name),
        "macos" => macos_status(name),
        other => Err(ServiceError::Unsupported(other.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// A service name ends up in `sc.exe` arguments, a scheduled-task name and a
/// unit/plist file name, so keep it to a conservative character set. This also
/// prevents `../` from escaping the systemd/launchd directory.
fn validate_service_name(name: &str) -> Result<(), ServiceError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ServiceError::Command(
            "service name must not be empty".to_string(),
        ));
    }
    if trimmed.len() > 128 {
        return Err(ServiceError::Command(
            "service name must be at most 128 bytes".to_string(),
        ));
    }
    if trimmed != name {
        return Err(ServiceError::Command(format!(
            "service name {name:?} must not start or end with whitespace"
        )));
    }
    if trimmed.starts_with('-') || trimmed.starts_with('.') {
        return Err(ServiceError::Command(format!(
            "service name {name:?} must not start with '-' or '.'"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(ServiceError::Command(format!(
            "service name {name:?} may only contain ASCII letters, digits, '-', '_' and '.'"
        )));
    }
    Ok(())
}

/// Absolute form of the program, so the error text and the unit files all name
/// the same path the service manager will execute.
fn resolved_program(program: &Path) -> PathBuf {
    std::path::absolute(program).unwrap_or_else(|_| program.to_path_buf())
}

/// Write a unit/plist and include the path in the failure, not just the OS error.
fn write_unit_file(path: &Path, contents: &str) -> Result<(), ServiceError> {
    std::fs::write(path, contents).map_err(|error| {
        ServiceError::Command(format!("failed to write `{}`: {error}", path.display()))
    })
}

/// Quote one argument for a human-readable command line. Only used in messages
/// (the machine paths always use argv), so `\"` is enough to keep it readable.
fn quote_for_display(arg: &str) -> String {
    if arg.is_empty() || arg.contains([' ', '\t', '"']) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

/// Render a command the same way it was executed, for error messages.
pub(crate) fn render_command(program: &str, args: &[String]) -> String {
    let mut out = quote_for_display(program);
    for arg in args {
        out.push(' ');
        out.push_str(&quote_for_display(arg));
    }
    out
}

struct CommandOutcome {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl CommandOutcome {
    fn detail(&self) -> String {
        let raw = if self.stderr.trim().is_empty() {
            self.stdout.trim()
        } else {
            self.stderr.trim()
        };
        if raw.is_empty() {
            "no output".to_string()
        } else {
            raw.chars().take(500).collect()
        }
    }

    fn looks_like_access_denied(&self) -> bool {
        if self.code == Some(5) {
            return true;
        }
        let text = format!("{} {}", self.stdout, self.stderr).to_ascii_lowercase();
        text.contains("access is denied")
            || text.contains("permission denied")
            || text.contains("a password is required")
            || text.contains("not in the sudoers")
            || text.contains("must be root")
            || text.contains("are you root")
    }
}

/// Run argv with no shell in between and capture its output.
fn run(program: &str, args: &[String]) -> Result<CommandOutcome, ServiceError> {
    let display = render_command(program, args);
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|error| ServiceError::Command(format!("failed to run `{display}`: {error}")))?;
    Ok(CommandOutcome {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn command_error(program: &str, args: &[String], outcome: &CommandOutcome) -> ServiceError {
    let display = render_command(program, args);
    if outcome.looks_like_access_denied() {
        ServiceError::Command(format!(
            "`{display}` was refused for lack of privileges; run exactly this command \
             yourself from an elevated (Administrator / root) prompt: {display}"
        ))
    } else {
        ServiceError::Command(format!(
            "`{display}` failed with exit code {:?}: {}",
            outcome.code,
            outcome.detail()
        ))
    }
}

fn run_checked(program: &str, args: &[String]) -> Result<(), ServiceError> {
    let outcome = run(program, args)?;
    if outcome.code == Some(0) {
        Ok(())
    } else {
        Err(command_error(program, args, &outcome))
    }
}

/// Best effort: a failed cleanup step should not mask the real result.
fn run_ignored(program: &str, args: &[String]) {
    if let Ok(outcome) = run(program, args) {
        if outcome.code != Some(0) {
            tracing::debug!(
                command = %render_command(program, args),
                detail = %outcome.detail(),
                "ignored non-zero exit from service helper"
            );
        }
    }
}

/// Run `sudo -n <program> args`. If sudo needs a password, say which command to
/// run by hand instead of pretending the install worked.
fn sudo_command(program: &str, args: &[String]) -> Result<(), ServiceError> {
    let mut full: Vec<String> = vec!["-n".to_string(), program.to_string()];
    full.extend(args.iter().cloned());
    let manual = render_command(program, args);

    let outcome = match run("sudo", &full) {
        Ok(outcome) => outcome,
        Err(ServiceError::Command(message)) => {
            return Err(ServiceError::Command(format!(
                "{message}; a system-scope service needs root - run `{manual}` yourself"
            )))
        }
        Err(other) => return Err(other),
    };

    if outcome.code == Some(0) {
        return Ok(());
    }
    Err(ServiceError::Command(format!(
        "`{}` failed with exit code {:?}: {}. sudo is not available non-interactively; \
         run `{manual}` yourself as root",
        render_command("sudo", &full),
        outcome.code,
        outcome.detail()
    )))
}

fn home_dir() -> Result<PathBuf, ServiceError> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .ok_or_else(|| {
            ServiceError::Command(
                "cannot determine the home directory: HOME/USERPROFILE is unset".to_string(),
            )
        })
}

// ---------------------------------------------------------------------------
// systemd (Linux) and launchd (macOS) renderers - pure and unit tested
// ---------------------------------------------------------------------------

/// Quote one ExecStart word the way systemd's own command-line parser expects:
/// `%` is a specifier, `\` and `"` need escaping inside quotes.
pub(crate) fn systemd_quote(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '"' | '\'' | '\\'));
    let escaped = arg
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    if needs_quotes {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

/// One line, so a description cannot smuggle an `ExecStart=` into the unit.
fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

pub(crate) fn render_systemd_unit(
    description: &str,
    program: &Path,
    args: &[String],
    user_scope: bool,
) -> String {
    let exec_start = std::iter::once(program.display().to_string())
        .chain(args.iter().cloned())
        .map(|word| systemd_quote(&word))
        .collect::<Vec<_>>()
        .join(" ");
    let wanted_by = if user_scope {
        "default.target"
    } else {
        "multi-user.target"
    };
    format!(
        "[Unit]\n\
         Description={description}\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={exec_start}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy={wanted_by}\n",
        description = one_line(description),
    )
}

pub(crate) fn render_launchd_plist(
    label: &str,
    program: &Path,
    args: &[String],
    keep_alive: bool,
) -> String {
    let mut arguments = String::new();
    arguments.push_str(&format!(
        "    <string>{}</string>\n",
        xml_escape(&program.display().to_string())
    ));
    for arg in args {
        arguments.push_str(&format!("    <string>{}</string>\n", xml_escape(arg)));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20 <key>Label</key>\n\
         \x20 <string>{label}</string>\n\
         \x20 <key>ProgramArguments</key>\n\
         \x20 <array>\n\
         {arguments}\
         \x20 </array>\n\
         \x20 <key>RunAtLoad</key>\n\
         \x20 <true/>\n\
         \x20 <key>KeepAlive</key>\n\
         \x20 <{keep_alive}/>\n\
         </dict>\n\
         </plist>\n",
        label = xml_escape(label),
        arguments = arguments,
        keep_alive = if keep_alive { "true" } else { "false" },
    )
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// Quote one word for embedding inside a single Windows command-line string
/// (`sc binPath=` and `schtasks /TR` both take one). Command lines are never
/// handed to a shell.
fn quote_windows_word(arg: &str) -> String {
    if arg.is_empty() || arg.contains([' ', '\t']) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.replace('"', "\\\"")
    }
}

fn windows_install(spec: &ServiceSpec) -> Result<(), ServiceError> {
    validate_service_name(&spec.name)?;
    let program = resolved_program(&spec.program);

    // The service manager stores ONE command line; the executable is quoted so
    // a path under "C:\Program Files" survives the space.
    let mut command_line = quote_windows_word(&program.display().to_string());
    for arg in &spec.args {
        command_line.push(' ');
        command_line.push_str(&quote_windows_word(arg));
    }

    match spec.kind {
        ServiceKind::SystemService => {
            let args: Vec<String> = vec![
                "create".to_string(),
                spec.name.clone(),
                format!("binPath= {command_line}"),
                "start=".to_string(),
                "auto".to_string(),
                "DisplayName=".to_string(),
                format!("Mesh-Compute agent ({})", spec.name),
                "obj=".to_string(),
                "LocalSystem".to_string(),
            ];
            let created = run("sc.exe", &args)?;
            if created.code != Some(0) {
                return Err(command_error("sc.exe", &args, &created));
            }
            // Starting is best effort: a pending start is not an install
            // failure, and `status` reports whether it actually came up.
            let start: Vec<String> = vec!["start".to_string(), spec.name.clone()];
            run_ignored("sc.exe", &start);
            Ok(())
        }
        ServiceKind::UserAgent => {
            let args: Vec<String> = vec![
                "/Create".to_string(),
                "/SC".to_string(),
                "ONLOGON".to_string(),
                "/TN".to_string(),
                spec.name.clone(),
                "/TR".to_string(),
                command_line,
                // LIMITED keeps the logon task out of the admin boundary.
                "/RL".to_string(),
                "LIMITED".to_string(),
                "/F".to_string(),
            ];
            let created = run("schtasks", &args)?;
            if created.code != Some(0) {
                return Err(command_error("schtasks", &args, &created));
            }
            Ok(())
        }
    }
}

/// `sc` reports "the specified service does not exist" as 1060.
fn windows_service_missing(outcome: &CommandOutcome) -> bool {
    if outcome.code == Some(1060) {
        return true;
    }
    let text = format!("{} {}", outcome.stdout, outcome.stderr).to_ascii_lowercase();
    text.contains("1060") || text.contains("does not exist")
}

fn windows_task_missing(outcome: &CommandOutcome) -> bool {
    let text = format!("{} {}", outcome.stdout, outcome.stderr).to_ascii_lowercase();
    text.contains("cannot find the file")
        || text.contains("does not exist")
        || text.contains("cannot find")
        || (outcome.code == Some(1) && text.contains("not found"))
}

/// True when the scheduled task's own `Status:` field says it is running.
fn windows_task_running(stdout: &str) -> bool {
    stdout.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.trim_start().starts_with("status:") && lower.contains("running")
    })
}

fn windows_status(name: &str) -> Result<ServiceStatus, ServiceError> {
    validate_service_name(name)?;
    let service_args: Vec<String> = vec!["query".to_string(), name.to_string()];
    let service = run("sc.exe", &service_args)?;

    if service.code == Some(0) {
        // `sc query` prints "STATE : 4  RUNNING".
        let running = service.stdout.to_ascii_uppercase().contains("RUNNING");
        return Ok(ServiceStatus::Installed { running });
    }
    if !windows_service_missing(&service) {
        // Access denied or a broken service manager: do not claim NotInstalled.
        return Err(command_error("sc.exe", &service_args, &service));
    }

    let task_args: Vec<String> = vec![
        "/Query".to_string(),
        "/TN".to_string(),
        name.to_string(),
        "/FO".to_string(),
        "LIST".to_string(),
    ];
    let task = run("schtasks", &task_args)?;
    if task.code == Some(0) {
        return Ok(ServiceStatus::Installed {
            running: windows_task_running(&task.stdout),
        });
    }
    if windows_task_missing(&task) {
        return Ok(ServiceStatus::NotInstalled);
    }
    Err(command_error("schtasks", &task_args, &task))
}

fn windows_uninstall(name: &str) -> Result<(), ServiceError> {
    validate_service_name(name)?;

    let service_args: Vec<String> = vec!["delete".to_string(), name.to_string()];
    let service = run("sc.exe", &service_args)?;
    if service.code == Some(0) {
        return Ok(());
    }

    let task_args: Vec<String> = vec![
        "/Delete".to_string(),
        "/F".to_string(),
        "/TN".to_string(),
        name.to_string(),
    ];
    let task = run("schtasks", &task_args)?;
    if task.code == Some(0) {
        return Ok(());
    }

    // Removing something that is not there is success, not an error.
    if windows_service_missing(&service) && windows_task_missing(&task) {
        return Ok(());
    }
    if service.looks_like_access_denied() {
        return Err(command_error("sc.exe", &service_args, &service));
    }
    if task.looks_like_access_denied() {
        return Err(command_error("schtasks", &task_args, &task));
    }
    Err(ServiceError::Command(format!(
        "neither the service (`{}`) nor the scheduled task (`{}`) could be removed: {}; {}",
        render_command("sc.exe", &service_args),
        render_command("schtasks", &task_args),
        service.detail(),
        task.detail()
    )))
}

// ---------------------------------------------------------------------------
// systemd (Linux)
// ---------------------------------------------------------------------------

fn xdg_config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn systemctl(scope_user: bool, rest: &[String]) -> Vec<String> {
    let mut args: Vec<String> = Vec::with_capacity(rest.len() + 1);
    if scope_user {
        args.push("--user".to_string());
    }
    args.extend(rest.iter().cloned());
    args
}

fn linux_install(spec: &ServiceSpec) -> Result<(), ServiceError> {
    validate_service_name(&spec.name)?;
    let program = resolved_program(&spec.program);
    let user_scope = spec.kind == ServiceKind::UserAgent;
    let unit_name = format!("{}.service", spec.name);
    let unit = render_systemd_unit(
        &format!("Mesh-Compute agent ({})", spec.name),
        &program,
        &spec.args,
        user_scope,
    );

    if user_scope {
        let dir = match xdg_config_home() {
            Some(base) => base.join("systemd").join("user"),
            None => home_dir()?.join(".config").join("systemd").join("user"),
        };
        std::fs::create_dir_all(&dir).map_err(|error| {
            ServiceError::Command(format!(
                "failed to create `{}`: {error}",
                dir.display()
            ))
        })?;
        let path = dir.join(&unit_name);
        write_unit_file(&path, &unit)?;
        run_checked("systemctl", &systemctl(true, &["daemon-reload".to_string()]))?;
        run_checked(
            "systemctl",
            &systemctl(
                true,
                &[
                    "enable".to_string(),
                    "--now".to_string(),
                    unit_name.clone(),
                ],
            ),
        )?;
        return Ok(());
    }

    // System scope: stage the unit, then install it as root. The temp file is
    // world-readable so `sudo install` can read it from the same user.
    let staged = std::env::temp_dir().join(format!("{unit_name}.{}", std::process::id()));
    write_unit_file(&staged, &unit)?;
    let destination = format!("/etc/systemd/system/{unit_name}");
    let install_args: Vec<String> = vec![
        "-m".to_string(),
        "0644".to_string(),
        staged.display().to_string(),
        destination,
    ];
    let installed = sudo_command("install", &install_args);
    let _ = std::fs::remove_file(&staged);
    installed?;

    sudo_command(
        "systemctl",
        &["daemon-reload".to_string()],
    )?;
    sudo_command(
        "systemctl",
        &[
            "enable".to_string(),
            "--now".to_string(),
            unit_name,
        ],
    )?;
    Ok(())
}

fn linux_status(name: &str) -> Result<ServiceStatus, ServiceError> {
    validate_service_name(name)?;
    let unit_name = format!("{}.service", name);

    // `systemctl show -p LoadState --value` prints "loaded" for an installed
    // unit and "not-found" otherwise, with exit code 0 either way.
    for user_scope in [true, false] {
        let show = systemctl(
            user_scope,
            &[
                "show".to_string(),
                "-p".to_string(),
                "LoadState".to_string(),
                "--value".to_string(),
                unit_name.clone(),
            ],
        );
        let outcome = run("systemctl", &show)?;
        if outcome.stdout.trim() == "loaded" {
            let active = systemctl(
                user_scope,
                &["is-active".to_string(), "--quiet".to_string(), unit_name],
            );
            let running = run("systemctl", &active)?.code == Some(0);
            return Ok(ServiceStatus::Installed { running });
        }
    }
    Ok(ServiceStatus::NotInstalled)
}

fn linux_uninstall(name: &str) -> Result<(), ServiceError> {
    validate_service_name(name)?;
    let unit_name = format!("{}.service", name);
    let mut removed_something = false;

    let user_unit = match xdg_config_home() {
        Some(base) => Some(base.join("systemd").join("user").join(&unit_name)),
        None => home_dir()
            .ok()
            .map(|home| home.join(".config").join("systemd").join("user").join(&unit_name)),
    };
    if let Some(path) = user_unit {
        if path.exists() {
            run_ignored(
                "systemctl",
                &systemctl(
                    true,
                    &[
                        "disable".to_string(),
                        "--now".to_string(),
                        unit_name.clone(),
                    ],
                ),
            );
            std::fs::remove_file(&path).map_err(|error| {
                ServiceError::Command(format!("failed to remove `{}`: {error}", path.display()))
            })?;
            run_ignored("systemctl", &systemctl(true, &["daemon-reload".to_string()]));
            removed_something = true;
        }
    }

    let system_unit = PathBuf::from(format!("/etc/systemd/system/{unit_name}"));
    if system_unit.exists() {
        // The unit may already be stopped; the removal below is the real check.
        if let Ok(outcome) = run(
            "sudo",
            &sudo_argv(
                "systemctl",
                &[
                    "disable".to_string(),
                    "--now".to_string(),
                    unit_name.clone(),
                ],
            ),
        ) {
            if outcome.code != Some(0) {
                tracing::debug!(
                    detail = %outcome.detail(),
                    "system unit was not running when it was removed"
                );
            }
        }
        sudo_command(
            "rm",
            &["-f".to_string(), system_unit.display().to_string()],
        )?;
        sudo_command("systemctl", &["daemon-reload".to_string()])?;
        removed_something = true;
    }

    // Idempotent: nothing installed means the request is already satisfied.
    if !removed_something {
        tracing::debug!(name, "no systemd unit found to remove");
    }
    Ok(())
}

fn sudo_argv(program: &str, args: &[String]) -> Vec<String> {
    let mut full: Vec<String> = vec!["-n".to_string(), program.to_string()];
    full.extend(args.iter().cloned());
    full
}

// ---------------------------------------------------------------------------
// launchd (macOS)
// ---------------------------------------------------------------------------

fn current_uid() -> Result<String, ServiceError> {
    let outcome = run("id", &["-u".to_string()])?;
    if outcome.code != Some(0) {
        return Err(ServiceError::Command(format!(
            "`id -u` failed with exit code {:?}: {}",
            outcome.code,
            outcome.detail()
        )));
    }
    let uid = outcome.stdout.trim().to_string();
    if uid.is_empty() || !uid.chars().all(|c| c.is_ascii_digit()) {
        return Err(ServiceError::Command(format!(
            "`id -u` returned an unusable uid: {uid:?}"
        )));
    }
    Ok(uid)
}

fn launchd_user_plist(name: &str) -> Result<PathBuf, ServiceError> {
    Ok(home_dir()?
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{name}.plist")))
}

fn launchd_system_plist(name: &str) -> PathBuf {
    PathBuf::from(format!("/Library/LaunchDaemons/{name}.plist"))
}

fn macos_install(spec: &ServiceSpec) -> Result<(), ServiceError> {
    validate_service_name(&spec.name)?;
    let program = resolved_program(&spec.program);
    let plist = render_launchd_plist(
        &spec.name,
        &program,
        &spec.args,
        spec.kind == ServiceKind::SystemService,
    );

    match spec.kind {
        ServiceKind::UserAgent => {
            let path = launchd_user_plist(&spec.name)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    ServiceError::Command(format!(
                        "failed to create `{}`: {error}",
                        parent.display()
                    ))
                })?;
            }
            write_unit_file(&path, &plist)?;

            let uid = current_uid()?;
            // Unload a previous copy so the new plist takes effect; a first
            // install has nothing to unload.
            run_ignored(
                "launchctl",
                &[
                    "bootout".to_string(),
                    format!("gui/{uid}/{}", spec.name),
                ],
            );
            run_checked(
                "launchctl",
                &[
                    "bootstrap".to_string(),
                    format!("gui/{uid}"),
                    path.display().to_string(),
                ],
            )?;
            Ok(())
        }
        ServiceKind::SystemService => {
            let path = launchd_system_plist(&spec.name);
            let staged = std::env::temp_dir().join(format!(
                "{}.plist.{}",
                spec.name,
                std::process::id()
            ));
            write_unit_file(&staged, &plist)?;
            let installed = sudo_command(
                "install",
                &[
                    "-m".to_string(),
                    "0644".to_string(),
                    staged.display().to_string(),
                    path.display().to_string(),
                ],
            );
            let _ = std::fs::remove_file(&staged);
            installed?;

            if let Ok(outcome) = run(
                "sudo",
                &sudo_argv(
                    "launchctl",
                    &[
                        "bootout".to_string(),
                        "system".to_string(),
                        path.display().to_string(),
                    ],
                ),
            ) {
                if outcome.code != Some(0) {
                    tracing::debug!(
                        detail = %outcome.detail(),
                        "launchd daemon was not loaded before install"
                    );
                }
            }
            sudo_command(
                "launchctl",
                &[
                    "bootstrap".to_string(),
                    "system".to_string(),
                    path.display().to_string(),
                ],
            )?;
            Ok(())
        }
    }
}

fn macos_status(name: &str) -> Result<ServiceStatus, ServiceError> {
    validate_service_name(name)?;

    if let Ok(uid) = current_uid() {
        let outcome = run(
            "launchctl",
            &["print".to_string(), format!("gui/{uid}/{name}")],
        )?;
        if outcome.code == Some(0) {
            let running = outcome.stdout.contains("state = running");
            return Ok(ServiceStatus::Installed { running });
        }
    }

    let system = run("launchctl", &["print".to_string(), format!("system/{name}")])?;
    if system.code == Some(0) {
        let running = system.stdout.contains("state = running");
        return Ok(ServiceStatus::Installed { running });
    }

    // Unreadable job tables (permissions) still tell us nothing about the
    // files, so fall back to the plists the install wrote.
    if launchd_user_plist(name).map(|path| path.exists()).unwrap_or(false)
        || launchd_system_plist(name).exists()
    {
        return Ok(ServiceStatus::Installed { running: false });
    }
    Ok(ServiceStatus::NotInstalled)
}

fn macos_uninstall(name: &str) -> Result<(), ServiceError> {
    validate_service_name(name)?;

    if let Some(path) = launchd_user_plist(name).ok() {
        if path.exists() {
            if let Ok(uid) = current_uid() {
                run_ignored(
                    "launchctl",
                    &[
                        "bootout".to_string(),
                        format!("gui/{uid}/{name}"),
                    ],
                );
            }
            std::fs::remove_file(&path).map_err(|error| {
                ServiceError::Command(format!("failed to remove `{}`: {error}", path.display()))
            })?;
        }
    }

    let system = launchd_system_plist(name);
    if system.exists() {
        if let Ok(outcome) = run(
            "sudo",
            &sudo_argv(
                "launchctl",
                &[
                    "bootout".to_string(),
                    "system".to_string(),
                    system.display().to_string(),
                ],
            ),
        ) {
            if outcome.code != Some(0) {
                tracing::debug!(
                    detail = %outcome.detail(),
                    "launchd daemon was not loaded before removal"
                );
            }
        }
        sudo_command("rm", &["-f".to_string(), system.display().to_string()])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_unit_quotes_arguments_and_target() {
        let unit = render_systemd_unit(
            "Mesh-Compute agent (mesh-agent)",
            Path::new("/opt/Mesh Compute/mesh agent"),
            &[
                "--daemon".to_string(),
                "--label=my agent".to_string(),
                "100%".to_string(),
            ],
            true,
        );
        assert!(unit.contains(
            "ExecStart=\"/opt/Mesh Compute/mesh agent\" --daemon \"--label=my agent\" 100%%"
        ));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains("Type=simple"));
        assert!(unit.ends_with('\n'));

        let system = render_systemd_unit(
            "Mesh-Compute agent",
            Path::new("/usr/local/bin/mesh-agent"),
            &[],
            false,
        );
        assert!(system.contains("ExecStart=/usr/local/bin/mesh-agent\n"));
        assert!(system.contains("WantedBy=multi-user.target"));
    }

    #[test]
    fn systemd_unit_escapes_quotes_backslashes_and_newlines() {
        // A quote/backslash in an argument cannot break out of ExecStart.
        let unit = render_systemd_unit(
            "agent\nExecStart=/bin/evil",
            Path::new("/usr/bin/mesh-agent"),
            &[r#"--note="x"\y"#.to_string()],
            true,
        );
        let exec_lines = unit
            .lines()
            .filter(|line| line.starts_with("ExecStart="))
            .count();
        assert_eq!(exec_lines, 1, "newline in description must not add a key");
        assert!(unit.contains(r#"ExecStart=/usr/bin/mesh-agent "--note=\"x\"\\y""#));
        assert!(!unit.contains("\nExecStart=/bin/evil"));
    }

    #[test]
    fn systemd_quote_leaves_simple_words_alone() {
        assert_eq!(systemd_quote("--daemon"), "--daemon");
        assert_eq!(systemd_quote("/usr/bin/mesh-agent"), "/usr/bin/mesh-agent");
        assert_eq!(systemd_quote(""), "\"\"");
        assert_eq!(systemd_quote("a b"), "\"a b\"");
        assert_eq!(systemd_quote("100%"), "100%%");
    }

    #[test]
    fn launchd_plist_escapes_xml_values() {
        let plist = render_launchd_plist(
            "mesh-agent",
            Path::new("/Applications/Mesh & Compute/mesh-agent"),
            &[
                "--title=<ready>".to_string(),
                r#"--label="quoted""#.to_string(),
            ],
            false,
        );
        assert!(plist.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(plist.contains("<!DOCTYPE plist"));
        assert!(plist.contains("<string>mesh-agent</string>"));
        assert!(plist.contains("Mesh &amp; Compute"));
        assert!(plist.contains("--title=&lt;ready&gt;"));
        assert!(plist.contains("--label=&quot;quoted&quot;"));
        assert!(!plist.contains("<ready>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<KeepAlive/>") || plist.contains("<false/>"));
        // ProgramArguments lists the executable first, then the flags.
        let program_at = plist.find("ProgramArguments").unwrap();
        let exe_at = plist[program_at..]
            .find("/Applications/Mesh &amp; Compute/mesh-agent")
            .map(|offset| program_at + offset)
            .unwrap();
        assert!(exe_at > program_at);

        let daemon = render_launchd_plist("mesh-agent", Path::new("/bin/a"), &[], true);
        assert!(daemon.contains("<true/>"));
    }

    #[test]
    fn service_name_validation_blocks_traversal_and_flags() {
        for good in ["mesh-agent", "mesh_agent", "Mesh.Agent", "agent1"] {
            assert!(validate_service_name(good).is_ok(), "{good} should be valid");
        }
        for bad in [
            "",
            " ",
            "..",
            "../agent",
            "agent/other",
            "agent name",
            "-rm",
            ".hidden",
            "agent\n",
            "агент",
        ] {
            assert!(
                validate_service_name(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn render_command_quotes_words_with_spaces() {
        let args: Vec<String> = vec![
            "create".to_string(),
            "Mesh Agent".to_string(),
            r#"binPath= "C:\Program Files\Mesh Compute\mesh-agent.exe" --daemon"#.to_string(),
        ];
        let rendered = render_command("sc.exe", &args);
        assert!(rendered.starts_with("sc.exe create"));
        assert!(rendered.contains("\"Mesh Agent\""));
        assert!(rendered.contains("Program Files"));
        assert!(rendered.contains(r#"\"C:\Program Files"#));
        // It is a message, never passed to a shell.
        assert_eq!(render_command("systemctl", &[]), "systemctl");
    }

    #[test]
    fn resolved_program_is_absolute() {
        let relative = Path::new("target/debug/mesh-agent");
        let resolved = resolved_program(relative);
        assert!(resolved.is_absolute(), "{resolved:?} should be absolute");
    }
}
