//! Engine: owns the store, builds the index (MFT when elevated, walker
//! otherwise), runs USN live monitoring, executes searches, saves the cache.

use crate::meta::MetaCache;
use crate::mft;
use crate::query::{self, Query};
use crate::store::{Store, VolState};
use crate::walk;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

pub const WM_APP_SEARCH_DONE: u32 = 0x8000 + 1; // lparam = &mut Vec<u32> boxed
pub const WM_APP_INDEX: u32 = 0x8000 + 2; // wparam = files so far
pub const WM_APP_MONITOR: u32 = 0x8000 + 3; // USN changed something
pub const WM_APP_META: u32 = 0x8000 + 4; // metadata batch fetched
pub const WM_APP_SORT_DONE: u32 = 0x8000 + 5;

pub struct Engine {
    pub store: Mutex<Store>,
    pub meta: MetaCache,
    pub elevated: bool,
    pub build_done: AtomicBool,
    pub dirty: AtomicBool,
    pub searches: AtomicU64,
    pub last_search_ms: AtomicU64,
    pub mode: Mutex<String>, // "MFT" | "walker" | "cache+MFT" ...
}

impl Engine {
    pub fn new(elevated: bool) -> Arc<Engine> {
        let vols = mft::enumerate_volumes();
        Arc::new(Engine {
            store: Mutex::new(Store::new(vols)),
            meta: MetaCache::new(),
            elevated,
            build_done: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            searches: AtomicU64::new(0),
            last_search_ms: AtomicU64::new(0),
            mode: Mutex::new(String::new()),
        })
    }

    /// Full rebuild strategy decision + spawn of builder threads.
    /// Posts WM_APP_INDEX(hwnd, files) progress; WM_APP_MONITOR nudges search.
    pub fn start_background(self: &Arc<Self>, hwnd: Option<isize>, use_cache: bool) {
        let eng = Arc::clone(self);
        std::thread::spawn(move || {
            eng.build(use_cache, hwnd);
            eng.build_done.store(true, Ordering::Release);
            if let Some(h) = hwnd {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        h as _,
                        WM_APP_INDEX,
                        usize::MAX,
                        0,
                    )
                };
            }
            eng.spawn_monitors(hwnd);
            eng.save_cache();
        });
    }

    fn build(self: &Arc<Self>, use_cache: bool, hwnd: Option<isize>) {
        let vols: Vec<mft::Volume> = {
            let s = self.store.lock().unwrap();
            s.vols.clone()
        };
        let loaded = if use_cache { Store::load(&vols) } else { None };
        let delta_ok = loaded.is_some();
        match loaded {
            Some(cached) => {
                let count = cached.entries.len();
                {
                    let mut s = self.store.lock().unwrap();
                    *s = cached;
                }
                if let Some(h) = hwnd {
                    post_index(h, count);
                }
            }
            None => {}
        }
        self.refresh_all_volumes(hwnd, delta_ok);
        let mode = if self.elevated {
            let has_ntfs = {
                let s = self.store.lock().unwrap();
                s.vols.iter().any(|v| v.ntfs)
            };
            if has_ntfs {
                "MFT"
            } else {
                "walker"
            }
        } else {
            "walker (run elevated for instant MFT index)"
        };
        *self.mode.lock().unwrap() = mode.to_string();
    }

    /// For every volume: MFT scan (elevated) or walker; optionally only delta.
    fn refresh_all_volumes(self: &Arc<Self>, hwnd: Option<isize>, delta_ok: bool) {
        let vols: Vec<mft::Volume> = self.store.lock().unwrap().vols.clone();
        let elevated = self.elevated;
        let mut handles = Vec::new();
        for v in vols {
            let eng = Arc::clone(self);
            let delta = delta_ok;
            handles.push(std::thread::spawn(move || {
                eng.refresh_one(&v, elevated, delta, hwnd);
            }));
        }
        for h in handles {
            let _ = h.join();
        }
    }

    fn refresh_one(
        self: &Arc<Self>,
        v: &mft::Volume,
        elevated: bool,
        delta: bool,
        hwnd: Option<isize>,
    ) {
        let Some(vi) = self.store.lock().unwrap().vol_index(v.letter) else {
            return;
        };
        if elevated && v.ntfs {
            // try USN delta from the cached position first
            if delta {
                if self.delta_from_journal(vi, v, hwnd) {
                    return;
                }
            }
            self.full_mft(vi, v, hwnd);
        } else if delta {
            // walker volumes keep their cached entries in delta mode (no
            // journal to follow); F5 / --reindex forces a rescan
        } else {
            self.full_walk(vi, v, hwnd);
        }
    }

    fn set_state(&self, vi: u8, jid: u64, next_usn: i64) {
        let mut s = self.store.lock().unwrap();
        if s.states.len() <= vi as usize {
            s.states.resize(vi as usize + 1, VolState::default());
        }
        s.states[vi as usize] = VolState {
            journal_id: jid,
            next_usn,
            from_cache: true,
        };
    }

    /// Catch up from the cached next_usn. True if the delta succeeded.
    fn delta_from_journal(self: &Arc<Self>, vi: u8, v: &mft::Volume, _hwnd: Option<isize>) -> bool {
        let (saved_id, saved_usn) = {
            let s = self.store.lock().unwrap();
            match s.states.get(vi as usize) {
                Some(st) if st.journal_id != 0 => (st.journal_id, st.next_usn),
                _ => {
                    eprintln!("everything-rs: {} delta: no cached journal state", v.letter);
                    return false;
                }
            }
        };
        let Ok(h) = mft::open_volume(&v.root) else {
            eprintln!("everything-rs: {} delta: volume open failed", v.letter);
            return false;
        };
        let Ok(Some(j)) = mft::query_journal(h) else {
            eprintln!("everything-rs: {} delta: journal query failed", v.letter);
            mft::close(h);
            return false;
        };
        if j.UsnJournalID != saved_id {
            eprintln!("everything-rs: {} delta: journal id changed", v.letter);
            mft::close(h);
            return false; // journal recreated -> full rescan
        }
        let mut from = saved_usn.max(j.LowestValidUsn);
        let mut applied = 0u32;
        loop {
            match mft::read_journal(h, &j, from, 64 * 1024, 0) {
                Ok((next, recs)) => {
                    if recs.is_empty() && next == from {
                        break;
                    }
                    {
                        let mut s = self.store.lock().unwrap();
                        for r in &recs {
                            s.apply_usn(vi, r);
                        }
                    }
                    applied += recs.len() as u32;
                    self.dirty.store(true, Ordering::Relaxed);
                    from = next;
                    if next >= j.NextUsn || recs.is_empty() {
                        break;
                    }
                }
                Err(e) => {
                    eprintln!("everything-rs: {} delta: read failed: {e}", v.letter);
                    mft::close(h);
                    return false;
                }
            }
        }
        self.set_state(vi, j.UsnJournalID, j.NextUsn);
        mft::close(h);
        eprintln!("everything-rs: {} delta ok: {applied} records", v.letter);
        if applied > 0 {
            if let Some(h2) = _hwnd {
                post_monitor(h2);
            }
        }
        true
    }

    fn full_mft(self: &Arc<Self>, vi: u8, v: &mft::Volume, hwnd: Option<isize>) {
        {
            let mut s = self.store.lock().unwrap();
            s.clear_volume(vi);
        }
        let eng = Arc::clone(self);
        let letter = v.letter;
        let res = mft::scan_volume_mft(
            &v.root,
            move |frn, parent, attrs, name| {
                let mut s = eng.store.lock().unwrap();
                s.upsert(vi, frn, parent, attrs, name);
            },
            move |files| {
                if let Some(h) = hwnd {
                    post_index(h, files as usize);
                }
            },
        );
        match res {
            Ok(j) => {
                self.set_state(vi, j.UsnJournalID, j.NextUsn);
                self.dirty.store(true, Ordering::Relaxed);
            }
            Err(e) => {
                // MFT denied -> walker fallback for this volume
                eprintln!("everything-rs: {letter}: MFT scan failed ({e}); falling back to directory walk");
                self.full_walk(vi, v, hwnd);
            }
        }
    }

    fn full_walk(self: &Arc<Self>, vi: u8, v: &mft::Volume, hwnd: Option<isize>) {
        {
            let mut s = self.store.lock().unwrap();
            s.clear_volume(vi);
        }
        let eng = Arc::clone(self);
        let _ = walk::walk_volume(
            &v.root,
            move |name, is_dir, full, size, mtime| {
                let frn;
                let parent;
                {
                    let mut s = eng.store.lock().unwrap();
                    parent = s.walker_parent_for(vi, full);
                    frn = 0x1_0000_0000 + s.entries.len() as u64;
                    let attrs = if is_dir {
                        mft::FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        0x20
                    };
                    let idx = s.upsert(vi, frn, parent, attrs, name);
                    if is_dir {
                        s.remember_walker_dir(full.to_lowercase(), frn);
                        let _ = idx;
                    }
                }
                eng.meta.fetch_direct(vi, frn, size, mtime, is_dir);
            },
            move |files| {
                if let Some(h) = hwnd {
                    post_index(h, files as usize);
                }
            },
        );
        self.dirty.store(true, Ordering::Relaxed);
    }

    fn spawn_monitors(self: &Arc<Self>, hwnd: Option<isize>) {
        if !self.elevated {
            return;
        }
        let vols: Vec<mft::Volume> = self.store.lock().unwrap().vols.clone();
        for v in vols.into_iter().filter(|v| v.ntfs) {
            let eng = Arc::clone(self);
            std::thread::spawn(move || eng.monitor_volume(&v, hwnd));
        }
    }

    fn monitor_volume(self: &Arc<Self>, v: &mft::Volume, hwnd: Option<isize>) {
        let Some(vi) = self.store.lock().unwrap().vol_index(v.letter) else {
            return;
        };
        let h = match mft::open_volume(&v.root) {
            Ok(h) => h,
            Err(_) => return,
        };
        loop {
            let (jid, from) = {
                let s = self.store.lock().unwrap();
                match s.states.get(vi as usize) {
                    Some(st) if st.journal_id != 0 => (st.journal_id, st.next_usn),
                    _ => break,
                }
            };
            let j = mft::UsnJournalData {
                UsnJournalID: jid,
                NextUsn: from,
                ..Default::default()
            };
            // bytes_to_wait = 1: the kernel blocks this call until new journal
            // data exists — the monitor wakes INSTANTLY on file system changes.
            match mft::read_journal(h, &j, from, 64 * 1024, 1) {
                Ok((next, recs)) => {
                    if !recs.is_empty() {
                        {
                            let mut s = self.store.lock().unwrap();
                            for r in &recs {
                                s.apply_usn(vi, r);
                                self.meta.invalidate(vi, r.frn);
                            }
                        }
                        self.set_state(vi, jid, next);
                        self.dirty.store(true, Ordering::Relaxed);
                        if let Some(hw) = hwnd {
                            post_monitor(hw);
                        }
                    } else {
                        self.set_state(vi, jid, next);
                    }
                }
                Err(_) => {
                    // journal rolled/recreated -> rescan this volume once
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    self.full_mft(vi, v, hwnd);
                    if let Some(hw) = hwnd {
                        post_monitor(hw);
                    }
                }
            }
        }
        mft::close(h);
    }

    /// Synchronous build for CLI mode (parallel across volumes).
    pub fn build_blocking(self: &Arc<Self>, use_cache: bool) {
        let vols: Vec<mft::Volume> = self.store.lock().unwrap().vols.clone();
        let mut delta_ok = false;
        if use_cache {
            if let Some(cached) = Store::load(&vols) {
                {
                    let mut s = self.store.lock().unwrap();
                    *s = cached;
                }
                delta_ok = true;
            }
        }
        self.refresh_all_volumes(None, delta_ok);
        *self.mode.lock().unwrap() = if self.elevated {
            "MFT"
        } else {
            "walker (run elevated for instant MFT index)"
        }
        .to_string();
        self.build_done.store(true, Ordering::Release);
    }

    pub fn save_cache(&self) {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let s = self.store.lock().unwrap();
        match s.save() {
            Ok(_) => {}
            Err(e) => eprintln!("everything-rs: cache save failed: {e}"),
        }
    }

    /// Run a query, sort hits (rank, name) and return entry indices.
    pub fn search(self: &Arc<Self>, q: &Query) -> Vec<u32> {
        let t0 = std::time::Instant::now();
        let hits = {
            let s = self.store.lock().unwrap();
            query::search(&s, q)
        };
        let mut out = match hits {
            Some(mut hs) => {
                let s = self.store.lock().unwrap();
                hs.sort_by(|a, b| {
                    a.rank.cmp(&b.rank).then_with(|| {
                        s.entries[a.idx as usize]
                            .lc
                            .cmp(&s.entries[b.idx as usize].lc)
                    })
                });
                hs.into_iter().map(|h| h.idx).collect::<Vec<u32>>()
            }
            None => Vec::new(),
        };
        self.searches.fetch_add(1, Ordering::Relaxed);
        self.last_search_ms
            .store(t0.elapsed().as_millis() as u64, Ordering::Relaxed);
        out.shrink_to_fit();
        out
    }

    /// Re-sort current results by a metadata column (fetching metadata as needed).
    pub fn sort_by_meta(self: &Arc<Self>, idxs: &[u32], by_date: bool) -> Vec<u32> {
        let mut with: Vec<(u32, u64)> = Vec::with_capacity(idxs.len());
        {
            let s = self.store.lock().unwrap();
            for &i in idxs {
                let e = &s.entries[i as usize];
                let path = s.path_of_nocache(i);
                let m = self.meta.fetch(e.vol, e.frn, &path);
                let key = if by_date { m.mtime_ft } else { m.size };
                with.push((i, key));
            }
        }
        with.sort_by(|a, b| b.1.cmp(&a.1));
        with.into_iter().map(|x| x.0).collect()
    }
}

fn post_index(h: isize, files: usize) {
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h as _, WM_APP_INDEX, files, 0)
    };
}

fn post_monitor(h: isize) {
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h as _, WM_APP_MONITOR, 0, 0)
    };
}

/// Is a GUI instance already serving the named pipe?
pub fn server_running() -> bool {
    unsafe { WaitNamedPipeW(crate::util::wide(r"\\.\pipe\everything-rs").as_ptr(), 50) != 0 }
}

/// Open the pipe as a client (HANDLE for ipc::client_talk).
pub fn pipe_connect() -> Result<HANDLE, String> {
    let h = unsafe {
        CreateFileW(
            crate::util::wide(r"\\.\pipe\everything-rs").as_ptr(),
            0x80000000 | 0x40000000, // GENERIC_READ | GENERIC_WRITE
            0,
            std::ptr::null(),
            3, // OPEN_EXISTING
            0,
            std::ptr::null_mut(),
        )
    };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err("pipe not available".into());
    }
    Ok(h)
}

pub fn pipe_close(h: HANDLE) {
    unsafe { CloseHandle(h) };
}
