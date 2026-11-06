//! Volume enumeration + NTFS Master File Table scan via FSCTL_ENUM_USN_DATA.
//!
//! This is the exact mechanism reverse-engineered out of voidtools Everything:
//! `DeviceIoControl` + `GetOverlappedResult` + `QueryDosDeviceW` +
//! `GetVolumeInformationW` imports (see docs/rea-evidence/). One volume handle,
//! a 1 MB output buffer, and a loop over USN_RECORD_V2 records yields every
//! filename on the volume with zero directory traversal.

#![allow(non_snake_case, non_upper_case_globals, non_camel_case_types)]

use crate::util::{from_wide, from_wide_slice, wide};
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

// ---- FSCTL codes (ntifs.h) ----
pub const FSCTL_ENUM_USN_DATA: u32 = 0x000900b3;
pub const FSCTL_READ_USN_JOURNAL: u32 = 0x000900bb;
pub const FSCTL_QUERY_USN_JOURNAL: u32 = 0x000900f4;
pub const FSCTL_CREATE_USN_JOURNAL: u32 = 0x000900e7;

// USN record reason flags (winioctl.h)
pub const USN_REASON_FILE_CREATE: u32 = 0x00000100;
pub const USN_REASON_FILE_DELETE: u32 = 0x00000200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x00001000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x00002000;

pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
#[allow(dead_code)]
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// A mounted volume we can index.
#[derive(Clone, Debug)]
pub struct Volume {
    pub letter: char, // 'C'
    pub root: String, // "C:\"
    pub fs: String,   // "NTFS", "FAT32", ...
    pub label: String,
    pub ntfs: bool,
    pub drive_type: u32, // GetDriveTypeW: 3=FIXED, 2=REMOVABLE
}

/// USN_JOURNAL_DATA_V0 from FSCTL_QUERY_USN_JOURNAL.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UsnJournalData {
    pub UsnJournalID: u64,
    pub FirstUsn: i64,
    pub NextUsn: i64,
    pub LowestValidUsn: i64,
    pub MaxUsn: i64,
    pub MaximumSize: u64,
    pub AllocationDelta: u64,
}

/// One decoded USN_RECORD_V2 (name as UTF-8).
#[derive(Clone, Debug)]
#[allow(dead_code)] // usn/timestamp_ft are part of the on-wire record
pub struct UsnRecord {
    pub frn: u64,
    pub parent_frn: u64,
    pub usn: i64,
    pub timestamp_ft: u64,
    pub reason: u32,
    pub attributes: u32,
    pub name: String,
}

/// Decode a USN_RECORD_V2 starting at `off` in `buf`. None if malformed/v3.
pub fn decode_usn_record_v2(buf: &[u8], off: usize) -> Option<UsnRecord> {
    if off + 60 > buf.len() {
        return None;
    }
    let rd_u32 = |o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
    let rd_u16 = |o: usize| u16::from_le_bytes(buf[o..o + 2].try_into().unwrap());
    let rd_u64 = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
    let record_len = rd_u32(off) as usize;
    if record_len < 60 || off + record_len > buf.len() {
        return None;
    }
    if rd_u16(off + 4) != 2 {
        return None; // USN_RECORD_V3 (ReFS) has a different layout
    }
    let name_len = rd_u16(off + 56) as usize;
    let name_off = rd_u16(off + 58) as usize;
    if name_len % 2 != 0 || name_off + name_len > record_len {
        return None;
    }
    let name_units: Vec<u16> = (0..name_len / 2)
        .map(|i| rd_u16(off + name_off + i * 2))
        .collect();
    Some(UsnRecord {
        frn: rd_u64(off + 8),
        parent_frn: rd_u64(off + 16),
        usn: rd_u64(off + 24) as i64,
        timestamp_ft: rd_u64(off + 32),
        reason: rd_u32(off + 40),
        attributes: rd_u32(off + 52),
        name: from_wide_slice(&name_units),
    })
}

/// Enumerate volumes: fixed + removable local drives (skip optical/network).
pub fn enumerate_volumes() -> Vec<Volume> {
    unsafe {
        let mut buf = [0u16; 256];
        let n = GetLogicalDriveStringsW(256, buf.as_mut_ptr()) as usize;
        let mut out = Vec::new();
        if n == 0 || n > 256 {
            return out;
        }
        let mut i = 0;
        while i < n {
            let end = buf[i..n]
                .iter()
                .position(|&c| c == 0)
                .map(|p| i + p)
                .unwrap_or(n);
            if end > i {
                let root = from_wide(&buf[i..end]);
                let dt = GetDriveTypeW(wide(&root).as_ptr());
                let mut fsbuf = [0u16; 64];
                let mut labelbuf = [0u16; 64];
                let ok = GetVolumeInformationW(
                    wide(&root).as_ptr(),
                    labelbuf.as_mut_ptr(),
                    64,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    fsbuf.as_mut_ptr(),
                    64,
                );
                if ok != 0 {
                    let fs = from_wide(&fsbuf);
                    out.push(Volume {
                        letter: root.chars().next().unwrap_or('?'),
                        ntfs: fs.eq_ignore_ascii_case("NTFS"),
                        label: from_wide(&labelbuf),
                        root,
                        fs,
                        drive_type: dt,
                    });
                }
            }
            i = end + 1;
        }
        out.retain(|v| v.drive_type == 2 || v.drive_type == 3);
        out
    }
}

/// Open a volume handle for USN work. Elevation is required for MFT enum.
pub fn open_volume(root: &str) -> Result<HANDLE, String> {
    let path = format!("\\\\.\\{}:", root.chars().next().unwrap_or('?'));
    let h = unsafe {
        CreateFileW(
            wide(&path).as_ptr(),
            0x80000000, // GENERIC_READ
            0x1 | 0x2,  // FILE_SHARE_READ | FILE_SHARE_WRITE
            std::ptr::null(),
            3, // OPEN_EXISTING
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Err(format!("CreateFileW({path}) failed (err {})", unsafe {
            windows_sys::Win32::Foundation::GetLastError()
        }));
    }
    Ok(h)
}

pub fn close(h: HANDLE) {
    unsafe {
        if !h.is_null() && h != INVALID_HANDLE_VALUE {
            CloseHandle(h);
        }
    }
}

/// Synchronous DeviceIoControl. Returns bytes returned.
fn ioctl(h: HANDLE, code: u32, inbuf: &[u8], outbuf: &mut [u8]) -> Result<u32, String> {
    let mut ret: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            h,
            code,
            inbuf.as_ptr() as *const c_void,
            inbuf.len() as u32,
            outbuf.as_mut_ptr() as *mut c_void,
            outbuf.len() as u32,
            &mut ret,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        return Err(format!("ioctl {code:#x} err {err} ret {ret}"));
    }
    Ok(ret)
}

/// Query the USN journal; Ok(None) if the volume has none (yet).
pub fn query_journal(h: HANDLE) -> Result<Option<UsnJournalData>, String> {
    let mut out = vec![0u8; 64];
    match ioctl(h, FSCTL_QUERY_USN_JOURNAL, &[], &mut out) {
        Ok(_) => {
            let d = UsnJournalData {
                UsnJournalID: u64::from_le_bytes(out[0..8].try_into().unwrap()),
                FirstUsn: i64::from_le_bytes(out[8..16].try_into().unwrap()),
                NextUsn: i64::from_le_bytes(out[16..24].try_into().unwrap()),
                LowestValidUsn: i64::from_le_bytes(out[24..32].try_into().unwrap()),
                MaxUsn: i64::from_le_bytes(out[32..40].try_into().unwrap()),
                MaximumSize: u64::from_le_bytes(out[40..48].try_into().unwrap()),
                AllocationDelta: u64::from_le_bytes(out[48..56].try_into().unwrap()),
            };
            Ok(Some(d))
        }
        Err(e) => {
            if e.contains("err 1178") {
                Ok(None) // ERROR_JOURNAL_NOT_FOUND
            } else {
                Err(e)
            }
        }
    }
}

/// Create the USN journal (admin) — Everything's installer/service does this;
/// we do it lazily so live updates work out of the box.
pub fn create_journal(h: HANDLE) -> Result<(), String> {
    let sz: u64 = 32 * 1024 * 1024;
    let mut inp = vec![0u8; 16];
    inp[0..8].copy_from_slice(&sz.to_le_bytes());
    inp[8..16].copy_from_slice(&sz.to_le_bytes());
    let mut out = vec![0u8; 16];
    ioctl(h, FSCTL_CREATE_USN_JOURNAL, &inp, &mut out).map(|_| ())
}

/// Read the next chunk of the USN journal.
/// `bytes_to_wait` = 0 → return immediately with whatever exists (catch-up);
/// ≥ 1 → block kernel-side until that much new data arrives (live monitor).
/// Returns (next_usn_position, records).
///
/// Input struct is the real READ_USN_JOURNAL_DATA_V1 from winioctl.h — note
/// Timeout/BytesToWaitFor/UsnJournalID are 64-bit (this was reverse-engineered
/// empirically; the 32-bit-field variants are rejected with err 87/1784).
pub fn read_journal(
    h: HANDLE,
    jd: &UsnJournalData,
    from_usn: i64,
    out_capacity: usize,
    bytes_to_wait: u64,
) -> Result<(i64, Vec<UsnRecord>), String> {
    #[repr(C)]
    struct ReadUsnJournalDataV1 {
        StartUsn: i64,          // 0
        ReasonMask: u32,        // 8
        ReturnOnlyOnClose: u32, // 12
        Timeout: u64,           // 16
        BytesToWaitFor: u64,    // 24
        UsnJournalID: u64,      // 32
        MinMajorVersion: u16,   // 40
        MaxMajorVersion: u16,   // 42
    }
    let inp = ReadUsnJournalDataV1 {
        StartUsn: from_usn,
        ReasonMask: 0xFFFFFFFF,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: bytes_to_wait,
        UsnJournalID: jd.UsnJournalID,
        MinMajorVersion: 2,
        MaxMajorVersion: 2, // NTFS journals are v2
    };
    let inb = unsafe {
        std::slice::from_raw_parts(
            &inp as *const _ as *const u8,
            std::mem::size_of::<ReadUsnJournalDataV1>(),
        )
    };
    let mut out = vec![0u8; out_capacity];
    let n = match ioctl(h, FSCTL_READ_USN_JOURNAL, inb, &mut out) {
        Ok(n) => n as usize,
        Err(e) => return Err(e),
    };
    if n < 8 {
        return Ok((from_usn, Vec::new()));
    }
    let next = i64::from_le_bytes(out[0..8].try_into().unwrap());
    let mut recs = Vec::new();
    let mut off = 8usize;
    while off < n {
        match decode_usn_record_v2(&out[..n], off) {
            Some(r) => {
                let reclen = u32::from_le_bytes(out[off..off + 4].try_into().unwrap()) as usize;
                if reclen == 0 {
                    break;
                }
                recs.push(r);
                off += reclen;
            }
            None => break,
        }
    }
    Ok((next, recs))
}

/// Full MFT scan of one volume. `sink(frn, parent_frn, attributes, name)` per
/// file name record; `progress(files_seen)` roughly every 100k files.
/// Returns final journal data for later live monitoring.
pub fn scan_volume_mft<S, P>(root: &str, mut sink: S, progress: P) -> Result<UsnJournalData, String>
where
    S: FnMut(u64, u64, u32, &str),
    P: Fn(u32),
{
    let h = open_volume(root)?;
    let j = match query_journal(h)? {
        Some(j) => j,
        None => {
            create_journal(h)?;
            query_journal(h)?.ok_or("journal still missing after create")?
        }
    };

    // MFT_ENUM_DATA layout calibration. The documented V0 is
    //   {u64 start, i64 low_usn, i64 high_usn, u16 min_major, u16 max_major} = 28B;
    // V1/V2 widen the versions to u32 pairs (+u32 MaxRecords) = 36B. We try the
    // classic 28-byte form first and fall back to 36 bytes once.
    let mut in28: Vec<u8> = vec![0u8; 28];
    in28[16..24].copy_from_slice(&i64::MAX.to_le_bytes());
    in28[24..26].copy_from_slice(&2u16.to_le_bytes());
    in28[26..28].copy_from_slice(&3u16.to_le_bytes());
    let mut in36: Vec<u8> = vec![0u8; 36];
    in36[16..24].copy_from_slice(&i64::MAX.to_le_bytes());
    in36[24..28].copy_from_slice(&2u32.to_le_bytes());
    in36[28..32].copy_from_slice(&3u32.to_le_bytes());
    in36[32..36].copy_from_slice(&0u32.to_le_bytes());

    let mut out = vec![0u8; 1024 * 1024];
    let mut use28 = true;
    let mut files: u32 = 0;
    let mut last_prog: u32 = 0;

    loop {
        let n = match if use28 {
            ioctl(h, FSCTL_ENUM_USN_DATA, &in28, &mut out)
        } else {
            ioctl(h, FSCTL_ENUM_USN_DATA, &in36, &mut out)
        } {
            Ok(n) => n as usize,
            Err(e) => {
                // ERROR_HANDLE_EOF (38) is the documented end-of-enumeration
                // signal for FSCTL_ENUM_USN_DATA — a clean finish, not a fault.
                if e.contains("err 38") {
                    break;
                }
                if use28 {
                    use28 = false; // retry once with the 36-byte V1 layout
                    continue;
                }
                close(h);
                return Err(format!("enum failed: {e}"));
            }
        };
        if n <= 8 {
            break;
        }
        let next_start = u64::from_le_bytes(out[0..8].try_into().unwrap());
        let mut off = 8usize;
        while off < n {
            if off + 4 > n {
                break;
            }
            let reclen = u32::from_le_bytes(out[off..off + 4].try_into().unwrap()) as usize;
            if reclen == 0 || off + reclen > n {
                break;
            }
            if let Some(r) = decode_usn_record_v2(&out[..n], off) {
                sink(r.frn, r.parent_frn, r.attributes, &r.name);
                files += 1;
                if files.saturating_sub(last_prog) >= 100_000 {
                    last_prog = files;
                    progress(files);
                }
            }
            // undecodable records (e.g. v3) are skipped by length, not fatal
            off += reclen;
        }
        if next_start == 0 {
            break;
        }
        let inp: &mut Vec<u8> = if use28 { &mut in28 } else { &mut in36 };
        inp[0..8].copy_from_slice(&next_start.to_le_bytes());
    }
    close(h);
    Ok(j)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_synthetic_v2() {
        let name: Vec<u16> = "readme.md".encode_utf16().collect();
        let reclen = 60 + name.len() * 2;
        let mut b = vec![0u8; reclen];
        b[0..4].copy_from_slice(&(reclen as u32).to_le_bytes());
        b[4..6].copy_from_slice(&2u16.to_le_bytes());
        b[6..8].copy_from_slice(&0u16.to_le_bytes());
        b[8..16].copy_from_slice(&0x0005_0000_0000_1234u64.to_le_bytes());
        b[16..24].copy_from_slice(&0x0005_0000_0000_0005u64.to_le_bytes());
        b[24..32].copy_from_slice(&4096i64.to_le_bytes());
        b[32..40].copy_from_slice(&133000000000000000u64.to_le_bytes());
        b[40..44].copy_from_slice(&USN_REASON_FILE_CREATE.to_le_bytes());
        b[52..56].copy_from_slice(&0x20u32.to_le_bytes());
        b[56..58].copy_from_slice(&((name.len() * 2) as u16).to_le_bytes());
        b[58..60].copy_from_slice(&60u16.to_le_bytes());
        for (i, u) in name.iter().enumerate() {
            b[60 + i * 2..62 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        let r = decode_usn_record_v2(&b, 0).expect("decode");
        assert_eq!(r.name, "readme.md");
        assert_eq!(r.frn & 0x0000_FFFF_FFFF_FFFF, 0x1234);
        assert_eq!(r.reason, USN_REASON_FILE_CREATE);
        assert_eq!(r.attributes, 0x20);
        assert_eq!(r.usn, 4096);
    }

    #[test]
    fn rejects_v3_and_garbage() {
        assert!(decode_usn_record_v2(&[0u8; 16], 0).is_none());
        let mut b = vec![0u8; 80];
        b[4..6].copy_from_slice(&3u16.to_le_bytes()); // major=3
        assert!(decode_usn_record_v2(&b, 0).is_none());
    }

    #[test]
    fn volume_enum_works() {
        let vols = enumerate_volumes();
        assert!(vols.iter().any(|v| v.ntfs), "this host has NTFS volumes");
    }
}
