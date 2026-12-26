//! `serve <real folder> <projected folder> <seconds>`: shows one local folder
//! through a projection, for trying the file view without a second laptop.
use mesh_guest::projfs::{Change, Entry, Projection, Source};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;

struct Local(PathBuf);
fn entry(name: String, meta: &std::fs::Metadata) -> Entry {
    Entry { name, is_dir: meta.is_dir(), size: meta.len(), modified: meta.last_write_time() as i64 }
}
impl Source for Local {
    fn list(&self, dir: &str) -> std::io::Result<Vec<Entry>> {
        Ok(std::fs::read_dir(self.0.join(dir))?.flatten()
            .filter_map(|e| Some(entry(e.file_name().to_string_lossy().into(), &e.metadata().ok()?))).collect())
    }
    fn stat(&self, path: &str) -> std::io::Result<Entry> {
        let full = self.0.join(path);
        Ok(entry(full.file_name().unwrap_or_default().to_string_lossy().into(), &std::fs::metadata(&full)?))
    }
    fn read(&self, path: &str, offset: u64, length: u32) -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(self.0.join(path))?;
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; length as usize];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    fn changed(&self, change: Change) { println!("{change:?}"); }
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let _keep = Projection::start(args[2].as_ref(), std::sync::Arc::new(Local(args[1].clone().into()))).expect("start");
    println!("serving");
    std::thread::sleep(std::time::Duration::from_secs(args[3].parse().unwrap()));
}
