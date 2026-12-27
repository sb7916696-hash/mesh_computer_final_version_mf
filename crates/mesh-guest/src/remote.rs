//! The owner's files as the runner sees them, over the network.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;

use crate::owner::{Near, Want, SMALL};
use crate::projfs::{Change, Entry, Source};
use crate::{Ticket, TOKEN_HEADER};

/// How long a folder listing is trusted. Programs probe for hundreds of files
/// that do not exist; answering those here is what makes a slow link usable.
const LISTING_LIFE: Duration = Duration::from_secs(10);
/// The same for installed programs and libraries, which do not change while a
/// job runs. They are looked at afresh when the next job starts.
const INSTALLED_LIFE: Duration = Duration::from_secs(300);

fn life(dir: &str) -> Duration {
    let installed = [r"\site-packages", r"\node_modules", r"\program files", r"\appdata\local\programs", r"\appdata\local\python"];
    if installed.iter().any(|part| dir.contains(part)) { INSTALLED_LIFE } else { LISTING_LIFE }
}

#[derive(Clone)]
pub struct Link {
    pub http: reqwest::Client,
    pub base: String,
    pub token: String,
    /// Since when nothing gets through.
    down: Arc<Mutex<Option<Instant>>>,
}

/// How long the network may be gone before what is sent home is given up.
const PATIENCE: Duration = Duration::from_secs(60);

impl Link {
    pub fn new(http: reqwest::Client, base: String, token: String) -> Self {
        Self { http, base, token, down: Arc::default() }
    }

    pub fn client() -> io::Result<reqwest::Client> {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .tcp_nodelay(true)
            // Without it an answer lost with the Wi-Fi is waited for for ever.
            .tcp_keepalive(Duration::from_secs(10))
            .pool_max_idle_per_host(16)
            .build()
            .map_err(io::Error::other)
    }

    /// Use whichever of the owner's addresses answers first.
    pub async fn open(ticket: &Ticket) -> io::Result<Self> {
        let http = Self::client()?;
        let mut tries = futures_util::stream::FuturesUnordered::new();
        for base in &ticket.addresses {
            let link = Self::new(http.clone(), base.clone(), ticket.token.clone());
            tries.push(async move {
                link.get("command").send().await.ok()?.error_for_status().ok()?;
                Some(link)
            });
        }
        use futures_util::StreamExt;
        while let Some(found) = tries.next().await {
            if let Some(link) = found {
                return Ok(link);
            }
        }
        Err(io::Error::other(format!(
            "cannot reach the laptop that owns this job at {}",
            ticket.addresses.join(", ")
        )))
    }

    /// Send something home, again if Wi-Fi drops for a moment. What is sent
    /// must do no harm when it arrives twice.
    pub async fn deliver(&self, request: impl Fn() -> reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
        loop {
            let error = match request().send().await {
                Ok(reply) => {
                    self.down.lock().unwrap_or_else(|e| e.into_inner()).take();
                    return Ok(reply);
                }
                Err(error) => error,
            };
            let since = *self.down.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Instant::now);
            if since.elapsed() >= PATIENCE {
                return Err(error);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    pub fn get(&self, what: &str) -> reqwest::RequestBuilder {
        self.http.get(format!("{}/guest/{what}", self.base)).header(TOKEN_HEADER, &self.token)
    }

    pub fn post(&self, what: &str) -> reqwest::RequestBuilder {
        self.http.post(format!("{}/guest/{what}", self.base)).header(TOKEN_HEADER, &self.token)
    }
}

type Listing = Arc<Vec<Entry>>;

pub struct Remote {
    handle: Handle,
    /// The drive's folder on this computer.
    root: PathBuf,
    links: RwLock<Vec<Link>>,
    listings: Mutex<HashMap<String, (Instant, Listing)>>,
    /// Folders being asked about, so that each is asked about once at a time.
    asking: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Small files whose text had to be adjusted for this computer.
    adjusted: Mutex<HashMap<String, Vec<u8>>>,
    /// Small files that came along with one that was asked for.
    near: Mutex<HashMap<String, (i64, Vec<u8>)>>,
    /// Folders a small file was read from.
    read_from: Mutex<HashSet<String>>,
    /// The owner has an older Mesh, which answers one question at a time.
    plain: AtomicBool,
    /// What each kept file looked like when it was fetched.
    kept: Mutex<BTreeMap<String, (u64, i64)>>,
    /// Of those, the ones an older version gave a wrong name.
    misspelt: Mutex<Vec<String>>,
    changes: Mutex<Vec<Change>>,
    touched: Mutex<HashSet<String>>,
    /// Maps a path inside a settings file to where it is on this computer.
    adjust: Box<dyn Fn(&str) -> String + Send + Sync>,
}

fn failed(error: reqwest::Error) -> io::Error {
    match error.status() {
        Some(status) if status == 404 || status == 403 => io::Error::from_raw_os_error(2),
        // ERROR_NETNAME_DELETED: the program sees a network failure, not a
        // missing file, which it might quietly work around.
        _ => io::Error::from_raw_os_error(64),
    }
}

/// Where the copies held here are written down, beside the drive's folder.
const KEPT: &str = "kept";

/// Paths with a name all in capitals, and what lies in such folders.
fn misspelt(kept: &BTreeMap<String, (u64, i64)>) -> Vec<String> {
    let capitals = |name: &str| name.len() > 1 && name.chars().any(char::is_alphabetic) && !name.chars().any(char::is_lowercase);
    kept.keys().filter(|path| path.split('\\').any(capitals)).cloned().collect()
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('\\').unwrap_or(("", path))
}

impl Remote {
    pub fn new(root: PathBuf, adjust: impl Fn(&str) -> String + Send + Sync + 'static) -> Self {
        let read = |kind: &str| -> Option<BTreeMap<String, (u64, i64)>> {
            serde_json::from_slice(&std::fs::read(root.with_extension(kind)).ok()?).ok()
        };
        // Up to 2.13.0 a copy was named as it was first asked for. Those in
        // capitals are fetched again, once, under their own name.
        let (kept, misspelt) = match read(KEPT) {
            Some(kept) => (kept, Vec::new()),
            None => {
                let kept = read("json").unwrap_or_default();
                let wrong = misspelt(&kept);
                (kept, wrong)
            }
        };
        Self {
            handle: Handle::current(),
            root,
            links: RwLock::default(),
            listings: Mutex::default(),
            asking: Mutex::default(),
            adjusted: Mutex::default(),
            near: Mutex::default(),
            read_from: Mutex::default(),
            plain: AtomicBool::new(false),
            kept: Mutex::new(kept),
            misspelt: Mutex::new(misspelt),
            changes: Mutex::default(),
            touched: Mutex::default(),
            adjust: Box::new(adjust),
        }
    }

    pub fn attach(&self, link: Link) {
        self.links.write().unwrap_or_else(|e| e.into_inner()).push(link);
    }

    pub fn detach(&self, token: &str) {
        self.links.write().unwrap_or_else(|e| e.into_inner()).retain(|l| l.token != token);
        // Beside the drive's folder, not in it.
        if let Ok(bytes) = serde_json::to_vec(&*self.kept.lock().unwrap_or_else(|e| e.into_inner())) {
            let _ = std::fs::write(self.root.with_extension(KEPT), bytes);
        }
    }

    fn link(&self) -> io::Result<Link> {
        self.links
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned()
            .ok_or_else(|| io::Error::from_raw_os_error(64))
    }

    /// Kept files that changed on the owner's laptop since they were fetched.
    pub async fn stale(&self, link: &Link) -> io::Result<Vec<String>> {
        self.listings.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.near.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.plain.store(false, Ordering::Relaxed);
        let kept: Vec<_> = self
            .kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(path, (size, modified))| (path.clone(), *size, *modified))
            .collect();
        if kept.is_empty() {
            return Ok(Vec::new());
        }
        let reply = link.deliver(|| link.post("stale").json(&kept)).await.and_then(|r| r.error_for_status());
        let mut stale: Vec<String> = reply.map_err(failed)?.json().await.map_err(failed)?;
        stale.append(&mut self.misspelt.lock().unwrap_or_else(|e| e.into_inner()));
        // Contents before the folder holding them.
        stale.sort_by_key(|p| std::cmp::Reverse(p.len()));
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        for path in &stale {
            kept.remove(path);
        }
        Ok(stale)
    }

    pub fn take_changes(&self) -> Vec<Change> {
        std::mem::take(&mut *self.changes.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Everything the program changed, for discarding the local copies.
    pub fn take_touched(&self) -> Vec<String> {
        let mut all: Vec<_> = self.touched.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
        // Contents before the folder holding them.
        all.sort_by_key(|p| std::cmp::Reverse(p.len()));
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        for path in &all {
            kept.remove(path);
        }
        all
    }

    fn fetch(&self, path: &str, offset: u64, length: u64) -> io::Result<Vec<u8>> {
        let link = self.link()?;
        self.handle.block_on(async {
            let mut last = io::Error::from_raw_os_error(64);
            // Wi-Fi drops for a moment; a running program should not die of it.
            for pause in [0u64, 300, 1500, 4000, 8000, 12000, 14000] {
                tokio::time::sleep(Duration::from_millis(pause)).await;
                let reply = link
                    .get("read")
                    .query(&[("p", path), ("o", &offset.to_string()), ("n", &length.to_string())])
                    .send()
                    .await
                    .and_then(|r| r.error_for_status());
                last = match reply {
                    Ok(reply) => match reply.bytes().await {
                        Ok(bytes) => return Ok(bytes.to_vec()),
                        Err(error) => failed(error),
                    },
                    Err(error) if error.status().is_some() => return Err(failed(error)),
                    Err(error) => failed(error),
                };
            }
            Err(last)
        })
    }

    /// The folder is known to exist, so "no such thing" means the question.
    fn old_owner(&self, error: &reqwest::Error) {
        if error.status().is_some_and(|s| s == 404) {
            self.plain.store(true, Ordering::Relaxed);
        }
    }

    /// A small file, from what came along earlier or together with the ones
    /// after it. Nothing when it has to be asked for by itself.
    fn read_near(&self, path: &str, length: u32) -> Option<Vec<u8>> {
        if u64::from(length) > SMALL || self.plain.load(Ordering::Relaxed) {
            return None;
        }
        let (dir, name) = split(path);
        let key = path.to_lowercase();
        let now = self.listing(dir).ok()?.iter().find(|e| e.name.eq_ignore_ascii_case(name)).cloned()?;
        let same = |modified: i64, data: &[u8]| modified == now.modified && data.len() as u64 == now.size && data.len() == length as usize;
        if let Some((modified, data)) = self.near.lock().unwrap_or_else(|e| e.into_inner()).remove(&key) {
            if same(modified, &data) {
                return Some(data);
            }
        }
        // One file alone may be all the program wants from this folder.
        if self.read_from.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_lowercase()) {
            return None;
        }
        let link = self.link().ok()?;
        let reply = self.handle.block_on(async { link.get("near").query(&[("p", path)]).send().await?.error_for_status()?.bytes().await });
        let reply = reply.inspect_err(|error| self.old_owner(error)).ok()?;
        let mut near = self.near.lock().unwrap_or_else(|e| e.into_inner());
        if near.values().map(|(_, data)| data.len()).sum::<usize>() > 64 << 20 {
            near.clear();
        }
        for (about, data) in unpack(&reply) {
            near.insert(format!("{dir}\\{}", about.name).to_lowercase(), (about.modified, data.to_vec()));
        }
        near.remove(&key).filter(|(modified, data)| same(*modified, data)).map(|(_, data)| data)
    }

    fn known(&self, key: &str) -> Option<Listing> {
        let listings = self.listings.lock().unwrap_or_else(|e| e.into_inner());
        listings.get(key).filter(|(at, _)| at.elapsed() < life(key)).map(|(_, found)| Arc::clone(found))
    }

    fn listing(&self, dir: &str) -> io::Result<Listing> {
        let key = dir.to_lowercase();
        if let Some(found) = self.known(&key) {
            return Ok(found);
        }
        // A folder that is not in its parent need not be asked about.
        if !dir.is_empty() {
            let (parent, name) = split(dir);
            let known = self.listing(parent)?;
            if !known.iter().any(|e| e.is_dir && e.name.eq_ignore_ascii_case(name)) {
                return Err(io::Error::from_raw_os_error(3));
            }
        }
        // Programs open many files at once; the first question answers them all.
        let turn = Arc::clone(self.asking.lock().unwrap_or_else(|e| e.into_inner()).entry(key.clone()).or_default());
        let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = self.known(&key) {
            return Ok(found);
        }
        let link = self.link()?;
        if life(&key) == INSTALLED_LIFE && !self.plain.load(Ordering::Relaxed) {
            let lists = self.handle.block_on(async {
                link.get("lists").query(&[("p", dir)]).send().await?.error_for_status()?.json::<Vec<(String, Vec<Entry>)>>().await
            });
            match lists {
                Ok(lists) => {
                    let mut listings = self.listings.lock().unwrap_or_else(|e| e.into_inner());
                    for (path, inside) in lists {
                        if !inside.iter().any(|e| e.name.eq_ignore_ascii_case("pyvenv.cfg")) {
                            listings.insert(path.to_lowercase(), (Instant::now(), Arc::new(inside)));
                        }
                    }
                    if let Some((_, found)) = listings.get(&key) {
                        return Ok(Arc::clone(found));
                    }
                }
                Err(error) => self.old_owner(&error),
            }
        }
        let mut found: Vec<Entry> = self.handle.block_on(async {
            // Not once only: most programs take any failure for a missing file.
            link.deliver(|| link.get("list").query(&[("p", dir)])).await?.error_for_status()?.json().await
        }).map_err(failed)?;
        for entry in &mut found {
            // A Python environment names its interpreter by full path.
            if entry.name.eq_ignore_ascii_case("pyvenv.cfg") && entry.size < 64 * 1024 {
                let path = if dir.is_empty() { entry.name.clone() } else { format!("{dir}\\{}", entry.name) };
                let text = String::from_utf8_lossy(&self.fetch(&path, 0, entry.size)?).into_owned();
                let text: String = text
                    .lines()
                    .map(|line| match line.split_once(" = ") {
                        Some((key, value)) => format!("{key} = {}\r\n", (self.adjust)(value.trim())),
                        None => format!("{line}\r\n"),
                    })
                    .collect();
                entry.size = text.len() as u64;
                self.adjusted.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_lowercase(), text.into());
            }
        }
        let found = Arc::new(found);
        self.listings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (Instant::now(), Arc::clone(&found)));
        Ok(found)
    }
}

fn unpack(mut all: &[u8]) -> Vec<(Near, &[u8])> {
    let mut found = Vec::new();
    while let Some((length, rest)) = all.split_first_chunk::<4>() {
        let length = u32::from_le_bytes(*length) as usize;
        let Some(about) = rest.get(..length).and_then(|b| serde_json::from_slice::<Near>(b).ok()) else { break };
        let Some(data) = rest.get(length..).and_then(|r| r.get(..about.size as usize)) else { break };
        all = &rest[length + data.len()..];
        found.push((about, data));
    }
    found
}

impl Source for Remote {
    fn list(&self, dir: &str) -> io::Result<Vec<Entry>> {
        self.listing(dir).map(|found| found.to_vec())
    }

    fn stat(&self, path: &str) -> io::Result<Entry> {
        let (dir, name) = split(path);
        let entry = self
            .listing(dir)?
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .cloned()
            .ok_or_else(|| io::Error::from_raw_os_error(2))?;
        // Folders too: one deleted on the owner's laptop must go here as well,
        // or a program that makes it again is told it is both there and not.
        self.kept
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(if dir.is_empty() { entry.name.clone() } else { format!("{dir}\\{}", entry.name) }, (entry.size, entry.modified));
        Ok(entry)
    }

    fn read(&self, path: &str, offset: u64, length: u32) -> io::Result<Vec<u8>> {
        if let Some(text) = self.adjusted.lock().unwrap_or_else(|e| e.into_inner()).get(&path.to_lowercase()) {
            let from = (offset as usize).min(text.len());
            return Ok(text[from..(from + length as usize).min(text.len())].to_vec());
        }
        if offset == 0 {
            if let Some(data) = self.read_near(path, length) {
                return Ok(data);
            }
        }
        self.fetch(path, offset, u64::from(length))
    }

    fn changed(&self, change: Change) {
        {
            let mut touched = self.touched.lock().unwrap_or_else(|e| e.into_inner());
            match &change {
                Change::Written(path) | Change::Deleted(path) => {
                    touched.insert(path.clone());
                }
                Change::Renamed { from, to } => {
                    touched.insert(from.clone());
                    touched.insert(to.clone());
                }
            }
        }
        self.changes.lock().unwrap_or_else(|e| e.into_inner()).push(change);
    }
}

/// What happened to the changes given to [`send_changes`].
#[derive(Debug, Default)]
pub struct Sent {
    /// To try again: files still being written.
    pub later: Vec<Change>,
    /// Lost work.
    pub problems: Vec<String>,
    /// Files outside the job's folders, which the owner did not take.
    pub refused: Vec<String>,
}

enum One {
    Done,
    /// Gone again, unchanged, or not worth sending.
    Nothing,
    InUse,
    Refused,
}

/// Send one file or folder as it is now.
async fn send_one(root: &Path, path: &str, link: &Link) -> reqwest::Result<One> {
    let local = root.join(path);
    let Ok(meta) = tokio::fs::metadata(&local).await else {
        return Ok(One::Nothing);
    };
    match wanted(link, path, &meta).await? {
        Want::Skip => return Ok(One::Nothing),
        Want::Refused => return Ok(One::Refused),
        Want::Send => {}
    }
    if meta.is_dir() {
        link.deliver(|| link.post("change").json(&serde_json::json!({ "dir": path }))).await?.error_for_status()?;
        return Ok(One::Done);
    }
    match tokio::fs::File::open(&local).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(One::Nothing),
        Err(_) => return Ok(One::InUse),
    }
    // From the start of the file each time it is sent.
    let body = || futures_util::stream::try_unfold((None, local.clone()), |(file, local)| async move {
        use tokio::io::AsyncReadExt;
        let mut file = match file {
            Some(file) => file,
            None => tokio::fs::File::open(&local).await?,
        };
        let mut piece = vec![0u8; 1 << 20];
        let read = file.read(&mut piece).await?;
        piece.truncate(read);
        Ok::<_, io::Error>((read > 0).then_some((piece, (Some(file), local))))
    });
    link.deliver(|| {
        link.http
            .put(format!("{}/guest/write", link.base))
            .header(TOKEN_HEADER, &link.token)
            .query(&[("p", path)])
            .body(reqwest::Body::wrap_stream(body()))
    })
    .await?
    .error_for_status()?;
    Ok(One::Done)
}

/// `path` and everything in it, folders before their contents.
fn tree(root: &Path, path: &str) -> Vec<String> {
    let mut found = vec![path.to_string()];
    let mut next = 0;
    while next < found.len() {
        if let Ok(entries) = std::fs::read_dir(root.join(&found[next])) {
            let inside: Vec<_> = entries
                .flatten()
                .map(|e| format!("{}\\{}", found[next], e.file_name().to_string_lossy()))
                .collect();
            found.extend(inside);
        }
        next += 1;
    }
    found
}

/// Send home what the program changed, in the order it happened.
///
/// Opens files on the drive, so never call it from the process serving them.
pub async fn send_changes(root: &Path, changes: Vec<Change>, link: &Link) -> Sent {
    let mut sent = Sent::default();
    for (index, change) in changes.iter().enumerate() {
        let paths = match change {
            // Only the last write of a file matters.
            Change::Written(path) => {
                if changes[index + 1..].iter().any(|c| matches!(c, Change::Written(p) if p == path)) {
                    continue;
                }
                vec![path.clone()]
            }
            Change::Deleted(_) => {
                // Removing something the owner never had, or may not lose, is
                // not lost work.
                if let Err(error) = link.deliver(|| link.post("change").json(change)).await {
                    sent.problems.push(format!("{change:?}: {error}"));
                }
                continue;
            }
            Change::Renamed { from, to } => {
                let moved = link.deliver(|| link.post("change").json(change)).await.and_then(|r| r.error_for_status());
                let inside = format!("{from}\\");
                let written_before = changes[..index]
                    .iter()
                    .any(|c| matches!(c, Change::Written(p) if p == from || p.starts_with(&inside)));
                match moved {
                    Ok(_) if !written_before => continue,
                    // Written under its old name and never sent, or never at
                    // home at all: send it as it is now.
                    Ok(_) => {}
                    Err(error) if error.status().is_some() => {}
                    Err(error) => {
                        sent.problems.push(format!("{change:?}: {error}"));
                        continue;
                    }
                }
                tree(root, to)
            }
        };
        for path in paths {
            match send_one(root, &path, link).await {
                Ok(One::Done | One::Nothing) => {}
                Ok(One::InUse) => sent.later.push(Change::Written(path)),
                Ok(One::Refused) => sent.refused.push(path.replacen('\\', ":\\", 1)),
                Err(error) => sent.problems.push(format!("{path}: {error}")),
            }
        }
    }
    sent
}

async fn wanted(link: &Link, path: &str, meta: &std::fs::Metadata) -> reqwest::Result<Want> {
    use std::os::windows::fs::MetadataExt;
    let (size, modified) = (meta.len().to_string(), meta.last_write_time().to_string());
    link.deliver(|| link.get("want").query(&[("p", path), ("o", &size), ("n", &modified)])).await?.error_for_status()?.json().await
}

/// Where the copies fetched from one owner are kept.
pub fn store(base: &Path, owner_id: &str) -> PathBuf {
    let safe: String = owner_id.chars().filter(char::is_ascii_alphanumeric).collect();
    base.join(&safe[safe.len().saturating_sub(6)..])
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The owner's server as seen over Wi-Fi that drops once: the first request
    /// arrives, its answer does not.
    pub async fn dropping_once(owner: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let real = owner.trim_start_matches("http://").to_string();
        let between = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", between.local_addr().unwrap());
        tokio::spawn(async move {
            for count in 0.. {
                let (mut near, _) = between.accept().await.unwrap();
                let mut far = tokio::net::TcpStream::connect(&real).await.unwrap();
                tokio::spawn(async move {
                    if count == 0 {
                        let mut asked = vec![0u8; 4096];
                        let read = near.read(&mut asked).await.unwrap();
                        far.write_all(&asked[..read]).await.unwrap();
                        let _ = far.read(&mut asked).await;
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                });
            }
        });
        base
    }

    #[test]
    fn copies_named_in_capitals_are_fetched_again() {
        let kept = [r"C\web\src\APP.TSX", r"C\web\SRC\a.ts", r"C\web\src\App.tsx", "C", r"C\web"];
        let mut wrong = misspelt(&kept.iter().map(|p| (p.to_string(), (1, 1))).collect());
        wrong.sort();
        assert_eq!(wrong, [r"C\web\SRC\a.ts", r"C\web\src\APP.TSX"]);
    }

    fn temp() -> PathBuf {
        crate::owner::long_names(&std::env::temp_dir().to_string_lossy()).into()
    }

    /// A program told that a file is missing gives up; it must wait instead.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_is_found_though_wifi_drops() {
        let work = temp().join(format!("mesh-drop-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("work.tcl"), "word").unwrap();
        let owner = crate::owner::Owner::start("test-drop").await.unwrap();
        let command = crate::Command { cwd: work.to_string_lossy().into(), ..Default::default() };
        let (lease, _output) = owner.admit(command, &["127.0.0.1".into()]);
        let base = dropping_once(&lease.ticket.addresses[0]).await;
        let remote = Remote::new(std::env::temp_dir().join("mesh-drop-none"), str::to_string);
        remote.attach(Link::new(Link::client().unwrap(), base, lease.ticket.token.clone()));
        let path = work.join("work.tcl").to_string_lossy().replacen(":\\", "\\", 1);
        let size = tokio::task::spawn_blocking(move || remote.stat(&path).map(|e| e.size)).await.unwrap();
        assert_eq!(size.unwrap(), 4);
        std::fs::remove_dir_all(&work).ok();
    }

    /// Listing a full folder takes a while; many questions must not each start it.
    #[tokio::test(flavor = "multi_thread")]
    async fn questions_at_the_same_time_are_asked_once() {
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let list = move || async move {
            count.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            let entry = |name: &str, is_dir| Entry { name: name.into(), is_dir, size: 1, modified: 1 };
            axum::Json(vec![entry("a", true), entry("b.txt", false)])
        };
        let app = axum::Router::new().route("/guest/list", axum::routing::get(list));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let remote = Arc::new(Remote::new(temp().join("mesh-once-none"), str::to_string));
        remote.attach(Link::new(Link::client().unwrap(), base, String::new()));
        let all: Vec<_> = (0..16)
            .map(|_| {
                let remote = remote.clone();
                tokio::task::spawn_blocking(move || remote.stat(r"a\a\b.txt").map(|e| e.size))
            })
            .collect();
        for one in all {
            assert_eq!(one.await.unwrap().unwrap(), 1);
        }
        // The drives, `a` and `a\a`.
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }

    /// A library of many small files must not cost a trip for each.
    #[tokio::test(flavor = "multi_thread")]
    async fn small_files_come_together_and_stay_correct() {
        let work = temp().join(format!("mesh-near-{}", std::process::id())).join("site-packages");
        for n in 0..5 {
            std::fs::create_dir_all(work.join(format!("p{n}"))).unwrap();
            for m in 0..50 {
                std::fs::write(work.join(format!("p{n}/m{m:02}.py")), format!("{n} {m}")).unwrap();
            }
        }
        let owner = crate::owner::Owner::start("test-near").await.unwrap();
        let command = crate::Command { cwd: work.to_string_lossy().into(), ..Default::default() };
        let (lease, _output) = owner.admit(command, &["127.0.0.1".into()]);
        let link = Link::open(&lease.ticket).await.unwrap();
        let remote = Arc::new(Remote::new(std::env::temp_dir().join("mesh-near-none"), str::to_string));
        remote.attach(link);
        let base = work.to_string_lossy().replacen(":\\", "\\", 1);
        let (reader, folder) = (remote.clone(), base.clone());
        let look = move |path: &str| {
            let path = format!("{folder}\\{path}");
            let entry = reader.stat(&path).unwrap();
            String::from_utf8(reader.read(&path, 0, entry.size as u32).unwrap()).unwrap()
        };
        let edited = work.join("p0/m40.py");
        tokio::task::spawn_blocking(move || {
            assert_eq!((look(r"p0\m00.py"), look(r"p0\m01.py")), ("0 0".into(), "0 1".into()));
            // m02 to m49 are here already.
            assert_eq!(remote.near.lock().unwrap().len(), 48);
            assert!(remote.listings.lock().unwrap().contains_key(&format!("{base}\\p4").to_lowercase()));
            // Changed since it came along: the old contents must not be used.
            std::fs::write(edited, "new words").unwrap();
            remote.listings.lock().unwrap().clear();
            assert_eq!(look(r"p0\m40.py"), "new words");
            for (n, m) in (0..5).flat_map(|n| (0..50).map(move |m| (n, m))).filter(|at| *at != (0, 40)) {
                assert_eq!(look(&format!(r"p{n}\m{m:02}.py")), format!("{n} {m}"));
            }
            assert!(!remote.plain.load(Ordering::Relaxed));
        })
        .await
        .unwrap();
        std::fs::remove_dir_all(work.parent().unwrap()).ok();
    }
}
