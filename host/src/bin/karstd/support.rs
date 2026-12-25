//! Karst Support: help for one time, on a computer where Karst is not installed.
//!
//! The person who wants help starts this one program. It shows a code; whoever gets that code
//! can add this computer to Karst on their phone and connect. Nothing is installed and nothing
//! is kept: the key and the list of phones live in a folder that is thrown away when the
//! window closes, and with it every way back in.

use karst::*;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const ICON: &[u8] = include_bytes!("../../../../assets/icon/windows/karst.ico");
const STONE: u32 = rgb(0x24, 0x22, 0x19);
const SAND: u32 = rgb(0xE0, 0xD5, 0xB6);
const ROCK: u32 = rgb(0x96, 0x4E, 0x2E);
/// How long the code can be used to add this computer. It works once.
const CODE_MINUTES: u64 = 60;

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | g << 8 | b << 16
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// True in the program that only gives help for one time.
pub static ON: AtomicBool = AtomicBool::new(false);
/// The name of the phone that is connected now, for the window.
pub static HELPER: Mutex<Option<String>> = Mutex::new(None);
static CODE: Mutex<String> = Mutex::new(String::new());
static COPIED: AtomicBool = AtomicBool::new(false);
static SHOWN: Mutex<Option<String>> = Mutex::new(None);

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

unsafe fn text(dc: HDC, s: &str, size: i32, bold: bool, r: &mut RECT) {
    let font = CreateFontW(-size, 0, 0, 0, if bold { 600 } else { 400 }, 0, 0, 0, 0, 0, 0, 5 /* ClearType */, 0, wide("Segoe UI").as_ptr());
    let old = SelectObject(dc, font);
    DrawTextW(dc, wide(s).as_ptr(), -1, r, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
    SelectObject(dc, old);
    DeleteObject(font);
}

/// Where the "Copy the code" button is, in the units of `paint`.
const BUTTON: (i32, i32, i32, i32) = (90, 452, 290, 492);

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut client: RECT = zeroed();
    GetClientRect(hwnd, &mut client);
    let u = |v: i32| v * GetDpiForWindow(hwnd) as i32 / 96;
    let fill = |r: &RECT, colour: u32| {
        let brush = CreateSolidBrush(colour);
        FillRect(dc, r, brush);
        DeleteObject(brush);
    };
    fill(&client, STONE);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, SAND);
    let mut r = RECT { left: u(24), top: u(20), right: client.right - u(24), bottom: u(50) };
    text(dc, "Let someone help you", u(19), true, &mut r);
    let mut r = RECT { left: u(24), top: u(52), right: client.right - u(24), bottom: u(112) };
    text(dc, "Send the code to the person who is helping you. With it they will see your screen and use your mouse and keyboard.", u(14), false, &mut r);

    // The code as a picture, for a helper who is in the room with a phone.
    let code = CODE.lock().unwrap().clone();
    if let Ok(qr) = qrcode::QrCode::new(format!("karst:{code}").as_bytes()) {
        let n = qr.width() as i32;
        let card = u(300);
        let cell = (card - u(24)) / n;
        let (left, top) = ((client.right - card) / 2, u(122));
        fill(&RECT { left, top, right: left + card, bottom: top + card }, rgb(255, 255, 255));
        let (x0, y0) = (left + (card - cell * n) / 2, top + (card - cell * n) / 2);
        for (i, c) in qr.to_colors().iter().enumerate() {
            if *c == qrcode::Color::Dark {
                let (x, y) = (x0 + (i as i32 % n) * cell, y0 + (i as i32 / n) * cell);
                fill(&RECT { left: x, top: y, right: x + cell, bottom: y + cell }, STONE);
            }
        }
    }
    let copied = COPIED.load(Ordering::Relaxed);
    fill(&RECT { left: u(BUTTON.0), top: u(BUTTON.1), right: u(BUTTON.2), bottom: u(BUTTON.3) }, if copied { STONE } else { ROCK });
    let mut r = RECT { left: u(BUTTON.0), top: u(BUTTON.1 + 9), right: u(BUTTON.2), bottom: u(BUTTON.3) };
    text(dc, if copied { "The code is copied" } else { "Copy the code" }, u(16), true, &mut r);
    let mut r = RECT { left: u(24), top: u(500), right: client.right - u(24), bottom: u(540) };
    text(dc, if copied { "Now paste it into a message to your helper." } else { "They can also scan the picture with Karst on their phone." }, u(13), false, &mut r);

    let helper = HELPER.lock().unwrap().clone();
    let mut r = RECT { left: u(24), top: u(548), right: client.right - u(24), bottom: u(580) };
    let now = match &helper {
        Some(name) => format!("{name} is connected."),
        None => "Nobody is connected.".to_string(),
    };
    text(dc, &now, u(16), true, &mut r);
    let mut r = RECT { left: u(24), top: u(584), right: client.right - u(24), bottom: client.bottom };
    text(dc, "Close this window to end the help. After that nobody can connect any more.", u(13), false, &mut r);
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

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => paint(hwnd),
        WM_LBUTTONUP => {
            let s = GetDpiForWindow(hwnd) as i32;
            let (x, y) = ((l & 0xFFFF) as i16 as i32 * 96 / s, ((l >> 16) & 0xFFFF) as i16 as i32 * 96 / s);
            if x >= BUTTON.0 && x < BUTTON.2 && y >= BUTTON.1 && y < BUTTON.3 {
                copy(hwnd, &CODE.lock().unwrap().clone());
                COPIED.store(true, Ordering::Relaxed);
                InvalidateRect(hwnd, null(), 1);
            }
        }
        // Twice a second: has somebody come or gone?
        WM_TIMER => {
            let helper = HELPER.lock().unwrap().clone();
            let mut shown = SHOWN.lock().unwrap();
            if *shown != helper {
                *shown = helper;
                InvalidateRect(hwnd, null(), 1);
            }
        }
        WM_ERASEBKGND => return 1,
        WM_DESTROY => PostQuitMessage(0),
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

/// Runs Karst Support until its window is closed.
pub fn run() -> anyhow::Result<()> {
    ON.store(true, Ordering::Relaxed);
    // A folder of its own for this one time, so nothing of it stays on the computer and an
    // installed Karst is left alone.
    let folder = std::env::temp_dir().join(format!("KarstSupport-{}", hex::encode(rand::random::<[u8; 6]>())));
    std::env::set_var("KARST_DATA", &folder);
    let mut state = load_state()?;
    state.name = format!("{} (support)", state.name);
    save_state(&state)?;
    *CODE.lock().unwrap() = new_pairing_code(CODE_MINUTES)?;
    std::thread::spawn(|| {
        if let Ok(runtime) = tokio::runtime::Runtime::new() {
            let _ = runtime.block_on(crate::serve());
        }
    });
    unsafe {
        let instance = GetModuleHandleW(null());
        let name = wide("KarstSupport");
        let mut class: WNDCLASSW = zeroed();
        class.lpfnWndProc = Some(proc);
        class.hInstance = instance;
        class.lpszClassName = name.as_ptr();
        class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        class.hIcon = load_icon(GetSystemMetrics(SM_CXICON));
        RegisterClassW(&class);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(0, name.as_ptr(), wide("Karst Support").as_ptr(), style, CW_USEDEFAULT, CW_USEDEFAULT, 400, 680, null_mut(), null_mut(), instance, null());
        let s = GetDpiForWindow(hwnd) as i32;
        let mut r = RECT { left: 0, top: 0, right: 380 * s / 96, bottom: 630 * s / 96 };
        AdjustWindowRectEx(&mut r, style, 0, 0);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        SetWindowPos(hwnd, null_mut(), (GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2, w, h, SWP_NOZORDER);
        ShowWindow(hwnd, SW_SHOW);
        SetTimer(hwnd, 1, 500, None);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // The key goes with the window: the code and the phone that used it are worth nothing now.
    let _ = std::fs::remove_dir_all(&folder);
    // Whatever a session changed for its own use is put back before leaving.
    crate::win::restore();
    crate::desk::restore();
    crate::guard::release();
    std::process::exit(0)
}
