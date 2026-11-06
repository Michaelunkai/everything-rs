//! Non-admin fallback: plain recursive directory walk (FindFirstFileW).
//!
//! Everything cannot index without its service; everything-rs degrades to a
//! background walker instead — slower, but it always works, and FAT/exFAT
//! volumes are indexed this way even when elevated.

use crate::mft::FILE_ATTRIBUTE_DIRECTORY;
use crate::util::wide;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};

const FIND_FIRST_EX_LARGE_FETCH: u32 = 2;

/// Walk one volume root, calling `sink(name, is_dir, full_path, size, mtime_ft)`.
/// `progress(files_seen)` every ~50k files. Reparse points are skipped
/// (cycle safety). Returns files seen.
pub fn walk_volume<S, P>(root: &str, mut sink: S, progress: P) -> u32
where
    S: FnMut(&str, bool, &str, u64, u64),
    P: Fn(u32),
{
    let mut seen: u32 = 0;
    let mut last_prog: u32 = 0;
    let mut stack: Vec<String> = vec![root.trim_end_matches('\\').to_string()];
    while let Some(dir) = stack.pop() {
        let pattern = format!("{dir}\\*");
        unsafe {
            let mut fd: WIN32_FIND_DATAW = std::mem::zeroed();
            let h = FindFirstFileExW(
                wide(&pattern).as_ptr(),
                FindExInfoBasic,
                &mut fd as *mut _ as *mut _,
                FindExSearchNameMatch,
                std::ptr::null(),
                FIND_FIRST_EX_LARGE_FETCH,
            );
            if h == INVALID_HANDLE_VALUE || h.is_null() {
                continue; // access denied or empty
            }
            loop {
                let name = crate::util::from_wide_slice(&fd.cFileName);
                if name != "." && name != ".." {
                    let is_dir = fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
                    let full = format!("{dir}\\{name}");
                    let size = ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64;
                    let mtime = ((fd.ftLastWriteTime.dwHighDateTime as u64) << 32)
                        | fd.ftLastWriteTime.dwLowDateTime as u64;
                    sink(&name, is_dir, &full, size, mtime);
                    seen += 1;
                    if seen.saturating_sub(last_prog) >= 50_000 {
                        last_prog = seen;
                        progress(seen);
                    }
                    if is_dir && fd.dwFileAttributes & 0x400 == 0 {
                        stack.push(full);
                    }
                }
                if FindNextFileW(h, &mut fd) == 0 {
                    break;
                }
            }
            let _ = CloseHandle(h as HANDLE);
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    #[test]
    fn walks_fonts_dir() {
        let mut count = 0u32;
        let mut dirs: Vec<String> = Vec::new();
        crate::walk::walk_volume(
            "C:\\Windows\\Fonts",
            |name, is_dir, full, _s, _m| {
                count += 1;
                if is_dir && dirs.len() < 12 {
                    dirs.push(full.to_string());
                }
                if count % 200 == 0 {
                    eprintln!("seen {count}: {full}");
                }
            },
            |_| {},
        );
        eprintln!("TOTAL {count}, dirs pushed (first): {dirs:?}");
        assert!(count > 10, "Fonts dir has many files, saw {count}");
    }
}
