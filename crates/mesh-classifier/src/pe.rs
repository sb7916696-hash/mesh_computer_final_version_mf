//! Pure-Rust bounds-checked PE32/PE32+ subsystem and import table inspector.
//!
//! Zero `unsafe` code; safely handles malformed or truncated binaries.

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PeError {
    #[error("I/O error reading PE file: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid or truncated PE image: {0}")]
    Invalid(&'static str),
}

/// Windows PE subsystem (`IMAGE_OPTIONAL_HEADER.Subsystem`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeSubsystem {
    Native,
    Gui,
    Console,
    Other(u16),
}

impl PeSubsystem {
    pub fn from_raw(raw: u16) -> Self {
        match raw {
            1 => Self::Native,
            2 => Self::Gui,
            3 => Self::Console,
            other => Self::Other(other),
        }
    }
}

/// Extracted static PE traits used by the classifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeInfo {
    pub is_64bit: bool,
    pub subsystem: PeSubsystem,
    pub imported_dlls: Vec<String>,
}

impl PeInfo {
    /// Reads and parses a PE file from disk.
    pub fn from_path(path: &Path) -> Result<Self, PeError> {
        let bytes = std::fs::read(path)?;
        Self::parse_bytes(&bytes)
    }

    /// Parses PE32/PE32+ headers and import descriptor DLL names from raw bytes.
    pub fn parse_bytes(data: &[u8]) -> Result<Self, PeError> {
        if data.len() < 64 {
            return Err(PeError::Invalid("buffer smaller than DOS header"));
        }
        if &data[0..2] != b"MZ" {
            return Err(PeError::Invalid("missing MZ signature"));
        }
        let pe_offset = read_u32(data, 0x3C)? as usize;
        if pe_offset.checked_add(24).is_none_or(|end| end > data.len()) {
            return Err(PeError::Invalid("PE header offset out of bounds"));
        }
        if &data[pe_offset..pe_offset + 4] != b"PE\0\0" {
            return Err(PeError::Invalid("missing PE\\0\\0 signature"));
        }

        let coff_offset = pe_offset + 4;
        let num_sections = read_u16(data, coff_offset + 2)? as usize;
        let opt_size = read_u16(data, coff_offset + 16)? as usize;
        let opt_offset = coff_offset + 20;
        if opt_offset.checked_add(opt_size).is_none_or(|end| end > data.len()) || opt_size < 96 {
            return Err(PeError::Invalid("optional header out of bounds"));
        }

        let magic = read_u16(data, opt_offset)?;
        let (is_64bit, subsystem_off, dd_off) = match magic {
            0x010B => (false, opt_offset + 68, opt_offset + 96), // PE32
            0x020B => {
                if opt_size < 112 {
                    return Err(PeError::Invalid("PE32+ optional header truncated"));
                }
                (true, opt_offset + 68, opt_offset + 112)
            }
            _ => return Err(PeError::Invalid("unknown optional header magic")),
        };

        let subsystem = PeSubsystem::from_raw(read_u16(data, subsystem_off)?);

        // DataDirectory[1] is the Import Table (8 bytes each: RVA + Size).
        let import_rva = if dd_off + 16 <= opt_offset + opt_size && dd_off + 16 <= data.len() {
            read_u32(data, dd_off + 8)?
        } else {
            0
        };

        let sections_offset = opt_offset + opt_size;
        let sections = parse_sections(data, sections_offset, num_sections)?;
        let imported_dlls = if import_rva != 0 {
            parse_import_dlls(data, import_rva, &sections)
        } else {
            Vec::new()
        };

        Ok(Self {
            is_64bit,
            subsystem,
            imported_dlls,
        })
    }

    pub fn imports_any(&self, prefixes_lower: &[&str]) -> bool {
        self.imported_dlls.iter().any(|dll| {
            let lower = dll.to_ascii_lowercase();
            prefixes_lower.iter().any(|p| lower.contains(p))
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw_ptr: u32,
}

fn parse_sections(data: &[u8], start: usize, count: usize) -> Result<Vec<Section>, PeError> {
    let mut out = Vec::with_capacity(count.min(128));
    for i in 0..count.min(128) {
        let off = start + i * 40;
        if off + 40 > data.len() {
            break;
        }
        let virtual_size = read_u32(data, off + 8)?;
        let virtual_address = read_u32(data, off + 12)?;
        let raw_size = read_u32(data, off + 16)?;
        let raw_ptr = read_u32(data, off + 20)?;
        out.push(Section {
            virtual_address,
            virtual_size,
            raw_size,
            raw_ptr,
        });
    }
    Ok(out)
}

fn rva_to_offset(rva: u32, sections: &[Section]) -> Option<usize> {
    for sec in sections {
        let span = sec.virtual_size.max(sec.raw_size);
        let end = sec.virtual_address.saturating_add(span);
        if rva >= sec.virtual_address && rva < end {
            let delta = rva - sec.virtual_address;
            if delta < sec.raw_size {
                return Some((sec.raw_ptr.saturating_add(delta)) as usize);
            }
        }
    }
    None
}

fn parse_import_dlls(data: &[u8], import_rva: u32, sections: &[Section]) -> Vec<String> {
    let Some(mut desc_off) = rva_to_offset(import_rva, sections) else {
        return Vec::new();
    };
    let mut dlls = Vec::new();
    // Each IMAGE_IMPORT_DESCRIPTOR is 20 bytes; Name RVA is at +12.
    for _ in 0..512 {
        if desc_off + 20 > data.len() {
            break;
        }
        let orig_first_thunk = read_u32(data, desc_off).unwrap_or(0);
        let name_rva = read_u32(data, desc_off + 12).unwrap_or(0);
        let first_thunk = read_u32(data, desc_off + 16).unwrap_or(0);
        if orig_first_thunk == 0 && name_rva == 0 && first_thunk == 0 {
            break;
        }
        if name_rva != 0 {
            if let Some(name_off) = rva_to_offset(name_rva, sections) {
                if let Some(name) = read_cstr(data, name_off) {
                    if !name.is_empty() {
                        dlls.push(name);
                    }
                }
            }
        }
        desc_off += 20;
    }
    dlls
}

fn read_u16(data: &[u8], off: usize) -> Result<u16, PeError> {
    let slice = data
        .get(off..off + 2)
        .ok_or(PeError::Invalid("unexpected EOF reading u16"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(data: &[u8], off: usize) -> Result<u32, PeError> {
    let slice = data
        .get(off..off + 4)
        .ok_or(PeError::Invalid("unexpected EOF reading u32"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_cstr(data: &[u8], off: usize) -> Option<String> {
    let tail = data.get(off..)?;
    let max_len = tail.len().min(260);
    let end = tail[..max_len].iter().position(|&b| b == 0)?;
    Some(String::from_utf8_lossy(&tail[..end]).to_string())
}
