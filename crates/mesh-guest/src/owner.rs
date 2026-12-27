//! The side that owns the job: serves files to the laptop running it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::response::{Html, IntoResponse, Response};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use crate::live::Doors;
use crate::projfs::{Change, Entry};
use crate::{Command, Ticket, TOKEN_HEADER};

/// Text the program printed, as it printed it.
#[derive(Debug, Clone)]
pub enum Output {
    Out(Bytes),
    Err(Bytes),
    /// The program's window is up; it can be seen and used at this address,
    /// from this laptop only.
    Window(String),
    /// The program is waiting for typing. Send what it should read; nothing
    /// at all means there is no more.
    Ask(mpsc::Sender<Bytes>),
    /// The paused original has lost its port to this job, so it cannot run
    /// here any more.
    PortTaken,
}

struct Job {
    command: Command,
    /// Which of this laptop's drives over there it uses. Jobs running at the
    /// same time never share one: the first to end would clear away what the
    /// other has not sent home yet.
    place: usize,
    /// Folders this job works in: its own and any named on its command line.
    folders: Vec<PathBuf>,
    /// Gone once nobody here listens any more.
    output: Mutex<Option<mpsc::Sender<Output>>>,
    /// The last numbered piece of output and of errors that was shown.
    heard: [tokio::sync::Mutex<u64>; 2],
    /// The other laptop has sent everything home and cleared up.
    done: AtomicBool,
    view: View,
    typing: mpsc::Sender<Bytes>,
    typed: tokio::sync::Mutex<mpsc::Receiver<Bytes>>,
    /// An `Ask` is out and not answered yet.
    asked: AtomicBool,
    doors: Doors,
}

/// The program's window: pictures one way, mouse and keyboard the other.
struct View {
    /// Not the job's token: this one appears in a browser's address bar.
    id: String,
    picture: watch::Sender<Bytes>,
    shown: AtomicBool,
    input: mpsc::UnboundedSender<Vec<serde_json::Value>>,
    pending: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<serde_json::Value>>>,
}

impl View {
    fn new() -> Self {
        let (input, pending) = mpsc::unbounded_channel();
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            picture: watch::channel(Bytes::new()).0,
            shown: AtomicBool::new(false),
            input,
            pending: pending.into(),
        }
    }
}

/// Serves every job this laptop has sent out, each with its own token.
#[derive(Clone)]
pub struct Owner {
    id: String,
    port: u16,
    jobs: Arc<RwLock<HashMap<String, Arc<Job>>>>,
    places: Arc<Mutex<Places>>,
}

#[derive(Default)]
struct Places {
    used: HashSet<usize>,
    /// Left by a stopped job that may not have cleared up, oldest first.
    untidy: VecDeque<usize>,
}

/// Closes the job's access to this laptop when dropped.
pub struct Lease {
    owner: Owner,
    pub ticket: Ticket,
    /// The program has a window.
    pub window: bool,
    settled: AtomicBool,
}

/// How long a stopped job may still send home what it had already made.
const LAST_FILES: std::time::Duration = std::time::Duration::from_secs(30);

impl Lease {
    /// The other laptop said the job is over, so everything is home.
    pub fn settle(&self) {
        self.settled.store(true, Ordering::Relaxed);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let (owner, token) = (self.owner.clone(), self.ticket.token.clone());
        let runtime = tokio::runtime::Handle::try_current();
        match (self.settled.load(Ordering::Relaxed), runtime) {
            (false, Ok(runtime)) => {
                if let Some(job) = owner.jobs.read().unwrap_or_else(|e| e.into_inner()).get(&token) {
                    // Whoever shows the output must not wait for the rest.
                    job.output.lock().unwrap_or_else(|e| e.into_inner()).take();
                    job.doors.close();
                }
                runtime.spawn(async move {
                    tokio::time::sleep(LAST_FILES).await;
                    owner.close(&token, false);
                });
            }
            (settled, _) => owner.close(&token, settled),
        }
    }
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase()
}

fn within(path: &str, folder: &str) -> bool {
    path == folder || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('\\'))
}

/// Folders people keep private things in. Hidden unless the job works there.
const PERSONAL: &[&str] = &[
    "desktop", "documents", "downloads", "pictures", "videos", "music", "onedrive",
];

impl Job {
    fn new(command: Command, place: usize, folders: Vec<PathBuf>, output: mpsc::Sender<Output>) -> Self {
        let (typing, typed) = mpsc::channel(4);
        Self {
            command,
            place,
            folders,
            output: Mutex::new(Some(output)),
            heard: Default::default(),
            done: AtomicBool::new(false),
            view: View::new(),
            typing,
            typed: typed.into(),
            asked: AtomicBool::new(false),
            doors: Doors::default(),
        }
    }

    async fn tell(&self, output: Output) -> Result<(), mpsc::error::SendError<Output>> {
        let to = self.output.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match to {
            Some(to) => to.send(output).await,
            None => Err(mpsc::error::SendError(output)),
        }
    }

    /// Whether the runner may know about `path` at all.
    fn may_read(&self, path: &Path) -> bool {
        let full = lower(path);
        // What is kept here for other laptops' jobs is theirs, not ours to show.
        if crate::in_store(path)
            || mesh_exec::pv_lite::is_windows_system_path(path)
            || mesh_exec::pv_lite::check_sensitive_path(path, &[]).is_some()
        {
            return false;
        }
        let parts: Vec<&str> = full.split('\\').collect();
        let personal = parts.len() > 3
            && parts[1] == "users"
            && PERSONAL.iter().any(|p| parts[3] == *p || parts[3].starts_with(&format!("{p} ")));
        !personal
            || self.folders.iter().any(|folder| {
                let folder = lower(folder);
                // Inside it, or on the way to it.
                within(&full, &folder) || within(&folder, &full)
            })
    }

    /// Programs may write where the job works and in their own settings.
    fn may_write(&self, path: &Path) -> bool {
        let full = lower(path);
        self.may_read(path)
            && (self.folders.iter().any(|f| within(&full, &lower(f)))
                || full.split('\\').nth(3) == Some("appdata"))
    }
}

/// `C\Users\me` to `C:\Users\me`, refusing anything that is not a plain path.
fn real_path(relative: &str) -> Option<PathBuf> {
    let (drive, rest) = relative.split_once('\\').unwrap_or((relative, ""));
    if drive.len() != 1 || !drive.chars().all(|c| c.is_ascii_alphabetic()) || rest.contains([':', '/']) {
        return None;
    }
    let path = PathBuf::from(format!("{drive}:\\{rest}"));
    path.components()
        .all(|c| match c {
            Component::Prefix(p) => matches!(p.kind(), Prefix::Disk(_)),
            Component::RootDir | Component::Normal(_) => true,
            _ => false,
        })
        .then_some(path)
}

fn entry(name: String, meta: &std::fs::Metadata) -> Entry {
    use std::os::windows::fs::MetadataExt;
    Entry { name, is_dir: meta.is_dir(), size: meta.len(), modified: meta.last_write_time() as i64 }
}

type Reply<T> = Result<T, StatusCode>;

#[derive(Deserialize)]
struct At {
    p: String,
    #[serde(default)]
    o: u64,
    #[serde(default)]
    n: u64,
}

impl Owner {
    /// Listen for runners, on a port the installer opened in the firewall if
    /// one is free (8080 and 8081 are the coordinator's).
    pub async fn start(id: impl Into<String>) -> std::io::Result<Self> {
        let mut listener = None;
        for port in (8082..=8099).chain([0]) {
            listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.ok();
            if listener.is_some() {
                break;
            }
        }
        let listener = listener.ok_or_else(|| std::io::Error::other("no port to listen on"))?;
        let owner = Self { id: id.into(), port: listener.local_addr()?.port(), jobs: Arc::default(), places: Arc::default() };
        let app = Router::new()
            .route("/guest/command", get(command))
            .route("/guest/list", get(list))
            .route("/guest/lists", get(lists))
            .route("/guest/read", get(read))
            .route("/guest/near", get(near))
            .route("/guest/want", get(want))
            .route("/guest/write", put(write))
            .route("/guest/change", post(change))
            .route("/guest/stale", post(stale))
            .route("/guest/done", post(done))
            .route("/guest/output/:kind", post(output))
            .route("/guest/picture", post(picture))
            .route("/guest/input", get(input))
            .route("/guest/typed", post(typed))
            .route("/guest/port/:port", post(port))
            .route("/guest/dial", get(dial))
            .route("/guest/tunnel/:id", get(tunnel_down).post(tunnel_up))
            .route("/view/:id", get(view_page))
            .route("/view/:id/stream", get(view_stream))
            .route("/view/:id/input", post(view_input))
            .route("/view/:id/alive", get(view_alive))
            .layer(DefaultBodyLimit::disable())
            .with_state(owner.clone());
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await {
                tracing::error!(%error, "the job file server stopped");
            }
        });
        Ok(owner)
    }

    /// Open this laptop's files to one job. Output arrives on the receiver.
    pub fn admit(&self, mut command: Command, addresses: &[String]) -> (Lease, mpsc::Receiver<Output>) {
        let texts = [&mut command.exe, &mut command.cwd].into_iter().chain(&mut command.args);
        for text in texts.chain(command.env.iter_mut().map(|(_, value)| value)) {
            *text = long_names(text);
        }
        let mut folders = vec![PathBuf::from(&command.cwd)];
        for arg in &command.args {
            let value = arg.split_once('=').map_or(arg.as_str(), |(_, v)| v).trim_matches('"');
            let path = Path::new(value);
            if path.is_absolute() && path.parent().is_some_and(|p| p.parent().is_some()) {
                folders.push(if path.is_dir() { path.into() } else { path.parent().unwrap_or(path).into() });
            }
        }
        let window = command.window;
        let (tx, rx) = mpsc::channel(256);
        let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let place = {
            let mut places = self.places.lock().unwrap_or_else(|e| e.into_inner());
            // The lowest free one, so what was fetched before is used again.
            let place = (1..).find(|n| !places.used.contains(n)).unwrap_or_default();
            places.used.insert(place);
            place
        };
        self.jobs
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), Arc::new(Job::new(command, place, folders, tx)));
        let ticket = Ticket {
            owner_id: format!("{}{place}", self.id),
            addresses: addresses.iter().map(|a| format!("http://{a}:{}", self.port)).collect(),
            token,
        };
        (Lease { owner: self.clone(), ticket, window, settled: AtomicBool::new(false) }, rx)
    }

    /// Jobs running elsewhere from this laptop's disk, or stopped just now.
    pub fn busy(&self) -> bool {
        !self.jobs.read().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    fn close(&self, token: &str, settled: bool) {
        let Some(job) = self.jobs.write().unwrap_or_else(|e| e.into_inner()).remove(token) else {
            return;
        };
        let mut places = self.places.lock().unwrap_or_else(|e| e.into_inner());
        if settled || job.done.load(Ordering::Relaxed) {
            places.used.remove(&job.place);
            return;
        }
        // Files of the stopped job may still lie there. Not used again, unless
        // so many are left that they would fill the other laptop's disk.
        places.untidy.push_back(job.place);
        if places.untidy.len() > 3 {
            let oldest = places.untidy.pop_front().unwrap_or_default();
            places.used.remove(&oldest);
        }
    }

    fn job(&self, headers: &HeaderMap) -> Reply<Arc<Job>> {
        // The token is 244 random bits and looked up whole, so response time
        // tells a guesser nothing useful.
        headers
            .get(TOKEN_HEADER)
            .and_then(|v| v.to_str().ok())
            .and_then(|t| self.jobs.read().unwrap_or_else(|e| e.into_inner()).get(t).cloned())
            .ok_or(StatusCode::UNAUTHORIZED)
    }

    /// The job behind a window, for a browser on this laptop.
    fn viewed(&self, from: SocketAddr, id: &str) -> Reply<Arc<Job>> {
        let jobs = self.jobs.read().unwrap_or_else(|e| e.into_inner());
        jobs.values()
            .find(|job| from.ip().is_loopback() && job.view.id == id)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)
    }

    fn readable(&self, headers: &HeaderMap, relative: &str) -> Reply<PathBuf> {
        let job = self.job(headers)?;
        let path = real_path(relative).ok_or(StatusCode::BAD_REQUEST)?;
        // A link must not lead somewhere the job may not go.
        let target = std::fs::canonicalize(&path).map_err(|_| StatusCode::NOT_FOUND)?;
        let target = PathBuf::from(target.to_string_lossy().trim_start_matches(r"\\?\"));
        (job.may_read(&path) && job.may_read(&target)).then_some(path).ok_or(StatusCode::NOT_FOUND)
    }

    fn writable(&self, headers: &HeaderMap, relative: &str) -> Reply<PathBuf> {
        let job = self.job(headers)?;
        let path = real_path(relative).ok_or(StatusCode::BAD_REQUEST)?;
        let parent = path.ancestors().skip(1).find_map(|p| std::fs::canonicalize(p).ok());
        let parent_ok = parent.is_some_and(|p| {
            job.may_read(Path::new(p.to_string_lossy().trim_start_matches(r"\\?\")))
        });
        if job.may_write(&path) && parent_ok {
            Ok(path)
        } else {
            tracing::warn!(path = %path.display(), "refused a write outside the job's folders");
            Err(StatusCode::FORBIDDEN)
        }
    }
}

async fn command(State(owner): State<Owner>, headers: HeaderMap) -> Reply<Json<Command>> {
    Ok(Json(owner.job(&headers)?.command.clone()))
}

/// `quick` trusts the folder's own record of its files instead of opening each
/// one. That record lags behind for files being written.
fn contents(job: &Job, dir: &Path, quick: bool) -> std::io::Result<Vec<Entry>> {
    let look = |all: &[std::fs::DirEntry]| -> Vec<Entry> {
        all.iter()
            .filter(|e| job.may_read(&e.path()))
            // Follow links, so a linked folder looks like a folder.
            .filter_map(|e| {
                let own = e.metadata().ok().filter(|m| quick && !m.is_symlink());
                let meta = own.or_else(|| std::fs::metadata(e.path()).ok())?;
                Some(entry(e.file_name().to_string_lossy().into_owned(), &meta))
            })
            .collect()
    };
    let all: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
    // TEMP can hold thousands, and opening them one after another takes seconds.
    let part = all.len().div_ceil(8).max(100);
    Ok(std::thread::scope(|s| {
        let parts: Vec<_> = all.chunks(part).skip(1).map(|part| s.spawn(move || look(part))).collect();
        let mut found = all.chunks(part).next().map(look).unwrap_or_default();
        found.extend(parts.into_iter().flat_map(|p| p.join().unwrap_or_default()));
        found
    }))
}

/// A folder and the folders in it, by path. Libraries are looked through
/// folder by folder, and every question costs a trip over the network.
async fn lists(State(owner): State<Owner>, headers: HeaderMap, Query(at): Query<At>) -> Reply<Json<Vec<(String, Vec<Entry>)>>> {
    let job = owner.job(&headers)?;
    let dir = owner.readable(&headers, &at.p)?;
    tokio::task::spawn_blocking(move || {
        let first = contents(&job, &dir, true).map_err(|_| StatusCode::NOT_FOUND)?;
        let (mut total, mut found) = (first.len(), vec![(at.p.clone(), Vec::new())]);
        for inner in first.iter().filter(|e| e.is_dir).take(40) {
            if total > 2000 {
                break;
            }
            let path = format!("{}\\{}", at.p, inner.name);
            // Not through links, which may lead where the job may not go.
            let plain = std::fs::symlink_metadata(dir.join(&inner.name)).is_ok_and(|m| m.is_dir());
            if let Some(inside) = plain.then(|| contents(&job, &dir.join(&inner.name), true).ok()).flatten() {
                total += inside.len();
                found.push((path, inside));
            }
        }
        found[0].1 = first;
        Ok(Json(found))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

/// Files up to this size are worth sending before they are asked for.
pub(crate) const SMALL: u64 = 128 * 1024;

#[derive(Serialize, Deserialize)]
pub(crate) struct Near {
    pub name: String,
    pub size: u64,
    pub modified: i64,
}

/// A small file, and the ones of its kind after it in the same folder. Each is
/// the length of its description, the description, and the contents.
async fn near(State(owner): State<Owner>, headers: HeaderMap, Query(at): Query<At>) -> Reply<Bytes> {
    let job = owner.job(&headers)?;
    let path = owner.readable(&headers, &at.p)?;
    tokio::task::spawn_blocking(move || {
        let missing = |_| StatusCode::NOT_FOUND;
        let dir = path.parent().ok_or(StatusCode::NOT_FOUND)?;
        let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
            .map_err(missing)?
            .flatten()
            .filter(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() <= SMALL))
            .map(|e| e.path())
            .filter(|p| p.extension() == path.extension() && lower(p) > lower(&path) && job.may_read(p))
            .collect();
        names.sort_by_key(|p| lower(p));
        let mut all = Vec::new();
        for file in std::iter::once(path.clone()).chain(names.into_iter().take(200)) {
            let read = || -> std::io::Result<_> { Ok((std::fs::metadata(&file)?, std::fs::read(&file)?)) };
            let Ok((meta, data)) = read() else { continue };
            let about = Near {
                name: file.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                size: data.len() as u64,
                modified: entry(String::new(), &meta).modified,
            };
            let about = serde_json::to_vec(&about).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            all.extend_from_slice(&(about.len() as u32).to_le_bytes());
            all.extend_from_slice(&about);
            all.extend_from_slice(&data);
            if all.len() > 1 << 20 {
                break;
            }
        }
        Ok(all.into())
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

async fn list(State(owner): State<Owner>, headers: HeaderMap, Query(at): Query<At>) -> Reply<Json<Vec<Entry>>> {
    let job = owner.job(&headers)?;
    if at.p.is_empty() {
        let drives = ('A'..='Z').filter_map(|d| {
            let meta = std::fs::metadata(format!("{d}:\\")).ok()?;
            Some(entry(d.to_string(), &meta))
        });
        return Ok(Json(drives.collect()));
    }
    let dir = owner.readable(&headers, &at.p)?;
    tokio::task::spawn_blocking(move || {
        contents(&job, &dir, false).map(Json).map_err(|_| StatusCode::NOT_FOUND)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

async fn read(State(owner): State<Owner>, headers: HeaderMap, Query(at): Query<At>) -> Reply<Bytes> {
    let path = owner.readable(&headers, &at.p)?;
    let mut file = tokio::fs::File::open(path).await.map_err(|_| StatusCode::NOT_FOUND)?;
    file.seek(std::io::SeekFrom::Start(at.o)).await.map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut bytes = Vec::with_capacity(at.n.min(16 << 20) as usize);
    file.take(at.n.min(16 << 20)).read_to_end(&mut bytes).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(bytes.into())
}

async fn write(State(owner): State<Owner>, headers: HeaderMap, Query(at): Query<At>, body: Body) -> Reply<()> {
    let path = owner.writable(&headers, &at.p)?;
    let job = owner.job(&headers)?;
    let failed = |error: std::io::Error| {
        tracing::warn!(%error, "could not save a file the job produced");
        StatusCode::INTERNAL_SERVER_ERROR
    };
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(failed)?;
    }
    // Written beside the target and moved into place, so a dropped connection
    // never leaves half a file under the real name.
    // Its own name each time: the same file may be sent again while an attempt
    // that lost its connection has not noticed yet.
    let partial = path.with_file_name(format!(
        ".{}.{}.mesh-part",
        path.file_name().unwrap_or_default().to_string_lossy(),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut file = tokio::fs::File::create(&partial).await.map_err(failed)?;
    let mut stream = body.into_data_stream();
    while let Some(piece) = stream.next().await {
        let Ok(piece) = piece else {
            drop(file);
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(StatusCode::BAD_REQUEST);
        };
        file.write_all(&piece).await.map_err(failed)?;
    }
    file.flush().await.map_err(failed)?;
    drop(file);
    let text = partial.clone();
    let _ = tokio::task::spawn_blocking(move || name_our_folders(&text)).await;
    if tokio::fs::rename(&partial, &path).await.is_ok() {
        return Ok(());
    }
    // The paused original may have it open, as databases do. It cannot be
    // replaced then, but it can be given the new contents.
    let mut saved = fill(&partial, &path).await;
    let held = job.command.held;
    if saved.is_err() && held != 0 {
        // Or it lets nobody else write to it. Then it loses the file, and with
        // that the chance to run here after all.
        let file = path.clone();
        if tokio::task::spawn_blocking(move || crate::live::free_file(held, &file)).await.unwrap_or(false) {
            let _ = job.tell(Output::PortTaken).await;
            saved = tokio::fs::rename(&partial, &path).await;
        }
    }
    let _ = tokio::fs::remove_file(&partial).await;
    saved.map_err(failed)
}

/// Build tools write down the folders they work in. Over there these were on
/// the job's drive (`Z:\\C\\work`); in the file kept here they must be ours.
fn name_our_folders(file: &Path) -> std::io::Result<()> {
    if std::fs::metadata(file)?.len() > 8 << 20 {
        return Ok(());
    }
    let bytes = std::fs::read(file)?;
    if bytes.contains(&0) {
        return Ok(()); // not text
    }
    match our_folders(&bytes, |drive| Path::new(&format!("{}:\\", char::from(drive))).exists()) {
        Some(changed) => std::fs::write(file, changed),
        None => Ok(()),
    }
}

/// `Z:\\C\\work`, `Z:/C/work` and the escaped form become `C:...`, if this laptop
/// has a drive C and none called Z. Nothing when there is no such path.
fn our_folders(text: &[u8], ours: impl Fn(u8) -> bool) -> Option<Vec<u8>> {
    let mark = |at: usize| match text.get(at) {
        Some(b'/') => 1,
        Some(b'\\') if text.get(at + 1) == Some(&b'\\') => 2,
        Some(b'\\') => 1,
        _ => 0,
    };
    let mut drives = std::collections::HashMap::new();
    let mut have = |drive: u8| *drives.entry(drive.to_ascii_uppercase()).or_insert_with_key(|d| ours(*d));
    let (mut result, mut kept) = (Vec::new(), 0);
    for colon in 1..text.len() {
        // Ninja writes `Z$:` and make `Z\:`.
        let escaped = colon > 1 && matches!(text[colon - 1], b'$' | b'\\');
        let at = colon - 1 - usize::from(escaped);
        let theirs = text[at];
        if text[colon] != b':' || !theirs.is_ascii_alphabetic() || (at > 0 && text[at - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let first = mark(colon + 1);
        let letter = colon + 1 + first;
        if first == 0 || mark(letter + 1) == 0 || !text[letter].is_ascii_alphabetic() || have(theirs) || !have(text[letter]) {
            continue;
        }
        // Everything up to the drive, then its own letter and a colon.
        result.extend_from_slice(&text[kept..at]);
        result.push(text[letter]);
        result.extend_from_slice(&text[at + 1..=colon]);
        kept = letter + 1;
    }
    (kept > 0).then(|| {
        result.extend_from_slice(&text[kept..]);
        result
    })
}

async fn fill(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut from = tokio::fs::File::open(from).await?;
    let mut to = tokio::fs::OpenOptions::new().write(true).truncate(true).open(to).await?;
    tokio::io::copy(&mut from, &mut to).await?;
    to.flush().await
}

/// What to do with a file the runner believes the program changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Want {
    Send,
    /// Not really changed: Windows also reports files that were only mapped
    /// into memory. Or a place no ordinary program could write to here either.
    Skip,
    Refused,
}

/// `o` and `n` are the size and time of the runner's copy.
/// Graphics shader caches: made again by whichever laptop needs them, and
/// often still open when the job ends.
fn rebuilds_itself(path: &str) -> bool {
    [r"\appdata\local\nvidia\", r"\appdata\locallow\nvidia\", r"\appdata\local\d3dscache\",
        r"\appdata\local\amd\dxcache\", r"\appdata\local\amd\vkcache\"]
        .iter()
        .any(|cache| path.to_ascii_lowercase().contains(cache))
}

async fn want(State(owner): State<Owner>, headers: HeaderMap, Query(at): Query<At>) -> Reply<Json<Want>> {
    owner.job(&headers)?;
    let Some(path) = real_path(&at.p) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let same = std::fs::metadata(&path)
        .is_ok_and(|m| !m.is_dir() && m.len() == at.o && entry(String::new(), &m).modified as u64 == at.n);
    let full = lower(&path);
    let installed = [r"c:\program files", r"c:\program files (x86)", r"c:\windows", r"c:\programdata\microsoft"]
        .iter().any(|p| within(&full, p));
    Ok(Json(if same || installed || rebuilds_itself(&full) {
        Want::Skip
    } else if owner.writable(&headers, &at.p).is_ok() {
        Want::Send
    } else {
        Want::Refused
    }))
}

#[derive(Deserialize)]
struct NewDir {
    dir: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum AnyChange {
    Dir(NewDir),
    File(Change),
}

async fn change(State(owner): State<Owner>, headers: HeaderMap, Json(change): Json<AnyChange>) -> Reply<()> {
    let done = match change {
        AnyChange::Dir(new) => std::fs::create_dir_all(owner.writable(&headers, &new.dir)?),
        AnyChange::File(Change::Deleted(path)) => {
            let path = owner.writable(&headers, &path)?;
            // Only an empty folder goes; never a tree.
            if path.is_dir() { std::fs::remove_dir(path) } else { std::fs::remove_file(path) }
        }
        AnyChange::File(Change::Renamed { from, to }) => {
            std::fs::rename(owner.writable(&headers, &from)?, owner.writable(&headers, &to)?)
        }
        AnyChange::File(Change::Written(_)) => return Err(StatusCode::BAD_REQUEST),
    };
    done.map_err(|_| StatusCode::NOT_FOUND)
}

/// Adds the folders that went with the files. A runner that keeps an empty one
/// tells a program making it again that it is both there and not.
fn with_lost_folders(mut stale: Vec<String>, lost: impl Fn(&str) -> bool) -> Vec<String> {
    let mut folders = std::collections::BTreeSet::new();
    for path in &stale {
        let mut inner = path.as_str();
        while let Some((folder, _)) = inner.rsplit_once('\\') {
            if folders.contains(folder) || !lost(folder) {
                break;
            }
            folders.insert(folder.to_string());
            inner = folder;
        }
    }
    stale.extend(folders);
    // Contents before the folder holding them.
    stale.sort_by_key(|path| std::cmp::Reverse(path.len()));
    stale
}

/// Of the files the runner kept from last time, which are out of date?
async fn stale(
    State(owner): State<Owner>,
    headers: HeaderMap,
    Json(kept): Json<Vec<(String, u64, i64)>>,
) -> Reply<Json<Vec<String>>> {
    let job = owner.job(&headers)?;
    tokio::task::spawn_blocking(move || {
        let stale: Vec<String> = kept
            .into_iter()
            .filter(|(path, size, modified)| {
                let now = real_path(path)
                    .filter(|p| job.may_read(p))
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| entry(String::new(), &m));
                !now.is_some_and(|e| e.is_dir || (e.size == *size && e.modified == *modified))
            })
            .map(|(path, ..)| path)
            .collect();
        Json(with_lost_folders(stale, |p| real_path(p).is_some_and(|p| job.may_read(&p) && !p.exists())))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn done(State(owner): State<Owner>, headers: HeaderMap) -> Reply<()> {
    owner.job(&headers)?.done.store(true, Ordering::Relaxed);
    Ok(())
}

#[derive(Deserialize)]
struct Piece {
    /// Older versions do not number them.
    n: Option<u64>,
}

async fn output(
    State(owner): State<Owner>,
    headers: HeaderMap,
    UrlPath(kind): UrlPath<String>,
    Query(piece): Query<Piece>,
    body: Bytes,
) -> Reply<()> {
    let job = owner.job(&headers)?;
    let (output, heard) = if kind == "err" { (Output::Err(body), &job.heard[1]) } else { (Output::Out(body), &job.heard[0]) };
    // Sent again after the network dropped, though it had arrived.
    let mut heard = heard.lock().await;
    if piece.n.is_some_and(|n| n <= *heard) {
        return Ok(());
    }
    // Nobody listening is not the runner's problem.
    let _ = job.tell(output).await;
    *heard = piece.n.unwrap_or(*heard);
    Ok(())
}

/// One picture of the program's window.
async fn picture(State(owner): State<Owner>, headers: HeaderMap, jpeg: Bytes) -> Reply<()> {
    let job = owner.job(&headers)?;
    job.view.picture.send_replace(jpeg);
    if !job.view.shown.swap(true, Ordering::SeqCst) {
        let url = format!("http://127.0.0.1:{}/view/{}", owner.port, job.view.id);
        let _ = job.tell(Output::Window(url)).await;
    }
    Ok(())
}

/// Mouse and keyboard for the runner. Waits, so they arrive at once.
async fn input(State(owner): State<Owner>, headers: HeaderMap) -> Reply<Json<Vec<serde_json::Value>>> {
    let job = owner.job(&headers)?;
    let mut pending = job.view.pending.lock().await;
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), pending.recv()).await;
    let mut events = first.ok().flatten().unwrap_or_default();
    while let Ok(more) = pending.try_recv() {
        events.extend(more);
    }
    Ok(Json(events))
}

/// What the program should read next. No content means nothing was typed yet.
async fn typed(State(owner): State<Owner>, headers: HeaderMap) -> Reply<Response> {
    let job = owner.job(&headers)?;
    let mut typed = job.typed.lock().await;
    if !job.asked.swap(true, Ordering::SeqCst) && job.tell(Output::Ask(job.typing.clone())).await.is_err() {
        return Ok(Bytes::new().into_response());
    }
    match tokio::time::timeout(std::time::Duration::from_secs(20), typed.recv()).await {
        Ok(Some(bytes)) => {
            job.asked.store(false, Ordering::SeqCst);
            Ok(bytes.into_response())
        }
        _ => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

/// The program listens on `port` over there, so listen on it here as well.
async fn port(State(owner): State<Owner>, headers: HeaderMap, UrlPath(port): UrlPath<u16>) -> Reply<()> {
    let job = owner.job(&headers)?;
    let opened = {
        let job = job.clone();
        tokio::task::spawn_blocking(move || job.doors.open(port, job.command.held)).await
    };
    match opened.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)? {
        Ok(false) => {}
        Ok(true) => {
            let _ = job.tell(Output::PortTaken).await;
        }
        Err(error) => {
            let note = format!("mesh: port {port} is already in use on this laptop: {error}\r\n");
            let _ = job.tell(Output::Err(note.into())).await;
        }
    }
    Ok(())
}

/// The next connection made to one of those ports.
async fn dial(State(owner): State<Owner>, headers: HeaderMap) -> Reply<Json<Option<(String, u16)>>> {
    let job = owner.job(&headers)?;
    Ok(Json(job.doors.next(std::time::Duration::from_secs(20)).await))
}

async fn tunnel_down(State(owner): State<Owner>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> Reply<Response> {
    let from = owner.job(&headers)?.doors.reader(&id).ok_or(StatusCode::NOT_FOUND)?;
    Ok(Body::from_stream(crate::live::pieces(from)).into_response())
}

async fn tunnel_up(State(owner): State<Owner>, headers: HeaderMap, UrlPath(id): UrlPath<String>, body: Body) -> Reply<()> {
    let mut to = owner.job(&headers)?.doors.writer(&id).ok_or(StatusCode::NOT_FOUND)?;
    let mut stream = body.into_data_stream();
    while let Some(Ok(piece)) = stream.next().await {
        to.write_all(&piece).await.map_err(|_| StatusCode::GONE)?;
    }
    let _ = to.shutdown().await;
    Ok(())
}

async fn view_page(
    State(owner): State<Owner>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    UrlPath(id): UrlPath<String>,
) -> Reply<Html<String>> {
    let job = owner.viewed(from, &id)?;
    let name = Path::new(&job.command.exe).file_stem().unwrap_or_default().to_string_lossy();
    let name = name.replace(['<', '>', '&', '"'], "");
    Ok(Html(include_str!("view.html").replace("__NAME__", &name)))
}

async fn view_stream(
    State(owner): State<Owner>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    UrlPath(id): UrlPath<String>,
) -> Reply<Response> {
    let mut pictures = owner.viewed(from, &id)?.view.picture.subscribe();
    pictures.mark_changed();
    let stream = futures_util::stream::unfold(pictures, |mut pictures| async move {
        pictures.changed().await.ok()?;
        let jpeg = pictures.borrow_and_update().clone();
        let mut part = format!("--picture\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", jpeg.len()).into_bytes();
        part.extend_from_slice(&jpeg);
        part.extend_from_slice(b"\r\n");
        Some((Ok::<_, std::io::Error>(Bytes::from(part)), pictures))
    });
    let kind = [("content-type", "multipart/x-mixed-replace; boundary=picture"), ("cache-control", "no-store")];
    Ok((kind, Body::from_stream(stream)).into_response())
}

async fn view_input(
    State(owner): State<Owner>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    UrlPath(id): UrlPath<String>,
    Json(events): Json<Vec<serde_json::Value>>,
) -> Reply<()> {
    let _ = owner.viewed(from, &id)?.view.input.send(events);
    Ok(())
}

async fn view_alive(
    State(owner): State<Owner>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    UrlPath(id): UrlPath<String>,
) -> Reply<()> {
    owner.viewed(from, &id).map(drop)
}

/// `text` with short folder names such as `RUNNER~1` in its paths written out.
/// Windows makes them up for each disk, so the other laptop does not know them.
pub(crate) fn long_names(text: &str) -> String {
    use windows::core::PCWSTR;
    let mut result = text.to_string();
    let mut from = 0;
    while let Some(mark) = result[from..].find('~').map(|at| from + at) {
        from = mark + 1;
        let end = result[mark..].find(['\\', '/', '"', '\'', ' ', ';', ',', '&', '|', '<', '>']).map_or(result.len(), |at| mark + at);
        let Some(start) = result[..mark].rfind(r":\").max(result[..mark].rfind(":/")).and_then(|at| at.checked_sub(1)) else { continue };
        if !result.is_char_boundary(start) {
            continue;
        }
        let short: Vec<u16> = result[start..end].encode_utf16().chain(Some(0)).collect();
        let mut long = [0u16; 1024];
        // SAFETY: the name is terminated and the buffer carries its length.
        let length = unsafe { windows::Win32::Storage::FileSystem::GetLongPathNameW(PCWSTR(short.as_ptr()), Some(&mut long)) } as usize;
        let Some(long) = long.get(..length).filter(|l| !l.is_empty()).map(String::from_utf16_lossy) else { continue };
        // Inside a longer command line a new space would cut the path in two.
        let alone = start == 0 || result[..start].ends_with(['=', ';', '"']);
        if alone || long.matches(' ').count() == result[start..end].matches(' ').count() {
            result.replace_range(start..end, &long);
            from = start + long.len();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(cwd: &str) -> Job {
        Job::new(Command::default(), 1, vec![cwd.into()], mpsc::channel(1).0)
    }

    #[test]
    fn secrets_and_private_folders_stay_home() {
        let job = job(r"C:\Users\me\Documents\film");
        for hidden in [
            r"C:\Windows\System32\kernel32.dll",
            r"C:\Users\me\.ssh\id_rsa",
            r"C:\ProgramData\MeshGuest\other1\C\work\a.txt",
            r"C:\Users\me\Documents\bank.xlsx",
            r"C:\Users\me\Pictures\a.jpg",
            r"C:\Users\me\OneDrive - College\marks.xlsx",
            r"C:\Users\me\AppData\Local\Google\Chrome\User Data\Default\Cookies",
        ] {
            assert!(!job.may_read(Path::new(hidden)), "{hidden}");
        }
        for shown in [
            r"C:\Users\me\Documents",
            r"C:\Users\me\Documents\film\scene.blend",
            r"C:\Program Files\Blender\blender.exe",
            r"D:\models\a.gguf",
        ] {
            assert!(job.may_read(Path::new(shown)), "{shown}");
        }
    }

    #[test]
    fn writes_land_only_where_the_job_works() {
        let job = job(r"D:\film");
        assert!(job.may_write(Path::new(r"D:\film\out\1.png")));
        assert!(job.may_write(Path::new(r"C:\Users\me\AppData\Roaming\Blender\a.txt")));
        assert!(!job.may_write(Path::new(r"D:\filmography\a.txt")));
        assert!(!job.may_write(Path::new(r"C:\Program Files\Blender\blender.exe")));
    }

    #[tokio::test]
    async fn jobs_at_the_same_time_get_their_own_drive() {
        let owner = Owner::start("node-1").await.unwrap();
        let admit = || owner.admit(Command::default(), &[]).0;
        let (first, second) = (admit(), admit());
        assert_eq!((&*first.ticket.owner_id, &*second.ticket.owner_id), ("node-11", "node-12"));
        first.settle();
        drop(first);
        assert_eq!(admit().ticket.owner_id, "node-11", "a free one is used again");
    }

    #[test]
    fn folders_deleted_here_are_reported_with_their_files() {
        let lost = |p: &str| p.starts_with(r"C\w\obj");
        let stale = vec![r"C\w\obj\a\x".to_string(), r"C\w\y".into()];
        assert_eq!(with_lost_folders(stale, lost), [r"C\w\obj\a\x", r"C\w\obj\a", r"C\w\obj", r"C\w\y"]);
    }

    #[test]
    fn files_kept_here_name_our_folders() {
        let ours = |drive: u8| drive == b'C';
        let read = |text: &str| our_folders(text.as_bytes(), ours).map(|t| String::from_utf8(t).unwrap());
        assert_eq!(read("dir=Z:/C/work;z:\\C\\a \"Z:\\\\C\\\\b\"").unwrap(), "dir=C:/work;C:\\a \"C:\\\\b\"");
        assert_eq!(read("build a: x Z$:/C/work/m.c | Z\\:/C/n").unwrap(), "build a: x C$:/work/m.c | C\\:/n");
        for same in ["C:/C/work", "http://x/C/y", "Z:/data/x", "Z:/D/x", "abcz:/C/x", "plain"] {
            assert_eq!(read(same), None, "{same}");
        }
    }

    #[test]
    fn a_path_cannot_climb_out() {
        assert_eq!(real_path(r"C\Users\me"), Some(PathBuf::from(r"C:\Users\me")));
        for bad in ["", r"..\x", r"C\..\Windows", r"CD\x", r"C\a:b", r"\\server\x", "C/x"] {
            assert_eq!(real_path(bad), None, "{bad}");
        }
    }

    /// Longer user names have one, and Windows uses it for the TEMP folder.
    #[test]
    fn short_folder_names_are_written_out() {
        if !Path::new(r"C:\PROGRA~1").exists() {
            return;
        }
        for (short, long) in [
            (r"C:\PROGRA~1", r"C:\Program Files"),
            (r"--out=C:\progra~1\new\a.txt", r"--out=C:\Program Files\new\a.txt"),
            (r"C:\PROGRA~1\a;D:\b;C:\PROGRA~1\c", r"C:\Program Files\a;D:\b;C:\Program Files\c"),
            (r#"type "C:\PROGRA~1\a""#, r#"type "C:\Program Files\a""#),
            (r"type C:\PROGRA~1\a", r"type C:\PROGRA~1\a"),
            (r"C:\no such folder\X~1", r"C:\no such folder\X~1"),
            ("~/notes ~1 é:~", "~/notes ~1 é:~"),
        ] {
            assert_eq!(long_names(short), long);
        }
    }

    /// Looked at by several threads, but nothing lost and nothing twice.
    #[test]
    fn a_very_full_folder_is_listed_whole() {
        let work = std::env::temp_dir().join(format!("mesh-full-{}", std::process::id()));
        std::fs::create_dir_all(work.join("folder")).unwrap();
        for n in 0..1000 {
            std::fs::write(work.join(format!("{n}.txt")), "x".repeat(n % 7)).unwrap();
        }
        std::fs::write(work.join("secret.pem"), "x").unwrap();
        let job = Job::new(Command::default(), 1, vec![work.clone()], mpsc::channel(1).0);
        let found = contents(&job, &work, false).unwrap();
        let by_name: HashMap<_, _> = found.iter().map(|e| (e.name.clone(), e)).collect();
        assert_eq!((found.len(), by_name.len()), (1001, 1001));
        assert!(by_name["folder"].is_dir);
        assert!((0..1000).all(|n| by_name[&format!("{n}.txt")].size == n % 7));
        std::fs::remove_dir_all(&work).ok();
    }
}
