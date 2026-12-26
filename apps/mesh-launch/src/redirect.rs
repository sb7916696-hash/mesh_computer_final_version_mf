//! Where a program was told to write its output. A moved program writes nothing
//! here itself, so `> log.txt` would stay empty unless Mesh writes to the same
//! file the program was started with. What it was told to read is found the same way.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::FromRawHandle as _;

use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_DISK, FILE_TYPE_PIPE};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// `PROCESS_BASIC_INFORMATION`; only the address of the environment block is used.
#[repr(C)]
#[derive(Default)]
struct BasicInformation {
    exit_status: usize,
    peb: usize,
    rest: [usize; 4],
}

/// What a standard stream leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Disk,
    Pipe,
    Other,
}

/// The file or pipe that process `pid` has as its standard output (`stream` 1)
/// or standard error (2). `None` when it prints to a terminal, or cannot be
/// asked.
pub fn target(pid: u32, stream: u8) -> Option<File> {
    stream_of(pid, stream).filter(|(kind, _)| *kind != Kind::Other).map(|(_, file)| file)
}

/// As above, with standard input (0) too, and whatever it leads to.
pub fn stream_of(pid: u32, stream: u8) -> Option<(Kind, File)> {
    // Offsets of these fields in a 64-bit process.
    const PARAMETERS_IN_PEB: usize = 0x20;
    let handle_at = 0x20 + 8 * usize::from(stream);

    // SAFETY: the handle is closed below, and every pointer is to a local of the
    // size passed with it. A wrong remote address only makes the read fail.
    unsafe {
        let process = OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE,
            false,
            pid,
        )
        .ok()?;
        let read = |address: usize| -> Option<usize> {
            let mut value = 0usize;
            ReadProcessMemory(
                process,
                address as *const c_void,
                std::ptr::from_mut(&mut value).cast(),
                size_of::<usize>(),
                None,
            )
            .ok()?;
            Some(value)
        };
        let theirs = (|| {
            let mut info = BasicInformation::default();
            let status = NtQueryInformationProcess(
                process,
                0,
                std::ptr::from_mut(&mut info).cast(),
                size_of::<BasicInformation>() as u32,
                std::ptr::null_mut(),
            );
            if status != 0 {
                return None;
            }
            let parameters = read(info.peb + PARAMETERS_IN_PEB)?;
            read(parameters + handle_at)
        })();
        let mut ours = HANDLE::default();
        let copied = theirs.is_some_and(|theirs| {
            DuplicateHandle(
                process,
                HANDLE(theirs as *mut c_void),
                GetCurrentProcess(),
                &mut ours,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
            .is_ok()
        });
        let _ = CloseHandle(process);
        if !copied {
            return None;
        }
        let kind = GetFileType(ours);
        let kind = if kind == FILE_TYPE_DISK {
            Kind::Disk
        } else if kind == FILE_TYPE_PIPE {
            Kind::Pipe
        } else {
            Kind::Other
        };
        // The same open file, so writing continues where the program would.
        Some((kind, File::from_raw_handle(ours.0)))
    }
}
