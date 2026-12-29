//! The Mac's mouse and keyboard, moved by what the phone sends (see native.m).

use serde_json::Value;
use std::ffi::c_int;
use std::sync::atomic::{AtomicU64, Ordering};

extern "C" {
    fn karst_screen(w: *mut c_int, h: *mut c_int);
    fn karst_cursor(x: *mut c_int, y: *mut c_int);
    fn karst_mouse_move(x: c_int, y: c_int);
    fn karst_mouse_button(button: c_int, down: c_int);
    fn karst_wheel(dy: c_int, dx: c_int);
    fn karst_key(keycode: c_int, down: c_int);
    fn karst_held() -> c_int;
    fn karst_text(units: *const u16, count: c_int);
    fn karst_access() -> c_int;
    fn karst_ask_access();
    fn karst_displays() -> c_int;
    fn karst_awake();
}

static LAST_MOVE: AtomicU64 = AtomicU64::new(0);

// A Mac has one desktop for a session to follow; these exist for the Windows side of karstd.
pub fn following() -> bool {
    false
}
pub fn desktop_generation() -> u32 {
    0
}
pub fn follow_desktop() {}
pub fn attach() {}

/// Says what macOS has allowed, and asks for what is missing: that lists Karst in System
/// Settings, where the person at the Mac switches it on.
pub fn init() {
    let access = unsafe { karst_access() };
    if access != 3 {
        if access & 1 == 0 {
            karst::log!("macOS has not allowed Karst to record the screen yet: System Settings, Privacy & Security, Screen & System Audio Recording");
        }
        if access & 2 == 0 {
            karst::log!("macOS has not allowed Karst to use the mouse and keyboard yet: System Settings, Privacy & Security, Accessibility");
        }
        unsafe { karst_ask_access() };
    }
}

/// (the screen may be recorded, the mouse and keyboard may be used)
pub fn access() -> (bool, bool) {
    let access = unsafe { karst_access() };
    (access & 1 != 0, access & 2 != 0)
}

static VIEW: std::sync::Mutex<Option<(i32, i32, i32, i32)>> = std::sync::Mutex::new(None);

pub fn set_view(view: Option<(i32, i32, i32, i32)>) {
    *VIEW.lock().unwrap() = view;
}

pub fn view() -> Option<(i32, i32, i32, i32)> {
    *VIEW.lock().unwrap()
}

pub fn whole_screen() -> (i32, i32) {
    let (mut w, mut h) = (0, 0);
    unsafe { karst_screen(&mut w, &mut h) };
    (w.max(1), h.max(1))
}

pub fn screen_size() -> (i32, i32) {
    match view() {
        Some((_, _, w, h)) => (w, h),
        None => whole_screen(),
    }
}

/// The screen the session shows, as a part of the desktop: left, top, width, height.
pub fn shown_screen() -> (i32, i32, i32, i32) {
    let (w, h) = whole_screen();
    (0, 0, w, h)
}

pub fn has_display() -> bool {
    unsafe { karst_displays() > 0 }
}

pub fn last_move() -> u64 {
    LAST_MOVE.load(Ordering::Relaxed)
}

pub fn cursor_pos() -> (i32, i32) {
    let (mut x, mut y) = (0, 0);
    unsafe { karst_cursor(&mut x, &mut y) };
    (x, y)
}

/// The shape of the pointer; a Mac does not tell a program in the background.
pub fn cursor_kind() -> u8 {
    0
}

/// Holds a Mac that was just woken over the network, until a phone has had time to say hello.
pub fn stay_up(seconds: i32) {
    extern "C" {
        fn karst_stay_up(seconds: std::ffi::c_int);
    }
    unsafe { karst_stay_up(seconds) };
}

/// The Mac does not fall asleep while a phone is connected.
pub fn in_session(on: bool) {
    extern "C" {
        fn karst_in_session(on: std::ffi::c_int);
    }
    unsafe { karst_in_session(on as std::ffi::c_int) };
}

/// Keeps the screen and the Mac awake, and wakes a sleeping screen.
pub fn stay_awake() {
    unsafe { karst_awake() };
}

/// For a Mac that is used without its screen: it stays awake for the next two minutes, and the
/// screen is left dark. Called again and again for as long as the use lasts.
pub fn stay_awake_quietly() {
    extern "C" {
        fn karst_stay_up(seconds: std::ffi::c_int);
    }
    unsafe { karst_stay_up(120) };
}

/// The Mac's key for a key as Windows numbers it, which is what the phone sends.
fn keycode(vk: i32) -> Option<i32> {
    const LETTERS: [i32; 26] = [0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6];
    const DIGITS: [i32; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    const F: [i32; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
    Some(match vk {
        0x41..=0x5A => LETTERS[(vk - 0x41) as usize],
        0x30..=0x39 => DIGITS[(vk - 0x30) as usize],
        0x70..=0x7B => F[(vk - 0x70) as usize],
        8 => 51,
        9 => 48,
        13 => 36,
        16 | 160 => 56,
        161 => 60,
        17 | 162 => 59,
        163 => 62,
        18 | 164 => 58,
        165 => 61,
        20 => 57,
        27 => 53,
        32 => 49,
        33 => 116,
        34 => 121,
        35 => 119,
        36 => 115,
        37 => 123,
        38 => 126,
        39 => 124,
        40 => 125,
        45 => 114,
        46 => 117,
        // The Windows key is the Command key.
        91 => 55,
        92 => 54,
        0xBA => 41,
        0xBB => 24,
        0xBC => 43,
        0xBD => 27,
        0xBE => 47,
        0xBF => 44,
        0xC0 => 50,
        0xDB => 33,
        0xDC => 42,
        0xDD => 30,
        0xDE => 39,
        _ => return None,
    })
}

fn tap(code: i32) {
    unsafe {
        karst_key(code, 1);
        karst_key(code, 0);
    }
}

/// Handles one message from the phone. Unknown messages are ignored.
pub fn handle(msg: &Value) {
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
            let (w, h) = whole_screen();
            let (left, top, vw, vh) = view().unwrap_or((0, 0, w, h));
            let x = (left + int("x").clamp(0, vw - 1)).clamp(0, w - 1);
            let y = (top + int("y").clamp(0, vh - 1)).clamp(0, h - 1);
            unsafe { karst_mouse_move(x, y) };
        }
        "btn" => {
            let button = match msg.get("b").and_then(Value::as_str).unwrap_or("l") {
                "r" => 1,
                "m" => 2,
                _ => 0,
            };
            unsafe { karst_mouse_button(button, down as c_int) };
        }
        "whl" => {
            // The phone counts as Windows does, 120 to a notch of the wheel.
            let (dy, dx) = (int("dy"), int("dx"));
            let px = |v: i32| if v == 0 { 0 } else { (v / 3).clamp(-400, 400) + v.signum() * (v.abs() < 3) as i32 };
            unsafe { karst_wheel(px(dy), -px(dx)) };
        }
        "key" => {
            if let Some(code) = keycode(int("vk")) {
                unsafe { karst_key(code, down as c_int) };
            }
        }
        "act" => match msg.get("a").and_then(Value::as_str).unwrap_or("") {
            "lock" => {
                karst::log!("locking the Mac");
                // Control, Command and Q together lock the screen.
                unsafe {
                    karst_key(59, 1);
                    karst_key(55, 1);
                    tap(12);
                    karst_key(55, 0);
                    karst_key(59, 0);
                }
            }
            "restart" => karst::log!("restarting a Mac from the phone is not built yet"),
            _ => {}
        },
        "bs" => {
            for _ in 0..int("n").clamp(0, 500) {
                tap(51);
            }
        }
        "txt" => {
            let text: String = msg.get("s").and_then(Value::as_str).unwrap_or("").chars().take(2000).collect();
            let mut run: Vec<u16> = Vec::new();
            let flush = |run: &mut Vec<u16>| {
                if !run.is_empty() {
                    unsafe { karst_text(run.as_ptr(), run.len() as c_int) };
                    run.clear();
                }
            };
            for ch in text.chars() {
                match ch {
                    '\n' => {
                        flush(&mut run);
                        tap(36);
                    }
                    '\t' => {
                        flush(&mut run);
                        tap(48);
                    }
                    '\r' => {}
                    _ => {
                        let mut buf = [0u16; 2];
                        run.extend_from_slice(ch.encode_utf16(&mut buf));
                    }
                }
            }
            flush(&mut run);
        }
        _ => {}
    }
}

/// Releases the modifiers that are held down, so none stays down after a session ends.
pub fn release_all() {
    let held = unsafe { karst_held() };
    for (bit, code) in [(1, 56), (2, 59), (4, 58), (8, 55)] {
        if held & bit != 0 {
            unsafe { karst_key(code, 0) };
        }
    }
    for button in 0..3 {
        unsafe { karst_mouse_button(button, 0) };
    }
}

/// Only the ffmpeg capture of Windows needs the pointer moved to get a first picture.
pub fn nudge() {}
