//! The side that runs the job: gives the program the owner's disk as a drive.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use mesh_exec::pv_lite::{rewrite_arg, rewrite_path_str};
use mesh_types::v2::PathMapRule;
use tokio::io::{AsyncRead, AsyncReadExt};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    DefineDosDeviceW, GetLogicalDrives, QueryDosDeviceW, DEFINE_DOS_DEVICE_FLAGS, DDD_REMOVE_DEFINITION,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use crate::disk::Disk;
use crate::projfs::Change;
use crate::remote::{send_changes, store, Link};
use crate::{Command, Ticket};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub exit_code: i32,
    /// Files that could not be sent home. Empty on a clean run.
    pub problems: Vec<String>,
    /// Files written outside the job's folders, which were left behind.
    pub refused: Vec<String>,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// A drive letter pointing at a folder, for this Windows session only.
struct Drive(char);

impl Drive {
    fn map(letter: char, folder: &Path) -> io::Result<Self> {
        let (name, target) = (wide(&format!("{letter}:")), wide(&folder.to_string_lossy()));
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe { DefineDosDeviceW(DEFINE_DOS_DEVICE_FLAGS(0), PCWSTR(name.as_ptr()), PCWSTR(target.as_ptr())) }?;
        Ok(Self(letter))
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        let name = wide(&format!("{}:", self.0));
        // SAFETY: as above; removes only the newest definition, which is ours.
        let _ = unsafe { DefineDosDeviceW(DDD_REMOVE_DEFINITION, PCWSTR(name.as_ptr()), PCWSTR::null()) };
    }
}

/// Letters in use, after removing any a killed app left behind. `live` ones
/// belong to jobs running now.
fn letters_in_use(base: &Path, live: &[char]) -> Vec<char> {
    let ours = format!(r"\??\{}", base.display()).to_lowercase();
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    let used = ('A'..='Z').enumerate().filter(|(i, _)| mask & (1 << i) != 0).map(|(_, letter)| letter);
    used.filter(|letter| {
        let mut target = [0u16; 1024];
        let name = wide(&format!("{letter}:"));
        // SAFETY: the buffer length is passed with the buffer.
        let length = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut target)) } as usize;
        let target = String::from_utf16_lossy(&target[..length]).to_lowercase();
        let stale = target.starts_with(&ours) && !live.contains(letter);
        if stale {
            drop(Drive(*letter));
        }
        !stale
    })
    .collect()
}

/// One owner's disk, shared by all of that owner's jobs running here.
struct Guest {
    rules: Vec<PathMapRule>,
    drive: char,
    root: PathBuf,
    // Unmapped before the folder behind them stops being served.
    drives: Vec<Drive>,
    disk: Disk,
}

type Guests = tokio::sync::Mutex<HashMap<String, Weak<Guest>>>;

fn guests() -> &'static Guests {
    static GUESTS: OnceLock<Guests> = OnceLock::new();
    GUESTS.get_or_init(Default::default)
}

fn rule(from: impl Into<String>, to: impl Into<String>) -> PathMapRule {
    PathMapRule { from_prefix: from.into(), to_prefix: to.into() }
}

/// Where each of the owner's paths is found here. Longest first.
fn path_rules(drive: char, same_letter: &[char], windows_dir: &str) -> Vec<PathMapRule> {
    let mut rules = vec![rule(r"C:\Windows", windows_dir)];
    rules.extend(
        ('A'..='Z')
            .filter(|letter| !same_letter.contains(letter))
            .map(|letter| rule(format!("{letter}:"), format!(r"{drive}:\{letter}"))),
    );
    rules
}

async fn open_guest(base: &Path, helper: &Path, owner_id: &str, link: &Link) -> io::Result<Arc<Guest>> {
    let mut guests = guests().lock().await;
    if let Some(guest) = guests.get(owner_id).and_then(Weak::upgrade) {
        return Ok(guest);
    }
    let ownerdrives: Vec<crate::projfs::Entry> = async {
        link.deliver(|| link.get("list").query(&[("p", "")])).await?.error_for_status()?.json().await
    }
    .await
    .map_err(io::Error::other)?;

    guests.retain(|_, guest| guest.strong_count() > 0);
    let live: Vec<char> = guests.values().filter_map(Weak::upgrade).flat_map(|g| g.drives.iter().map(|d| d.0).collect::<Vec<_>>()).collect();
    let used = letters_in_use(base, &live);
    let drive = ('G'..='Z').rev().find(|l| !used.contains(l)).ok_or_else(|| io::Error::other("no free drive letter"))?;
    let root = store(base, owner_id);
    std::fs::create_dir_all(&root)?;
    // A drive the owner has and this computer does not keeps its own letter,
    // so paths on it need no translation at all.
    let same: Vec<char> = ownerdrives
        .iter()
        .filter_map(|e| e.name.chars().next())
        .filter(|letter| *letter != drive && !used.contains(letter))
        .collect();
    let windows_dir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let rules = path_rules(drive, &same, &windows_dir);

    let disk = Disk::start(helper, &root, &rules).await?;
    let mut drives = vec![Drive::map(drive, &root)?];
    for letter in same {
        drives.push(Drive::map(letter, &root.join(letter.to_string()))?);
    }
    let guest = Arc::new(Guest { rules, drive, root, drives, disk });
    guests.insert(owner_id.to_string(), Arc::downgrade(&guest));
    Ok(guest)
}

/// Variables that describe this computer and must not come from the owner.
fn belongs_here(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    matches!(
        name.as_str(),
        "SYSTEMROOT" | "WINDIR" | "COMSPEC" | "SYSTEMDRIVE" | "TEMP" | "TMP" | "COMPUTERNAME" | "OS"
            | "NUMBER_OF_PROCESSORS" | "DRIVERDATA" | "LOGONSERVER" | "SESSIONNAME" | "USERDOMAIN"
            | "USERDOMAIN_ROAMINGPROFILE" | "LLAMA_ARG_RPC"
    ) || name.starts_with("PROCESSOR_")
}

/// The program's environment: the owner's, with paths translated, on top of
/// what describes this computer.
fn environment(owner: &[(String, String)], rules: &[PathMapRule], drive: char) -> Vec<(String, String)> {
    let translate = |value: &str| {
        value.split(';').map(|part| rewrite_path_str(part, rules)).collect::<Vec<_>>().join(";")
    };
    let mut result: Vec<(String, String)> = std::env::vars().filter(|(k, _)| belongs_here(k)).collect();
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    for (name, value) in owner.iter().filter(|(k, _)| !belongs_here(k) && !k.starts_with('=')) {
        let value = match name.to_ascii_uppercase().as_str() {
            "PATH" => format!(r"{};{system}\System32;{system};{system}\System32\WindowsPowerShell\v1.0", translate(value)),
            "HOMEDRIVE" => format!("{drive}:"),
            "HOMEPATH" => format!(r"\C{value}"),
            _ => translate(value),
        };
        result.push((name.clone(), value));
    }
    result.push((crate::GUEST_MARK.into(), "1".into()));
    result
}

/// How long a file must be left alone before it is sent home mid-run.
const QUIET: Duration = Duration::from_secs(30);

/// Kills the program and everything it started when dropped.
struct Tree(HANDLE);
// SAFETY: a job handle may be used from any thread.
unsafe impl Send for Tree {}

impl Tree {
    fn holding(process: HANDLE) -> io::Result<Self> {
        // SAFETY: the structure matches the information class, and the handle
        // is owned by the returned value.
        unsafe {
            let tree = Self(CreateJobObjectW(None, PCWSTR::null())?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                tree.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )?;
            AssignProcessToJobObject(tree.0, process)?;
            Ok(tree)
        }
    }

    /// The program and everything it started that is still running.
    fn members(&self) -> Vec<u32> {
        let mut list = [0usize; 513];
        // SAFETY: the buffer and its size match; the first word of the result
        // holds two counts, the process numbers follow.
        let asked = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                list.as_mut_ptr().cast(),
                std::mem::size_of_val(&list) as u32,
                None,
            )
        };
        let count = if asked.is_ok() { list[0] >> 32 } else { 0 };
        list[1..].iter().take(count).map(|pid| *pid as u32).collect()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Send output home as it appears, keeping the end of it for the record.
async fn relay(mut from: impl AsyncRead + Unpin, link: Link, kind: &'static str) -> String {
    let mut tail = Vec::new();
    let mut buffer = vec![0u8; 32 * 1024];
    // Numbered, so that a piece sent again is not shown again.
    let mut number = 0u64;
    while let Ok(read) = from.read(&mut buffer).await {
        if read == 0 {
            break;
        }
        let piece = Bytes::copy_from_slice(&buffer[..read]);
        tail.extend_from_slice(&piece);
        let excess = tail.len().saturating_sub(64 * 1024);
        tail.drain(..excess);
        number += 1;
        let what = format!("output/{kind}?n={number}");
        if let Err(error) = link.deliver(|| link.post(&what).body(piece.clone())).await {
            tracing::warn!(%error, "some output could not be sent home");
        }
    }
    String::from_utf8_lossy(&tail).into_owned()
}

/// Run the ticket's program here. Dropping the future stops the program; what
/// it had made by then still goes home, in the background.
/// `helper` is `mesh-guest.exe`; `base` is where fetched files are kept. A
/// program with a window is given to `show`, whose work ends with the program.
pub async fn run<S: Future<Output = ()> + Send + 'static>(
    ticket: &Ticket,
    base: &Path,
    helper: &Path,
    show: impl FnOnce(u32, Link) -> S + Send + 'static,
) -> io::Result<Finished> {
    // Closed when this future is dropped.
    let (_wanted, stopped) = tokio::sync::oneshot::channel();
    tokio::spawn(run_until(stopped, ticket.clone(), base.into(), helper.into(), show))
        .await
        .map_err(io::Error::other)?
}

async fn run_until<S: Future<Output = ()> + Send + 'static>(
    stopped: tokio::sync::oneshot::Receiver<()>,
    ticket: Ticket,
    base: PathBuf,
    helper: PathBuf,
    show: impl FnOnce(u32, Link) -> S,
) -> io::Result<Finished> {
    let (ticket, base, helper) = (&ticket, &*base, &*helper);
    let link = Link::open(ticket).await?;
    let command: Command = async { link.deliver(|| link.get("command")).await?.error_for_status()?.json().await }
        .await
        .map_err(io::Error::other)?;
    let guest = open_guest(base, helper, &ticket.owner_id, &link).await?;
    let result = async {
        guest.disk.attach(&link).await?;
        let result = execute(&guest, &command, &link, stopped, show).await;
        guest.disk.detach(&link).await?;
        Ok::<_, io::Error>(result)
    }
    .await;
    // Never while another job is choosing its drive: it could take this letter
    // and then lose it when the old drive goes.
    let choosing = guests().lock().await;
    drop(guest);
    drop(choosing);
    let result = result?;
    let _ = link.deliver(|| link.post("done")).await;
    result
}

async fn execute<S: Future<Output = ()> + Send + 'static>(
    guest: &Guest,
    command: &Command,
    link: &Link,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
    show: impl FnOnce(u32, Link) -> S,
) -> io::Result<Finished> {
    let here = |path: &str| rewrite_path_str(path, &guest.rules);
    let exe = PathBuf::from(here(&command.exe));
    let (typing, theirs) = if crate::live::reads_only_pipes(&exe) {
        (None, Stdio::null())
    } else {
        crate::live::input_pipe().map(|(ours, theirs)| (Some(ours), theirs))?
    };
    let mut process = tokio::process::Command::new(&exe);
    process
        .args(command.args.iter().map(|a| rewrite_arg(a, &guest.rules)))
        .current_dir(here(&command.cwd))
        .env_clear()
        .envs(environment(&command.env, &guest.rules, guest.drive))
        .stdin(theirs)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000); // no console window
    let mut child = process
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("cannot start `{}`: {e}", command.exe)))?;
    // It holds the program's end of the input pipe.
    drop(process);
    let mut tree = child.raw_handle().map(|h| Tree::holding(HANDLE(h))).transpose()?;
    tracing::info!(exe = %exe.display(), "running another laptop's program");

    // Dropped, and so stopped, when this function returns.
    let mut window = tokio::task::JoinSet::new();
    if let (true, Some(pid)) = (command.window, child.id()) {
        window.spawn(show(pid, link.clone()));
    }
    if let Some(stdin) = typing {
        window.spawn(crate::live::feed(stdin, link.clone()));
    }
    // Connections to a server this program runs arrive on the owner's laptop.
    let mut ports = std::collections::HashSet::new();
    // A person saving in an editor should not wait long to have the file.
    let quiet = if command.window { Duration::from_secs(4) } else { QUIET };
    let out = tokio::spawn(relay(child.stdout.take().expect("piped"), link.clone(), "out"));
    let err = tokio::spawn(relay(child.stderr.take().expect("piped"), link.clone(), "err"));
    let (mut problems, mut refused) = (Vec::new(), Vec::new());
    let mut waiting: Vec<(Instant, Change)> = Vec::new();
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            _ = &mut stopped => {
                // Everything it started ends with it.
                drop(tree.take());
                let _ = child.start_kill();
                break child.wait().await?;
            }
            () = tokio::time::sleep(Duration::from_secs(if ports.is_empty() { 1 } else { 2 })) => {
                let mut pids = tree.as_ref().map(Tree::members).unwrap_or_default();
                pids.extend(child.id());
                for port in crate::live::listening(&pids) {
                    if ports.is_empty() {
                        window.spawn(crate::live::answer_dials(link.clone()));
                    }
                    if ports.insert(port) {
                        let _ = link.deliver(|| link.post(&format!("port/{port}"))).await;
                    }
                }
                let now = Instant::now();
                waiting.extend(guest.disk.changes().await?.into_iter().map(|c| (now, c)));
                // Reading a file the program still needs can lock it out, and
                // compilers then fail. Send only what has long been left alone,
                // in the order it happened.
                let quiet = waiting.iter().take_while(|(at, _)| at.elapsed() >= quiet).count();
                if quiet > 0 {
                    let ready = waiting.drain(..quiet).map(|(_, c)| c).collect();
                    let sent = send_changes(&guest.root, ready, link).await;
                    waiting.splice(..0, sent.later.into_iter().map(|c| (now, c)));
                    problems.extend(sent.problems);
                    refused.extend(sent.refused);
                }
            }
        }
    };
    // A helper the program left running may hold its output open.
    let end = |task: tokio::task::JoinHandle<String>| async {
        tokio::time::timeout(Duration::from_secs(5), task).await.ok().and_then(Result::ok).unwrap_or_default()
    };
    let (stdout_tail, stderr_tail) = tokio::join!(end(out), end(err));
    let mut waiting: Vec<Change> = waiting.into_iter().map(|(_, c)| c).collect();
    // The last close can be reported a moment after the program has gone.
    for round in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        waiting.extend(guest.disk.changes().await?);
        let sent = send_changes(&guest.root, waiting, link).await;
        waiting = sent.later;
        problems.extend(sent.problems);
        refused.extend(sent.refused);
        if round >= 2 && waiting.is_empty() {
            break;
        }
    }
    problems.extend(waiting.iter().map(|c| format!("{c:?}: still in use")));
    if !refused.is_empty() {
        let note = format!("mesh: not saved, outside this job's folders: {}\r\n", refused.join(", "));
        let _ = link.deliver(|| link.post("output/err").body(note.clone())).await;
    }
    Ok(Finished { exit_code: status.code().unwrap_or(-1), problems, refused, stdout_tail, stderr_tail })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owners_paths_are_found_on_the_drive() {
        let rules = path_rules('M', &['E'], r"C:\Windows");
        let at = |p: &str| rewrite_path_str(p, &rules);
        assert_eq!(at(r"C:\Users\me\a.py"), r"M:\C\Users\me\a.py");
        assert_eq!(at("D:/models/x.gguf"), r"M:\D\models\x.gguf");
        assert_eq!(at(r"E:\film"), r"E:\film", "a letter this computer lacks is kept");
        assert_eq!(at(r"C:\Windows\System32\cmd.exe"), r"C:\Windows\System32\cmd.exe");
        assert_eq!(rewrite_arg(r"--out=C:\r\1.png", &rules), r"--out=M:\C\r\1.png");
        assert_eq!(at("https://example.com/a"), "https://example.com/a");
    }

    #[test]
    fn the_environment_mixes_both_computers_correctly() {
        let owner = [("PATH", r"C:\Tools;D:\bin"), ("SystemRoot", r"X:\Bogus"), ("API", "a;b"), ("HOMEPATH", r"\Users\me")]
            .map(|(k, v)| (k.to_string(), v.to_string()));
        let env: HashMap<_, _> = environment(&owner, &path_rules('M', &[], r"C:\Windows"), 'M').into_iter().collect();
        assert!(env["PATH"].starts_with(r"M:\C\Tools;M:\D\bin;"));
        assert_eq!(env["API"], "a;b");
        assert_eq!(env["HOMEPATH"], r"\C\Users\me");
        assert_ne!(env.get("SystemRoot").or(env.get("SYSTEMROOT")).map(String::as_str), Some(r"X:\Bogus"));
    }

    fn built_helper() -> PathBuf {
        // Built by `cargo build -p mesh-guest`, somewhere above this test.
        std::env::current_exe()
            .unwrap()
            .ancestors()
            .map(|dir| dir.join("mesh-guest.exe"))
            .find(|p| p.is_file())
            .expect("run `cargo build -p mesh-guest` first")
    }

    /// A program that asks a question gets the answer typed on the owner's
    /// laptop, and one that serves a port is reached there.
    #[tokio::test(flavor = "multi_thread")]
    async fn typing_and_ports_reach_the_program() {
        if !crate::available() {
            return eprintln!("skipped: the Windows feature is off");
        }
        let work = std::env::temp_dir().join(format!("mesh-live-{}", std::process::id()));
        let base = std::env::temp_dir().join(format!("mesh-live-store-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        std::fs::write(
            work.join("job.ps1"),
            format!(
                "$a = [Console]::In.ReadLine(); $b = [Console]::In.ReadLine(); \"got $a and $b\"\r\n\
                 $l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Any, {free}); $l.Start()\r\n\
                 $c = $l.AcceptTcpClient(); $s = $c.GetStream(); $r = [IO.StreamReader]::new($s)\r\n\
                 $w = [IO.StreamWriter]::new($s); $w.WriteLine('hello ' + $r.ReadLine()); $w.Flush(); $c.Close()\r\n"
            ),
        )
        .unwrap();
        let owner = crate::owner::Owner::start("test-live").await.unwrap();
        let command = Command {
            exe: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into(),
            args: ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "job.ps1"].map(String::from).into(),
            cwd: work.to_string_lossy().into(),
            env: std::env::vars().collect(),
            ..Default::default()
        };
        let (lease, mut output) = owner.admit(command, &["127.0.0.1".into()]);
        let person = tokio::spawn(async move {
            let mut lines = [&b"red\r\n"[..], b"blue\r\n"].into_iter();
            let mut text = String::new();
            while let Some(output) = output.recv().await {
                match output {
                    crate::owner::Output::PortTaken => {}
                    crate::owner::Output::Ask(answer) => {
                        let line = lines.next().unwrap_or_default();
                        answer.send(line.into()).await.unwrap();
                    }
                    crate::owner::Output::Out(b) | crate::owner::Output::Err(b) => text += &String::from_utf8_lossy(&b),
                    crate::owner::Output::Window(_) => {}
                }
            }
            text
        });
        let ticket = lease.ticket.clone();
        let visitor = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            // Both halves run on this computer, so the program itself holds the
            // port here; the relay is exercised by asking for it through a job.
            for _ in 0..1200 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if let Ok(mut door) = tokio::net::TcpStream::connect(("127.0.0.1", free)).await {
                    door.write_all(b"mesh\n").await.unwrap();
                    let mut answer = String::new();
                    door.read_to_string(&mut answer).await.unwrap();
                    return answer;
                }
            }
            String::new()
        });
        let helper = built_helper();
        let run = run(&ticket, &base, &helper, |_, _| async {});
        let done = tokio::time::timeout(Duration::from_secs(150), run).await.expect("it never finished").unwrap();
        drop(lease);
        assert_eq!(done.exit_code, 0, "{done:?}");
        assert!(person.await.unwrap().contains("got red and blue"), "{done:?}");
        assert_eq!(visitor.await.unwrap().trim(), "hello mesh");
        std::fs::remove_dir_all(&work).ok();
        std::fs::remove_dir_all(&base).ok();
    }

    /// Wi-Fi drops after a line arrived and before the answer to it did.
    #[tokio::test(flavor = "multi_thread")]
    async fn output_sent_again_is_shown_once() {
        let owner = crate::owner::Owner::start("test-again").await.unwrap();
        let (lease, mut output) = owner.admit(Command::default(), &["127.0.0.1".into()]);
        let base = crate::remote::tests::dropping_once(&lease.ticket.addresses[0]).await;
        let link = Link::new(Link::client().unwrap(), base, lease.ticket.token.clone());
        assert_eq!(relay(&b"step 10\n"[..], link.clone(), "out").await, "step 10\n");
        drop(link);
        drop(lease);
        let mut shown = String::new();
        while let Some(crate::owner::Output::Out(bytes)) = output.recv().await {
            shown += &String::from_utf8_lossy(&bytes);
        }
        assert_eq!(shown, "step 10\n");
    }

    /// The first of two jobs to end must leave the other its drive and files.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_jobs_at_the_same_time_do_not_disturb_each_other() {
        if !crate::available() {
            return eprintln!("skipped: the Windows feature is off");
        }
        let work = std::env::temp_dir().join(format!("mesh-two-{}", std::process::id()));
        let base = std::env::temp_dir().join(format!("mesh-two-store-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("in.txt"), "word").unwrap();
        std::fs::write(work.join("short.cmd"), "@ping -n 3 127.0.0.1 >nul\r\n@copy in.txt short.txt >nul\r\n").unwrap();
        std::fs::write(work.join("long.cmd"), "@echo one> first.txt\r\n@ping -n 7 127.0.0.1 >nul\r\n@copy in.txt long.txt >nul\r\n").unwrap();
        let owner = crate::owner::Owner::start("test-two").await.unwrap();
        let helper = built_helper();
        let job = async |name: &str| {
            let command = Command {
                exe: work.join(name).to_string_lossy().into(),
                cwd: work.to_string_lossy().into(),
                env: std::env::vars().collect(),
                ..Default::default()
            };
            let (lease, _output) = owner.admit(command, &["127.0.0.1".into()]);
            let done = run(&lease.ticket, &base, &helper, |_, _| async {}).await.unwrap();
            lease.settle();
            done
        };
        let (long, short) = tokio::join!(job("long.cmd"), job("short.cmd"));
        assert_eq!((long.exit_code, short.exit_code), (0, 0), "{long:?} {short:?}");
        for (file, holds) in [("short.txt", "word"), ("long.txt", "word"), ("first.txt", "one")] {
            assert_eq!(std::fs::read_to_string(work.join(file)).unwrap().trim(), holds, "{file}");
        }
        std::fs::remove_dir_all(&work).ok();
        std::fs::remove_dir_all(&base).ok();
    }

    /// A drive going away as another job picks its letter must not take the
    /// new job's drive with it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_job_may_start_while_another_ends() {
        if !crate::available() {
            return eprintln!("skipped: the Windows feature is off");
        }
        let work = std::env::temp_dir().join(format!("mesh-turn-{}", std::process::id()));
        let base = std::env::temp_dir().join(format!("mesh-turn-store-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("in.txt"), "word").unwrap();
        let owner = crate::owner::Owner::start("test-turn").await.unwrap();
        let helper = built_helper();
        let lane = async |lane: usize| {
            for turn in 0..6 {
                let name = format!("{lane}-{turn}");
                std::fs::write(work.join(format!("{name}.cmd")), format!("@copy in.txt {name}.txt >nul\r\n")).unwrap();
                let command = Command {
                    exe: work.join(format!("{name}.cmd")).to_string_lossy().into(),
                    cwd: work.to_string_lossy().into(),
                    env: std::env::vars().collect(),
                    ..Default::default()
                };
                let (lease, _output) = owner.admit(command, &["127.0.0.1".into()]);
                let done = run(&lease.ticket, &base, &helper, |_, _| async {}).await;
                lease.settle();
                assert_eq!(done.as_ref().map(|d| d.exit_code).ok(), Some(0), "{name}: {done:?}");
                assert_eq!(std::fs::read_to_string(work.join(format!("{name}.txt"))).unwrap(), "word", "{name}");
            }
        };
        tokio::join!(lane(0), lane(1), lane(2));
        std::fs::remove_dir_all(&work).ok();
        std::fs::remove_dir_all(&base).ok();
    }

    /// Stopping a server must not lose what it had just written.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_program_still_sends_its_files() {
        if !crate::available() {
            return eprintln!("skipped: the Windows feature is off");
        }
        let work = std::env::temp_dir().join(format!("mesh-stop-{}", std::process::id()));
        let base = std::env::temp_dir().join(format!("mesh-stop-store-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("job.cmd"), "@echo off\r\necho kept> made.txt\r\necho ready\r\nping -n 60 127.0.0.1 >nul\r\n").unwrap();
        let owner = crate::owner::Owner::start("test-stop").await.unwrap();
        let command = Command {
            exe: work.join("job.cmd").to_string_lossy().into(),
            cwd: work.to_string_lossy().into(),
            env: std::env::vars().collect(),
            ..Default::default()
        };
        let (lease, mut output) = owner.admit(command, &["127.0.0.1".into()]);
        let helper = built_helper();
        tokio::select! {
            done = run(&lease.ticket, &base, &helper, |_, _| async {}) => panic!("it ended by itself: {done:?}"),
            () = async {
                while let Some(said) = output.recv().await {
                    if matches!(&said, crate::owner::Output::Out(b) if b.starts_with(b"ready")) {
                        return;
                    }
                }
            } => {}
        }
        drop(lease);
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if work.join("made.txt").exists() {
                break;
            }
        }
        assert_eq!(std::fs::read_to_string(work.join("made.txt")).unwrap().trim(), "kept");
        std::fs::remove_dir_all(&work).ok();
        std::fs::remove_dir_all(&base).ok();
    }

    /// Two real halves on one computer: the owner's Python runs from the
    /// projected drive, reads a file, writes one, and prints.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_runs_from_the_owners_disk() {
        if !crate::available() {
            return eprintln!("skipped: the Windows feature is off");
        }
        let work = std::env::temp_dir().join(format!("mesh-owner-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("in.txt"), "forty two").unwrap();
        std::fs::create_dir(work.join("old")).unwrap();
        std::fs::write(
            work.join("job.cmd"),
            "@echo off\r\nset /p word=<in.txt\r\necho read %word%\r\necho %word%> out.txt\r\nmkdir sub\r\necho deep> sub\\d.txt\r\nif not exist old mkdir old\r\necho new> old\\b.txt\r\nexit /b 7\r\n",
        )
        .unwrap();
        let owner = crate::owner::Owner::start("test-owner").await.unwrap();
        let command = Command {
            exe: work.join("job.cmd").to_string_lossy().into(),
            cwd: work.to_string_lossy().into(),
            env: std::env::vars().collect(),
            ..Default::default()
        };
        let base = std::env::temp_dir().join(format!("mesh-store-{}", std::process::id()));
        let helper = built_helper();
        for round in 0..2 {
            let (lease, mut output) = owner.admit(command.clone(), &["127.0.0.1".into()]);
            let done = run(&lease.ticket, &base, &helper, |_, _| async {}).await.unwrap();
            assert_eq!((done.exit_code, &done.problems[..]), (7, &[][..]), "{done:?}");
            drop(lease);
            let mut text = Vec::new();
            while let Some(crate::owner::Output::Out(bytes)) = output.recv().await {
                text.extend_from_slice(&bytes);
            }
            let expected = if round == 0 { "forty two" } else { "changed" };
            assert_eq!(String::from_utf8_lossy(&text).trim(), format!("read {expected}"));
            assert_eq!(std::fs::read_to_string(work.join("out.txt")).unwrap().trim(), expected);
            assert_eq!(std::fs::read_to_string(work.join(r"sub\d.txt")).unwrap().trim(), "deep");
            std::fs::remove_dir_all(work.join("sub")).unwrap();
            // A folder that was here all along and is then deleted here: the
            // next run must be able to make it again.
            assert_eq!(std::fs::read_to_string(work.join(r"old\b.txt")).unwrap().trim(), "new");
            std::fs::remove_dir_all(work.join("old")).unwrap();
            // An edit between runs must be noticed.
            std::fs::write(work.join("in.txt"), "changed").unwrap();
        }
        std::fs::remove_dir_all(&work).ok();
        std::fs::remove_dir_all(&base).ok();
    }
}
