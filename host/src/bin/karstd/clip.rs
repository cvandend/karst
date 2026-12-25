//! The clipboard, shared with the phone: text only.
//!
//! A hidden window hears of every change. Text that a program has marked as not to be kept
//! (password managers do) is left alone.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, Once};
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Longer text is not shared at all.
pub const MOST: usize = 20_000;
const CF_UNICODETEXT: u32 = 13;
const WM_PUT: u32 = WM_APP + 1;

static WINDOW: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(null_mut());
static WATCHER: Mutex<Option<UnboundedSender<String>>> = Mutex::new(None);
/// What was last put on or read from the clipboard, so that nothing bounces back and forth.
static LAST: Mutex<String> = Mutex::new(String::new());
static PENDING: Mutex<Option<String>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn open(window: HWND) -> bool {
    // Another program may be using the clipboard just now.
    for _ in 0..10 {
        if OpenClipboard(window) != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

unsafe fn read(window: HWND) -> Option<String> {
    for private in ["ExcludeClipboardContentFromMonitorProcessing", "CanIncludeInClipboardHistory"] {
        let format = RegisterClipboardFormatW(wide(private).as_ptr());
        if format != 0 && IsClipboardFormatAvailable(format) != 0 && private.starts_with("Exclude") {
            return None;
        }
    }
    if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 || !open(window) {
        return None;
    }
    let mut text = None;
    let handle = GetClipboardData(CF_UNICODETEXT);
    if !handle.is_null() {
        let p = GlobalLock(handle) as *const u16;
        if !p.is_null() {
            let mut len = 0;
            while len <= MOST && *p.add(len) != 0 {
                len += 1;
            }
            if len > 0 && len <= MOST {
                text = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
            }
            GlobalUnlock(handle);
        }
    }
    CloseClipboard();
    text
}

unsafe fn write(window: HWND, text: &str) {
    let units = wide(text);
    if !open(window) {
        return;
    }
    EmptyClipboard();
    let handle = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
    if !handle.is_null() {
        let p = GlobalLock(handle) as *mut u16;
        std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
        GlobalUnlock(handle);
        if SetClipboardData(CF_UNICODETEXT, handle).is_null() {
            GlobalFree(handle);
        }
    }
    CloseClipboard();
}

unsafe extern "system" fn on_message(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            if WATCHER.lock().unwrap().is_some() {
                if let Some(text) = read(window) {
                    let mut last = LAST.lock().unwrap();
                    if *last != text {
                        *last = text.clone();
                        if let Some(tx) = WATCHER.lock().unwrap().as_ref() {
                            let _ = tx.send(text);
                        }
                    }
                }
            }
            0
        }
        WM_PUT => {
            if let Some(text) = PENDING.lock().unwrap().take() {
                *LAST.lock().unwrap() = text.clone();
                write(window, &text);
            }
            0
        }
        _ => DefWindowProcW(window, msg, w, l),
    }
}

fn thread() {
    unsafe {
        let class = wide("KarstClipboard");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(on_message);
        wc.hInstance = GetModuleHandleW(null());
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let window = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), wc.hInstance, null());
        if window.is_null() || AddClipboardFormatListener(window) == 0 {
            karst::log!("the clipboard cannot be shared: {}", std::io::Error::last_os_error());
            return;
        }
        WINDOW.store(window, Ordering::Relaxed);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    }
}

fn start() {
    static START: Once = Once::new();
    START.call_once(|| {
        std::thread::Builder::new().name("clipboard".into()).spawn(thread).ok();
    });
}

/// From now on every new text on the clipboard goes to `tx`.
pub fn watch(tx: UnboundedSender<String>) {
    start();
    LAST.lock().unwrap().clear();
    *WATCHER.lock().unwrap() = Some(tx);
}

pub fn unwatch() {
    *WATCHER.lock().unwrap() = None;
}

/// Puts text from the phone on the clipboard.
pub fn set(text: &str) {
    if text.is_empty() || text.encode_utf16().count() > MOST {
        return;
    }
    start();
    *PENDING.lock().unwrap() = Some(text.to_string());
    // The window may need a moment after the very first start.
    for _ in 0..50 {
        let window = WINDOW.load(Ordering::Relaxed);
        if !window.is_null() {
            unsafe { PostMessageW(window, WM_PUT, 0, 0) };
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
