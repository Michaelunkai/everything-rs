//! Named-pipe IPC: the GUI serves `\\.\pipe\everything-rs`; `everything-rs -q`
//! clients talk to it (like voidtools es.exe), and when no server is running
//! the CLI transparently builds its own index from the on-disk cache —
//! no service installation, ever.

use crate::engine::Engine;
use crate::util::wide;
use std::sync::Arc;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe};

pub const PIPE_NAME: &str = r"\\.\pipe\everything-rs";
const PIPE_ACCESS_DUPLEX: u32 = 0x00000003; // NOT GENERIC_* — pipe access mode
const PIPE_TYPE_MESSAGE: u32 = 4;
const PIPE_READMODE_MESSAGE: u32 = 2;
const PIPE_WAIT: u32 = 0;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;

/// Serve forever on a background thread (one instance loop, message mode).
pub fn serve(engine: Arc<Engine>) {
    std::thread::spawn(move || loop {
        let h: HANDLE = unsafe {
            CreateNamedPipeW(
                wide(PIPE_NAME).as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                std::ptr::null(),
            )
        };
        if h.is_null() || h as isize == -1 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            continue;
        }
        if unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) } == 0 {
            let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            if err != 535 && err != 0 {
                // 535 = ERROR_NO_DATA; anything else: retry
                unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
                continue;
            }
        }
        let req = match read_msg(h) {
            Some(m) => m,
            None => {
                unsafe { DisconnectNamedPipe(h) };
                unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
                continue;
            }
        };
        let resp = answer(&engine, &req);
        write_msg(h, &resp);
        unsafe { DisconnectNamedPipe(h) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    });
}

/// Protocol: request = `<query>\n<limit>\n`; response = `<total>\n` + lines
/// `<path>\t<size>\t<mtime-ft>`.
fn answer(engine: &Arc<Engine>, req: &str) -> String {
    let mut lines = req.lines();
    let q = lines.next().unwrap_or("");
    let limit: usize = lines.next().unwrap_or("100").trim().parse().unwrap_or(100);
    let parsed = crate::query::parse_query(q);
    let idxs = engine.search(&parsed);
    let total = idxs.len();
    let mut out = format!("{total}\n");
    {
        let mut s = engine.store.lock().unwrap();
        for &i in idxs.iter().take(limit) {
            let path = s.path_of(i);
            let e = &s.entries[i as usize];
            let m = engine.meta.fetch(e.vol, e.frn, &path);
            out.push_str(&path);
            out.push('\t');
            out.push_str(&m.size.to_string());
            out.push('\t');
            out.push_str(&m.mtime_ft.to_string());
            out.push('\n');
        }
    }
    out
}

fn read_msg(h: HANDLE) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut got: u32 = 0;
        let ok = unsafe {
            ReadFile(
                h,
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return if buf.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&buf).into_owned())
            };
        }
        buf.extend_from_slice(&chunk[..got as usize]);
        if (got as usize) < chunk.len() {
            break; // short read = message complete in message mode
        }
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn write_msg(h: HANDLE, s: &str) {
    let b = s.as_bytes();
    let mut written: u32 = 0;
    unsafe {
        WriteFile(
            h,
            b.as_ptr(),
            b.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        )
    };
}

/// Client side. Returns the server's raw response.
pub fn ask(query: &str, limit: usize) -> Result<String, String> {
    let h = crate::engine::pipe_connect()?;
    let msg = format!("{query}\n{limit}\n");
    write_msg(h, &msg);
    let resp = read_msg(h).ok_or("no response")?;
    crate::engine::pipe_close(h);
    Ok(resp)
}
