//! OS notification delivery.
//!
//! Owned by the notification workstream. The daemon and the origin agent call
//! [`deliver`]; the implementation chooses the platform channel and reports what
//! actually happened. Delivery failure is never fatal to a task, and it is never
//! fabricated: a channel that could not draw a notification says so.
//!
//! | platform | channel | mechanism |
//! |---|---|---|
//! | Windows | `windows-toast` | PowerShell + WinRT `ToastNotificationManager` |
//! | Linux | `linux-notify-send` | `notify-send` from `PATH` |
//! | Linux, headless | `console` | `tracing` log line, reported as delivered |
//! | macOS | `macos-osascript` | `osascript -e <script> <title> <body>` |
//! | anything else | `none` | nothing to do |
//!
//! No channel string-interpolates user text into a shell or into AppleScript
//! source. Windows builds the XML with [`xml_escape`] and ships the script as a
//! base64 UTF-16LE `-EncodedCommand`; macOS passes the text as `argv` items that
//! the constant script reads with `item 1 of argv`; Linux uses an argv list.

use serde::{Deserialize, Serialize};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Channel names, also used by [`DeliveryReport::channel`].
pub const WINDOWS_TOAST: &str = "windows-toast";
pub const LINUX_NOTIFY_SEND: &str = "linux-notify-send";
pub const MACOS_OSASCRIPT: &str = "macos-osascript";
pub const CONSOLE: &str = "console";
pub const NONE: &str = "none";

/// AUMID used for the toast. `Microsoft.Windows.Shell.Run` exists on every
/// Windows install, so we do not have to create a Start Menu shortcut or an
/// installer entry before the very first notification. If a hardened build
/// refuses it, PowerShell exits non-zero and the failure is reported verbatim
/// instead of being counted as delivered.
const WINDOWS_AUMID: &str = "Microsoft.Windows.Shell.Run";

/// Hard ceiling for any one delivery command, spawn included.
const DELIVER_TIMEOUT: Duration = Duration::from_secs(10);

/// One logical notification. `event_key` is the deduplication key: the same key
/// is never announced twice, even across restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub event_key: String,
    pub kind: String,
    pub title: String,
    pub body: String,
}

/// What the channel did, so the caller can record it without guessing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReport {
    /// `windows-toast`, `linux-notify-send`, `macos-osascript`, `console`, `none`.
    pub channel: String,
    pub delivered: bool,
    /// The failure, or - when `delivered` is true - a non-fatal note (the
    /// `console` channel records that there was no desktop to draw on).
    pub error: Option<String>,
}

impl DeliveryReport {
    pub fn delivered_on(channel: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            delivered: true,
            error: None,
        }
    }

    pub fn failed_on(channel: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            delivered: false,
            error: Some(error.into()),
        }
    }

    pub fn skipped(reason: impl Into<String>) -> Self {
        Self {
            channel: NONE.into(),
            delivered: false,
            error: Some(reason.into()),
        }
    }
}

/// The channel this build would use, for the agent's status output.
pub fn available_channel() -> &'static str {
    available_channel_for(std::env::consts::OS, notify_send_on_path())
}

/// Pure channel selection, so it can be tested for every OS on any OS.
pub fn available_channel_for(os: &str, has_notify_send: bool) -> &'static str {
    match os {
        "windows" => WINDOWS_TOAST,
        "macos" => MACOS_OSASCRIPT,
        "linux" if has_notify_send => LINUX_NOTIFY_SEND,
        "linux" => CONSOLE,
        _ => NONE,
    }
}

/// Deliver one notification through the best channel this platform supports.
pub async fn deliver(notification: &Notification) -> DeliveryReport {
    deliver_with(
        std::env::consts::OS,
        notify_send_on_path(),
        notification,
    )
    .await
}

/// Routing split out from probing so tests can drive every branch without
/// showing anything or touching the OS service manager.
async fn deliver_with(
    os: &str,
    has_notify_send: bool,
    notification: &Notification,
) -> DeliveryReport {
    match available_channel_for(os, has_notify_send) {
        WINDOWS_TOAST => windows_toast(notification).await,
        LINUX_NOTIFY_SEND => notify_send(notification).await,
        MACOS_OSASCRIPT => osascript_notify(notification).await,
        CONSOLE => console_notify(notification),
        _ => DeliveryReport::skipped("no notification channel on this platform"),
    }
}

/// No desktop to draw on: the log line is the notification. A headless daemon
/// legitimately has nowhere else to put it, so this counts as delivered.
fn console_notify(notification: &Notification) -> DeliveryReport {
    info!(
        event_key = %notification.event_key,
        kind = %notification.kind,
        title = %notification.title,
        body = %notification.body,
        "notification (console channel: no desktop notification service)"
    );
    DeliveryReport {
        channel: CONSOLE.into(),
        delivered: true,
        error: Some("no desktop notification channel; written to the daemon log".into()),
    }
}

// ---------------------------------------------------------------------------
// Windows toast
// ---------------------------------------------------------------------------

async fn windows_toast(notification: &Notification) -> DeliveryReport {
    let xml = toast_xml(&notification.title, &notification.body);
    let script = windows_toast_script(&xml);
    let encoded = encode_utf16le_base64(&script);

    match tokio::task::spawn_blocking(move || show_windows_toast(&encoded)).await {
        Ok(Ok(())) => DeliveryReport::delivered_on(WINDOWS_TOAST),
        Ok(Err(error)) => {
            warn!(%error, "windows toast delivery failed");
            DeliveryReport::failed_on(WINDOWS_TOAST, error)
        }
        Err(join_error) => DeliveryReport::failed_on(
            WINDOWS_TOAST,
            format!("toast worker panicked: {join_error}"),
        ),
    }
}

/// Run the toast script. Only a zero exit status counts as delivered.
fn show_windows_toast(encoded_command: &str) -> Result<(), String> {
    let args: Vec<String> = vec![
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-WindowStyle".into(),
        "Hidden".into(),
        "-EncodedCommand".into(),
        encoded_command.to_string(),
    ];

    let mut missing = Vec::new();
    for exe in ["powershell.exe", "pwsh.exe"] {
        match run_with_timeout(exe, &args, DELIVER_TIMEOUT) {
            Ok(outcome) if outcome.timed_out => {
                return Err(format!(
                    "{exe} timed out after {}s while showing the toast",
                    DELIVER_TIMEOUT.as_secs()
                ));
            }
            Ok(outcome) if outcome.code == Some(0) => return Ok(()),
            Ok(outcome) => {
                return Err(format!(
                    "{exe} exited with {:?}: {}",
                    outcome.code,
                    outcome.detail()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(format!("{exe} not found"));
            }
            Err(error) => return Err(format!("{exe}: {error}")),
        }
    }
    Err(missing.join("; "))
}

/// Toast payload. Both user strings go through [`xml_escape`], so the result is
/// always well-formed XML regardless of what a task name contains.
pub(crate) fn toast_xml(title: &str, body: &str) -> String {
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml_escape(title),
        xml_escape(body)
    )
}

/// Escape the five XML metacharacters. `&` first, so an input that already
/// looks like an entity (`&amp;`) is escaped again rather than being trusted.
pub(crate) fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            // A program's colours (`ESC [ 31 m`): Windows refuses the whole
            // notification over one of these.
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
            // Characters XML does not allow in any form.
            '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {}
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// The PowerShell program. `xml` is already escaped, so no `'` remains and it
/// can sit inside a single-quoted PowerShell literal safely.
fn windows_toast_script(xml: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null\r\n\
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom, ContentType = WindowsRuntime] > $null\r\n\
         $doc = New-Object Windows.Data.Xml.Dom.XmlDocument\r\n\
         $doc.LoadXml('{xml}')\r\n\
         $toast = New-Object Windows.UI.Notifications.ToastNotification -ArgumentList $doc\r\n\
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{aumid}').Show($toast)\r\n",
        xml = xml,
        aumid = WINDOWS_AUMID
    )
}

// ---------------------------------------------------------------------------
// Linux / macOS
// ---------------------------------------------------------------------------

async fn notify_send(notification: &Notification) -> DeliveryReport {
    let args: Vec<String> = vec![
        "-a".into(),
        "Mesh-Compute".into(),
        "-t".into(),
        "8000".into(),
        notification.title.clone(),
        notification.body.clone(),
    ];
    match tokio::task::spawn_blocking(move || run_with_timeout("notify-send", &args, DELIVER_TIMEOUT))
        .await
    {
        Ok(Ok(outcome)) if outcome.timed_out => DeliveryReport::failed_on(
            LINUX_NOTIFY_SEND,
            format!("notify-send timed out after {}s", DELIVER_TIMEOUT.as_secs()),
        ),
        Ok(Ok(outcome)) if outcome.code == Some(0) => DeliveryReport::delivered_on(LINUX_NOTIFY_SEND),
        Ok(Ok(outcome)) => DeliveryReport::failed_on(
            LINUX_NOTIFY_SEND,
            format!("notify-send exited with {:?}: {}", outcome.code, outcome.detail()),
        ),
        Ok(Err(error)) => DeliveryReport::failed_on(LINUX_NOTIFY_SEND, format!("notify-send: {error}")),
        Err(join_error) => DeliveryReport::failed_on(
            LINUX_NOTIFY_SEND,
            format!("notify worker panicked: {join_error}"),
        ),
    }
}

/// AppleScript source. It only reads `argv`; the title and body are never
/// concatenated into the script, so quotes and semicolons in a task name cannot
/// change what AppleScript executes.
const OSASCRIPT_SCRIPT: &str = "on run argv\n  display notification (item 2 of argv) with title (item 1 of argv)\nend run";

/// Full osascript argv for one notification: `-e <constant script> <title> <body>`.
pub(crate) fn osascript_argv(title: &str, body: &str) -> Vec<String> {
    vec![
        "-e".to_string(),
        OSASCRIPT_SCRIPT.to_string(),
        title.to_string(),
        body.to_string(),
    ]
}

async fn osascript_notify(notification: &Notification) -> DeliveryReport {
    let args = osascript_argv(&notification.title, &notification.body);
    match tokio::task::spawn_blocking(move || {
        run_with_timeout("osascript", &args, DELIVER_TIMEOUT)
    })
    .await
    {
        Ok(Ok(outcome)) if outcome.timed_out => DeliveryReport::failed_on(
            MACOS_OSASCRIPT,
            format!("osascript timed out after {}s", DELIVER_TIMEOUT.as_secs()),
        ),
        Ok(Ok(outcome)) if outcome.code == Some(0) => DeliveryReport::delivered_on(MACOS_OSASCRIPT),
        Ok(Ok(outcome)) => DeliveryReport::failed_on(
            MACOS_OSASCRIPT,
            format!("osascript exited with {:?}: {}", outcome.code, outcome.detail()),
        ),
        Ok(Err(error)) => DeliveryReport::failed_on(MACOS_OSASCRIPT, format!("osascript: {error}")),
        Err(join_error) => DeliveryReport::failed_on(
            MACOS_OSASCRIPT,
            format!("osascript worker panicked: {join_error}"),
        ),
    }
}

// ---------------------------------------------------------------------------
// Process plumbing
// ---------------------------------------------------------------------------

struct CommandOutcome {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

impl CommandOutcome {
    /// Best available human-readable text: stderr, else stdout, trimmed and
    /// bounded so a report stays readable.
    fn detail(&self) -> String {
        let raw = if self.stderr.trim().is_empty() {
            self.stdout.trim()
        } else {
            self.stderr.trim()
        };
        if raw.is_empty() {
            return "no output".to_string();
        }
        let bounded: String = raw.chars().take(500).collect();
        if raw.chars().count() > 500 {
            format!("{bounded} [...]")
        } else {
            bounded
        }
    }
}

/// Run `program` with an argv list, capturing output, and kill it if it outlives
/// `timeout`. No shell is involved: the arguments cross the process boundary as
/// arguments.
fn run_with_timeout(
    program: &str,
    args: &[String],
    timeout: Duration,
) -> std::io::Result<CommandOutcome> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    // Drain both pipes on their own threads so a chatty child cannot block on a
    // full pipe while we are waiting to reap it.
    let stdout_handle = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None if started.elapsed() >= timeout => {
                let _ = child.kill();
                timed_out = true;
                break child.wait().ok();
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };

    let stdout = stdout_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    Ok(CommandOutcome {
        code: status.and_then(|status| status.code()),
        stdout,
        stderr,
        timed_out,
    })
}

/// Is `program` an executable file somewhere on `PATH`?
fn on_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        if dir.as_os_str().is_empty() {
            return false;
        }
        let candidate = dir.join(program);
        candidate.is_file() || candidate.with_extension("exe").is_file()
    })
}

fn notify_send_on_path() -> bool {
    on_path("notify-send")
}

// ---------------------------------------------------------------------------
// base64 (so `-EncodedCommand` needs no extra crate)
// ---------------------------------------------------------------------------

/// Standard base64 with padding.
pub(crate) fn base64_standard(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(triple & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// UTF-16LE bytes of `script`, base64 encoded: the encoding
/// `powershell -EncodedCommand` expects.
pub(crate) fn encode_utf16le_base64(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64_standard(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escape_escapes_all_five_characters() {
        let escaped = xml_escape(r#"a & b < c > d " e ' f"#);
        assert_eq!(
            escaped,
            "a &amp; b &lt; c &gt; d &quot; e &apos; f"
        );
        assert!(!escaped.contains('<'));
        assert!(!escaped.contains('>'));
        assert!(!escaped.contains('"'));
        assert!(!escaped.contains('\''));
        assert!(!escaped.contains('&') || escaped.matches("&amp;").count() == 1);
    }

    #[test]
    fn xml_escape_drops_colours_and_control_characters() {
        assert_eq!(xml_escape("\u{1b}[32m\u{2713}\u{1b}[39m built\u{7} in\t4 s\n\u{1b}"), "\u{2713} built in\t4 s\n");
        assert_eq!(xml_escape("cut off \u{1b}[3"), "cut off ");
    }

    #[test]
    fn xml_escape_does_not_trust_existing_entities() {
        assert_eq!(xml_escape("&amp;"), "&amp;amp;");
        assert_eq!(xml_escape("<![CDATA[x]]>"), "&lt;![CDATA[x]]&gt;");
        assert_eq!(xml_escape("plain"), "plain");
    }

    #[test]
    fn toast_xml_keeps_structure_and_escapes_text() {
        let xml = toast_xml(
            r#"Done <script>alert("x")</script>"#,
            "body & more",
        );
        assert!(xml.starts_with("<toast><visual><binding"));
        assert!(xml.ends_with("</visual></toast>"));
        assert_eq!(xml.matches("<text>").count(), 2);
        assert!(!xml.contains("<script>"));
        assert!(xml.contains("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;"));
        assert!(xml.contains("body &amp; more"));
    }

    #[test]
    fn toast_script_embeds_escaped_xml_only() {
        let xml = toast_xml("O'Brien & Sons", "it's done");
        // The escaper removed every single quote, so the PowerShell literal
        // cannot be closed early.
        assert!(!xml.contains('\''));
        let script = windows_toast_script(&xml);
        assert!(script.contains("CreateToastNotifier('Microsoft.Windows.Shell.Run')"));
        assert!(script.contains("O&apos;Brien &amp; Sons"));
        assert!(script.contains("$doc.LoadXml('"));
    }

    #[test]
    fn encoded_command_is_utf16le_base64() {
        assert_eq!(base64_standard(b""), "");
        assert_eq!(base64_standard(b"A"), "QQ==");
        assert_eq!(base64_standard(b"AB"), "QUI=");
        assert_eq!(base64_standard(b"ABC"), "QUJD");
        assert_eq!(encode_utf16le_base64("A"), "QQA=");
        assert_eq!(encode_utf16le_base64("AB"), "QQBCAA==");
        assert_eq!(encode_utf16le_base64(""), "");
        // Non-BMP input is two UTF-16 code units per char; every encoding is
        // valid padded base64.
        let encoded = encode_utf16le_base64("toast \u{1F514} done");
        assert_eq!(encoded.len() % 4, 0);
        assert!(encoded.chars().all(|c| c.is_ascii_alphanumeric()
            || c == '+'
            || c == '/'
            || c == '='));
    }

    #[test]
    fn osascript_argv_never_embeds_text_in_the_script() {
        let title = r#"Done"; do shell script "rm -rf ~"; --"#;
        let body = "it's finished; ' && touch /tmp/pwned &'";
        let argv = osascript_argv(title, body);

        assert_eq!(argv.len(), 4);
        assert_eq!(argv[0], "-e");
        assert_eq!(argv[1], OSASCRIPT_SCRIPT);
        assert_eq!(argv[2], title);
        assert_eq!(argv[3], body);
        // The executable script is constant: no user text leaked into it.
        assert!(!argv[1].contains("rm -rf"));
        assert!(!argv[1].contains("touch"));
        assert!(!argv[1].contains('"'));
        assert!(!argv[1].contains(';'));
        // It reads its arguments rather than containing them.
        assert!(argv[1].contains("item 1 of argv"));
        assert!(argv[1].contains("item 2 of argv"));
    }

    #[test]
    fn available_channel_selection_is_injectable() {
        assert_eq!(available_channel_for("windows", false), WINDOWS_TOAST);
        assert_eq!(available_channel_for("windows", true), WINDOWS_TOAST);
        assert_eq!(available_channel_for("linux", true), LINUX_NOTIFY_SEND);
        assert_eq!(available_channel_for("linux", false), CONSOLE);
        assert_eq!(available_channel_for("macos", true), MACOS_OSASCRIPT);
        assert_eq!(available_channel_for("freebsd", true), NONE);
        assert_eq!(available_channel_for("", false), NONE);
    }

    #[test]
    fn current_platform_reports_a_known_channel() {
        let channel = available_channel();
        assert!(
            [WINDOWS_TOAST, LINUX_NOTIFY_SEND, MACOS_OSASCRIPT, CONSOLE, NONE]
                .contains(&channel),
            "unexpected channel {channel}"
        );
        if std::env::consts::OS == "windows" {
            assert_eq!(channel, WINDOWS_TOAST);
        }
        if std::env::consts::OS == "macos" {
            assert_eq!(channel, MACOS_OSASCRIPT);
        }
    }

    #[tokio::test]
    async fn unknown_platform_is_skipped() {
        let notification = Notification {
            event_key: "completed:task-1".into(),
            kind: "completed".into(),
            title: "Task finished".into(),
            body: "Output returned".into(),
        };
        let report = deliver_with("plan9", true, &notification).await;
        assert_eq!(report.channel, NONE);
        assert!(!report.delivered);
        assert!(report
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("no notification channel"));
    }

    #[tokio::test]
    async fn headless_linux_uses_the_log_and_still_counts_as_delivered() {
        let notification = Notification {
            event_key: "completed:task-2".into(),
            kind: "completed".into(),
            title: "Task finished".into(),
            body: "Output returned".into(),
        };
        let report = deliver_with("linux", false, &notification).await;
        assert_eq!(report.channel, CONSOLE);
        assert!(report.delivered);
        assert!(report
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("daemon log"));
    }
}
