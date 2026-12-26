//! A folder whose contents live somewhere else and are fetched on first use.
//!
//! What has been fetched stays on disk, so a program's second run does not
//! cross the network again. Files the program writes are reported when they
//! are closed, which is when they are sent home.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Arc, Mutex};

use windows::core::{GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{BOOLEAN, E_OUTOFMEMORY, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, S_OK};
use windows::Win32::Storage::ProjectedFileSystem::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Windows file time; also how a changed file is noticed.
    pub modified: i64,
}

/// What the program did to a file, by path relative to the root.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Change {
    Written(String),
    Deleted(String),
    Renamed { from: String, to: String },
}

/// Where the files really are. Paths are relative, with backslashes.
pub trait Source: Send + Sync + 'static {
    fn list(&self, dir: &str) -> std::io::Result<Vec<Entry>>;
    fn stat(&self, path: &str) -> std::io::Result<Entry>;
    fn read(&self, path: &str, offset: u64, length: u32) -> std::io::Result<Vec<u8>>;
    fn changed(&self, _change: Change) {}
}

#[derive(Debug, thiserror::Error)]
pub enum ProjError {
    #[error("Windows Projected File System is not switched on")]
    NotEnabled,
    #[error("{step}: {source}")]
    Windows { step: &'static str, source: windows::core::Error },
}

/// Largest piece fetched and written at once.
const PIECE: u32 = 4 * 1024 * 1024;

macro_rules! api {
    ($($field:ident : $name:literal = fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// Loaded at run time: the library is absent until the feature is on,
        /// and linking to it would stop the whole app from starting.
        struct Api { $($field: unsafe extern "system" fn($($arg),*) $(-> $ret)?,)* }
        impl Api {
            fn load() -> Result<Self, ProjError> {
                let name: Vec<u16> = "ProjectedFSLib.dll\0".encode_utf16().collect();
                // SAFETY: a NUL-terminated name; symbols are cast to the
                // signatures documented in projectedfslib.h.
                unsafe {
                    let lib = LoadLibraryW(PCWSTR(name.as_ptr())).map_err(|_| ProjError::NotEnabled)?;
                    Ok(Self { $($field: std::mem::transmute(
                        GetProcAddress(lib, PCSTR(concat!($name, "\0").as_ptr())).ok_or(ProjError::NotEnabled)?
                    ),)* })
                }
            }
        }
    };
}
api! {
    mark: "PrjMarkDirectoryAsPlaceholder" = fn(PCWSTR, PCWSTR, *const c_void, *const GUID) -> HRESULT;
    start: "PrjStartVirtualizing" = fn(PCWSTR, *const PRJ_CALLBACKS, *const c_void, *const PRJ_STARTVIRTUALIZING_OPTIONS, *mut PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT) -> HRESULT;
    stop: "PrjStopVirtualizing" = fn(PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT);
    fill: "PrjFillDirEntryBuffer" = fn(PCWSTR, *const PRJ_FILE_BASIC_INFO, PRJ_DIR_ENTRY_BUFFER_HANDLE) -> HRESULT;
    matches: "PrjFileNameMatch" = fn(PCWSTR, PCWSTR) -> BOOLEAN;
    compare: "PrjFileNameCompare" = fn(PCWSTR, PCWSTR) -> i32;
    placeholder: "PrjWritePlaceholderInfo" = fn(PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT, PCWSTR, *const PRJ_PLACEHOLDER_INFO, u32) -> HRESULT;
    alloc: "PrjAllocateAlignedBuffer" = fn(PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT, usize) -> *mut c_void;
    free: "PrjFreeAlignedBuffer" = fn(*const c_void);
    write: "PrjWriteFileData" = fn(PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT, *const GUID, *const c_void, u64, u32) -> HRESULT;
    delete: "PrjDeleteFile" = fn(PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT, PCWSTR, u32, *mut u32) -> HRESULT;
}

/// Whether the Windows feature is switched on.
pub fn enabled() -> bool {
    Api::load().is_ok()
}

struct Listing {
    entries: Vec<(Vec<u16>, Entry)>,
    next: usize,
    pattern: Option<Vec<u16>>,
}

struct State {
    api: Api,
    source: Arc<dyn Source>,
    listings: Mutex<HashMap<u128, Listing>>,
}

/// Keeps the folder alive; dropping it stops serving but keeps fetched files.
pub struct Projection {
    context: PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT,
    state: *mut State,
}
// SAFETY: ProjFS contexts may be used from any thread, and `State` is only
// reached through shared references to `Sync` contents.
unsafe impl Send for Projection {}
unsafe impl Sync for Projection {}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// # Safety
/// `text` must be null or point to a NUL-terminated string.
unsafe fn text(value: PCWSTR) -> String {
    if value.is_null() { String::new() } else { value.to_string().unwrap_or_default() }
}

fn hresult(error: &std::io::Error) -> HRESULT {
    match error.raw_os_error() {
        Some(code) => HRESULT::from_win32(code as u32),
        None => HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0),
    }
}

fn info(entry: &Entry) -> PRJ_FILE_BASIC_INFO {
    PRJ_FILE_BASIC_INFO {
        IsDirectory: BOOLEAN(entry.is_dir as u8),
        FileSize: if entry.is_dir { 0 } else { entry.size as i64 },
        CreationTime: entry.modified,
        LastAccessTime: entry.modified,
        LastWriteTime: entry.modified,
        ChangeTime: entry.modified,
        FileAttributes: if entry.is_dir { 0x10 } else { 0x80 },
    }
}

impl Projection {
    /// Serve `source` at `root`. A root used before keeps what it fetched.
    pub fn start(root: &Path, source: Arc<dyn Source>) -> Result<Self, ProjError> {
        let api = Api::load()?;
        std::fs::create_dir_all(root).map_err(|e| ProjError::Windows {
            step: "creating the folder",
            source: e.into(),
        })?;
        // Two live projections may not share an identity, and one folder must
        // keep its own across runs, so it comes from the folder's path.
        let id = GUID::from_u128(uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_OID,
            root.to_string_lossy().to_lowercase().as_bytes(),
        ).as_u128());
        let root = wide(&root.to_string_lossy());
        let state = Box::into_raw(Box::new(State { api, source, listings: Mutex::default() }));
        // SAFETY: `state` outlives the context (freed in `drop` after `stop`),
        // and every callback has the signature ProjFS documents.
        unsafe {
            let api = &(*state).api;
            // Fails harmlessly when the root is already one of ours.
            let _ = (api.mark)(PCWSTR(root.as_ptr()), PCWSTR::null(), std::ptr::null(), &id);
            let callbacks = PRJ_CALLBACKS {
                StartDirectoryEnumerationCallback: Some(list_start),
                EndDirectoryEnumerationCallback: Some(list_end),
                GetDirectoryEnumerationCallback: Some(list_next),
                GetPlaceholderInfoCallback: Some(stat),
                GetFileDataCallback: Some(read),
                QueryFileNameCallback: None,
                NotificationCallback: Some(notify),
                CancelCommandCallback: None,
            };
            let everywhere = wide("");
            let mut mapping = PRJ_NOTIFICATION_MAPPING {
                NotificationBitMask: PRJ_NOTIFY_FILE_HANDLE_CLOSED_FILE_MODIFIED
                    | PRJ_NOTIFY_FILE_HANDLE_CLOSED_FILE_DELETED
                    | PRJ_NOTIFY_FILE_RENAMED
                    | PRJ_NOTIFY_HARDLINK_CREATED
                    | PRJ_NOTIFY_NEW_FILE_CREATED,
                NotificationRoot: PCWSTR(everywhere.as_ptr()),
            };
            let options = PRJ_STARTVIRTUALIZING_OPTIONS {
                NotificationMappings: &mut mapping,
                NotificationMappingsCount: 1,
                ..Default::default()
            };
            let mut context = PRJ_NAMESPACE_VIRTUALIZATION_CONTEXT::default();
            let result = (api.start)(PCWSTR(root.as_ptr()), &callbacks, state.cast(), &options, &mut context);
            if result.is_err() {
                drop(Box::from_raw(state));
                return Err(ProjError::Windows { step: "starting the projection", source: result.into() });
            }
            Ok(Self { context, state })
        }
    }

    /// Drop the local copy of `path`, so the next use fetches it again. Also
    /// undoes a local deletion.
    pub fn forget(&self, path: &str) {
        let path = wide(path);
        // Changed data, changed attributes, deleted, read-only: all go.
        const ANY: u32 = 1 | 2 | 4 | 0x20;
        let mut cause = 0u32;
        // SAFETY: the context is live until `drop`, the name is terminated.
        let _ = unsafe { ((*self.state).api.delete)(self.context, PCWSTR(path.as_ptr()), ANY, &mut cause) };
    }
}

impl Drop for Projection {
    fn drop(&mut self) {
        // SAFETY: `stop` waits for running callbacks, so nothing uses `state`
        // afterwards.
        unsafe {
            ((*self.state).api.stop)(self.context);
            drop(Box::from_raw(self.state));
        }
    }
}

/// # Safety
/// `data` comes from ProjFS and carries the `State` passed to `start`.
unsafe fn state<'a>(data: *const PRJ_CALLBACK_DATA) -> &'a State {
    &*((*data).InstanceContext as *const State)
}

unsafe extern "system" fn list_start(data: *const PRJ_CALLBACK_DATA, id: *const GUID) -> HRESULT {
    let state = state(data);
    let found = match state.source.list(&text((*data).FilePathName)) {
        Ok(found) => found,
        Err(error) => return hresult(&error),
    };
    let mut entries: Vec<_> = found.into_iter().map(|e| (wide(&e.name), e)).collect();
    // ProjFS merges this with what is on disk and needs its own ordering.
    entries.sort_by(|a, b| (state.api.compare)(PCWSTR(a.0.as_ptr()), PCWSTR(b.0.as_ptr())).cmp(&0));
    state
        .listings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((*id).to_u128(), Listing { entries, next: 0, pattern: None });
    S_OK
}

unsafe extern "system" fn list_end(data: *const PRJ_CALLBACK_DATA, id: *const GUID) -> HRESULT {
    state(data).listings.lock().unwrap_or_else(|e| e.into_inner()).remove(&(*id).to_u128());
    S_OK
}

unsafe extern "system" fn list_next(
    data: *const PRJ_CALLBACK_DATA,
    id: *const GUID,
    pattern: PCWSTR,
    buffer: PRJ_DIR_ENTRY_BUFFER_HANDLE,
) -> HRESULT {
    let state = state(data);
    let mut listings = state.listings.lock().unwrap_or_else(|e| e.into_inner());
    let Some(listing) = listings.get_mut(&(*id).to_u128()) else {
        return HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0);
    };
    if (*data).Flags.0 & PRJ_CB_DATA_FLAG_ENUM_RESTART_SCAN.0 != 0 || listing.pattern.is_none() {
        listing.next = 0;
        listing.pattern = Some(wide(&text(pattern)));
    }
    let pattern = listing.pattern.clone().unwrap_or_default();
    let mut added = false;
    while let Some((name, entry)) = listing.entries.get(listing.next) {
        let wanted = pattern.len() <= 1
            || (state.api.matches)(PCWSTR(name.as_ptr()), PCWSTR(pattern.as_ptr())).as_bool();
        if wanted {
            let result = (state.api.fill)(PCWSTR(name.as_ptr()), &info(entry), buffer);
            if result == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0) {
                // The rest goes into the next call.
                return if added { S_OK } else { result };
            }
            added = true;
        }
        listing.next += 1;
    }
    S_OK
}

unsafe extern "system" fn stat(data: *const PRJ_CALLBACK_DATA) -> HRESULT {
    let state = state(data);
    let path = text((*data).FilePathName);
    match state.source.stat(&path) {
        Ok(entry) => {
            let placeholder = PRJ_PLACEHOLDER_INFO { FileBasicInfo: info(&entry), ..Default::default() };
            // The owner's spelling, not that of whoever asks first: a virus
            // scanner asks in capitals, and to a build tool `.TSX` is no `.tsx`.
            let name = wide(&match path.rsplit_once('\\') {
                Some((dir, _)) => format!("{dir}\\{}", entry.name),
                None => entry.name.clone(),
            });
            (state.api.placeholder)(
                (*data).NamespaceVirtualizationContext,
                PCWSTR(name.as_ptr()),
                &placeholder,
                std::mem::size_of::<PRJ_PLACEHOLDER_INFO>() as u32,
            )
        }
        Err(error) => hresult(&error),
    }
}

unsafe extern "system" fn read(data: *const PRJ_CALLBACK_DATA, offset: u64, length: u32) -> HRESULT {
    let state = state(data);
    let context = (*data).NamespaceVirtualizationContext;
    let path = text((*data).FilePathName);
    let buffer = (state.api.alloc)(context, PIECE.min(length).max(1) as usize);
    if buffer.is_null() {
        return E_OUTOFMEMORY;
    }
    let mut done = 0u32;
    let mut result = S_OK;
    while done < length {
        let want = PIECE.min(length - done);
        let bytes = match state.source.read(&path, offset + u64::from(done), want) {
            Ok(bytes) if bytes.len() == want as usize => bytes,
            // The owner's file shrank or vanished: fail the read, never pad it.
            Ok(_) => {
                result = HRESULT::from_win32(38);
                break;
            }
            Err(error) => {
                result = hresult(&error);
                break;
            }
        };
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast(), bytes.len());
        result = (state.api.write)(context, &(*data).DataStreamId, buffer, offset + u64::from(done), want);
        if result.is_err() {
            break;
        }
        done += want;
    }
    (state.api.free)(buffer);
    result
}

unsafe extern "system" fn notify(
    data: *const PRJ_CALLBACK_DATA,
    is_dir: BOOLEAN,
    kind: PRJ_NOTIFICATION,
    to: PCWSTR,
    _parameters: *mut PRJ_NOTIFICATION_PARAMETERS,
) -> HRESULT {
    let path = text((*data).FilePathName);
    let change = match kind {
        PRJ_NOTIFICATION_FILE_HANDLE_CLOSED_FILE_MODIFIED if !is_dir.as_bool() => Some(Change::Written(path)),
        PRJ_NOTIFICATION_NEW_FILE_CREATED => Some(Change::Written(path)),
        PRJ_NOTIFICATION_FILE_HANDLE_CLOSED_FILE_DELETED => Some(Change::Deleted(path)),
        // A second name for a file is a file of its own to the owner. Cargo
        // gives what it built its final name this way.
        PRJ_NOTIFICATION_HARDLINK_CREATED => Some(text(to)).filter(|to| !to.is_empty()).map(Change::Written),
        PRJ_NOTIFICATION_FILE_RENAMED => Some(Change::Renamed { from: path, to: text(to) }),
        _ => None,
    };
    if let Some(change) = change {
        state(data).source.changed(change);
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake { reads: AtomicUsize, changes: Mutex<Vec<Change>> }
    const BIG: usize = 3 * 1024 * 1024 + 17;

    impl Source for Fake {
        fn list(&self, dir: &str) -> std::io::Result<Vec<Entry>> {
            let file = |n: &str, size| Entry { name: n.into(), is_dir: false, size, modified: 133_000_000_000_000_000 };
            Ok(match dir.to_lowercase().as_str() {
                "" => vec![file("big.bin", BIG as u64), Entry { is_dir: true, ..file("src", 0) }],
                "src" => vec![file("b.txt", 5), file("A.txt", 5)],
                _ => return Err(std::io::Error::from_raw_os_error(3)),
            })
        }
        fn stat(&self, path: &str) -> std::io::Result<Entry> {
            let (dir, name) = path.rsplit_once('\\').unwrap_or(("", path));
            self.list(dir)?.into_iter().find(|e| e.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| std::io::Error::from_raw_os_error(2))
        }
        fn read(&self, path: &str, offset: u64, length: u32) -> std::io::Result<Vec<u8>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(if path.to_lowercase().ends_with(".txt") { b"hello"[offset as usize..][..length as usize].to_vec() }
               else { (offset..offset + u64::from(length)).map(|i| (i % 251) as u8).collect() })
        }
        fn changed(&self, change: Change) { self.changes.lock().unwrap().push(change); }
    }

    #[test]
    fn files_appear_are_fetched_once_and_writes_are_reported() {
        let root = std::env::temp_dir().join(format!("mesh-guest-{}", std::process::id()));
        let source = Arc::new(Fake { reads: AtomicUsize::new(0), changes: Mutex::default() });
        let projection = match Projection::start(&root, source.clone()) {
            Ok(projection) => projection,
            Err(ProjError::NotEnabled) => return eprintln!("skipped: the Windows feature is off"),
            Err(error) => panic!("{error}"),
        };
        // ProjFS never calls back into the process that serves it, so another
        // process has to do the reading.
        let shell = |command: String| {
            let out = std::process::Command::new("cmd").args(["/c", &command]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let dir = root.display();
        // Asked for in capitals first, as a virus scanner does.
        assert_eq!(shell(format!("type {dir}\\SRC\\B.TXT")), "hello");
        assert_eq!(shell(format!("dir /b {dir}")).lines().collect::<Vec<_>>(), ["big.bin", "src"]);
        assert_eq!(shell(format!("dir /b {dir}\\src")).lines().collect::<Vec<_>>(), ["A.txt", "b.txt"]);
        assert_eq!(shell(format!("type {dir}\\src\\b.txt")), "hello");
        shell(format!("copy /b {dir}\\big.bin {dir}.copy"));
        let copied = std::fs::read(format!("{dir}.copy")).unwrap();
        assert_eq!(copied.len(), BIG);
        assert!(copied.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
        let reads = source.reads.load(Ordering::SeqCst);
        shell(format!("type {dir}\\src\\b.txt"));
        assert_eq!(source.reads.load(Ordering::SeqCst), reads, "a fetched file is not fetched again");
        shell(format!("echo result> {dir}\\src\\out.txt"));
        shell(format!("mklink /h {dir}\\src\\same.txt {dir}\\src\\out.txt"));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(source.changes.lock().unwrap().contains(&Change::Written("src\\out.txt".into())));
        assert!(source.changes.lock().unwrap().contains(&Change::Written("src\\same.txt".into())));
        drop(projection);
        std::fs::remove_file(format!("{dir}.copy")).ok();
        std::fs::remove_dir_all(&root).ok();
    }
}
