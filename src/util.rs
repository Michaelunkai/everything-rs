//! Wide-string helpers + small shared utilities.

#![allow(non_snake_case)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

/// Encode a Rust string as a NUL-terminated UTF-16 vector (for PCWSTR params).
pub fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

/// Decode a NUL-terminated UTF-16 buffer into a Rust String (lossy).
pub fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Decode a UTF-16 buffer that holds a NUL-terminated string in a fixed-width
/// field (e.g. `WIN32_FIND_DATAW.cFileName`): stops at the first NUL and
/// ignores stale bytes beyond it.
pub fn from_wide_slice(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Zero a POD-style struct (windows-sys structs are plain data).
pub fn z<T>() -> T {
    unsafe { std::mem::zeroed() }
}

/// Format a FILETIME (u64, 100ns since 1601) as a local civil "YYYY-MM-DD HH:MM".
pub fn fmt_filetime(ft: u64) -> String {
    if ft == 0 {
        return String::new();
    }
    // FILETIME -> Unix seconds
    let unix = (ft as i64 - 116_444_736_000_000_000) / 10_000_000;
    let secs = unix;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let (hh, mm) = (rem / 3600, (rem % 3600) / 60);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// Howard Hinnant's days->civil algorithm.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Inverse: civil -> days since 1970.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64; // [0, 399]
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Local-time FILETIME for "start of today" comparisons in dm: filters.
pub fn local_today_filetime() -> u64 {
    // GetLocalTime -> SYSTEMTIME of today at 00:00 -> SystemTimeToFileTime
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::System::Time::SystemTimeToFileTime;
    let mut st: SYSTEMTIME = z();
    unsafe { GetLocalTime(&mut st) };
    st.wHour = 0;
    st.wMinute = 0;
    st.wSecond = 0;
    st.wMilliseconds = 0;
    let mut ft: u64 = 0;
    unsafe { SystemTimeToFileTime(&st, &mut ft as *mut u64 as *mut _) };
    ft
}

/// Human size: 1.2 GB / 345 MB / 12 KB / 812 B.
pub fn fmt_size(v: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;
    if v >= TB {
        format!("{:.2} TB", v as f64 / TB as f64)
    } else if v >= GB {
        format!("{:.2} GB", v as f64 / GB as f64)
    } else if v >= MB {
        format!("{:.1} MB", v as f64 / MB as f64)
    } else if v >= KB {
        format!("{:.1} KB", v as f64 / KB as f64)
    } else {
        format!("{v} B")
    }
}

/// Case-insensitive substring search over UTF-8, Unicode-aware, no allocation.
/// Returns the byte index of the first match, or None.
pub fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    // Fast ASCII reject: compare ASCII-lowercase first bytes when both ASCII at position.
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.iter().all(|c| c.is_ascii()) && h.iter().all(|c| c.is_ascii()) {
        let nl: Vec<u8> = n.iter().map(|c| c.to_ascii_lowercase()).collect();
        let first = nl[0];
        let mut i = 0;
        while i + nl.len() <= h.len() {
            if h[i].to_ascii_lowercase() == first {
                let mut ok = true;
                for j in 0..nl.len() {
                    if h[i + j].to_ascii_lowercase() != nl[j] {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return Some(i);
                }
            }
            i += 1;
        }
        return None;
    }
    // Unicode path: slide by chars, compare lowercased chars.
    'outer: for (i, hc) in hay.char_indices() {
        if hc.to_lowercase().next() != needle.chars().next().unwrap().to_lowercase().next() {
            continue;
        }
        let mut hi = hay[i..].chars();
        let mut ni = needle.chars();
        loop {
            match (hi.next(), ni.next()) {
                (Some(a), Some(b)) => {
                    let mut al = a.to_lowercase();
                    let mut bl = b.to_lowercase();
                    if al.next() != bl.next() || al.next() != bl.next() {
                        continue 'outer;
                    }
                }
                (None, Some(_)) => continue 'outer,
                (Some(_), None) | (None, None) => return Some(i),
            }
        }
    }
    None
}

/// True if `needle` matches at a word boundary in `hay` (case-insensitive
/// whole word). Word chars are alphanumerics and `_`; `-`/`.`/space are
/// separators, which matches how filenames read ("my-report" → "my","report").
pub fn contains_word_ci(hay: &str, needle: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut search_from = 0;
    while let Some(rel) = find_ci(&hay[search_from..], needle) {
        let at = search_from + rel;
        let before_ok = at == 0 || !hay[..at].chars().next_back().map(is_word).unwrap_or(false);
        let end = at + needle.len();
        let after_ok = end >= hay.len() || !hay[end..].chars().next().map(is_word).unwrap_or(false);
        if before_ok && after_ok {
            return true;
        }
        // advance past this match start
        let step = hay[at..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        search_from = at + step;
        if search_from >= hay.len() {
            return false;
        }
    }
    false
}

/// Wildcard match (`*`, `?`), case-insensitive. Iterative two-pointer backtracking.
pub fn wildcard_ci(hay: &str, pat: &str) -> bool {
    let h: Vec<char> = hay.to_lowercase().chars().collect();
    let p: Vec<char> = pat.to_lowercase().chars().collect();
    let (mut hi, mut pi, mut star, mut mark) = (0usize, 0usize, usize::MAX, 0usize);
    while hi < h.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == h[hi]) {
            hi += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = hi;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            hi = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_ci_ascii() {
        assert_eq!(find_ci("Hello World", "world"), Some(6));
        assert_eq!(find_ci("Hello World", "xyz"), None);
        assert_eq!(find_ci("", ""), Some(0));
    }

    #[test]
    fn find_ci_unicode() {
        assert!(find_ci("Ünïcode-Datei.txt", "ünïcode").is_some());
        assert!(find_ci("КАФЕ", "кафе").is_some());
        assert!(find_ci("CAFÉ", "café").is_some());
    }

    #[test]
    fn word_match() {
        assert!(contains_word_ci("my-report-v2.pdf", "report"));
        assert!(!contains_word_ci("my-report-v2.pdf", "port"));
        assert!(contains_word_ci("readme", "readme"));
    }

    #[test]
    fn wildcards() {
        assert!(wildcard_ci("Report.PDF", "*.pdf"));
        assert!(wildcard_ci("bootmgr", "boot*"));
        assert!(wildcard_ci("a.b.c", "?.?.?"));
        assert!(!wildcard_ci("abc", "*.pdf"));
        assert!(wildcard_ci("x", "*"));
    }

    #[test]
    fn sizes() {
        assert_eq!(fmt_size(0), "0 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn dates_roundtrip() {
        let d = civil_from_days(19_000);
        assert_eq!(days_from_civil(d.0, d.1, d.2), 19_000);
    }
}
