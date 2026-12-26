//! Binary entrypoint for the `mesh-launch` IFEO proxy executable.

use std::ffi::OsString;
use std::process::ExitCode;

mod redirect;

use mesh_launch::{parse_target_and_args, run_target, LauncherConfig};

fn main() -> ExitCode {
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    // Turning decide-before-start on or off. Windows never passes this: it
    // puts the full path of the program first.
    if raw_args.get(1).is_some_and(|a| a == "--ifeo") {
        return manage(&raw_args[2..]);
    }
    if raw_args.get(1).is_some_and(|a| a == "--console") {
        return print_to(raw_args.get(2).and_then(|p| p.to_str()?.parse().ok()));
    }
    if raw_args.get(1).is_some_and(|a| a == "--hold") {
        return hold(raw_args.get(2).and_then(|p| p.to_str()?.parse().ok()));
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

/// Keep process `pid` suspended while Mesh runs its work on another device.
/// `end <code>` on standard input ends it with that code. Anything else,
/// including Mesh stopping and closing the pipe, lets it run here.
fn hold(pid: Option<u32>) -> ExitCode {
    use std::io::Write;
    let Some(Ok(held)) = pid.map(mesh_winplat::governor::hold_process) else {
        return ExitCode::from(1);
    };
    let held = std::sync::Arc::new(held);
    let say = |word: &str| {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{word}").and_then(|()| out.flush());
    };
    say("held");
    let watched = held.clone();
    std::thread::spawn(move || {
        watched.wait();
        say("gone");
        std::process::exit(0);
    });
    let mut order = String::new();
    let _ = std::io::stdin().read_line(&mut order);
    match order.trim().strip_prefix("end ").and_then(|code| code.parse().ok()) {
        Some(code) => held.end(code),
        None => held.release(),
    }
    ExitCode::SUCCESS
}

/// Write a moved program's output where process `pid` would have written it:
/// the file or pipe it was redirected to, otherwise the terminal it is using.
/// Standard input holds parts of `[stream: 1 or 2][length: u32 LE][bytes]`. A
/// part with stream 3 asks for what the program should read next, and the
/// answer goes to standard output in the same form, with 1 first if the text is
/// used up by reading it and 0 if the program could still read it itself. A 2
/// with no text says the program has lost its own place at the terminal.
fn print_to(pid: Option<u32>) -> ExitCode {
    use std::io::{Read as _, Write};
    use windows::Win32::System::Console::{AttachConsole, FreeConsole};
    let Some(pid) = pid else {
        return ExitCode::from(2);
    };
    // SAFETY: plain calls with no pointers.
    let joined = unsafe {
        let _ = FreeConsole();
        AttachConsole(pid).is_ok()
    };
    let mut terminal = joined
        .then(|| std::fs::OpenOptions::new().write(true).open("CONOUT$").ok())
        .flatten();
    let mut files = [redirect::target(pid, 1), redirect::target(pid, 2)];

    // Reading waits for the person, and printing must go on meanwhile.
    let (ask, asked) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut source = Source::of(pid);
        while asked.recv().is_ok() {
            if source.take_turn() {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&[2, 0, 0, 0, 0]).and_then(|()| out.flush());
            }
            let (used, text) = source.next();
            let mut out = std::io::stdout().lock();
            let sent = out
                .write_all(&[u8::from(used)])
                .and_then(|()| out.write_all(&(text.len() as u32).to_le_bytes()))
                .and_then(|()| out.write_all(&text))
                .and_then(|()| out.flush());
            if sent.is_err() {
                return;
            }
        }
    });

    let mut input = std::io::stdin().lock();
    let mut head = [0u8; 5];
    while input.read_exact(&mut head).is_ok() {
        let length = u64::from(u32::from_le_bytes([head[1], head[2], head[3], head[4]]));
        let mut part = (&mut input).take(length);
        if head[0] == 3 {
            let _ = ask.send(());
            continue;
        }
        let to = files[usize::from(head[0] == 2)].as_mut().or(terminal.as_mut());
        let written = match to {
            Some(to) => std::io::copy(&mut part, to).and_then(|_| to.flush()),
            None => std::io::copy(&mut part, &mut std::io::sink()).map(|_| ()),
        };
        if written.is_err() {
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}

/// Where a held program reads from.
enum Source {
    /// A file, and how far the program elsewhere has read. The program's own
    /// place in it is not moved, so it can still read it all if it runs here.
    File(std::fs::File, u64),
    Pipe(std::fs::File),
    /// The keyboard, and whether the program's own turn at it is over.
    Terminal(std::fs::File, bool),
    Nothing,
}

impl Source {
    fn of(pid: u32) -> Self {
        use std::io::Seek as _;
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Console::{GetConsoleMode, CONSOLE_MODE};
        match redirect::stream_of(pid, 0) {
            Some((redirect::Kind::Disk, mut file)) => {
                let at = file.stream_position().unwrap_or(0);
                Self::File(file, at)
            }
            Some((redirect::Kind::Pipe, file)) => Self::Pipe(file),
            Some((redirect::Kind::Other, file)) => {
                let mut mode = CONSOLE_MODE::default();
                // SAFETY: the handle is open and the mode is a local.
                let terminal = unsafe { GetConsoleMode(HANDLE(file.as_raw_handle()), &mut mode) }.is_ok();
                let typed = terminal
                    .then(|| std::fs::OpenOptions::new().read(true).write(true).open("CONIN$").ok())
                    .flatten();
                typed.map_or(Self::Nothing, |keys| Self::Terminal(keys, false))
            }
            None => Self::Nothing,
        }
    }

    /// The paused program may have been waiting at the keyboard already, and
    /// would then be given the first line typed. An Enter ends its wait. True if
    /// it was waiting.
    fn take_turn(&mut self) -> bool {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Console::{
            GetConsoleScreenBufferInfo, GetNumberOfConsoleInputEvents, ReadConsoleInputW, SetConsoleCursorPosition,
            WriteConsoleInputW, CONSOLE_SCREEN_BUFFER_INFO, INPUT_RECORD, INPUT_RECORD_0, KEY_EVENT, KEY_EVENT_RECORD,
            KEY_EVENT_RECORD_0,
        };
        let Self::Terminal(keys, done @ false) = self else {
            return false;
        };
        *done = true;
        let keys = HANDLE(keys.as_raw_handle());
        let screen = std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$").ok();
        let place = || {
            let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
            let screen = HANDLE(screen.as_ref()?.as_raw_handle());
            // SAFETY: the handle is open and the answer is a local.
            unsafe { GetConsoleScreenBufferInfo(screen, &mut info) }.ok().map(|()| (screen, info.dwCursorPosition))
        };
        let waiting = || {
            let mut count = 0;
            // SAFETY: as above.
            unsafe { GetNumberOfConsoleInputEvents(keys, &mut count) }.map_or(u32::MAX, |()| count)
        };
        // Typed early and still unread, so nobody was waiting for it.
        if waiting() != 0 {
            return false;
        }
        let before = place();
        let enter = INPUT_RECORD {
            EventType: KEY_EVENT as u16,
            Event: INPUT_RECORD_0 {
                KeyEvent: KEY_EVENT_RECORD {
                    bKeyDown: true.into(),
                    wRepeatCount: 1,
                    wVirtualKeyCode: 13,
                    wVirtualScanCode: 28,
                    uChar: KEY_EVENT_RECORD_0 { UnicodeChar: 13 },
                    dwControlKeyState: 0,
                },
            },
        };
        let mut count = 0;
        // SAFETY: as above.
        if unsafe { WriteConsoleInputW(keys, &[enter], &mut count) }.is_err() {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
        if waiting() != 0 {
            // Nobody took it. It is the first in line, so take it back.
            // SAFETY: as above, with room for the one that is there.
            let _ = unsafe { ReadConsoleInputW(keys, &mut [INPUT_RECORD::default()], &mut count) };
            return false;
        }
        // The Enter moved to a new line; the answer belongs after the question.
        if let (Some((screen, mut from)), Some((_, now))) = (before, place()) {
            if now.Y == from.Y {
                from.Y = (from.Y - 1).max(0); // the last line, so the text went up
            }
            // SAFETY: as above.
            let _ = unsafe { SetConsoleCursorPosition(screen, from) };
        }
        true
    }

    /// The next text, empty at the end, and whether reading it used it up.
    fn next(&mut self) -> (bool, Vec<u8>) {
        use std::io::{Read as _, Seek as _, SeekFrom};
        use std::os::windows::fs::FileExt as _;
        let mut text = vec![0u8; 32 * 1024];
        let (used, read) = match self {
            Self::File(file, at) => {
                let own = file.stream_position().unwrap_or(0);
                let read = file.seek_read(&mut text, *at).unwrap_or(0);
                let _ = file.seek(SeekFrom::Start(own));
                *at += read as u64;
                (false, read)
            }
            Self::Pipe(file) | Self::Terminal(file, _) => {
                let read = file.read(&mut text).unwrap_or(0);
                (read > 0, read)
            }
            Self::Nothing => (false, 0),
        };
        text.truncate(read);
        (used, text)
    }
}
