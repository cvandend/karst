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
const STONE: u32 = rgb(0x24, 0x22, 0x19);
const SAND: u32 = rgb(0xE0, 0xD5, 0xB6);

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
static COPIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn pair() {
    if !running() {
        return message("Karst is stopped. Start it first, then pair your phone.");
    }
    let Some(code) = ask_karstd("pair").filter(|c| !c.starts_with("error")) else {
        return message("Karst could not make a pairing code. Please try again.");
    };
    *CODE.lock().unwrap() = code;
    COPIED.store(false, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let class = wide("KarstPair");
        let old = FindWindowW(class.as_ptr(), null());
        if !old.is_null() {
            InvalidateRect(old, null(), 1);
            SetForegroundWindow(old);
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let hwnd = CreateWindowExW(0, class.as_ptr(), wide("Pair a new phone").as_ptr(), style, CW_USEDEFAULT, CW_USEDEFAULT, 400, 560, null_mut(), null_mut(), GetModuleHandleW(null()), null());
        // Sized for the screen it opened on, and put in the middle of it.
        let s = GetDpiForWindow(hwnd) as i32;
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
    let mut r = RECT { left: u(24), top: u(400), right: client.right - u(24), bottom: u(450) };
    text(dc, &format!("This code is valid for {PAIRING_MINUTES} minutes."), u(15), false, &mut r);
    let mut r = RECT { left: u(24), top: u(440), right: client.right - u(24), bottom: client.bottom };
    let copied = COPIED.load(std::sync::atomic::Ordering::Relaxed);
    text(dc, if copied { "The code is copied. You can paste it into a message." } else { "Is your phone somewhere else? Click here to copy the code as text." }, u(13), false, &mut r);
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
        WM_LBUTTONUP => {
            copy(hwnd, &CODE.lock().unwrap().clone());
            COPIED.store(true, std::sync::atomic::Ordering::Relaxed);
            InvalidateRect(hwnd, null(), 1);
        }
        WM_ERASEBKGND => return 1,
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
            pair();
        }
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
