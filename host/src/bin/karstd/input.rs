//! Mouse and keyboard injection on Windows.

use serde_json::Value;
use std::cell::Cell;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows_sys::Win32::System::RemoteDesktop::WTSDisconnectSession;
use windows_sys::Win32::System::Shutdown::LockWorkStation;
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, OpenInputDesktop, SetThreadDesktop, HDESK};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP};
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetCursorPos, GetSystemMetrics, LoadCursorW, CURSORINFO, CURSOR_SHOWING, IDC_HAND, IDC_IBEAM, SM_CXSCREEN, SM_CYSCREEN,
};

// ── Following the desktop that is showing ─────────────────────────────────────
//
// Windows has more than one desktop: the normal one, and a protected one for the sign-in
// screen, the lock screen and permission prompts. A thread reads the pointer from, and sends
// keys to, the desktop it is attached to. As the system, karstd may attach to either, so each
// thread moves along whenever the desktop that is showing changes.

static FOLLOW: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU32 = AtomicU32::new(1);

thread_local! {
    static ATTACHED: Cell<(u32, HDESK)> = const { Cell::new((0, std::ptr::null_mut())) };
}

pub fn following() -> bool {
    FOLLOW.load(Ordering::Relaxed)
}

/// Goes up by one each time another desktop takes the screen over.
pub fn desktop_generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// Starts following the desktop that is showing. Only useful with the rights of the system.
pub fn follow_desktop() {
    FOLLOW.store(true, Ordering::Relaxed);
    std::thread::spawn(|| {
        let mut last = String::new();
        loop {
            if let Some(name) = crate::service::input_desktop() {
                if name != last {
                    if !last.is_empty() {
                        karst::log!("desktop: {name}");
                    }
                    last = name;
                    GENERATION.fetch_add(1, Ordering::Relaxed);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    });
}

/// Attaches the calling thread to the desktop that is showing, if it is not already.
/// Moves the calling thread to the desktop that is showing, when that is being followed.
pub fn attach() {
    if !following() {
        return;
    }
    let generation = desktop_generation();
    ATTACHED.with(|a| {
        let (seen, old) = a.get();
        if seen == generation {
            return;
        }
        unsafe {
            let desk = OpenInputDesktop(0, 0, 0x1000_0000 /* GENERIC_ALL */);
            if desk.is_null() {
                return; // in the middle of a switch; the next call tries again
            }
            if SetThreadDesktop(desk) == 0 {
                CloseDesktop(desk);
                return;
            }
            if !old.is_null() {
                CloseDesktop(old);
            }
            a.set((generation, desk));
        }
    });
}

pub fn init() {
    // Without this, Windows reports scaled sizes and positions on a screen above 100 %.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// In window mode only a part of the screen is shown: left, top, width, height. The phone
/// then counts from the corner of that part, as if it were the whole screen.
static VIEW: std::sync::Mutex<Option<(i32, i32, i32, i32)>> = std::sync::Mutex::new(None);

pub fn set_view(view: Option<(i32, i32, i32, i32)>) {
    *VIEW.lock().unwrap() = view;
}

pub fn view() -> Option<(i32, i32, i32, i32)> {
    *VIEW.lock().unwrap()
}

/// (the screen may be shown, the mouse and keyboard may be used): on Windows, always.
pub fn access() -> (bool, bool) {
    (true, true)
}

pub fn whole_screen() -> (i32, i32) {
    attach();
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

/// The size of what the phone sees: the screen, or the one window in window mode.
pub fn screen_size() -> (i32, i32) {
    match view() {
        Some((_, _, w, h)) => (w, h),
        None => crate::screens::chosen().map_or_else(whole_screen, |s| (s.width, s.height)),
    }
}

/// The screen the session shows, as a part of the desktop: left, top, width, height.
pub fn shown_screen() -> (i32, i32, i32, i32) {
    match crate::screens::chosen() {
        Some(s) => (s.left, s.top, s.width, s.height),
        None => { let (w, h) = whole_screen(); (0, 0, w, h) }
    }
}

/// Brings a window to the front. Windows only lets the program that the last key came from
/// do that, so a key that does nothing is pressed first.
pub fn to_front(window: windows_sys::Win32::Foundation::HWND) {
    send(&[key(0xE8, 0, 0), key(0xE8, 0, KEYEVENTF_KEYUP)]);
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(window) };
}

/// False when no screen is attached at all, as on a computer whose monitor is switched off.
/// Windows then has nothing to draw on, and a capture shows an empty picture.
pub fn has_display() -> bool {
    let mut i = 0;
    loop {
        let mut d: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        d.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut d, 0) } == 0 {
            return false;
        }
        if d.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0 {
            return true;
        }
        i += 1;
    }
}

static LAST_MOVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of the last pointer move taken from the phone. It goes back with every report
/// of where the pointer is, so the phone can tell a fresh report from one that is out of date.
pub fn last_move() -> u64 {
    LAST_MOVE.load(Ordering::Relaxed)
}

pub fn cursor_pos() -> (i32, i32) {
    attach();
    // Windows refuses to say where the pointer is while a protected screen is showing that
    // this process may not touch. The last known place then stands, not the top left corner.
    static LAST: std::sync::Mutex<(i32, i32)> = std::sync::Mutex::new((0, 0));
    let mut p = POINT { x: 0, y: 0 };
    let mut last = LAST.lock().unwrap();
    if unsafe { GetCursorPos(&mut p) } != 0 {
        *last = (p.x, p.y);
    }
    *last
}

/// The shape of the pointer: 0 arrow (and everything else), 1 text, 2 hand, 3 hidden.
pub fn cursor_kind() -> u8 {
    attach();
    unsafe {
        let mut info: CURSORINFO = std::mem::zeroed();
        info.cbSize = size_of::<CURSORINFO>() as u32;
        if GetCursorInfo(&mut info) == 0 {
            return 0;
        }
        if info.flags & CURSOR_SHOWING == 0 {
            3
        } else if info.hCursor == LoadCursorW(std::ptr::null_mut(), IDC_IBEAM) {
            1
        } else if info.hCursor == LoadCursorW(std::ptr::null_mut(), IDC_HAND) {
            2
        } else {
            0
        }
    }
}

/// Moves the pointer one pixel and back: this wakes a sleeping screen and makes Windows draw.
pub fn nudge() {
    send(&[mouse(1, 0, 0, MOUSEEVENTF_MOVE), mouse(-1, 0, 0, MOUSEEVENTF_MOVE)]);
}

/// Only a Mac needs these two: Windows stays up for as long as the picture is sent.
pub fn stay_up(_seconds: i32) {}
pub fn in_session(_on: bool) {}

/// Keeps the screen and the computer awake; to be called every few seconds during a session.
pub fn stay_awake() {
    unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
}

/// The same for a computer that is used without its screen: it stays awake, the monitor may sleep.
pub fn stay_awake_quietly() {
    unsafe { SetThreadExecutionState(ES_SYSTEM_REQUIRED) };
}

fn send(inputs: &[INPUT]) {
    attach();
    if !inputs.is_empty() {
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent == 0 && following() {
            // Refused: another desktop took over just now. Attach again and try once more.
            ATTACHED.with(|a| a.set((0, a.get().1)));
            attach();
            unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        }
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE
            | VK_LWIN | VK_RWIN | VK_RCONTROL | VK_RMENU | VK_SNAPSHOT | VK_APPS | VK_NUMLOCK | VK_DIVIDE
    )
}

fn vk_event(vk: u16, down: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    key(vk, scan, flags)
}

fn tap(vk: u16, out: &mut Vec<INPUT>) {
    out.push(vk_event(vk, true));
    out.push(vk_event(vk, false));
}

/// Handles one message from the phone. Unknown messages are ignored.
pub fn handle(msg: &Value) {
    // KARST_DRY=1 shows what would be pressed instead of pressing it; the pointer still moves.
    if std::env::var("KARST_DRY").is_ok() && msg["t"] != "mv" {
        karst::log!("input: {msg}");
        return;
    }
    let int = |k: &str| msg.get(k).and_then(Value::as_i64).unwrap_or(0) as i32;
    let down = msg.get("d").and_then(Value::as_bool).unwrap_or(false);
    match msg.get("t").and_then(Value::as_str).unwrap_or("") {
        "mv" => {
            if let Some(n) = msg.get("n").and_then(Value::as_u64) {
                LAST_MOVE.store(n, Ordering::Relaxed);
            }
            // The phone counts from the corner of what it shows: a window, or one screen.
            let (sl, st, sw, sh) = shown_screen();
            let (left, top, vw, vh) = view().unwrap_or((sl, st, sw, sh));
            let x = (left + int("x").clamp(0, vw - 1)).clamp(sl, sl + sw - 1);
            let y = (top + int("y").clamp(0, vh - 1)).clamp(st, st + sh - 1);
            // Absolute positions run from 0 to 65535 across the whole desktop, all screens
            // (76 to 79: its left, top, width and height).
            let (dl, dt, dw, dh) = unsafe { (GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79)) };
            let nx = ((x - dl) as i64 * 65535 / (dw.max(2) as i64 - 1)) as i32;
            let ny = ((y - dt) as i64 * 65535 / (dh.max(2) as i64 - 1)) as i32;
            send(&[mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
        }
        "btn" => {
            let flags = match (msg.get("b").and_then(Value::as_str).unwrap_or("l"), down) {
                ("r", true) => MOUSEEVENTF_RIGHTDOWN,
                ("r", false) => MOUSEEVENTF_RIGHTUP,
                ("m", true) => MOUSEEVENTF_MIDDLEDOWN,
                ("m", false) => MOUSEEVENTF_MIDDLEUP,
                (_, true) => MOUSEEVENTF_LEFTDOWN,
                (_, false) => MOUSEEVENTF_LEFTUP,
            };
            send(&[mouse(0, 0, 0, flags)]);
        }
        "whl" => {
            let (dy, dx) = (int("dy"), int("dx"));
            if dy != 0 {
                send(&[mouse(0, 0, dy, MOUSEEVENTF_WHEEL)]);
            }
            if dx != 0 {
                send(&[mouse(0, 0, dx, MOUSEEVENTF_HWHEEL)]);
            }
        }
        "key" => {
            let vk = int("vk");
            if (1..=254).contains(&vk) {
                send(&[vk_event(vk as u16, down)]);
            }
        }
        "act" => match msg.get("a").and_then(Value::as_str).unwrap_or("") {
            "lock" => unsafe {
                karst::log!("locking the computer");
                // Windows only takes this from a program on the normal desktop; as the system
                // the other way in is to let go of the session, which locks it as well.
                if LockWorkStation() == 0 {
                    WTSDisconnectSession(std::ptr::null_mut(), u32::MAX, 0);
                }
            },
            "cad" => crate::guard::sas(),
            "restart" => {
                karst::log!("restarting the computer");
                let _ = std::process::Command::new("shutdown").args(["/r", "/t", "0"]).spawn();
            }
            _ => {}
        },
        "bs" => {
            let mut out = Vec::new();
            for _ in 0..int("n").clamp(0, 500) {
                tap(VK_BACK, &mut out);
            }
            send(&out);
        }
        "txt" => {
            let mut out = Vec::new();
            for ch in msg.get("s").and_then(Value::as_str).unwrap_or("").chars().take(2000) {
                match ch {
                    '\n' => tap(VK_RETURN, &mut out),
                    '\t' => tap(VK_TAB, &mut out),
                    '\r' => {}
                    _ => {
                        if type_with_keys(ch, &mut out) {
                            continue;
                        }
                        let mut buf = [0u16; 2];
                        for unit in ch.encode_utf16(&mut buf) {
                            out.push(key(0, *unit, KEYEVENTF_UNICODE));
                            out.push(key(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                        }
                    }
                }
            }
            send(&out);
        }
        _ => {}
    }
}

/// Types a character the way a person would: with the key it sits on, and Shift or AltGr when
/// it needs them. Some programs (a remote desktop viewer, a game) only listen to real keys
/// and never see a character that is handed over as text. False when the keyboard in use has
/// no key for it; then it goes as text after all.
fn type_with_keys(ch: char, out: &mut Vec<INPUT>) -> bool {
    let mut buf = [0u16; 2];
    let units = ch.encode_utf16(&mut buf);
    if units.len() != 1 {
        return false;
    }
    let found = unsafe {
        let layout = GetKeyboardLayout(windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow(), std::ptr::null_mut()));
        VkKeyScanExW(units[0], layout)
    };
    let (vk, with) = ((found & 0xff) as u16, (found >> 8) as u8);
    // 1 = Shift, 6 = Ctrl + Alt, which is AltGr. Anything else is not a plain character key.
    if found == -1 || vk == 0xff || !matches!(with, 0 | 1 | 6 | 7) {
        return false;
    }
    let mut held = Vec::new();
    if with & 1 != 0 {
        held.push(VK_SHIFT);
    }
    if with & 6 != 0 {
        held.extend([VK_CONTROL, VK_MENU]);
    }
    out.extend(held.iter().map(|m| vk_event(*m, true)));
    out.push(vk_event(vk, true));
    out.push(vk_event(vk, false));
    out.extend(held.iter().rev().map(|m| vk_event(*m, false)));
    true
}

/// Releases the modifiers that are held down, so none stays down after a session ends.
pub fn release_all() {
    attach();
    let mut out = Vec::new();
    for vk in [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN] {
        if unsafe { GetAsyncKeyState(vk as i32) } < 0 {
            out.push(vk_event(vk, false));
        }
    }
    send(&out);
}
