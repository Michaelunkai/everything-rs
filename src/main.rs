//! everything-rs — instant file search for Windows.
//!
//! Reverse-engineered from voidtools Everything 1.4.1.1032 (imports of
//! everything.exe + es.exe via REA, see docs/rea-evidence/) and rebuilt as a
//! single dependency-free Rust binary: MFT scan + USN live monitoring +
//! Win32 GUI + named-pipe CLI + cache — no service, no installer.

#![allow(non_snake_case, non_upper_case_globals)]

mod engine;
mod gui;
mod ipc;
mod meta;
mod mft;
mod query;
mod store;
mod util;
mod walk;

use std::sync::Arc;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = r#"everything-rs — instant file search (every file on every drive, instantly)

USAGE:
  everything-rs                      launch the GUI (default)
  everything-rs <QUERY>              launch the GUI with the search pre-filled
  everything-rs -q <QUERY> [flags]   console search (like es.exe)

SEARCH SYNTAX:
  invoice 2024            all terms must match (case-insensitive substring)
  *.pdf                   wildcards: * and ?
  !temp                   negation: exclude matches
  ext:txt;log             extension filter
  path:windows\system32   path substring filter
  size:>10mb  size:<1kb   size filter (kb/mb/gb/tb)
  dm:today|yesterday|thisweek|lastweek|thismonth|thisyear|2026-01-02
  file: / folder:         kind filter
  case:Foo                case-sensitive term
  w:foo                   whole-word term
  regex:^boot.*sys$       regex (linear-time engine, no hangs)

FLAGS:
  -q, --query <QUERY>     console search instead of GUI
  -n, --limit <N>         max results to print (default 50, GUI pipe: 100)
  -a, --all               print every match (no limit)
  -s, --stats             print index/volume statistics and exit
      --json              machine-readable JSON results (with -q)
      --reindex           GUI: ignore the on-disk cache, full rescan
      --no-tray           GUI: close button exits instead of hiding to tray
  -h, --help              this help
  -V, --version           version

NOTES:
  Elevated: indexes NTFS volumes via the Master File Table (instant) and
  follows the USN journal live. Not elevated: falls back to a directory
  walker (slower, still live). Console queries attach to a running GUI via
  \\.\pipe\everything-rs when present, else build/load their own index.

EXIT CODES: 0 = ok, 1 = usage error, 2 = no matches found."#;

fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut elev: u32 = 0;
        let mut ret: u32 = 0;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            &mut elev as *mut u32 as *mut _,
            4,
            &mut ret,
        );
        CloseHandle(tok);
        ok != 0 && elev != 0
    }
}

fn args() -> Vec<String> {
    std::env::args().skip(1).collect()
}

fn main() {
    let a = args();
    let mut query: Option<String> = None;
    let mut cli_mode = false; // -q selects console mode; bare query = GUI prefill
    let mut limit: usize = 50;
    let mut all = false;
    let mut stats = false;
    let mut json = false;
    let mut use_cache = true;
    let mut tray = true;

    let mut i = 0;
    while i < a.len() {
        match a[i].as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("everything-rs {VERSION}");
                std::process::exit(0);
            }
            "-q" | "--query" => {
                i += 1;
                query = a.get(i).cloned();
                cli_mode = true;
                if query.is_none() {
                    eprintln!("everything-rs: -q needs a query argument");
                    std::process::exit(1);
                }
            }
            "-n" | "--limit" => {
                i += 1;
                limit = a.get(i).and_then(|s| s.parse().ok()).unwrap_or(50);
            }
            "-a" | "--all" => all = true,
            "-s" | "--stats" => stats = true,
            "--json" => json = true,
            "--reindex" => use_cache = false,
            "--no-tray" => tray = false,
            other => {
                if other.starts_with('-') && other.len() > 1 {
                    // allow a bare query like: everything-rs *.pdf
                    if query.is_none() && !other.starts_with("--") {
                        query = Some(a[i].clone());
                    } else {
                        eprintln!("everything-rs: unknown flag {other} (see --help)");
                        std::process::exit(1);
                    }
                } else if query.is_none() {
                    query = Some(a[i].clone());
                }
            }
        }
        i += 1;
    }

    let elevated = is_elevated();

    if stats {
        cmd_stats(elevated);
        return;
    }

    match query {
        Some(q) if cli_mode => cmd_search(&q, limit, all, json, elevated, use_cache),
        initial => {
            // bare query (no -q): launch the GUI with the search pre-filled
            let engine = engine::Engine::new(elevated);
            let code = gui::run(engine, use_cache, tray, initial.as_deref().unwrap_or(""));
            std::process::exit(code);
        }
    }
}

fn cmd_stats(elevated: bool) {
    let vols = mft::enumerate_volumes();
    println!("everything-rs {VERSION} — index statistics");
    println!(
        "elevated: {}",
        if elevated {
            "yes (MFT scan available)"
        } else {
            "no (walker fallback)"
        }
    );
    println!();
    println!(
        "{:<4} {:<8} {:<10} {:<8} {}",
        "DRIVE", "FS", "LABEL", "TYPE", "LIVE-INDEX"
    );
    for v in &vols {
        let t = match v.drive_type {
            3 => "fixed",
            2 => "removable",
            _ => "?",
        };
        let live = if v.ntfs && elevated {
            "USN journal"
        } else if v.ntfs {
            "walker (needs elevation)"
        } else {
            "walker (non-NTFS)"
        };
        println!(
            "{:<4} {:<8} {:<10} {:<8} {}",
            format!("{}:", v.letter),
            v.fs,
            v.label,
            t,
            live
        );
    }
    if let Ok(size) = std::fs::metadata(cache_path()) {
        println!();
        println!("cache: {} ({} bytes)", cache_path(), size.len());
    } else {
        println!();
        println!("cache: none yet (created after the first index build)");
    }
}

fn cache_path() -> String {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
    format!("{base}\\everything-rs\\index.bin")
}

fn cmd_search(q: &str, limit: usize, all: bool, json: bool, elevated: bool, use_cache: bool) {
    // 1) fast path: a running GUI serves the pipe
    if engine::server_running() {
        match ipc::ask(q, if all { 1_000_000 } else { limit }) {
            Ok(resp) => {
                print_response(&resp, json, !all, limit);
                std::process::exit(0);
            }
            Err(_) => {}
        }
    }
    // 2) standalone: load cache / build index synchronously
    let engine = engine::Engine::new(elevated);
    engine.build_blocking(use_cache);
    let parsed = query::parse_query(q);
    let idxs = engine.search(&parsed);
    let n = idxs.len();
    let lines = render_local(&engine, &idxs, if all { usize::MAX } else { limit });
    if json {
        print_json(q, n, &lines);
    } else {
        for l in &lines {
            println!("{l}");
        }
        eprintln!(
            "{n} result(s) for '{q}' · {} · cache {}",
            engine.mode.lock().unwrap(),
            if use_cache { "on" } else { "ignored" }
        );
    }
    engine.save_cache();
    std::process::exit(if n == 0 { 2 } else { 0 });
}

fn print_response(resp: &str, json: bool, limited: bool, limit: usize) {
    let mut lines = resp.lines();
    let total: usize = lines.next().unwrap_or("0").trim().parse().unwrap_or(0);
    let mut rows: Vec<(String, u64, u64)> = Vec::new();
    for l in lines {
        let mut it = l.split('\t');
        if let (Some(p), Some(s), Some(m)) = (it.next(), it.next(), it.next()) {
            rows.push((
                p.to_string(),
                s.parse().unwrap_or(0),
                m.parse().unwrap_or(0),
            ));
        }
    }
    if json {
        print_json_rows(total, &rows);
    } else {
        for (p, s, m) in &rows {
            println!("{p}\t{}\t{}", util::fmt_size(*s), util::fmt_filetime(*m));
        }
        eprintln!(
            "{total} result(s) · from running everything-rs GUI{}",
            if limited && total > limit { "" } else { "" }
        );
    }
    std::process::exit(if total == 0 { 2 } else { 0 });
}

fn render_local(engine: &Arc<engine::Engine>, idxs: &[u32], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut s = engine.store.lock().unwrap();
    for &i in idxs.iter().take(limit) {
        if (i as usize) >= s.entries.len() {
            continue;
        }
        let path = s.path_of(i);
        let e = &s.entries[i as usize];
        let m = engine.meta.fetch(e.vol, e.frn, &path);
        out.push(format!(
            "{}\t{}\t{}",
            path,
            if e.is_dir() {
                "<DIR>".into()
            } else {
                util::fmt_size(m.size)
            },
            util::fmt_filetime(m.mtime_ft)
        ));
    }
    out
}

fn print_json(q: &str, total: usize, lines: &[String]) {
    print_json_rows(total, &parse_lines(lines));
    let _ = q;
}

fn parse_lines(lines: &[String]) -> Vec<(String, u64, u64)> {
    lines
        .iter()
        .filter_map(|l| {
            let mut it = l.split('\t');
            match (it.next(), it.next(), it.next()) {
                (Some(p), Some(s), Some(m)) => Some((
                    p.to_string(),
                    s.parse().unwrap_or(0),
                    m.parse::<u64>().ok().filter(|&x| x > 0).unwrap_or(0),
                )),
                _ => None,
            }
        })
        .collect()
}

fn print_json_rows(total: usize, rows: &[(String, u64, u64)]) {
    println!("{{");
    println!("  \"total\": {total},");
    println!("  \"results\": [");
    for (n, (p, s, m)) in rows.iter().enumerate() {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        println!(
            "    {{\"path\": \"{}\", \"size\": {}, \"mtime\": \"{}\"}}{}",
            esc(p),
            s,
            util::fmt_filetime(*m),
            if n + 1 < rows.len() { "," } else { "" }
        );
    }
    println!("  ]");
    println!("}}");
}
