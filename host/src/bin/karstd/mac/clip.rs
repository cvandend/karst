//! The Mac's clipboard, shared with the phone while the person there has switched that on.

use std::ffi::{c_char, c_long, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tokio::sync::mpsc::UnboundedSender;

/// The longest text that is shared, counted as the phone counts it.
pub const MOST: usize = 20_000;

extern "C" {
    fn karst_clip_count() -> c_long;
    fn karst_clip_get() -> *mut c_char;
    fn karst_clip_set(text: *const c_char);
    fn karst_free(p: *mut c_void);
}

static WATCHER: Mutex<Option<UnboundedSender<String>>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);
/// What the phone put on the clipboard last: that is not news to send back.
static LAST: Mutex<String> = Mutex::new(String::new());

fn get() -> Option<String> {
    unsafe {
        let p = karst_clip_get();
        if p.is_null() {
            return None;
        }
        let text = CStr::from_ptr(p).to_string_lossy().into_owned();
        karst_free(p as *mut c_void);
        Some(text)
    }
}

/// From now on every new text on the clipboard goes to `tx`.
pub fn watch(tx: UnboundedSender<String>) {
    *WATCHER.lock().unwrap() = Some(tx);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(|| {
            // A Mac does not say when its clipboard changes; it counts the changes.
            let mut seen = unsafe { karst_clip_count() };
            loop {
                std::thread::sleep(std::time::Duration::from_millis(400));
                let count = unsafe { karst_clip_count() };
                if count == seen {
                    continue;
                }
                seen = count;
                let Some(tx) = WATCHER.lock().unwrap().clone() else { continue };
                let Some(text) = get() else { continue };
                if text.is_empty() || text.encode_utf16().count() > MOST || *LAST.lock().unwrap() == text {
                    continue;
                }
                let _ = tx.send(text);
            }
        })
        .ok();
}

pub fn unwatch() {
    *WATCHER.lock().unwrap() = None;
}

/// Puts text from the phone on the clipboard.
pub fn set(text: &str) {
    if text.is_empty() || text.encode_utf16().count() > MOST {
        return;
    }
    let Ok(c) = CString::new(text) else { return };
    *LAST.lock().unwrap() = text.to_string();
    unsafe { karst_clip_set(c.as_ptr()) };
}
