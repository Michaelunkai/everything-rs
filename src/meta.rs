//! Lazy per-file metadata (size / modified time) via GetFileAttributesExW,
//! keyed by (vol, frn) so it survives index mutations. The GUI prefetches the
//! visible window in a background thread — details appear within milliseconds
//! without ever stat-ing a million files up front.

use crate::util::wide;
use std::collections::HashMap;
use std::sync::Mutex;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct Meta {
    pub size: u64,
    pub mtime_ft: u64,
    pub is_dir: bool,
    pub ok: bool,
}

pub struct MetaCache {
    map: Mutex<HashMap<u64, Meta>>,
}

fn ck(vol: u8, frn: u64) -> u64 {
    ((vol as u64) << 48) | (frn & 0x0000_FFFF_FFFF_FFFF)
}

impl MetaCache {
    pub fn new() -> MetaCache {
        MetaCache {
            map: Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, vol: u8, frn: u64) -> Option<Meta> {
        self.map
            .lock()
            .ok()
            .and_then(|m| m.get(&ck(vol, frn)).copied())
    }

    /// Insert metadata learned out-of-band (e.g. from the directory walker's
    /// FIND_DATAW, where size/mtime come for free).
    pub fn fetch_direct(&self, vol: u8, frn: u64, size: u64, mtime_ft: u64, is_dir: bool) {
        if let Ok(mut mm) = self.map.lock() {
            if mm.len() > 500_000 {
                mm.clear();
            }
            mm.insert(
                ck(vol, frn),
                Meta {
                    size,
                    mtime_ft,
                    is_dir,
                    ok: true,
                },
            );
        }
    }

    pub fn fetch(&self, vol: u8, frn: u64, path: &str) -> Meta {
        if let Some(m) = self.get(vol, frn) {
            return m;
        }
        let m = stat(path);
        if let Ok(mut mm) = self.map.lock() {
            if mm.len() > 500_000 {
                mm.clear();
            }
            mm.insert(ck(vol, frn), m);
        }
        m
    }

    pub fn invalidate(&self, vol: u8, frn: u64) {
        if let Ok(mut mm) = self.map.lock() {
            mm.remove(&ck(vol, frn));
        }
    }
}

impl Default for MetaCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Stat one path; Meta::ok=false on failure (deleted/unreadable).
pub fn stat(path: &str) -> Meta {
    unsafe {
        let mut d: WIN32_FILE_ATTRIBUTE_DATA = std::mem::zeroed();
        let ok = GetFileAttributesExW(
            wide(path).as_ptr(),
            GetFileExInfoStandard,
            &mut d as *mut _ as *mut _,
        );
        if ok == 0 {
            return Meta::default();
        }
        Meta {
            size: ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64,
            mtime_ft: ((d.ftLastWriteTime.dwHighDateTime as u64) << 32)
                | d.ftLastWriteTime.dwLowDateTime as u64,
            is_dir: d.dwFileAttributes & crate::mft::FILE_ATTRIBUTE_DIRECTORY != 0,
            ok: true,
        }
    }
}
