//! Native Win32 GUI: dark immersive window, big search box, virtual-mode
//! ListView with real shell icons, context menu, column sorting, status bar,
//! tray icon with close-to-tray. Zero non-Windows dependencies.

#![allow(
    non_snake_case,
    non_upper_case_globals,
    non_camel_case_types,
    dead_code
)]

use crate::engine::{
    Engine, WM_APP_INDEX, WM_APP_META, WM_APP_MONITOR, WM_APP_SEARCH_DONE, WM_APP_SORT_DONE,
};
use crate::util::{fmt_filetime, fmt_size, wide, z};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, InvalidateRect, RedrawWindow, SetBkColor,
    SetTextColor,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, INITCOMMONCONTROLSEX, LVCFMT_LEFT, LVCFMT_RIGHT, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_IMAGE, LVIF_TEXT, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_SETIMAGELIST, LVM_SETITEMCOUNT, LVN_COLUMNCLICK, LVN_GETDISPINFOW, LVSIL_SMALL,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_EX_LABELTIP, LVS_OWNERDATA, LVS_REPORT,
    LVS_SHOWSELALWAYS, NMHDR, NMLISTVIEW, NMLVDISPINFOW, NM_DBLCLK,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::UI::Shell::{
    SHGetFileInfoW, ShellExecuteExW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD,
    NIM_DELETE, NOTIFYICONDATAW, SHELLEXECUTEINFOW, SHFILEINFOW, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowTextW, KillTimer,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, TrackPopupMenu,
    TranslateMessage, EN_CHANGE, IDC_ARROW, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE,
    SW_SHOW, SW_SHOWNORMAL, TPM_RIGHTBUTTON, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLOREDIT,
    WM_DESTROY, WM_NOTIFY, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};

// messages/constants windows-sys doesn't expose under these exact names
const EM_SETCUEBANNER: u32 = 0x1501;
const WM_SETFONT: u32 = 0x0030;
const SB_SETTEXTW: u32 = 0x040B;
const LVM_DELETEALLITEMS: u32 = 0x1009;
const LVM_GETSELECTEDCOUNT: u32 = 0x1030;
const LVM_SETCOLUMNW: u32 = 0x1060;
const LVNI_FOCUSED: LPARAM = 1;
const LVNI_SELECTED: LPARAM = 2;
const WM_TRAY: u32 = 0x8000 + 10;
const GWLP_USERDATA: i32 = -21;
const IDC_EDIT: usize = 1;
const IDC_LIST: usize = 2;
const IDC_STATUS: usize = 3;
const TIMER_SEARCH: usize = 11;
const TIMER_SAVE: usize = 12;
const VK_ESCAPE: u32 = 0x1B;
const VK_RETURN: u32 = 0x0D;
const VK_F5: u32 = 0x74;
const VK_CONTROL: i32 = 0x11;
const VK_F_KEY: u32 = 0x46; // 'F'
const VK_C_KEY: u32 = 0x43; // 'C'

const BG: COLORREF = rgb(24, 26, 32);
const EDIT_BG: COLORREF = rgb(31, 34, 42);
const TEXT: COLORREF = rgb(228, 231, 238);

const fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    (b << 16) | (g << 8) | r
}

// uxtheme dark theming (hand-declared: 1 function, avoids the feature dance)
#[link(name = "uxtheme")]
extern "system" {
    fn SetWindowTheme(hwnd: HWND, pszsubtheme: *const u16, pszcolorid: *const u16) -> i32;
}

pub struct Ui {
    pub engine: Arc<Engine>,
    pub hwnd: HWND,
    pub hwnd_edit: HWND,
    pub hwnd_list: HWND,
    pub hwnd_status: HWND,
    pub hfont_big: usize,
    pub hfont_list: usize,
    pub hbr_panel: usize,
    pub results: Arc<Mutex<Vec<u32>>>,
    pub gen: AtomicU64,
    pub sort_col: i32,
    pub sort_asc: bool,
    pub tray_added: bool,
    pub icon_cache: Mutex<HashMap<String, i32>>,
    pub ctx_paths: Mutex<Vec<String>>,
    pub prefetch: std::sync::mpsc::Sender<(u32, u32)>,
    pub total_indexed: AtomicU64,
    pub want_tray: bool,
}

unsafe impl Send for Ui {}
unsafe impl Sync for Ui {}

pub fn run(engine: Arc<Engine>, use_cache: bool, want_tray: bool, initial_query: &str) -> i32 {
    unsafe {
        let mut icc: INITCOMMONCONTROLSEX = z();
        icc.dwSize = std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32;
        icc.dwICC = 0x1; // ICC_LISTVIEW_CLASSES
        InitCommonControlsEx(&icc);

        let (tx, rx) = std::sync::mpsc::channel::<(u32, u32)>();
        let results: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));

        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = wide("everythingrs_window");
        let mut wc: WNDCLASSEXW = z();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinst;
        wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16);
        wc.hbrBackground = CreateSolidBrush(BG);
        wc.lpszClassName = class_name.as_ptr();
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("everything-rs — instant file search").as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            60,
            60,
            1060,
            660,
            std::ptr::null_mut(),
            std::ptr::null_mut() as _,
            hinst,
            std::ptr::null(),
        );

        let ui = Box::new(Ui {
            engine: Arc::clone(&engine),
            hwnd,
            hwnd_edit: std::ptr::null_mut(),
            hwnd_list: std::ptr::null_mut(),
            hwnd_status: std::ptr::null_mut(),
            hfont_big: 0,
            hfont_list: 0,
            hbr_panel: 0,
            results: Arc::clone(&results),
            gen: AtomicU64::new(0),
            sort_col: 0,
            sort_asc: true,
            tray_added: false,
            icon_cache: Mutex::new(HashMap::new()),
            ctx_paths: Mutex::new(Vec::new()),
            prefetch: tx,
            total_indexed: AtomicU64::new(0),
            want_tray,
        });
        let ui_ptr = Box::into_raw(ui);
        windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            ui_ptr as isize,
        );

        build_controls(ui_ptr);
        if !initial_query.is_empty() {
            SetWindowTextW((*ui_ptr).hwnd_edit, wide(initial_query).as_ptr());
        }
        engine.start_background(Some(hwnd as isize), use_cache);
        crate::ipc::serve(Arc::clone(&engine));

        // metadata prefetch worker (fills size/date for visible rows)
        let eng2 = Arc::clone(&engine);
        let res2 = Arc::clone(&results);
        let hwnd_u = hwnd as usize;
        std::thread::spawn(move || {
            while let Ok((a, b)) = rx.recv() {
                let hi = {
                    let r = res2.lock().unwrap();
                    if a as usize >= r.len() {
                        continue;
                    }
                    (b as usize).min(r.len())
                };
                let slice: Vec<u32> = {
                    let r = res2.lock().unwrap();
                    r[a as usize..hi].to_vec()
                };
                if !slice.is_empty() {
                    let mut s = eng2.store.lock().unwrap();
                    for i in slice {
                        if i as usize >= s.entries.len() {
                            break;
                        }
                        let (vol, frn) = {
                            let e = &s.entries[i as usize];
                            (e.vol, e.frn)
                        };
                        let path = s.path_of(i);
                        eng2.meta.fetch(vol, frn, &path);
                    }
                    PostMessageW(hwnd_u as HWND, WM_APP_META, 0, 0);
                }
            }
        });

        SetTimer(hwnd, TIMER_SAVE, 120_000, None);
        ShowWindow(hwnd, SW_SHOW);
        SetFocus((*ui_ptr).hwnd_edit);

        // message loop with global hotkeys (Esc, Ctrl+F, F5, Enter, Ctrl+Enter, Ctrl+C)
        let mut msg: MSG = z();
        let rv;
        'loop_: loop {
            let r = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if r <= 0 {
                rv = if r == -1 { 1 } else { msg.wParam as i32 };
                break 'loop_;
            }
            if msg.message == 0x0100 {
                // WM_KEYDOWN
                let key = msg.wParam as u32;
                let ctrl = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(VK_CONTROL)
                    as u16
                    & 0x8000
                    != 0;
                let focus = GetFocus();
                let in_edit = focus == (*ui_ptr).hwnd_edit;
                match (key, ctrl, in_edit) {
                    (VK_ESCAPE, _, _) => {
                        SetWindowTextW((*ui_ptr).hwnd_edit, wide("").as_ptr());
                        SetFocus((*ui_ptr).hwnd_edit);
                        continue 'loop_;
                    }
                    (VK_F_KEY, true, _) => {
                        SetFocus((*ui_ptr).hwnd_edit);
                        continue 'loop_;
                    }
                    (VK_F5, _, false) => {
                        let eng = Arc::clone(&(*ui_ptr).engine);
                        eng.start_background(Some(hwnd as isize), false);
                        continue 'loop_;
                    }
                    (VK_RETURN, false, true) => {
                        open_first_result(&mut *ui_ptr);
                        continue 'loop_;
                    }
                    (VK_RETURN, true, _) => {
                        let p = selected_paths(&mut *ui_ptr);
                        if let Some(p) = p.first() {
                            reveal_in_explorer(p);
                        }
                        continue 'loop_;
                    }
                    (VK_C_KEY, true, false) => {
                        let p = selected_paths(&mut *ui_ptr);
                        if !p.is_empty() {
                            copy_to_clipboard(hwnd, &p.join("\r\n"));
                            continue 'loop_;
                        }
                    }
                    _ => {}
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        engine.save_cache();
        rv
    }
}

unsafe fn open_first_result(ui: &mut Ui) {
    let idx = ui.results.lock().unwrap().first().copied();
    if let Some(idx) = idx {
        let p = path_for(ui, idx);
        if !p.is_empty() {
            open_path(&p);
        }
    }
}

unsafe fn build_controls(ui_ptr: *mut Ui) {
    let ui = &mut *ui_ptr;
    let hinst = GetModuleHandleW(std::ptr::null());

    let on: i32 = 1; // dark immersive title bar
    DwmSetWindowAttribute(ui.hwnd, 20, &on as *const i32 as *const _, 4);

    ui.hfont_big = CreateFontW(
        20,
        0,
        0,
        0,
        600,
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        wide("Segoe UI Variable Display").as_ptr(),
    ) as usize;
    ui.hfont_list = CreateFontW(
        15,
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        wide("Segoe UI").as_ptr(),
    ) as usize;

    ui.hwnd_edit = CreateWindowExW(
        0,
        wide("EDIT").as_ptr(),
        wide("").as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | 0x80, // ES_AUTOHSCROLL
        14,
        12,
        700,
        34,
        ui.hwnd,
        IDC_EDIT as _,
        hinst,
        std::ptr::null(),
    );
    SendMessageW(
        ui.hwnd_edit,
        EM_SETCUEBANNER,
        1,
        wide(
            "Search every file on every drive…  (ext:  size:  dm:  path:  !neg  w:  case:  regex:)",
        )
        .as_ptr() as LPARAM,
    );
    SendMessageW(ui.hwnd_edit, WM_SETFONT, ui.hfont_big, 1);
    SetWindowTheme(
        ui.hwnd_edit,
        wide("DarkMode_CFD").as_ptr(),
        std::ptr::null(),
    );

    ui.hwnd_list = CreateWindowExW(
        0,
        wide("SysListView32").as_ptr(),
        wide("").as_ptr(),
        WS_CHILD | WS_VISIBLE | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | WS_TABSTOP,
        14,
        56,
        1020,
        500,
        ui.hwnd,
        IDC_LIST as _,
        hinst,
        std::ptr::null(),
    );
    SetWindowTheme(
        ui.hwnd_list,
        wide("DarkMode_Explorer").as_ptr(),
        std::ptr::null(),
    );
    // Belt-and-braces dark list: explicit colors regardless of theme support
    SendMessageW(
        ui.hwnd_list,
        0x1001, /*LVM_SETBKCOLOR*/
        0,
        BG as LPARAM,
    );
    SendMessageW(
        ui.hwnd_list,
        0x1024, /*LVM_SETTEXTCOLOR*/
        0,
        TEXT as LPARAM,
    );
    SendMessageW(
        ui.hwnd_list,
        0x1026, /*LVM_SETTEXTBKCOLOR*/
        0,
        BG as LPARAM,
    );
    SendMessageW(
        ui.hwnd_list,
        LVM_SETEXTENDEDLISTVIEWSTYLE_ADDR(),
        0,
        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP) as LPARAM,
    );
    SendMessageW(ui.hwnd_list, WM_SETFONT, ui.hfont_list, 1);
    let cols: [(&str, i32, i32); 4] = [
        ("Name", 320, LVCFMT_LEFT),
        ("Path", 430, LVCFMT_LEFT),
        ("Size", 90, LVCFMT_RIGHT),
        ("Date modified", 140, LVCFMT_LEFT),
    ];
    for (n, (label, w, fmt)) in cols.iter().enumerate() {
        let mut text = wide(label);
        let mut col: LVCOLUMNW = z();
        col.mask = LVCF_FMT | LVCF_WIDTH | LVCF_TEXT;
        col.fmt = *fmt;
        col.cx = *w;
        col.pszText = text.as_mut_ptr();
        SendMessageW(
            ui.hwnd_list,
            LVM_INSERTCOLUMNW,
            n,
            &col as *const _ as LPARAM,
        );
    }
    let mut sfi: SHFILEINFOW = z();
    let himl = SHGetFileInfoW(
        wide("C:\\").as_ptr(),
        0x10,
        &mut sfi,
        std::mem::size_of::<SHFILEINFOW>() as u32,
        SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES,
    );
    if himl != 0 {
        SendMessageW(
            ui.hwnd_list,
            LVM_SETIMAGELIST,
            LVSIL_SMALL as usize,
            himl as LPARAM,
        );
    }

    ui.hwnd_status = CreateWindowExW(
        0,
        wide("msctls_statusbar32").as_ptr(),
        wide("").as_ptr(),
        WS_CHILD | WS_VISIBLE,
        0,
        0,
        0,
        0,
        ui.hwnd,
        IDC_STATUS as _,
        hinst,
        std::ptr::null(),
    );
    SetWindowTheme(
        ui.hwnd_status,
        wide("DarkMode_Explorer").as_ptr(),
        std::ptr::null(),
    );
    set_status(ui, "Indexing…");
    layout(ui);
}

const fn LVM_SETEXTENDEDLISTVIEWSTYLE_ADDR() -> u32 {
    0x1036 // LVM_SETEXTENDEDLISTVIEWSTYLE
}

unsafe fn layout(ui: &mut Ui) {
    let mut rc: RECT = z();
    GetClientRect(ui.hwnd, &mut rc);
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    let sb_h = 26;
    SetWindowPos(
        ui.hwnd_edit,
        std::ptr::null_mut(),
        14,
        12,
        w - 28,
        34,
        0x0004,
    );
    SetWindowPos(
        ui.hwnd_list,
        std::ptr::null_mut(),
        14,
        56,
        w - 28,
        h - 56 - sb_h - 12,
        0x0004,
    );
    SetWindowPos(
        ui.hwnd_status,
        std::ptr::null_mut(),
        0,
        h - sb_h,
        w,
        sb_h,
        0x0004,
    );
}

unsafe fn set_status(ui: &Ui, text: &str) {
    let t = wide(text);
    SendMessageW(ui.hwnd_status, SB_SETTEXTW, 0, t.as_ptr() as LPARAM);
}

unsafe fn query_text(ui: &Ui) -> String {
    let mut buf = [0u16; 2048];
    let n = GetWindowTextW(ui.hwnd_edit, buf.as_mut_ptr(), 2048);
    crate::util::from_wide_slice(&buf[..n.max(0) as usize])
}

unsafe fn start_search(ui: &mut Ui) {
    let q = query_text(ui);
    let g = ui.gen.fetch_add(1, Ordering::AcqRel) + 1;
    let eng = Arc::clone(&ui.engine);
    let hwnd_u = ui.hwnd as usize;
    std::thread::spawn(move || {
        let parsed = crate::query::parse_query(&q);
        let idxs = if parsed.empty {
            Vec::new()
        } else {
            eng.search(&parsed)
        };
        PostMessageW(
            hwnd_u as HWND,
            WM_APP_SEARCH_DONE,
            0,
            Box::into_raw(Box::new((g, idxs))) as LPARAM,
        );
    });
    set_status(ui, "Searching…");
}

unsafe fn apply_results(ui: &mut Ui, g: u64, idxs: Vec<u32>) {
    if g != ui.gen.load(Ordering::Acquire) {
        return;
    }
    let n = idxs.len();
    *ui.results.lock().unwrap() = idxs;
    SendMessageW(ui.hwnd_list, LVM_DELETEALLITEMS, 0, 0);
    SendMessageW(ui.hwnd_list, LVM_SETITEMCOUNT, n, 1);
    let ms = ui.engine.last_search_ms.load(Ordering::Relaxed);
    let total = ui.total_indexed.load(Ordering::Relaxed);
    let mode = ui.engine.mode.lock().unwrap().clone();
    set_status(
        ui,
        &format!("{n} results · {ms} ms · {total} files indexed · {mode}"),
    );
    if n > 0 {
        let _ = ui.prefetch.send((0, n.min(60) as u32));
    }
}

fn path_for(ui: &mut Ui, idx: u32) -> String {
    let mut s = ui.engine.store.lock().unwrap();
    if (idx as usize) < s.entries.len() {
        s.path_of(idx)
    } else {
        String::new()
    }
}

unsafe fn open_path(path: &str) {
    let mut sei: SHELLEXECUTEINFOW = z();
    let w = wide(path);
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.lpFile = w.as_ptr();
    sei.nShow = SW_SHOWNORMAL as i32;
    ShellExecuteExW(&mut sei);
}

unsafe fn reveal_in_explorer(path: &str) {
    let mut sei: SHELLEXECUTEINFOW = z();
    let file = wide("explorer.exe");
    let params = wide(&format!("/select,\"{path}\""));
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.lpFile = file.as_ptr();
    sei.lpParameters = params.as_ptr();
    sei.nShow = SW_SHOWNORMAL as i32;
    ShellExecuteExW(&mut sei);
}

unsafe fn show_properties(path: &str) {
    let mut sei: SHELLEXECUTEINFOW = z();
    let verb = wide("properties");
    let file = wide(path);
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.nShow = SW_SHOWNORMAL as i32;
    ShellExecuteExW(&mut sei);
}

unsafe fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let units: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = units.len() * 2;
    if OpenClipboard(hwnd) == 0 {
        return;
    }
    EmptyClipboard();
    let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
    if !h.is_null() {
        let p = GlobalLock(h);
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(units.as_ptr(), p as *mut u16, units.len());
            GlobalUnlock(h);
            SetClipboardData(13, h); // CF_UNICODETEXT
        }
    }
    CloseClipboard();
}

unsafe fn icon_for(ui: &Ui, name: &str, is_dir: bool) -> i32 {
    let ext = if is_dir {
        String::new()
    } else {
        name.rfind('.')
            .map(|p| name[p..].to_lowercase())
            .unwrap_or_default()
    };
    if let Some(&i) = ui.icon_cache.lock().unwrap().get(&ext) {
        return i;
    }
    let attrs: u32 = if is_dir { 0x10 } else { 0x80 };
    let target = if is_dir {
        "folder"
    } else if ext.is_empty() {
        "file"
    } else {
        "x.ext"
    };
    let mut sfi: SHFILEINFOW = z();
    let r = SHGetFileInfoW(
        wide(target).as_ptr(),
        attrs,
        &mut sfi,
        std::mem::size_of::<SHFILEINFOW>() as u32,
        SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES,
    );
    let img = if r != 0 { sfi.iIcon } else { 0 };
    ui.icon_cache.lock().unwrap().insert(ext, img);
    img
}

unsafe fn selected_paths(ui: &mut Ui) -> Vec<String> {
    let mut out = Vec::new();
    let n_sel = SendMessageW(ui.hwnd_list, LVM_GETSELECTEDCOUNT, 0, 0);
    if n_sel == 0 {
        let item = SendMessageW(ui.hwnd_list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED);
        if item >= 0 {
            let idx = ui.results.lock().unwrap().get(item as usize).copied();
            if let Some(idx) = idx {
                out.push(path_for(ui, idx));
            }
        }
        return out;
    }
    let mut item: isize = -1;
    loop {
        item = SendMessageW(ui.hwnd_list, LVM_GETNEXTITEM, item as usize, LVNI_SELECTED);
        if item < 0 {
            break;
        }
        let idx = ui.results.lock().unwrap().get(item as usize).copied();
        if let Some(idx) = idx {
            out.push(path_for(ui, idx));
        }
    }
    out
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ui_ptr = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        as *mut Ui;
    match msg {
        WM_COMMAND => {
            let from = (wp & 0xFFFF) as u32; // id or control
            let code = ((wp >> 16) & 0xFFFF) as u32;
            if ui_ptr.is_null() {
                return 0;
            }
            let ui = &mut *ui_ptr;
            if from as usize == IDC_EDIT && code == EN_CHANGE {
                KillTimer(hwnd, TIMER_SEARCH);
                SetTimer(hwnd, TIMER_SEARCH, 180, None);
                return 0;
            }
            // context menu (100..) / tray menu (200..) commands
            let paths: Vec<String> = ui.ctx_paths.lock().unwrap().clone();
            match from {
                100 => {
                    for p in &paths {
                        open_path(p);
                    }
                }
                101 => {
                    if let Some(p) = paths.first() {
                        reveal_in_explorer(p);
                    }
                }
                102 => {
                    if !paths.is_empty() {
                        copy_to_clipboard(hwnd, &paths.join("\r\n"));
                    }
                }
                103 => {
                    if let Some(p) = paths.first() {
                        show_properties(p);
                    }
                }
                200 => toggle_window(ui),
                201 => {
                    let eng = Arc::clone(&ui.engine);
                    eng.start_background(Some(hwnd as isize), false);
                }
                202 => {
                    remove_tray(ui);
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            return 0;
        }
        WM_TIMER => {
            if wp == TIMER_SEARCH && !ui_ptr.is_null() {
                KillTimer(hwnd, TIMER_SEARCH);
                start_search(&mut *ui_ptr);
            } else if wp == TIMER_SAVE && !ui_ptr.is_null() {
                (*ui_ptr).engine.save_cache();
            }
            return 0;
        }
        WM_APP_SEARCH_DONE => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                let (g, idxs) = *Box::from_raw(lp as *mut (u64, Vec<u32>));
                apply_results(ui, g, idxs);
            }
            return 0;
        }
        WM_APP_INDEX => {
            if ui_ptr.is_null() {
                return 0;
            }
            let ui = &mut *ui_ptr;
            if wp == usize::MAX {
                let mode = ui.engine.mode.lock().unwrap().clone();
                let total = ui.total_indexed.load(Ordering::Relaxed);
                set_status(ui, &format!("Index ready · {total} files · {mode}"));
                start_search(ui);
            } else {
                ui.total_indexed.store(wp as u64, Ordering::Relaxed);
                let mode = ui.engine.mode.lock().unwrap().clone();
                set_status(
                    ui,
                    &format!(
                        "Indexing… {wp} files · {}",
                        if mode.is_empty() { "starting" } else { &mode }
                    ),
                );
            }
            return 0;
        }
        WM_APP_MONITOR => {
            if !ui_ptr.is_null() {
                KillTimer(hwnd, TIMER_SEARCH);
                SetTimer(hwnd, TIMER_SEARCH, 300, None);
            }
            return 0;
        }
        WM_APP_META => {
            if !ui_ptr.is_null() {
                RedrawWindow(
                    (*ui_ptr).hwnd_list,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0x0085, // RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW
                );
            }
            return 0;
        }
        WM_APP_SORT_DONE => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                let sorted = *Box::from_raw(lp as *mut Vec<u32>);
                *ui.results.lock().unwrap() = sorted;
                let n = ui.results.lock().unwrap().len();
                SendMessageW(ui.hwnd_list, LVM_SETITEMCOUNT, n, 1);
                InvalidateRect(ui.hwnd_list, std::ptr::null(), 1);
                set_status(ui, &format!("{n} results (sorted)"));
            }
            return 0;
        }
        WM_NOTIFY => {
            if ui_ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let ui = &mut *ui_ptr;
            let nm = lp as *const NMHDR;
            if (*nm).hwndFrom == ui.hwnd_list {
                match (*nm).code as u32 {
                    LVN_GETDISPINFOW => {
                        let di = lp as *mut NMLVDISPINFOW;
                        let item = (*di).item.iItem as usize;
                        let col = (*di).item.iSubItem;
                        let flags = (*di).item.mask;
                        let idx = ui.results.lock().unwrap().get(item).copied();
                        let Some(idx) = idx else { return 0 };
                        let (name, vol, frn, is_dir, path) = {
                            let s = ui.engine.store.lock().unwrap();
                            if (idx as usize) >= s.entries.len() {
                                return 0;
                            }
                            let e = &s.entries[idx as usize];
                            (
                                e.name.to_string(),
                                e.vol,
                                e.frn,
                                e.is_dir(),
                                s.path_of_nocache(idx),
                            )
                        };
                        if flags & LVIF_TEXT != 0 {
                            let text = match col {
                                0 => name.clone(),
                                1 => path,
                                2 | 3 => {
                                    let m = ui.engine.meta.get(vol, frn);
                                    match m {
                                        Some(m) if m.ok => {
                                            if col == 2 {
                                                if m.is_dir {
                                                    String::new()
                                                } else {
                                                    fmt_size(m.size)
                                                }
                                            } else {
                                                fmt_filetime(m.mtime_ft)
                                            }
                                        }
                                        _ => {
                                            let _ =
                                                ui.prefetch.send((item as u32, item as u32 + 1));
                                            "…".to_string()
                                        }
                                    }
                                }
                                _ => String::new(),
                            };
                            let dst = (*di).item.pszText;
                            let cap = (*di).item.cchTextMax.max(0) as usize;
                            let units: Vec<u16> =
                                text.encode_utf16().take(cap.saturating_sub(1)).collect();
                            if cap > 0 {
                                for (i, u) in units.iter().enumerate() {
                                    *dst.add(i) = *u;
                                }
                                *dst.add(units.len()) = 0;
                            }
                        }
                        if flags & LVIF_IMAGE != 0 {
                            (*di).item.iImage = icon_for(ui, &name, is_dir);
                        }
                        return 0;
                    }
                    NM_DBLCLK => {
                        let nmv = lp as *const NMLISTVIEW;
                        let idx = ui
                            .results
                            .lock()
                            .unwrap()
                            .get((*nmv).iItem as usize)
                            .copied();
                        if let Some(idx) = idx {
                            let p = path_for(ui, idx);
                            if !p.is_empty() {
                                open_path(&p);
                            }
                        }
                        return 1;
                    }
                    LVN_COLUMNCLICK => {
                        let nmv = lp as *const NMLISTVIEW;
                        on_column_click(ui, (*nmv).iSubItem);
                        return 0;
                    }
                    _ => {}
                }
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_CONTEXTMENU => {
            if !ui_ptr.is_null() && wp as isize == (*ui_ptr).hwnd_list as isize {
                context_menu(&mut *ui_ptr, lp);
                return 0;
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        WM_CTLCOLOREDIT => {
            if ui_ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let ui = &mut *ui_ptr;
            let hdc = wp as windows_sys::Win32::Graphics::Gdi::HDC;
            SetTextColor(hdc, TEXT);
            SetBkColor(hdc, EDIT_BG);
            if ui.hbr_panel == 0 {
                ui.hbr_panel = CreateSolidBrush(EDIT_BG) as usize;
            }
            return ui.hbr_panel as LRESULT;
        }
        WM_SIZE => {
            if !ui_ptr.is_null() {
                layout(&mut *ui_ptr);
            }
            return 0;
        }
        WM_CLOSE => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if ui.want_tray {
                    add_tray(ui);
                    ShowWindow(hwnd, SW_HIDE);
                    return 0;
                }
            }
            DestroyWindow(hwnd);
            return 0;
        }
        WM_TRAY => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if lp & 0x203 == 0x203 || lp & 0x202 == 0x202 {
                    toggle_window(ui);
                } else if lp & 0x205 == 0x205 {
                    tray_menu(hwnd, ui);
                }
            }
            return 0;
        }
        WM_DESTROY => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                remove_tray(ui);
                if ui.hfont_big != 0 {
                    DeleteObject(ui.hfont_big as _);
                }
                if ui.hfont_list != 0 {
                    DeleteObject(ui.hfont_list as _);
                }
                drop(Box::from_raw(ui_ptr));
                windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    hwnd,
                    GWLP_USERDATA,
                    0,
                );
            }
            PostQuitMessage(0);
            return 0;
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn toggle_window(ui: &mut Ui) {
    let visible = windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(ui.hwnd) != 0;
    if visible {
        ShowWindow(ui.hwnd, SW_HIDE);
    } else {
        ShowWindow(ui.hwnd, SW_SHOW);
        SetForegroundWindow(ui.hwnd);
        SetFocus(ui.hwnd_edit);
    }
}

unsafe fn add_tray(ui: &mut Ui) {
    if ui.tray_added {
        return;
    }
    let mut nid: NOTIFYICONDATAW = z();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = ui.hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = windows_sys::Win32::UI::WindowsAndMessaging::LoadIconW(
        GetModuleHandleW(std::ptr::null()),
        32512 as *const u16,
    );
    let tip = wide("everything-rs — click to toggle");
    for (i, u) in tip.iter().take(127).enumerate() {
        nid.szTip[i] = *u;
    }
    if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
        ui.tray_added = true;
    }
}

unsafe fn remove_tray(ui: &mut Ui) {
    if !ui.tray_added {
        return;
    }
    let mut nid: NOTIFYICONDATAW = z();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = ui.hwnd;
    nid.uID = 1;
    Shell_NotifyIconW(NIM_DELETE, &nid);
    ui.tray_added = false;
}

unsafe fn tray_menu(hwnd: HWND, _ui: &mut Ui) {
    let menu = CreatePopupMenu();
    AppendMenuW(menu, MF_STRING, 200, wide("Show everything-rs").as_ptr());
    AppendMenuW(menu, MF_STRING, 201, wide("Rebuild index (F5)").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(menu, MF_STRING, 202, wide("Exit").as_ptr());
    let mut pt: POINT = z();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
    DestroyMenu(menu);
}

unsafe fn context_menu(ui: &mut Ui, lp: LPARAM) {
    let x = (lp as u32 & 0xFFFF) as i16 as i32;
    let y = ((lp as u32) >> 16) as i16 as i32;
    let paths = selected_paths(ui);
    if paths.is_empty() {
        return;
    }
    *ui.ctx_paths.lock().unwrap() = paths;
    let menu = CreatePopupMenu();
    AppendMenuW(menu, MF_STRING, 100, wide("Open").as_ptr());
    AppendMenuW(menu, MF_STRING, 101, wide("Show in Explorer").as_ptr());
    AppendMenuW(menu, MF_STRING, 102, wide("Copy full path(s)").as_ptr());
    AppendMenuW(menu, MF_STRING, 103, wide("Properties").as_ptr());
    SetForegroundWindow(ui.hwnd);
    TrackPopupMenu(menu, TPM_RIGHTBUTTON, x, y, 0, ui.hwnd, std::ptr::null());
    DestroyMenu(menu);
}

unsafe fn on_column_click(ui: &mut Ui, col: i32) {
    if ui.sort_col == col {
        ui.sort_asc = !ui.sort_asc;
    } else {
        ui.sort_col = col;
        ui.sort_asc = col != 2 && col != 3; // size/date default to newest/largest first
    }
    let names = ["Name", "Path", "Size", "Date modified"];
    for (n, nm) in names.iter().enumerate() {
        let arrow = if n as i32 == col {
            if ui.sort_asc {
                "  ▲"
            } else {
                "  ▼"
            }
        } else {
            ""
        };
        let mut text = wide(&format!("{nm}{arrow}"));
        let mut lvc: LVCOLUMNW = z();
        lvc.mask = LVCF_TEXT;
        lvc.pszText = text.as_mut_ptr();
        SendMessageW(ui.hwnd_list, LVM_SETCOLUMNW, n, &lvc as *const _ as LPARAM);
    }
    let snapshot: Vec<u32> = ui.results.lock().unwrap().clone();
    if snapshot.is_empty() {
        return;
    }
    let asc = ui.sort_asc;
    let eng = Arc::clone(&ui.engine);
    let hwnd_u = ui.hwnd as usize;
    set_status(ui, "Sorting… fetching file details");
    std::thread::spawn(move || {
        let sorted = match col {
            0 => {
                let s = eng.store.lock().unwrap();
                let mut v = snapshot;
                v.sort_by(|a, b| {
                    let (xa, xb) = (&s.entries[*a as usize].lc, &s.entries[*b as usize].lc);
                    if asc {
                        xa.cmp(xb)
                    } else {
                        xb.cmp(xa)
                    }
                });
                v
            }
            1 => {
                let mut s = eng.store.lock().unwrap();
                let mut keyed: Vec<(String, u32)> =
                    snapshot.iter().map(|&i| (s.path_of(i), i)).collect();
                keyed.sort_by(|a, b| if asc { a.0.cmp(&b.0) } else { b.0.cmp(&a.0) });
                keyed.into_iter().map(|x| x.1).collect()
            }
            2 => {
                let mut v = eng.sort_by_meta(&snapshot, false);
                if asc {
                    v.reverse();
                }
                v
            }
            _ => {
                let mut v = eng.sort_by_meta(&snapshot, true);
                if asc {
                    v.reverse();
                }
                v
            }
        };
        PostMessageW(
            hwnd_u as HWND,
            WM_APP_SORT_DONE,
            0,
            Box::into_raw(Box::new(sorted)) as LPARAM,
        );
    });
}
