//! The in-memory filename index + path resolution + USN delta application +
//! binary cache persistence (Everything's "database", one flat struct).

use crate::mft::{self, Volume};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

/// One indexed filename.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: Box<str>, // display-case filename
    pub lc: Box<str>,   // lowercase of name (search key)
    pub frn: u64,       // file reference number (masked, volume-unique)
    pub parent: u64,    // parent directory FRN (volume-unique)
    pub vol: u8,        // index into Store.vols
    pub attrs: u32,     // FILE_ATTRIBUTE_*
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attrs & mft::FILE_ATTRIBUTE_DIRECTORY != 0
    }
}

/// Per-volume state for live monitoring + cache validation.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // from_cache kept for cache-format documentation
pub struct VolState {
    pub journal_id: u64,
    pub next_usn: i64,
    pub from_cache: bool,
}

pub struct Store {
    pub vols: Vec<Volume>,
    pub entries: Vec<Entry>,
    /// (vol<<48 | frn) -> index of ONE entry with that FRN (path resolution).
    pub by_frn: HashMap<u64, u32>,
    /// (frn-key, lowercase name) -> entry index. Exact identity: one entry per
    /// distinct name, so NTFS hard links and 8.3 aliases all stay searchable
    /// (exactly what the original Everything indexes).
    pub by_name: HashMap<(u64, Box<str>), u32>,
    pub states: Vec<VolState>, // parallel to vols
    path_cache: HashMap<u32, Box<str>>,
    /// walker-mode only: lowercase dir path -> fake FRN
    walker_dirs: HashMap<String, u64>,
}

const FRN_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

fn key(vol: u8, frn: u64) -> u64 {
    ((vol as u64) << 48) | (frn & FRN_MASK)
}

impl Store {
    pub fn new(vols: Vec<Volume>) -> Store {
        Store {
            vols,
            entries: Vec::new(),
            by_frn: HashMap::new(),
            by_name: HashMap::new(),
            states: Vec::new(),
            path_cache: HashMap::new(),
            walker_dirs: HashMap::new(),
        }
    }

    /// Walker-mode helpers: map a full child path to its parent dir's fake FRN.
    pub fn walker_parent_for(&mut self, vi: u8, full: &str) -> u64 {
        let lower = full.to_lowercase();
        let parent_path = match lower.rfind('\\') {
            Some(p) if p > 3 => lower[..p].to_string(),
            _ => format!("{}:", self.vol_letter(vi)).to_lowercase(),
        };
        if let Some(&f) = self.walker_dirs.get(&parent_path) {
            return f;
        }
        5 // volume root
    }

    pub fn remember_walker_dir(&mut self, lc_path: String, frn: u64) {
        if self.walker_dirs.len() > 2_000_000 {
            self.walker_dirs.clear();
        }
        self.walker_dirs.insert(lc_path, frn);
    }

    pub fn vol_index(&self, letter: char) -> Option<u8> {
        self.vols
            .iter()
            .position(|v| v.letter.eq_ignore_ascii_case(&letter))
            .map(|i| i as u8)
    }

    pub fn vol_letter(&self, vol: u8) -> char {
        self.vols.get(vol as usize).map(|v| v.letter).unwrap_or('?')
    }

    /// Drop every entry of one volume (before rescanning it).
    pub fn clear_volume(&mut self, vol: u8) {
        self.entries.retain(|e| e.vol != vol);
        self.rebuild_maps();
        if self.states.len() <= vol as usize {
            self.states.resize(vol as usize + 1, VolState::default());
        }
        self.states[vol as usize] = VolState::default();
        self.path_cache.clear();
        self.walker_dirs.clear();
    }

    /// Insert/replace one name record (from MFT scan or USN create/rename-new).
    /// Identity is (volume, FRN, lowercase name), so NTFS hard links and 8.3
    /// short-name aliases each stay searchable — exactly like the original
    /// Everything, which indexes every $FILE_NAME record.
    pub fn upsert(&mut self, vol: u8, frn: u64, parent: u64, attrs: u32, name: &str) -> u32 {
        let k = key(vol, frn);
        let lc = name.to_lowercase();
        let nk: (u64, Box<str>) = (k, lc.clone().into());
        if let Some(&idx) = self.by_name.get(&nk) {
            let e = &mut self.entries[idx as usize];
            if e.name.as_ref() != name {
                e.name = name.into();
                self.path_cache.clear();
            }
            e.parent = parent;
            e.attrs = attrs;
            return idx;
        }
        let idx = self.entries.len() as u32;
        self.entries.push(Entry {
            name: name.into(),
            lc: lc.into(),
            frn: frn & FRN_MASK,
            parent,
            vol,
            attrs,
        });
        self.by_name.insert(nk, idx);
        self.by_frn.entry(k).or_insert(idx);
        idx
    }

    /// Rebuild both indexes from `entries` (after load or volume clear).
    pub fn rebuild_maps(&mut self) {
        self.by_frn.clear();
        self.by_name.clear();
        self.by_frn.reserve(self.entries.len());
        self.by_name.reserve(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            let k = key(e.vol, e.frn);
            self.by_frn.entry(k).or_insert(i as u32);
            self.by_name.insert((k, e.lc.clone()), i as u32);
        }
    }

    /// Remove one entry by (vol, frn, lowercase name). Swap-removes and fixes
    /// both maps. Returns true if an entry was removed.
    pub fn remove(&mut self, vol: u8, frn: u64, lc_name: &str) -> bool {
        let k = key(vol, frn);
        let nk: (u64, Box<str>) = (k, lc_name.to_string().into_boxed_str());
        let Some(idx) = self.by_name.remove(&nk) else {
            return false;
        };
        if self.by_frn.get(&k) == Some(&idx) {
            self.by_frn.remove(&k);
        }
        let last = self.entries.len() - 1;
        let idx = idx as usize;
        if idx != last {
            let moved = self.entries[last].clone();
            let mk = key(moved.vol, moved.frn);
            let mname = moved.lc.clone();
            self.by_frn.insert(mk, idx as u32);
            self.by_name.insert((mk, mname), idx as u32);
            self.entries[idx] = moved;
        }
        self.entries.pop();
        self.path_cache.clear();
        true
    }

    /// Apply a live USN record.
    pub fn apply_usn(&mut self, vol: u8, r: &mft::UsnRecord) {
        let died = r.reason & (mft::USN_REASON_FILE_DELETE | mft::USN_REASON_RENAME_OLD_NAME) != 0;
        let born = r.reason & (mft::USN_REASON_FILE_CREATE | mft::USN_REASON_RENAME_NEW_NAME) != 0;
        if died {
            self.remove(vol, r.frn, &r.name.to_lowercase());
        }
        if born && !r.name.is_empty() && r.name != "." && r.name != ".." {
            self.upsert(vol, r.frn, r.parent_frn, r.attributes, &r.name);
        }
    }

    /// Resolve the full path of an entry by walking parent links (cached).
    pub fn path_of(&mut self, idx: u32) -> String {
        if let Some(p) = self.path_cache.get(&idx) {
            return p.to_string();
        }
        let p = self.path_of_nocache(idx);
        let b: Box<str> = p.as_str().into();
        if self.path_cache.len() > 400_000 {
            self.path_cache.clear();
        }
        self.path_cache.insert(idx, b);
        p
    }

    /// Full path without touching the cache (for filters over many rows).
    pub fn path_of_nocache(&self, idx: u32) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut cur = idx as usize;
        if cur >= self.entries.len() {
            return String::new();
        }
        let vol_letter = self.vol_letter(self.entries[cur].vol);
        let mut guard = 0;
        loop {
            let e = &self.entries[cur];
            parts.push(&e.name);
            guard += 1;
            if guard > 128 || e.parent == 5 || e.parent == e.frn {
                break; // volume root or cycle guard
            }
            match self.by_frn.get(&key(e.vol, e.parent)) {
                Some(&p) => cur = p as usize,
                None => break, // orphan — show partial path
            }
        }
        let mut path = String::with_capacity(64);
        path.push(vol_letter);
        path.push_str(":\\");
        for p in parts.iter().rev() {
            path.push_str(p);
            path.push('\\');
        }
        path.pop();
        path
    }

    // ---- persistence (Everything's "database file", but transparent) ----

    fn cache_dir() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
        PathBuf::from(base).join("everything-rs")
    }

    pub fn save(&self) -> std::io::Result<PathBuf> {
        let dir = Self::cache_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("index.bin");
        let mut buf: Vec<u8> = Vec::with_capacity(self.entries.len() * 64 + 4096);
        buf.extend_from_slice(b"EVRS");
        buf.extend_from_slice(&2u32.to_le_bytes()); // format version
        buf.extend_from_slice(&(self.vols.len() as u32).to_le_bytes());
        for (i, v) in self.vols.iter().enumerate() {
            let st = self.states.get(i);
            buf.push(v.letter as u8);
            buf.push(v.ntfs as u8);
            buf.extend_from_slice(&st.map(|s| s.journal_id).unwrap_or(0).to_le_bytes());
            buf.extend_from_slice(&(st.map(|s| s.next_usn).unwrap_or(0) as u64).to_le_bytes());
        }
        buf.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            buf.extend_from_slice(&e.frn.to_le_bytes());
            buf.extend_from_slice(&e.parent.to_le_bytes());
            buf.extend_from_slice(&e.attrs.to_le_bytes());
            buf.push(e.vol);
            let n = e.name.as_bytes();
            let l = e.lc.as_bytes();
            buf.extend_from_slice(&(n.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(l.len() as u32).to_le_bytes());
            buf.extend_from_slice(n);
            buf.extend_from_slice(l);
        }
        let mut f = std::fs::File::create(&path)?;
        f.write_all(&buf)?;
        f.flush()?;
        Ok(path)
    }

    /// Load the cache for the given current volumes (format v2: lowercase
    /// search keys stored alongside names, so loading is allocation-light).
    /// Entries for volumes that no longer exist are dropped; NTFS volumes are
    /// USN-validated by callers.
    pub fn load(vols: &[Volume]) -> Option<Store> {
        let t0 = std::time::Instant::now();
        let path = Self::cache_dir().join("index.bin");
        let buf = std::fs::read(path).ok()?;
        if buf.len() < 12 || &buf[0..4] != b"EVRS" {
            return None;
        }
        let rd_u32 = |o: usize| -> u32 { u32::from_le_bytes(buf[o..o + 4].try_into().unwrap()) };
        let rd_u64 = |o: usize| -> u64 { u64::from_le_bytes(buf[o..o + 8].try_into().unwrap()) };
        if rd_u32(4) != 2 {
            return None;
        }
        let nvols = rd_u32(8) as usize;
        let mut off = 12;
        if buf.len() < 12 + nvols * 18 + 4 {
            return None;
        }
        let mut stored: Vec<(char, bool, u64, i64)> = Vec::new();
        for _ in 0..nvols {
            let letter = buf[off] as char;
            let ntfs = buf[off + 1] != 0;
            let jid = rd_u64(off + 2);
            let nusn = rd_u64(off + 10) as i64;
            stored.push((letter, ntfs, jid, nusn));
            off += 18;
        }
        let count = rd_u32(off) as usize;
        off += 4;
        // old volume index -> current volume index (by letter)
        let mut old2new: Vec<u8> = vec![u8::MAX; nvols];
        let mut store = Store::new(vols.to_vec());
        store.states.resize(vols.len(), VolState::default());
        for (oi, (letter, ntfs, jid, nusn)) in stored.iter().enumerate() {
            if let Some(vi) = store.vol_index(*letter) {
                old2new[oi] = vi;
                store.states[vi as usize] = VolState {
                    journal_id: *jid,
                    next_usn: *nusn,
                    from_cache: *ntfs,
                };
            }
        }
        store.entries.reserve_exact(count);
        for _ in 0..count {
            if off + 29 > buf.len() {
                return None;
            }
            let frn = rd_u64(off);
            let parent = rd_u64(off + 8);
            let attrs = rd_u32(off + 16);
            let old_vol = buf[off + 20] as usize;
            let nlen = rd_u32(off + 21) as usize;
            let llen = rd_u32(off + 25) as usize;
            off += 29;
            if off + nlen + llen > buf.len() {
                return None;
            }
            let name = std::str::from_utf8(&buf[off..off + nlen]).ok()?;
            off += nlen;
            let lc = std::str::from_utf8(&buf[off..off + llen]).ok()?;
            off += llen;
            let Some(&vol) = old2new.get(old_vol) else {
                continue;
            };
            if vol == u8::MAX {
                continue;
            }
            store.entries.push(Entry {
                name: name.into(),
                lc: lc.into(),
                frn,
                parent,
                vol,
                attrs,
            });
        }
        store.rebuild_maps();
        eprintln!(
            "everything-rs: cache loaded: {} files in {:.2}s",
            store.entries.len(),
            t0.elapsed().as_secs_f64()
        );
        Some(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vol(letter: char, ntfs: bool) -> Volume {
        Volume {
            letter,
            root: format!("{letter}:\\"),
            fs: if ntfs { "NTFS".into() } else { "FAT32".into() },
            label: String::new(),
            ntfs,
            drive_type: 3,
        }
    }

    #[test]
    fn upsert_remove_path() {
        let mut s = Store::new(vec![vol('C', true)]);
        s.upsert(0, 100, 5, mft::FILE_ATTRIBUTE_DIRECTORY, "Users");
        let f = s.upsert(0, 101, 100, 0x20, "readme.md");
        assert_eq!(s.path_of_nocache(f), "C:\\Users\\readme.md");
        assert_eq!(s.path_of(f), "C:\\Users\\readme.md");
        assert!(s.remove(0, 101, "readme.md"));
        assert!(!s.remove(0, 999, "nope"));
        assert_eq!(s.entries.len(), 1);
    }

    #[test]
    fn clear_volume_keeps_others() {
        let mut s = Store::new(vec![vol('C', true), vol('D', true)]);
        s.upsert(0, 10, 5, 0x20, "a.txt");
        s.upsert(1, 20, 5, 0x20, "b.txt");
        s.clear_volume(0);
        assert_eq!(s.entries.len(), 1);
        assert_eq!(&*s.entries[0].name, "b.txt");
        assert!(s.by_frn.contains_key(&key(1, 20)));
        assert!(s.by_name.contains_key(&(key(1, 20), "b.txt".into())));
    }

    #[test]
    fn usn_lifecycle() {
        let mut s = Store::new(vec![vol('C', true)]);
        let r = mft::UsnRecord {
            frn: 77,
            parent_frn: 5,
            usn: 1,
            timestamp_ft: 0,
            reason: mft::USN_REASON_FILE_CREATE,
            attributes: 0x20,
            name: "new.txt".into(),
        };
        s.apply_usn(0, &r);
        assert_eq!(s.entries.len(), 1);
        let d = mft::UsnRecord {
            reason: mft::USN_REASON_FILE_DELETE,
            ..r
        };
        s.apply_usn(0, &d);
        assert_eq!(s.entries.len(), 0);
    }

    #[test]
    fn cache_roundtrip() {
        let vols = vec![vol('C', true), vol('D', true)];
        let mut s = Store::new(vols.clone());
        s.upsert(0, 10, 5, 0x20, "alpha.txt");
        s.upsert(1, 20, 5, 0x20, "beta.bin");
        s.states = vec![
            VolState {
                journal_id: 7,
                next_usn: 99,
                from_cache: true,
            },
            VolState {
                journal_id: 8,
                next_usn: 100,
                from_cache: true,
            },
        ];
        let p = s.save().expect("save");
        let mut l = Store::load(&vols).expect("load");
        assert_eq!(l.entries.len(), 2);
        assert_eq!(l.states[0].journal_id, 7);
        assert_eq!(l.states[1].next_usn, 100);
        assert!(l
            .entries
            .iter()
            .any(|e| *e.name == *"beta.bin" && e.vol == 1));
        let f = l.by_frn[&key(0, 10)];
        assert_eq!(l.path_of(f), "C:\\alpha.txt");
        let _ = std::fs::remove_file(p);
    }
}
