# 🔎 everything-rs

**Every file on every drive, before you finish typing.** An open-source, single-binary, dependency-free reimagining of voidtools **Everything** — reverse-engineered from the original (`everything.exe` 1.4.1.1032 + `es.exe`, import tables and architecture in [`docs/rea-evidence/`](docs/rea-evidence/)) and rebuilt in Rust to be better in every dimension that matters.

![everything-rs screenshot](docs/screenshot.png)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Language: Rust](https://img.shields.io/badge/language-Rust-DEA584.svg)](https://www.rust-lang.org)
[![Platform: Windows](https://img.shields.io/badge/platform-Windows%2010%2F11-0078D6.svg)](https://github.com/Michaelunkai/everything-rs)
[![Dependencies: 1](https://img.shields.io/badge/dependencies-1%20(windows--sys)-green.svg)](Cargo.toml)

## Why

Everything is the gold standard for file search: it reads the NTFS **Master File Table** directly, so results appear as you type — no indexing service crawling your disk. `everything-rs` is that idea, rebuilt:

| | Everything 1.4 (original) | everything-rs |
|---|---|---|
| Windows service for MFT access | ✅ installs `Everything Service` | ❌ **none** — just run elevated |
| Works without elevation at all | ❌ (needs service) | ✅ falls back to a background directory walker |
| Console search (`es.exe`) | separate binary, **fails** if the service/GUI isn't running | ✅ built in — attaches to a running GUI via named pipe, **or silently builds its own index from cache** |
| Non-admin cache reuse | service-only | ✅ USN-journal delta catch-up (only new records are read) |
| Hard links & 8.3 aliases | ✅ | ✅ every `$FILE_NAME` is indexed (per-link identity) |
| exFAT / FAT32 drives | ❌ (NTFS only) | ✅ indexed via the walker |
| Live updates | ✅ USN journal | ✅ USN journal — **kernel-blocked** reads, zero polling latency |
| Regex engine | PCRE-ish | linear-time NFA — `a*a*a*a*b` **cannot** hang (ReDoS-proof by construction) |
| GUI | light theme (dark needs hacks) | dark immersive out of the box, Segoe UI Variable, real shell icons |
| Close button | exits | hides to tray (click to restore) — like you expect |
| Database | opaque binary | transparent `index.bin` (documented layout, lowercase keys embedded for instant loads) |
| Binary size | 2.3 MB | **0.6 MB** |
| License | freeware, closed | ✅ MIT, one auditable dependency |

## How it works (and how it was reverse-engineered)

REA ([github.com/morluto/rea](https://github.com/morluto/rea)) `inspect-pe-imports` over `everything.exe` and `es.exe` revealed the whole architecture without touching a line of their code:

- `DeviceIoControl` + `QueryDosDeviceW` + `GetVolumeInformationW` → the MFT is read with **`FSCTL_ENUM_USN_DATA`** (one 1 MB buffer, zero directory traversal)
- `CreateNamedPipeW`/`ConnectNamedPipe` (server) and `WaitNamedPipeW` (client) → the es.exe IPC protocol
- full SCM imports → why the original needs a service just to hold an admin handle
- `FindFirstChangeNotificationW` → their non-journal fallback

Three things the imports can't tell you, so they were **discovered empirically** with probe binaries (kept as stories in the commit history):

1. `FSCTL_ENUM_USN_DATA` signals *end of enumeration* with `ERROR_HANDLE_EOF (38)` — not "0 bytes returned".
2. The input struct on modern builds is `MFT_ENUM_DATA_V0` = 28 bytes (`u16` version pair) — the 32-byte guess is silently misread.
3. `FSCTL_READ_USN_JOURNAL` takes `READ_USN_JOURNAL_DATA_V1`, where **`Timeout`, `BytesToWaitFor` and `UsnJournalID` are 64-bit** — every 32-bit variant is rejected with `ERROR_INVALID_USER_BUFFER (1784)` / `ERROR_INVALID_PARAMETER (87)`.

This project is an independent interoperability reimplementation, not a crack: no original code is used, and the goal is simply to search *your own* files faster.

## Measured on the dev machine (Win11 26200, C:+F: NTFS, 3.6 M files)

| Operation | Time |
|---|---|
| Cold full MFT index, both NTFS drives (parallel) | **~15 s** |
| Warm start from cache (3.6 M files loaded) | **~3.3 s** |
| Warm start + USN delta catch-up | **~4–5 s** |
| Query through a running GUI (`-q`, named pipe) | **< 0.7 s** |
| Search itself (3.6 M names, 16 threads) | **~20 ms** |

Coverage was verified against independent ground truth: a recursive `Get-ChildItem` of a 4 102-file tree matched the index **exactly** (4 103 = children + the folder itself), and files the original Everything's own `es.exe` could not find (hard links under protected system dirs) are the same ones the OS API hides from both tools.

## Usage

```text
everything-rs                       GUI (dark, tray, live)
everything-rs <QUERY>               GUI with the search pre-filled
everything-rs -q <QUERY> [flags]    console search (es.exe-style)

  -n, --limit <N>   max results (default 50)      -a, --all    print all
      --json        machine-readable output       -s, --stats  volume report
      --reindex     ignore cache, full rescan     --no-tray    close = exit
```

Search language (Everything-compatible subset):

```text
invoice 2024            all terms must match (case-insensitive, Unicode-aware)
*.pdf                   wildcards: * ?
!temp                   exclude matches
ext:txt;log             extension filter
path:windows\system32   path substring
size:>10mb  size:<1kb   size (kb/mb/gb/tb)
dm:today|yesterday|thisweek|lastweek|thismonth|thisyear|2026-01-02
file:  folder:          kind filter
case:Kernel32           case-sensitive
w:report                whole word (separators: anything but alnum/_)
regex:^boot.*\.sys$     linear-time regex — cannot hang
```

GUI keys: type to search · `Enter` open · `Ctrl+Enter` reveal in Explorer · `Ctrl+C` copy paths · `Ctrl+F` focus box · `Esc` clear · `F5` rebuild index · right-click: Open / Show in Explorer / Copy path / Properties · click column headers to sort (size/date fetch metadata on demand).

## Install

**Portable EXE:** Download `everything-rs.exe` from [GitHub Releases](https://github.com/Michaelunkai/everything-rs/releases) to keep using the existing portable route. The installer packages the same executable and does not change its GUI or CLI behavior. Run elevated for instant MFT indexing; run without elevation for walker mode.

**Windows x64 installer:** Download `everything-rs-setup-<version>.exe` from a GitHub Release. The wizard lets you select the install directory. The default is a per-user install without a UAC prompt; the installer also offers an all-users mode, which requires administrator approval. The selected directory must be writable in the chosen mode. Windows receives the normal uninstall entry.

**Build and test from source:** On Windows x64 with Rust and Inno Setup installed, run the commands in [`docs/windows-install.md`](docs/windows-install.md). The Windows GitHub Actions workflow performs formatting checks, Rust tests, release compilation, installer compilation, and an install/uninstall smoke test in a hosted runner. It uploads both EXEs as a workflow artifact. A tag matching the Cargo version (`v<version>`) publishes both files as a GitHub Release.

> Verification pending: this workflow and installer have not yet passed a GitHub Actions run. Use the portable EXE route until the Windows artifact is produced by a successful run.

## Troubleshooting

- **Status bar says `walker (run elevated…)`** → the process isn't elevated; the index builds by walking instead of reading the MFT. Everything refuses outright; everything-rs keeps working.
- **CLI feels slow on first run** → it's building the on-disk cache (`%LOCALAPPDATA%\everything-rs\index.bin`); subsequent runs delta via the USN journal. If the system-volume journal wrapped past the saved position (very busy machines), one full MFT rescan happens automatically.
- **A hard link under `C:\Windows\Boot\…` seems missing** → the filesystem API hides a handful of protected-system-dir hard-link names from *every* MFT-enum-based tool, including the original Everything; `F5` rebuilds everything the API exposes.
- **Only one app can hold some kernel traces** — not an issue here: everything-rs uses no ETW sessions and never conflicts with xperf/WPR.

## Project layout

```text
src/mft.rs     NTFS volume + MFT scan + USN journal IO (FSCTL_*), record decoding
src/store.rs   the index: entries, per-link identity, path resolution, cache I/O
src/usn logic  (in engine.rs) kernel-blocked live monitoring + delta catch-up
src/query.rs   query language + linear-time regex NFA + parallel scan
src/walk.rs    non-admin / non-NTFS directory walker
src/meta.rs    lazy per-file metadata (size/date) with prefetch cache
src/gui.rs     native Win32 GUI: dark immersive, virtual ListView, tray, menus
src/ipc.rs     \\.\pipe\everything-rs server + client (es.exe role)
docs/rea-evidence/  REA import dumps + changelog from the original binaries
tests/logic.rs CLI contract tests · 21 unit tests across modules
```

## License

[MIT](LICENSE). Windows is a trademark of Microsoft; Everything is a product of voidtools. This project is affiliated with neither — it just stands on the same filesystem APIs your own machine provides.
