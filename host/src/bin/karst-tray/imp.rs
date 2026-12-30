//! karst-tray: the Karst icon next to the clock.
//!
//! A click on it opens a menu to start or stop Karst and to pair a new phone, which shows a
//! QR code for the phone's camera. Where Karst is installed as a Windows service the menu
//! starts and stops that service (Windows asks for permission); otherwise it runs karstd
//! itself, in the background.


use karst::*;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ICON: &[u8] = include_bytes!("../../../../assets/icon/windows/karst.ico");
const NO_WINDOW: u32 = 0x0800_0000;
const WM_TRAY: u32 = WM_APP + 1;
const SERVICE: &str = "Karst";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

// The colours of the Karst icon.
const STONE: u32 = rgb(0x15, 0x19, 0x1E);
const SAND: u32 = rgb(0xE8, 0xED, 0xF2);

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | g << 8 | b << 16
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn folder() -> PathBuf {
    std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)).unwrap_or_default()
}

fn message(text: &str) {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide("Karst").as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

/// What the icon did, for when it is gone and nobody knows why. Kept short.
fn note(text: &str) {
    use std::io::Write;
    let Some(local) = std::env::var_os("LOCALAPPDATA") else { return };
    let dir = PathBuf::from(local).join("Karst");
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("tray.log");
    if std::fs::metadata(&file).map(|m| m.len() > 64_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&file);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "{:02}:{:02}:{:02}Z {} (v{}, process {}) {text}", now / 3600 % 24, now / 60 % 60, now % 60, now / 86400, env!("CARGO_PKG_VERSION"), std::process::id());
    }
}

// ── Starting and stopping ─────────────────────────────────────────────────────

fn running() -> bool {
    ask_karstd("ping").is_some()
}

fn sc(args: &[&str]) -> String {
    std::process::Command::new("sc").args(args).creation_flags(NO_WINDOW).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// True when Karst is installed as a Windows service whose program is still there.
fn has_service() -> bool {
    let config = sc(&["qc", SERVICE]);
    let Some(line) = config.lines().find(|l| l.contains("BINARY_PATH_NAME")) else { return false };
    let path = line.split_once(':').map(|(_, p)| p.trim()).unwrap_or("");
    let exe = path.trim_start_matches('"').split('"').next().unwrap_or("");
    std::path::Path::new(exe).exists()
}

/// Starts or stops the service. That takes an administrator, so Windows asks first.
fn service(verb: &str) {
    let args = wide(&format!("{verb} {SERVICE}"));
    unsafe { ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide("sc.exe").as_ptr(), args.as_ptr(), null(), SW_HIDE) };
}

fn start() {
    if has_service() {
        return service("start");
    }
    let exe = folder().join("karstd.exe");
    let log = (|| {
        let dir = data_dir().join("logs");
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::OpenOptions::new().create(true).append(true).open(dir.join("karstd.log")).ok()
    })();
    let mut cmd = std::process::Command::new(&exe);
    cmd.creation_flags(NO_WINDOW).stdin(std::process::Stdio::null());
    if let Some(log) = log {
        if let Ok(copy) = log.try_clone() {
            cmd.stdout(log).stderr(copy);
        }
    }
    if cmd.spawn().is_err() {
        message(&format!("Karst could not be started: {} is missing.", exe.display()));
    }
}

fn stop() {
    if sc(&["query", SERVICE]).contains("RUNNING") {
        return service("stop");
    }
    let _ = std::process::Command::new("taskkill").args(["/f", "/im", "karstd.exe"]).creation_flags(NO_WINDOW).status();
}

// ── Starting with Windows ─────────────────────────────────────────────────────

fn starts_with_windows() -> bool {
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide("Karst").as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0 }
}

fn set_starts_with_windows(on: bool) {
    unsafe {
        if on {
            let value = wide(&format!("\"{}\"", std::env::current_exe().unwrap_or_default().display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide("Karst").as_ptr(), REG_SZ, value.as_ptr() as *const c_void, (value.len() * 2) as u32);
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide("Karst").as_ptr());
        }
    }
}

// ── The icon and its menu ─────────────────────────────────────────────────────

/// Picks the picture in the icon file that fits the wanted size best.
unsafe fn load_icon(size: i32) -> HICON {
    let count = u16::from_le_bytes([ICON[4], ICON[5]]) as usize;
    let mut best: Option<(i32, usize, usize)> = None;
    for i in 0..count {
        let e = &ICON[6 + 16 * i..];
        let width = if e[0] == 0 { 256 } else { e[0] as i32 };
        let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let at = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let better = match best {
            None => true,
            Some((w, _, _)) => (width >= size && (w < size || width < w)) || (width < size && w < size && width > w),
        };
        if better {
            best = Some((width, at, len));
        }
    }
    let Some((_, at, len)) = best else { return null_mut() };
    CreateIconFromResourceEx(ICON[at..].as_ptr(), len as u32, 1, 0x0003_0000, size, size, 0)
}

/// Whether the icon is in the taskbar. Windows may refuse it while the taskbar is busy.
static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe fn tray(hwnd: HWND, action: u32) -> bool {
    let mut data: NOTIFYICONDATAW = zeroed();
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = load_icon(GetSystemMetrics(SM_CXSMICON));
    for (i, c) in "Karst".encode_utf16().enumerate() {
        data.szTip[i] = c;
    }
    let done = Shell_NotifyIconW(action, &data) != 0;
    if action == NIM_ADD {
        SHOWN.store(done, std::sync::atomic::Ordering::Relaxed);
    }
    done
}

const M_STATE: usize = 1;
const M_TOGGLE: usize = 2;
const M_PAIR: usize = 3;
const M_AUTO: usize = 4;
const M_EXIT: usize = 5;
const M_UPDATE: usize = 6;
const M_SERVICES: usize = 7;
const M_DEVICES: usize = 8;

unsafe fn menu(hwnd: HWND) {
    let on = running();
    let menu = CreatePopupMenu();
    let add = |flags: u32, id: usize, text: &str| {
        AppendMenuW(menu, flags, id, wide(text).as_ptr());
    };
    add(MF_STRING | MF_GRAYED, M_STATE, if on { "Karst is running" } else { "Karst is stopped" });
    add(MF_SEPARATOR, 0, "");
    add(MF_STRING, M_TOGGLE, if on { "Stop Karst" } else { "Start Karst" });
    add(MF_STRING, M_PAIR, "Pair a new phone…");
    add(MF_STRING, M_DEVICES, "Paired devices…");
    add(MF_STRING, M_SERVICES, "Services…");
    add(MF_SEPARATOR, 0, "");
    add(MF_STRING | if starts_with_windows() { MF_CHECKED } else { 0 }, M_AUTO, "Start with Windows");
    add(MF_STRING, M_UPDATE, "Check for updates");
    add(MF_STRING, M_EXIT, "Close this menu icon");
    add(MF_SEPARATOR, 0, "");
    add(MF_STRING | MF_GRAYED, M_STATE, concat!("Karst v", env!("CARGO_PKG_VERSION")));
    let mut at = POINT { x: 0, y: 0 };
    GetCursorPos(&mut at);
    // Without these two a menu from the taskbar does not close when clicked beside it.
    SetForegroundWindow(hwnd);
    let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, at.x, at.y, 0, hwnd, null()) as usize;
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
    match picked {
        M_TOGGLE if on => stop(),
        M_TOGGLE => start(),
        M_PAIR => pair(),
        M_SERVICES => services(),
        M_DEVICES => devices(),
        M_AUTO => set_starts_with_windows(!starts_with_windows()),
        M_UPDATE => check_for_updates(),
        M_EXIT => {
            DestroyWindow(hwnd);
        }
        _ => {}
    }
}

/// Asks the server whether there is a newer Karst, and has it fetched when there is.
fn check_for_updates() {
    // The answer may take a few seconds, and the menu must not hang for it.
    std::thread::spawn(|| {
        let (found, text) = karst::update::check(&folder());
        if found && ask_karstd("update").is_none() {
            return message("A newer Karst is available. Start Karst and it will install itself.");
        }
        message(&text);
    });
}

// ── A new icon after an update ────────────────────────────────────────────────

/// What says "only one icon"; let go before the new one starts.
static ONLY_ONE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STARTED_AS: Mutex<Option<(u64, std::time::SystemTime)>> = Mutex::new(None);
const TIMER: usize = 1;

/// The size and date of the program this icon was started from, as it is on disk now.
fn own_file() -> Option<(u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(folder().join("karst-tray.exe")).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// How often a new icon was started without it taking over.
static TRIED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// An update changes this program on disk while the old one keeps running. Once Karst is
/// back, the icon starts the new one. This one stays until the new one has its icon up and
/// tells it to leave: a new program that does not start must not leave the taskbar empty.
unsafe fn renew(hwnd: HWND) {
    if !SHOWN.load(std::sync::atomic::Ordering::Relaxed) && tray(hwnd, NIM_ADD) {
        note("the icon is in the taskbar now");
    }
    let now = own_file();
    if now.is_none() || now == *STARTED_AS.lock().unwrap() || !running() {
        return;
    }
    let tried = TRIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if tried >= 5 {
        note("the new icon did not take over after five starts; this one stays");
        *STARTED_AS.lock().unwrap() = now;
        TRIED.store(0, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    match std::process::Command::new(folder().join("karst-tray.exe")).arg("--replace").spawn() {
        Ok(child) => note(&format!("the program changed on disk: started the new icon (process {})", child.id())),
        Err(e) => note(&format!("the program changed on disk, but the new icon did not start: {e}")),
    }
}

/// Tells every other Karst icon of this person to leave.
unsafe fn dismiss_others(own: HWND) -> u32 {
    let class = wide("KarstTray");
    let (mut found, mut after) = (0, null_mut());
    loop {
        after = FindWindowExW(null_mut(), after, class.as_ptr(), null());
        if after.is_null() {
            return found;
        }
        if after != own {
            PostMessageW(after, WM_CLOSE, 0, 0);
            found += 1;
        }
    }
}

static TASKBAR_CREATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY if matches!(l as u32, WM_LBUTTONUP | WM_RBUTTONUP | WM_CONTEXTMENU) => menu(hwnd),
        WM_TIMER if w == TIMER => renew(hwnd),
        WM_DESTROY => {
            tray(hwnd, NIM_DELETE);
            note("leaving");
            PostQuitMessage(0);
        }
        // Windows is signing out or shutting down.
        WM_ENDSESSION if w != 0 => note("Windows is ending the session"),
        // Windows restarted the taskbar: the icon has to be put back.
        m if m != 0 && m == TASKBAR_CREATED.load(std::sync::atomic::Ordering::Relaxed) => {
            let done = tray(hwnd, NIM_ADD);
            note(if done { "the taskbar started again: icon put back" } else { "the taskbar started again, but it refused the icon; trying again" });
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

// ── The pairing window ────────────────────────────────────────────────────────

/// The pairing code that the open window shows.
static CODE: Mutex<String> = Mutex::new(String::new());
const C_COPY: i32 = 110;

fn pair() {
    pair_within(0)
}

/// Right after an install karstd has only just started and may not know its relay yet: the
/// code is asked for until it comes, for at most this many seconds.
fn pair_within(seconds: u32) {
    let mut code = None;
    for round in 0..=seconds * 2 {
        code = ask_karstd("pair").filter(|c| !c.starts_with("error"));
        if code.is_some() || round == seconds * 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    if code.is_none() && !running() {
        return message("Karst is stopped. Start it first, then pair your phone.");
    }
    let Some(code) = code else {
        return message("Karst could not make a pairing code. Please try again.");
    };
    *CODE.lock().unwrap() = code;
    unsafe {
        let class = wide("KarstPair");
        let old = FindWindowW(class.as_ptr(), null());
        if !old.is_null() {
            SetWindowTextW(GetDlgItem(old, C_COPY), wide("Copy code").as_ptr());
            InvalidateRect(old, null(), 1);
            SetForegroundWindow(old);
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let hwnd = CreateWindowExW(0, class.as_ptr(), wide("Pair a new phone").as_ptr(), style, CW_USEDEFAULT, CW_USEDEFAULT, 400, 560, null_mut(), null_mut(), GetModuleHandleW(null()), null());
        // Sized for the screen it opened on, and put in the middle of it.
        let s = GetDpiForWindow(hwnd) as i32;
        // The code as text, for a phone that is somewhere else.
        let font = CreateFontW(-13 * s / 96, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
        let button = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("Copy code").as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP, 130 * s / 96, 452 * s / 96, 120 * s / 96, 30 * s / 96, hwnd, C_COPY as isize as HMENU, GetModuleHandleW(null()), null());
        SendMessageW(button, WM_SETFONT, font as WPARAM, 1);
        SetPropW(hwnd, wide("font").as_ptr(), font as HANDLE);
        let mut r = RECT { left: 0, top: 0, right: 380 * s / 96, bottom: 500 * s / 96 };
        AdjustWindowRectEx(&mut r, style, 0, 0);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        // On top of everything: Windows does not let a menu icon bring its window to the front.
        SetWindowPos(hwnd, HWND_TOPMOST, (GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2, w, h, 0);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

unsafe fn text(dc: HDC, s: &str, size: i32, bold: bool, r: &mut RECT) {
    let font = CreateFontW(-size, 0, 0, 0, if bold { 600 } else { 400 }, 0, 0, 0, 0, 0, 0, 5 /* ClearType */, 0, wide("Segoe UI").as_ptr());
    let old = SelectObject(dc, font);
    DrawTextW(dc, wide(s).as_ptr(), -1, r, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
    SelectObject(dc, old);
    DeleteObject(font);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut client: RECT = zeroed();
    GetClientRect(hwnd, &mut client);
    let u = |v: i32| v * GetDpiForWindow(hwnd) as i32 / 96;
    let stone = CreateSolidBrush(STONE);
    FillRect(dc, &client, stone);
    DeleteObject(stone);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, SAND);
    let mut r = RECT { left: u(24), top: u(22), right: client.right - u(24), bottom: u(80) };
    text(dc, "Open Karst on your phone and scan this code.", u(19), true, &mut r);

    // The code on a white card, with the quiet border a camera needs around it.
    let code = CODE.lock().unwrap().clone();
    if let Ok(qr) = qrcode::QrCode::new(format!("karst:{code}").as_bytes()) {
        let n = qr.width() as i32;
        let card = u(300);
        let cell = (card - u(24)) / n;
        let (left, top) = ((client.right - card) / 2, u(86));
        let white = CreateSolidBrush(rgb(255, 255, 255));
        FillRect(dc, &RECT { left, top, right: left + card, bottom: top + card }, white);
        DeleteObject(white);
        let dark = CreateSolidBrush(STONE);
        let (x0, y0) = (left + (card - cell * n) / 2, top + (card - cell * n) / 2);
        for (i, c) in qr.to_colors().iter().enumerate() {
            if *c == qrcode::Color::Dark {
                let (x, y) = (x0 + (i as i32 % n) * cell, y0 + (i as i32 / n) * cell);
                FillRect(dc, &RECT { left: x, top: y, right: x + cell, bottom: y + cell }, dark);
            }
        }
        DeleteObject(dark);
    }
    let mut r = RECT { left: u(24), top: u(398), right: client.right - u(24), bottom: u(424) };
    text(dc, &format!("This code is valid for {PAIRING_MINUTES} minutes."), u(15), false, &mut r);
    let mut r = RECT { left: u(24), top: u(424), right: client.right - u(24), bottom: u(450) };
    text(dc, "Phone somewhere else? Send the code as text.", u(13), false, &mut r);
    EndPaint(hwnd, &ps);
}

unsafe fn copy(hwnd: HWND, s: &str) {
    let w = wide(s);
    if OpenClipboard(hwnd) == 0 {
        return;
    }
    EmptyClipboard();
    let mem = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
    let to = GlobalLock(mem) as *mut u16;
    if !to.is_null() {
        std::ptr::copy_nonoverlapping(w.as_ptr(), to, w.len());
        GlobalUnlock(mem);
        SetClipboardData(13 /* CF_UNICODETEXT */, mem as HANDLE);
    }
    CloseClipboard();
}

unsafe extern "system" fn pair_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => paint(hwnd),
        WM_COMMAND if (w & 0xFFFF) as i32 == C_COPY => {
            copy(hwnd, &CODE.lock().unwrap().clone());
            SetWindowTextW(GetDlgItem(hwnd, C_COPY), wide("Copied").as_ptr());
        }
        WM_DESTROY => {
            let font = RemovePropW(hwnd, wide("font").as_ptr());
            if !font.is_null() {
                DeleteObject(font as HGDIOBJ);
            }
        }
        WM_ERASEBKGND => return 1,
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

// ── The services window ───────────────────────────────────────────────────────
//
// What the paired devices may reach through this computer: the list, and a line to add to
// it. karstd keeps the list; this window only asks it.

const C_LIST: i32 = 101;
const C_REMOVE: i32 = 102;
const C_NEW: i32 = 111;
const C_UP: i32 = 112;
const C_DOWN: i32 = 113;
const C_NAME: i32 = 103;
const C_URL: i32 = 104;
const C_ADD: i32 = 105;
const C_DIR: i32 = 106;

/// The open services window, for the keys that move between its fields.
static SERVICES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The list as the window shows it.
static LISTED: Mutex<Vec<Service>> = Mutex::new(Vec::new());

/// karstd's answer, or why there is none, in words for a message box.
fn ask_services(request: &str) -> Result<String, String> {
    match ask_karstd(request) {
        None => Err("Karst is stopped.".into()),
        Some(reply) if reply == "error" => Err("Karst update required.".into()),
        Some(reply) => match reply.strip_prefix("error ") {
            // karstd's reasons start small, as they do in the terminal.
            Some(why) => {
                let mut letters = why.chars();
                Err(letters.next().map(|c| c.to_uppercase().collect::<String>() + letters.as_str() + ".").unwrap_or_default())
            }
            None => Ok(reply),
        },
    }
}

fn services() {
    if !running() {
        return message("Karst is stopped. Start it first.");
    }
    unsafe {
        let class = wide("KarstServices");
        let old = FindWindowW(class.as_ptr(), null());
        if !old.is_null() {
            fill(old);
            SetForegroundWindow(old);
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let hwnd = CreateWindowExW(0, class.as_ptr(), wide("Karst services").as_ptr(), style, CW_USEDEFAULT, CW_USEDEFAULT, 460, 440, null_mut(), null_mut(), GetModuleHandleW(null()), null());
        if hwnd.is_null() {
            return;
        }
        let s = GetDpiForWindow(hwnd) as i32;
        let px = |n: i32| n * s / 96;
        let font = CreateFontW(-px(12), 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
        let child = |class: &str, text: &str, style: u32, ex: u32, id: i32, x: i32, y: i32, w: i32, h: i32| {
            let c = CreateWindowExW(ex, wide(class).as_ptr(), wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | style, px(x), px(y), px(w), px(h), hwnd, id as isize as HMENU, GetModuleHandleW(null()), null());
            SendMessageW(c, WM_SETFONT, font as WPARAM, 1);
            c
        };
        let tab = WS_TABSTOP;
        child("STATIC", "Reachable from paired devices through this computer.", 0, 0, 0, 16, 14, 408, 18);
        child("LISTBOX", "", tab | WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32, WS_EX_CLIENTEDGE, C_LIST, 16, 40, 408, 170);
        child("BUTTON", "Up", tab, 0, C_UP, 16, 218, 60, 28);
        child("BUTTON", "Down", tab, 0, C_DOWN, 82, 218, 60, 28);
        child("BUTTON", "New", tab, 0, C_NEW, 236, 218, 90, 28);
        child("BUTTON", "Remove", tab, 0, C_REMOVE, 334, 218, 90, 28);
        child("STATIC", "Name", 0, 0, 0, 16, 266, 70, 18);
        let name = child("EDIT", "", tab | ES_AUTOHSCROLL as u32, WS_EX_CLIENTEDGE, C_NAME, 90, 262, 334, 24);
        child("STATIC", "Address", 0, 0, 0, 16, 298, 70, 18);
        let url = child("EDIT", "", tab | ES_AUTOHSCROLL as u32, WS_EX_CLIENTEDGE, C_URL, 90, 294, 334, 24);
        child("STATIC", "http://, https://, ssh:// or tcp://host:port", 0, 0, 0, 90, 322, 334, 18);
        child("STATIC", "terminal: or terminal:command", 0, 0, 0, 90, 340, 334, 18);
        child("STATIC", "Start in", 0, 0, 0, 16, 370, 70, 18);
        let dir = child("EDIT", "", tab | ES_AUTOHSCROLL as u32, WS_EX_CLIENTEDGE, C_DIR, 90, 366, 334, 24);
        child("BUTTON", "Add", tab | BS_DEFPUSHBUTTON as u32, 0, C_ADD, 236, 402, 90, 28);
        child("BUTTON", "Close", tab, 0, 2, 334, 402, 90, 28);
        SendMessageW(dir, 0x00C5 /* EM_LIMITTEXT */, 300, 0);
        SendMessageW(dir, windows_sys::Win32::UI::Controls::EM_SETCUEBANNER, 0, wide("Terminal folder, optional").as_ptr() as LPARAM);
        SendMessageW(name, 0x00C5 /* EM_LIMITTEXT */, 60, 0);
        SendMessageW(url, 0x00C5 /* EM_LIMITTEXT */, 500, 0);
        SendMessageW(name, windows_sys::Win32::UI::Controls::EM_SETCUEBANNER, 0, wide("Home Assistant").as_ptr() as LPARAM);
        SendMessageW(url, windows_sys::Win32::UI::Controls::EM_SETCUEBANNER, 0, wide("http://192.168.1.10:8123").as_ptr() as LPARAM);
        SetPropW(hwnd, wide("font").as_ptr(), font as HANDLE);
        fill(hwnd);
        let mut r = RECT { left: 0, top: 0, right: px(440), bottom: px(446) };
        AdjustWindowRectEx(&mut r, style, 0, 0);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        // On top of everything: Windows does not let a menu icon bring its window to the front.
        SetWindowPos(hwnd, HWND_TOPMOST, (GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2, w, h, 0);
        SERVICES.store(hwnd as usize, std::sync::atomic::Ordering::Relaxed);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(name);
    }
}

/// Reads the list from karstd and shows it.
unsafe fn fill(hwnd: HWND) {
    let list: Vec<Service> = ask_services("services").ok().and_then(|reply| serde_json::from_str(&reply).ok()).unwrap_or_default();
    let shown = GetDlgItem(hwnd, C_LIST);
    SendMessageW(shown, LB_RESETCONTENT, 0, 0);
    for service in &list {
        SendMessageW(shown, LB_ADDSTRING, 0, wide(&format!("{}  —  {}{}", service.name, service.url, if service.dir.is_empty() { String::new() } else { format!("  in {}", service.dir) })).as_ptr() as LPARAM);
    }
    *LISTED.lock().unwrap() = list;
    picked(hwnd);
}

/// The service that is picked in the list, if one is.
unsafe fn picked_service(hwnd: HWND) -> Option<Service> {
    let at = SendMessageW(GetDlgItem(hwnd, C_LIST), LB_GETCURSEL, 0, 0);
    usize::try_from(at).ok().and_then(|i| LISTED.lock().unwrap().get(i).cloned())
}

/// A service picked in the list is in the fields, to be changed and saved. Without one the
/// fields are for a new service.
unsafe fn picked(hwnd: HWND) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    let service = picked_service(hwnd);
    EnableWindow(GetDlgItem(hwnd, C_REMOVE), service.is_some() as i32);
    EnableWindow(GetDlgItem(hwnd, C_NEW), service.is_some() as i32);
    let (at, last) = (SendMessageW(GetDlgItem(hwnd, C_LIST), LB_GETCURSEL, 0, 0), LISTED.lock().unwrap().len() as isize - 1);
    EnableWindow(GetDlgItem(hwnd, C_UP), (service.is_some() && at > 0) as i32);
    EnableWindow(GetDlgItem(hwnd, C_DOWN), (service.is_some() && at < last) as i32);
    SetWindowTextW(GetDlgItem(hwnd, C_ADD), wide(if service.is_some() { "Save" } else { "Add" }).as_ptr());
    if let Some(s) = service {
        SetWindowTextW(GetDlgItem(hwnd, C_NAME), wide(&s.name).as_ptr());
        SetWindowTextW(GetDlgItem(hwnd, C_URL), wide(&s.url).as_ptr());
        SetWindowTextW(GetDlgItem(hwnd, C_DIR), wide(&s.dir).as_ptr());
    }
}

/// Nothing picked and empty fields: ready for a new service.
unsafe fn fresh(hwnd: HWND) {
    SendMessageW(GetDlgItem(hwnd, C_LIST), LB_SETCURSEL, usize::MAX, 0);
    for id in [C_NAME, C_URL, C_DIR] {
        SetWindowTextW(GetDlgItem(hwnd, id), wide("").as_ptr());
    }
    picked(hwnd);
    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(GetDlgItem(hwnd, C_NAME));
}

unsafe fn typed(hwnd: HWND, id: i32) -> String {
    let field = GetDlgItem(hwnd, id);
    let mut buf = vec![0u16; GetWindowTextLengthW(field) as usize + 1];
    let n = GetWindowTextW(field, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
    String::from_utf16_lossy(&buf[..n]).trim().to_string()
}

unsafe fn problem(hwnd: HWND, text: &str) {
    MessageBoxW(hwnd, wide(text).as_ptr(), wide("Karst").as_ptr(), MB_OK | MB_ICONWARNING);
}

unsafe fn add_service(hwnd: HWND) {
    let (name, url, dir) = (typed(hwnd, C_NAME), typed(hwnd, C_URL), typed(hwnd, C_DIR));
    if name.is_empty() || url.is_empty() {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(GetDlgItem(hwnd, if name.is_empty() { C_NAME } else { C_URL }));
        return;
    }
    // With a service picked its entry is changed; otherwise a new one is added.
    let request = match picked_service(hwnd) {
        Some(old) => format!("service-change {}", serde_json::json!({ "id": old.id, "name": name, "url": url, "dir": dir })),
        None => format!("service-add {}", serde_json::json!({ "name": name, "url": url, "dir": dir })),
    };
    match ask_services(&request) {
        Ok(_) => {
            fill(hwnd);
            fresh(hwnd);
        }
        Err(why) => problem(hwnd, &why),
    }
}

/// Moves the picked service one place up or down, and keeps it picked.
unsafe fn move_service(hwnd: HWND, by: i64) {
    let Some(service) = picked_service(hwnd) else { return };
    if let Err(why) = ask_services(&format!("service-move {}", serde_json::json!({ "id": service.id, "by": by }))) {
        problem(hwnd, &why);
    }
    fill(hwnd);
    if let Some(at) = LISTED.lock().unwrap().iter().position(|s| s.id == service.id) {
        SendMessageW(GetDlgItem(hwnd, C_LIST), LB_SETCURSEL, at, 0);
    }
    picked(hwnd);
}

unsafe fn remove_service(hwnd: HWND) {
    let Some(service) = picked_service(hwnd) else { return };
    if MessageBoxW(hwnd, wide(&format!("Remove {}?", service.name)).as_ptr(), wide("Karst").as_ptr(), MB_YESNO | MB_ICONQUESTION) != IDYES {
        return;
    }
    // The list may have changed since it was shown: the place is looked up again by id.
    let now: Vec<Service> = ask_services("services").ok().and_then(|reply| serde_json::from_str(&reply).ok()).unwrap_or_default();
    match now.iter().position(|s| s.id == service.id) {
        Some(i) => {
            if let Err(why) = ask_services(&format!("service-remove {}", i + 1)) {
                problem(hwnd, &why);
            }
        }
        None => {}
    }
    fill(hwnd);
    fresh(hwnd);
}

unsafe extern "system" fn services_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, what) = ((w & 0xFFFF) as i32, ((w >> 16) & 0xFFFF) as u32);
            match id {
                // Enter adds or saves, Esc closes.
                C_ADD | 1 => add_service(hwnd),
                C_NEW => fresh(hwnd),
                C_UP => move_service(hwnd, -1),
                C_DOWN => move_service(hwnd, 1),
                2 => {
                    DestroyWindow(hwnd);
                }
                C_REMOVE => remove_service(hwnd),
                C_LIST if what == LBN_SELCHANGE => picked(hwnd),
                _ => {}
            }
        }
        // The words on the window keep its colour behind them.
        WM_CTLCOLORSTATIC => {
            SetBkMode(w as HDC, 1 /* TRANSPARENT */);
            return GetSysColorBrush(COLOR_BTNFACE) as LRESULT;
        }
        WM_DESTROY => {
            SERVICES.store(0, std::sync::atomic::Ordering::Relaxed);
            let font = RemovePropW(hwnd, wide("font").as_ptr());
            if !font.is_null() {
                DeleteObject(font as HGDIOBJ);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

// ── The paired devices window ─────────────────────────────────────────────────
//
// Who may connect to this computer, and a button to take that away from one of them.

/// The open devices window, for the keys that move between its fields.
static DEVICES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The list as the window shows it.
static PAIRED: Mutex<Vec<DeviceLine>> = Mutex::new(Vec::new());

fn devices() {
    if !running() {
        return message("Karst is stopped. Start it first.");
    }
    unsafe {
        let class = wide("KarstDevices");
        let old = FindWindowW(class.as_ptr(), null());
        if !old.is_null() {
            fill_devices(old);
            SetForegroundWindow(old);
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let hwnd = CreateWindowExW(0, class.as_ptr(), wide("Karst paired devices").as_ptr(), style, CW_USEDEFAULT, CW_USEDEFAULT, 460, 340, null_mut(), null_mut(), GetModuleHandleW(null()), null());
        if hwnd.is_null() {
            return;
        }
        let s = GetDpiForWindow(hwnd) as i32;
        let px = |n: i32| n * s / 96;
        let font = CreateFontW(-px(12), 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, wide("Segoe UI").as_ptr());
        let child = |class: &str, text: &str, style: u32, ex: u32, id: i32, x: i32, y: i32, w: i32, h: i32| {
            let c = CreateWindowExW(ex, wide(class).as_ptr(), wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | style, px(x), px(y), px(w), px(h), hwnd, id as isize as HMENU, GetModuleHandleW(null()), null());
            SendMessageW(c, WM_SETFONT, font as WPARAM, 1);
            c
        };
        child("STATIC", "Allowed to connect to this computer.", 0, 0, 0, 16, 14, 408, 18);
        let list = child("LISTBOX", "", WS_TABSTOP | WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32, WS_EX_CLIENTEDGE, C_LIST, 16, 40, 408, 200);
        child("BUTTON", "Remove", WS_TABSTOP, 0, C_REMOVE, 236, 250, 90, 28);
        child("BUTTON", "Close", WS_TABSTOP, 0, 2, 334, 250, 90, 28);
        SetPropW(hwnd, wide("font").as_ptr(), font as HANDLE);
        fill_devices(hwnd);
        let mut r = RECT { left: 0, top: 0, right: px(440), bottom: px(294) };
        AdjustWindowRectEx(&mut r, style, 0, 0);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        SetWindowPos(hwnd, HWND_TOPMOST, (GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2, w, h, 0);
        DEVICES.store(hwnd as usize, std::sync::atomic::Ordering::Relaxed);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(list);
    }
}

fn paired() -> Vec<DeviceLine> {
    ask_services("devices").ok().and_then(|reply| serde_json::from_str(&reply).ok()).unwrap_or_default()
}

unsafe fn fill_devices(hwnd: HWND) {
    let list = paired();
    let shown = GetDlgItem(hwnd, C_LIST);
    SendMessageW(shown, LB_RESETCONTENT, 0, 0);
    for d in &list {
        let by = if d.by.is_empty() { String::new() } else { format!(", added by {}", d.by) };
        SendMessageW(shown, LB_ADDSTRING, 0, wide(&format!("{}  —  paired {}{by}", d.name, d.day)).as_ptr() as LPARAM);
    }
    windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(GetDlgItem(hwnd, C_REMOVE), 0);
    *PAIRED.lock().unwrap() = list;
}

unsafe fn remove_device(hwnd: HWND) {
    let at = SendMessageW(GetDlgItem(hwnd, C_LIST), LB_GETCURSEL, 0, 0);
    let Some(device) = usize::try_from(at).ok().and_then(|i| PAIRED.lock().unwrap().get(i).cloned()) else { return };
    // The devices it passed this computer on to go with it: named one by one, and "No" is
    // what Enter gives then.
    let (question, flags) = match device.with.len() {
        0 => (format!("Remove {}?", device.name), MB_YESNO | MB_ICONQUESTION),
        n => (
            format!("Remove {} and the {n} device{} it added?\n\n{}", device.name, if n == 1 { "" } else { "s" }, device.with.iter().map(|d| format!("\u{2022} {d}")).collect::<Vec<_>>().join("\n")),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ),
    };
    if MessageBoxW(hwnd, wide(&question).as_ptr(), wide("Karst").as_ptr(), flags) != IDYES {
        return;
    }
    if let Err(why) = ask_services(&format!("device-remove {}", device.tag)) {
        problem(hwnd, &why);
    }
    fill_devices(hwnd);
}

unsafe extern "system" fn devices_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let (id, what) = ((w & 0xFFFF) as i32, ((w >> 16) & 0xFFFF) as u32);
            match id {
                2 => {
                    DestroyWindow(hwnd);
                }
                C_REMOVE => remove_device(hwnd),
                C_LIST if what == LBN_SELCHANGE => picked(hwnd),
                _ => {}
            }
        }
        WM_CTLCOLORSTATIC => {
            SetBkMode(w as HDC, 1 /* TRANSPARENT */);
            return GetSysColorBrush(COLOR_BTNFACE) as LRESULT;
        }
        WM_DESTROY => {
            DEVICES.store(0, std::sync::atomic::Ordering::Relaxed);
            let font = RemovePropW(hwnd, wide("font").as_ptr());
            if !font.is_null() {
                DeleteObject(font as HGDIOBJ);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

// ── Start ─────────────────────────────────────────────────────────────────────

/// Waits until no other icon holds the name, for at most this many seconds.
unsafe fn only_one(seconds: u32) -> bool {
    let name = wide("Local\\karst-tray");
    for _ in 0..seconds * 10 {
        let only = CreateMutexW(null(), 0, name.as_ptr());
        if GetLastError() != ERROR_ALREADY_EXISTS {
            ONLY_ONE.store(only as usize, std::sync::atomic::Ordering::Relaxed);
            return true;
        }
        CloseHandle(only);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

pub fn main() {
    unsafe {
        // Started by the icon of the version before, to take its place.
        let replace = std::env::args().any(|a| a == "--replace");
        // One icon is enough: a second start does nothing. An icon from before version
        // 0.6.9 starts the new one itself and needs a moment to leave.
        if !replace && !only_one(3) {
            return;
        }
        *STARTED_AS.lock().unwrap() = own_file();
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(null());
        let register = |name: &str, proc: WNDPROC| {
            let mut class: WNDCLASSW = zeroed();
            class.lpfnWndProc = proc;
            class.hInstance = instance;
            class.lpszClassName = wide(name).leak().as_ptr();
            class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
            class.hIcon = load_icon(GetSystemMetrics(SM_CXICON));
            RegisterClassW(&class);
        };
        register("KarstTray", Some(tray_proc));
        register("KarstPair", Some(pair_proc));
        {
            for (name, proc) in [("KarstServices", services_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT), ("KarstDevices", devices_proc)] {
                let mut class: WNDCLASSW = zeroed();
                class.lpfnWndProc = Some(proc);
                class.hInstance = instance;
                class.lpszClassName = wide(name).leak().as_ptr();
                class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
                class.hIcon = load_icon(GetSystemMetrics(SM_CXICON));
                class.hbrBackground = GetSysColorBrush(COLOR_BTNFACE);
                RegisterClassW(&class);
            }
            let wanted = windows_sys::Win32::UI::Controls::INITCOMMONCONTROLSEX { dwSize: size_of::<windows_sys::Win32::UI::Controls::INITCOMMONCONTROLSEX>() as u32, dwICC: windows_sys::Win32::UI::Controls::ICC_STANDARD_CLASSES };
            windows_sys::Win32::UI::Controls::InitCommonControlsEx(&wanted);
        }
        TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), std::sync::atomic::Ordering::Relaxed);
        let hwnd = CreateWindowExW(0, wide("KarstTray").as_ptr(), wide("Karst").as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0, null_mut(), null_mut(), instance, null());
        let shown = tray(hwnd, NIM_ADD);
        note(match (replace, shown) {
            (false, true) => "started",
            (false, false) => "started, but the taskbar refused the icon; trying again",
            (true, true) => "started in place of the icon before",
            (true, false) => "started in place of the icon before, but the taskbar refused the icon",
        });
        if replace {
            // The icon before stays if this one could not show itself.
            if !shown {
                return;
            }
            let others = dismiss_others(hwnd);
            if !only_one(15) {
                note(&format!("{others} other icon(s) did not leave: leaving myself"));
                tray(hwnd, NIM_DELETE);
                return;
            }
        }
        SetTimer(hwnd, TIMER, 20_000, None);

        // Without the service, this icon is what keeps Karst running.
        if !running() && !has_service() {
            start();
            // karstd needs a moment before it answers.
            for _ in 0..30 {
                if running() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        if std::env::args().any(|a| a == "--pair") {
            pair_within(20);
        }
        if std::env::args().any(|a| a == "--services") {
            services();
        }
        if std::env::args().any(|a| a == "--devices") {
            devices();
        }
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            // Tab, Enter and Esc in the services and devices windows.
            let services = SERVICES.load(std::sync::atomic::Ordering::Relaxed) as HWND;
            if !services.is_null() && IsDialogMessageW(services, &msg) != 0 {
                continue;
            }
            let devices = DEVICES.load(std::sync::atomic::Ordering::Relaxed) as HWND;
            if !devices.is_null() && IsDialogMessageW(devices, &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
