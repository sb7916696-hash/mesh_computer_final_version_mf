//! What keeps a moved program connected to the person who started it: typing,
//! and the network ports it opens.

use std::collections::HashMap;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use futures_util::Stream;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER};
use windows::Win32::Networking::WinSock::{getsockname, AF_INET, AF_INET6, SOCKADDR, SOCKET};
use windows::Win32::Storage::FileSystem::{GetFileType, GetFinalPathNameByHandleW, FILE_TYPE_DISK, GETFINALPATHNAMEBYHANDLE_FLAGS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION};

use crate::remote::Link;

/// Search tools that read whatever is piped to them instead of the folder.
/// With no pipe they search the folder, which is what was asked for.
pub(crate) fn reads_only_pipes(exe: &Path) -> bool {
    let name = exe.file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    ["rg", "ag", "ack", "fzf"].contains(&name.as_str())
}

// --- typing -------------------------------------------------------------------

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationFile(file: HANDLE, status: *mut [usize; 2], info: *mut [u32; 10], length: u32, class: u32) -> i32;
    fn NtQueryInformationProcess(process: HANDLE, class: u32, info: *mut core::ffi::c_void, length: u32, needed: *mut u32) -> i32;
}

/// A pipe for a program's input. The ordinary kind may not be asked how full it
/// is, so this one is opened for both directions at this end.
pub(crate) fn input_pipe() -> io::Result<(NamedPipeServer, std::process::Stdio)> {
    let name = format!(r"\\.\pipe\mesh-input-{}", uuid::Uuid::new_v4().simple());
    let ours = ServerOptions::new().first_pipe_instance(true).max_instances(1).in_buffer_size(65536).out_buffer_size(65536).create(&name)?;
    let theirs = std::fs::File::open(&name)?;
    Ok((ours, theirs.into()))
}

/// How many bytes the pipe would take right now. A reader waiting on an empty
/// pipe is counted against it, which is how a waiting program is noticed.
fn space(pipe: &NamedPipeServer) -> Option<u32> {
    const LOCAL_INFORMATION: u32 = 24;
    const WRITE_QUOTA_AVAILABLE: usize = 7;
    let (mut status, mut info) = ([0usize; 2], [0u32; 10]);
    // SAFETY: both buffers outlive the call and the size is the buffer's own.
    let answer = unsafe {
        NtQueryInformationFile(HANDLE(pipe.as_raw_handle()), &mut status, &mut info, 40, LOCAL_INFORMATION)
    };
    (answer == 0).then_some(info[WRITE_QUOTA_AVAILABLE])
}

/// Give the program what is typed on the owner's laptop, but only when it is
/// really waiting for it. A line typed early stays in the owner's terminal.
pub(crate) async fn feed(mut stdin: NamedPipeServer, link: Link) {
    // Already joined, but writing needs to have been told so.
    if stdin.connect().await.is_err() {
        return;
    }
    let Some(mut full) = space(&stdin) else {
        return;
    };
    let (mut sent, mut steady) = (0u32, 0u32);
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let Some(now) = space(&stdin) else {
            return;
        };
        full = full.max(now);
        let short = full - now;
        // Less missing than was last sent may be text it has not read yet.
        steady = if short == 0 { 0 } else { steady + 1 };
        if short == 0 || (short <= sent && steady < 40) {
            continue;
        }
        let reply = link.post("typed").timeout(Duration::from_secs(40)).send().await;
        let Ok(reply) = reply.and_then(reqwest::Response::error_for_status) else {
            return;
        };
        if reply.status() == reqwest::StatusCode::NO_CONTENT {
            continue;
        }
        match reply.bytes().await {
            Ok(text) if !text.is_empty() => {
                sent = text.len() as u32;
                steady = 0;
                if stdin.write_all(&text).await.is_err() || stdin.flush().await.is_err() {
                    return;
                }
            }
            // The end of the input: closing the pipe says so to the program.
            _ => return,
        }
    }
}

// --- ports --------------------------------------------------------------------

/// Every listening TCP port with the process that has it.
fn listeners() -> Vec<(u16, u32)> {
    let mut found = Vec::new();
    // Row size, and where the port and process number are in a row.
    for (family, row, port, pid) in [(AF_INET.0, 24, 8, 20), (AF_INET6.0, 56, 20, 52)] {
        let mut size = 0u32;
        let ask = |to: Option<*mut core::ffi::c_void>, size: &mut u32| {
            // SAFETY: the size given is the size of the buffer.
            unsafe { GetExtendedTcpTable(to, size, false, u32::from(family), TCP_TABLE_OWNER_PID_LISTENER, 0) }
        };
        ask(None, &mut size);
        // Room for a few that appear between the two calls.
        size += 1024;
        let mut table = vec![0u8; size as usize];
        if ask(Some(table.as_mut_ptr().cast()), &mut size) != 0 {
            continue;
        }
        let word = |at: usize| u32::from_le_bytes([table[at], table[at + 1], table[at + 2], table[at + 3]]);
        for n in 0..word(0) as usize {
            let at = 4 + n * row;
            if at + row <= table.len() {
                found.push(((word(at + port) as u16).swap_bytes(), word(at + pid)));
            }
        }
    }
    found
}

/// The ports these processes are serving.
pub fn listening(pids: &[u32]) -> Vec<u16> {
    let mut ports: Vec<u16> =
        listeners().into_iter().filter(|(_, pid)| pids.contains(pid)).map(|(port, _)| port).collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Every open handle of a process, with the number of its kind.
fn handles(process: HANDLE) -> Vec<(usize, u32)> {
    const HANDLES: u32 = 51;
    // A count and a spare, then five words for each handle.
    let mut table = vec![0usize; 2 + 5 * 256];
    loop {
        let size = (table.len() * size_of::<usize>()) as u32;
        // SAFETY: the size given is the size of the buffer.
        let status = unsafe { NtQueryInformationProcess(process, HANDLES, table.as_mut_ptr().cast(), size, std::ptr::null_mut()) };
        if status == 0 {
            break;
        }
        if table.len() > 5 << 17 {
            return Vec::new();
        }
        table.resize(table.len() * 2, 0);
    }
    let count = table[0];
    // The kind is the upper half of the fourth word.
    table[2..].chunks_exact(5).take(count).map(|h| (h[0], (h[3] >> 32) as u32)).collect()
}

/// Close the sockets with which the paused program `pid` listens on `port`.
/// Paused, it would take visitors and never answer them.
fn free_port(pid: u32, port: u16) {
    let Ok(like) = std::net::UdpSocket::bind("127.0.0.1:0") else {
        return;
    };
    let kind = std::os::windows::io::AsRawSocket::as_raw_socket(&like) as usize;
    close_in(pid, kind, move |copy| {
        let mut address = [0u8; 128];
        let mut length = address.len() as i32;
        // SAFETY: the size given is the size of the buffer.
        let known = unsafe { getsockname(SOCKET(copy.0 as usize), address.as_mut_ptr().cast::<SOCKADDR>(), &mut length) } == 0;
        let family = u16::from_le_bytes([address[0], address[1]]);
        let at = u16::from_be_bytes([address[2], address[3]]);
        known && [AF_INET.0, AF_INET6.0].contains(&family) && at == port
    });
}

/// Close the file `path` in the paused program `pid`, which has it open in a
/// way that keeps the finished one from being saved. True if it was open.
pub(crate) fn free_file(pid: u32, path: &Path) -> bool {
    let Ok(like) = std::fs::File::open(std::env::current_exe().unwrap_or_default()) else {
        return false;
    };
    let Ok(wanted) = std::fs::canonicalize(path) else {
        return false;
    };
    let wanted = wanted.to_string_lossy().to_lowercase();
    close_in(pid, like.as_raw_handle() as usize, move |copy| {
        let mut name = [0u16; 1024];
        // SAFETY: plain calls; the size given is the size of the buffer.
        unsafe {
            if GetFileType(copy) != FILE_TYPE_DISK {
                return false;
            }
            let length = GetFinalPathNameByHandleW(copy, &mut name, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) as usize;
            length < name.len() && String::from_utf16_lossy(&name[..length]).to_lowercase() == wanted
        }
    })
}

/// Close the handles of process `pid` for which `is_it` says so. `like` is a
/// handle of ours of the same kind: sockets and files are both "File".
fn close_in(pid: u32, like: usize, is_it: impl Fn(HANDLE) -> bool + Clone + Send + 'static) -> bool {
    let mut closed = false;
    // SAFETY: plain calls; every handle opened here is closed here.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_DUP_HANDLE, false, pid) else {
            return false;
        };
        let kind = OpenProcess(PROCESS_QUERY_INFORMATION, false, GetCurrentProcessId()).ok().and_then(|me| {
            let kind = handles(me).into_iter().find(|(h, _)| *h == like).map(|(_, kind)| kind);
            let _ = CloseHandle(me);
            kind
        });
        for (theirs, _) in handles(process).into_iter().filter(|(_, k)| Some(*k) == kind) {
            let theirs = HANDLE(theirs as *mut _);
            let mut ours = HANDLE::default();
            if DuplicateHandle(process, theirs, GetCurrentProcess(), &mut ours, 0, false, DUPLICATE_SAME_ACCESS).is_err() {
                continue;
            }
            // Asking a pipe that is in use can wait for ever, so not on this thread.
            let (tell, told) = std::sync::mpsc::channel();
            let copy = ours.0 as usize;
            let is_it = is_it.clone();
            std::thread::spawn(move || {
                let copy = HANDLE(copy as *mut _);
                let found = is_it(copy);
                let _ = CloseHandle(copy);
                let _ = tell.send(found);
            });
            if told.recv_timeout(Duration::from_millis(200)) == Ok(true) {
                let mut last = HANDLE::default();
                if DuplicateHandle(process, theirs, GetCurrentProcess(), &mut last, 0, false, DUPLICATE_CLOSE_SOURCE).is_ok() {
                    let _ = CloseHandle(last);
                    closed = true;
                }
            }
        }
        let _ = CloseHandle(process);
    }
    closed
}

pub(crate) fn pieces(from: impl AsyncRead + Unpin + Send + 'static) -> impl Stream<Item = io::Result<Bytes>> + Send {
    futures_util::stream::unfold(from, |mut from| async move {
        let mut piece = vec![0u8; 32 * 1024];
        match from.read(&mut piece).await {
            Ok(0) => None,
            Ok(read) => {
                piece.truncate(read);
                Some((Ok(Bytes::from(piece)), from))
            }
            Err(error) => Some((Err(error), from)),
        }
    })
}

type Parked = Arc<Mutex<HashMap<String, (Option<OwnedReadHalf>, Option<OwnedWriteHalf>)>>>;

/// The owner's end of a moved program's ports. They close with the job.
pub(crate) struct Doors {
    open: Mutex<HashMap<u16, JoinSet<()>>>,
    closed: AtomicBool,
    parked: Parked,
    dial: mpsc::Sender<(String, u16)>,
    dials: tokio::sync::Mutex<mpsc::Receiver<(String, u16)>>,
}

impl Default for Doors {
    fn default() -> Self {
        let (dial, dials) = mpsc::channel(256);
        Self { open: Mutex::default(), closed: AtomicBool::new(false), parked: Arc::default(), dial, dials: dials.into() }
    }
}

impl Doors {
    /// Listen on `port` for this laptop only. The paused original may already
    /// have it, and then it is taken from it: true means that was done, and the
    /// original can no longer run here instead.
    pub(crate) fn open(&self, port: u16, held: u32) -> io::Result<bool> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if open.contains_key(&port) {
            return Ok(false);
        }
        if self.closed.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let users = || -> Vec<u32> { listeners().into_iter().filter(|(p, _)| *p == port).map(|(_, pid)| pid).collect() };
        let before = users();
        if before.iter().any(|pid| held == 0 || *pid != held) {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        let taken = !before.is_empty();
        if taken {
            free_port(held, port);
            if !users().is_empty() {
                return Err(io::ErrorKind::AddrInUse.into());
            }
        }
        let listen = |address: std::net::IpAddr| -> io::Result<TcpListener> {
            let socket = if address.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
            socket.bind((address, port).into())?;
            socket.listen(128)
        };
        let mut doors = JoinSet::new();
        doors.spawn(welcome(listen(std::net::Ipv4Addr::LOCALHOST.into())?, port, self.dial.clone(), self.parked.clone()));
        // Browsers try this one first for "localhost".
        if let Ok(six) = listen(std::net::Ipv6Addr::LOCALHOST.into()) {
            doors.spawn(welcome(six, port, self.dial.clone(), self.parked.clone()));
        }
        open.insert(port, doors);
        Ok(taken)
    }

    /// The job was stopped: nobody is let in any more.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.open.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.parked.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub(crate) async fn next(&self, wait: Duration) -> Option<(String, u16)> {
        tokio::time::timeout(wait, self.dials.lock().await.recv()).await.ok().flatten()
    }

    pub(crate) fn reader(&self, id: &str) -> Option<OwnedReadHalf> {
        self.parked.lock().unwrap_or_else(|e| e.into_inner()).get_mut(id)?.0.take()
    }

    pub(crate) fn writer(&self, id: &str) -> Option<OwnedWriteHalf> {
        // Asked for second or first; forgotten once both halves are taken.
        let mut parked = self.parked.lock().unwrap_or_else(|e| e.into_inner());
        let half = parked.get_mut(id)?.1.take();
        parked.retain(|_, (read, write)| read.is_some() || write.is_some());
        half
    }
}

async fn welcome(door: TcpListener, port: u16, dial: mpsc::Sender<(String, u16)>, parked: Parked) {
    while let Ok((visitor, _)) = door.accept().await {
        let _ = visitor.set_nodelay(true);
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (read, write) = visitor.into_split();
        parked.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), (Some(read), Some(write)));
        if dial.send((id, port)).await.is_err() {
            return;
        }
    }
}

/// The runner's end: connect each visitor to the program's own port.
pub(crate) async fn answer_dials(link: Link) {
    let mut visits = JoinSet::new();
    loop {
        let asked = async { link.get("dial").timeout(Duration::from_secs(40)).send().await?.error_for_status()?.json().await };
        let next: reqwest::Result<Option<(String, u16)>> = asked.await;
        while visits.try_join_next().is_some() {}
        match next {
            Ok(Some((id, port))) => {
                visits.spawn(visit(link.clone(), id, port));
            }
            Ok(None) => {}
            Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
}

async fn visit(link: Link, id: String, port: u16) {
    let tunnel = format!("tunnel/{id}");
    let program = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(program) => program,
        Err(_) => match TcpStream::connect(("::1", port)).await {
            Ok(program) => program,
            Err(error) => {
                tracing::warn!(port, %error, "the program does not answer on its port");
                // Taking both halves and dropping them closes the visitor.
                let _ = link.get(&tunnel).send().await;
                let _ = link.post(&tunnel).send().await;
                return;
            }
        },
    };
    let _ = program.set_nodelay(true);
    let (read, mut write) = program.into_split();
    let down = async {
        let mut from = link.get(&tunnel).send().await?.error_for_status()?;
        while let Some(piece) = from.chunk().await? {
            if write.write_all(&piece).await.is_err() {
                break;
            }
        }
        let _ = write.shutdown().await;
        reqwest::Result::Ok(())
    };
    let up = link.post(&tunnel).body(reqwest::Body::wrap_stream(pieces(read))).send();
    // The program closing its side ends the visit, whatever the visitor does.
    tokio::pin!(down, up);
    tokio::select! {
        _ = &mut up => {}
        _ = &mut down => { let _ = up.await; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sign that a program is waiting must appear when it reads and not before.
    #[tokio::test]
    async fn a_waiting_program_is_noticed() {
        let (stdin, theirs) = input_pipe().unwrap();
        let _child = tokio::process::Command::new(r"C:\Windows\System32\cmd.exe")
            .args(["/d", "/c", "ping -n 3 127.0.0.1 >nul & set /p a="])
            .stdin(theirs)
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut seen = Vec::new();
        for _ in 0..12 {
            seen.push(space(&stdin));
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        assert!(seen[0].is_some() && seen[1] == seen[0] && seen[11] < seen[0], "{seen:?}");
    }

    /// Not a test: the program that `a_port_is_taken_from_the_paused_program` starts.
    #[test]
    fn a_locked_file_is_taken_from_the_paused_program() {
        let path = std::env::temp_dir().join(format!("mesh-locked-{}.txt", uuid::Uuid::new_v4().simple()));
        // Opened as some packers do: nobody else may write to it or replace it.
        let script = format!("$f=[IO.File]::Open('{}','Create','Write','Read'); 'up'; Start-Sleep 60", path.display());
        let mut program = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = [0u8; 2];
        std::io::Read::read_exact(program.stdout.as_mut().unwrap(), &mut said).unwrap();
        assert!(std::fs::write(&path, "new").is_err());
        assert!(free_file(program.id(), &path));
        std::fs::write(&path, "new").unwrap();
        let _ = program.kill();
        let _ = program.wait();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_program_with_a_port() {
        if let Ok(port) = std::env::var("MESH_TEST_PORT") {
            let door = std::net::TcpListener::bind(("127.0.0.1", port.parse().unwrap())).unwrap();
            let _ = door.accept();
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_port_is_taken_from_the_paused_program() {
        let port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let mut program = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "live::tests::a_program_with_a_port"])
            .env("MESH_TEST_PORT", port.to_string())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = program.id().unwrap();
        for _ in 0..100 {
            if listening(&[pid]).contains(&port) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let doors = Doors::default();
        assert!(doors.open(port, 0).is_err(), "somebody else's port is never taken");
        assert!(doors.open(port, pid).unwrap());
        for _ in 0..8 {
            let _visitor = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            assert_eq!(doors.next(Duration::from_secs(2)).await.expect("the visitor came to us").1, port);
        }
        program.kill().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_visitor_is_carried_to_the_program_and_back() {
        // The program, on a port of its own so that both ends fit on one computer.
        let program = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = program.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = program.accept().await {
                let mut said = [0u8; 4];
                c.read_exact(&mut said).await.unwrap();
                let big = [&said[..], &vec![b'x'; 300_000]].concat();
                c.write_all(&big).await.unwrap();
            }
        });
        let here = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let owner = crate::owner::Owner::start("test-ports").await.unwrap();
        let (lease, _output) = owner.admit(crate::Command::default(), &["127.0.0.1".into()]);
        let link = Link::open(&lease.ticket).await.unwrap();
        link.post(&format!("port/{here}")).send().await.unwrap().error_for_status().unwrap();
        assert_eq!(listening(&[std::process::id()]).iter().filter(|p| **p == here).count(), 1);

        for word in [b"ping", b"pong"] {
            let mut visitor = TcpStream::connect(("127.0.0.1", here)).await.unwrap();
            visitor.write_all(word).await.unwrap();
            let next: Option<(String, u16)> = link.get("dial").send().await.unwrap().json().await.unwrap();
            let (id, port) = next.expect("someone called");
            assert_eq!(port, here);
            tokio::spawn(visit(link.clone(), id, there));
            let mut answer = Vec::new();
            visitor.read_to_end(&mut answer).await.unwrap();
            assert_eq!((&answer[..4], answer.len()), (&word[..], 300_004));
        }
        // The port closes with the job.
        drop(lease);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(TcpStream::connect(("127.0.0.1", here)).await.is_err());
    }
}
