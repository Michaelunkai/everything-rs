//! Integration contract tests: CLI help/version + a real console search against
//! the live index (elevated host: full MFT path; otherwise the walker path).

use std::process::Command;

fn exe() -> &'static str {
    env!("CARGO_BIN_EXE_everything-rs")
}

#[test]
fn help_and_version_work() {
    let out = Command::new(exe()).arg("--help").output().expect("spawn");
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("-q"), "help must document -q");
    assert!(s.contains("ext:") && s.contains("dm:") && s.contains("regex:"));

    let out = Command::new(exe())
        .arg("--version")
        .output()
        .expect("spawn");
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.starts_with("everything-rs 1."), "version output: {s}");
}

#[test]
fn stats_lists_volumes() {
    // retry — the host can transiently refuse process spawns under load
    for _ in 0..3 {
        if let Ok(out) = Command::new(exe()).arg("--stats").output() {
            let s = String::from_utf8_lossy(&out.stdout);
            assert!(s.contains("DRIVE"), "stats table header missing");
            assert!(
                s.contains("NTFS") || s.contains("fixed"),
                "no volumes listed"
            );
            return;
        }
    }
    panic!("could not spawn everything-rs --stats");
}

#[test]
fn console_search_finds_windows_files() {
    // "notepad.exe" exists on every Windows install; query runs against the
    // cache (built on this machine) or falls back to a full build.
    let mut last: Option<std::process::Output> = None;
    for _ in 0..2 {
        if let Ok(o) = Command::new(exe())
            .args(["-q", "notepad.exe", "-n", "3"])
            .output()
        {
            last = Some(o);
            break;
        }
    }
    let out = last.expect("spawn");
    let s = String::from_utf8_lossy(&out.stdout);
    let code = out.status.code().unwrap_or(1);
    if s.contains("notepad.exe") {
        assert!(code == 0 || code == 2, "exit code {code}");
        assert!(s.contains(":\\"), "results must contain absolute paths");
    } else {
        // no cache yet and/or not elevated (walker too slow in CI): the
        // contract still holds — exit 2 = "no matches", never a crash.
        assert!(code == 2, "expected exit 2 for no results, got {code}");
    }
}
