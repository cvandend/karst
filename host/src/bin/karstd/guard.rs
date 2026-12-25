//! What a session may do to the computer itself: Ctrl+Alt+Del, keeping the computer's own
//! mouse and keyboard out, and blacking out its own screen.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ── Ctrl+Alt+Del ──────────────────────────────────────────────────────────────

/// Windows takes Ctrl+Alt+Del from a program only when this setting allows services to send
/// it; `karst service install` turns it on.
pub fn can_sas() -> bool {
    if !crate::input::following() {
        return false;
    }
    let (key, value) = (wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System"), wide("SoftwareSASGeneration"));
    let (mut data, mut size) = (0u32, 4u32);
    let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut data as *mut u32 as *mut _, &mut size) };
    ok == 0 && data & 1 != 0
}

/// Windows takes it only from the service itself, not from the worker on the desktop. So
/// the worker asks the service, through an event that only the system may raise.
pub const SAS_EVENT: &str = "Global\\KarstSAS";

pub fn sas() {
    karst::log!("sending Ctrl+Alt+Del");
    unsafe {
        use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent};
        let event = OpenEventW(0x0002 /* EVENT_MODIFY_STATE */, 0, wide(SAS_EVENT).as_ptr());
        if event.is_null() {
            karst::log!("the service could not be asked: {}", std::io::Error::last_os_error());
            return;
        }
        SetEvent(event);
        CloseHandle(event);
    }
}

/// What the service does when asked.
pub fn send_sas() {
    unsafe {
        let lib = LoadLibraryW(wide("sas.dll").as_ptr());
        if lib.is_null() {
            return;
        }
        if let Some(f) = GetProcAddress(lib, c"SendSAS".as_ptr() as *const u8) {
            let send: unsafe extern "system" fn(i32) = std::mem::transmute(f);
            send(0);
        }
    }
}

// ── The computer's own mouse and keyboard ─────────────────────────────────────
//
// A thread listens in on every key and mouse event before Windows hands it on, and drops
// those that come from the real devices. What the phone sends is marked as made by a program
// and passes. Windows itself keeps Ctrl+Alt+Del for the person at the keyboard, and everything
// here ends with this process.

static BLOCK: AtomicBool = AtomicBool::new(false);
static BLOCKED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 && BLOCK.load(Ordering::Relaxed) && (*(l as *const KBDLLHOOKSTRUCT)).flags & LLKHF_INJECTED == 0 {
        return 1;
    }
    CallNextHookEx(null_mut(), code, w, l)
}

unsafe extern "system" fn on_mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 && BLOCK.load(Ordering::Relaxed) && (*(l as *const MSLLHOOKSTRUCT)).flags & LLMHF_INJECTED == 0 {
        return 1;
    }
    CallNextHookEx(null_mut(), code, w, l)
}

unsafe fn pump(wait: u32) {
    MsgWaitForMultipleObjects(0, null(), 0, wait, QS_ALLINPUT);
    let mut msg: MSG = std::mem::zeroed();
    while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

fn block_thread() {
    loop {
        if !BLOCK.load(Ordering::Relaxed) {
            BLOCKED.store(false, Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }
        // The listening is per desktop: it is set up again whenever another one takes over.
        crate::input::attach();
        let generation = crate::input::desktop_generation();
        unsafe {
            let module = GetModuleHandleW(null());
            let keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0);
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), module, 0);
            BLOCKED.store(!keys.is_null() && !mouse.is_null(), Ordering::Relaxed);
            if keys.is_null() || mouse.is_null() {
                karst::log!("the computer's mouse and keyboard could not be blocked: {}", std::io::Error::last_os_error());
            }
            while BLOCK.load(Ordering::Relaxed) && generation == crate::input::desktop_generation() && !keys.is_null() && !mouse.is_null() {
                pump(50);
            }
            if !keys.is_null() { UnhookWindowsHookEx(keys); }
            if !mouse.is_null() { UnhookWindowsHookEx(mouse); }
            if keys.is_null() || mouse.is_null() {
                BLOCK.store(false, Ordering::Relaxed);
            }
        }
    }
}

pub fn set_block(on: bool) {
    static START: Once = Once::new();
    START.call_once(|| {
        std::thread::Builder::new().name("block".into()).spawn(block_thread).ok();
    });
    if BLOCK.swap(on, Ordering::Relaxed) != on {
        karst::log!("the computer's own mouse and keyboard: {}", if on { "blocked" } else { "free" });
    }
}

pub fn blocked() -> bool {
    BLOCK.load(Ordering::Relaxed) && BLOCKED.load(Ordering::Relaxed)
}

// ── The computer's own screen ─────────────────────────────────────────────────
//
// A black window lies over everything on the normal desktop. Clicks go through it, and
// Windows is told to leave it out of every capture, so the phone still sees the desktop.

static DARK: AtomicBool = AtomicBool::new(false);
static DARKENED: AtomicBool = AtomicBool::new(false);
const WDA_EXCLUDEFROMCAPTURE: u32 = 0x11;

fn curtain_thread() {
    unsafe {
        let class = wide("KarstCurtain");
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(DefWindowProcW);
        wc.hInstance = GetModuleHandleW(null());
        wc.hbrBackground = GetStockObject(BLACK_BRUSH) as _;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0, 0, 1, 1,
            null_mut(), null_mut(), wc.hInstance, null(),
        );
        if window.is_null() {
            karst::log!("no black screen: {}", std::io::Error::last_os_error());
            return;
        }
        SetLayeredWindowAttributes(window, 0, 255, LWA_ALPHA);
        // Without this the phone would get the black window too, so then there is none.
        let hidden_from_capture = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE) != 0;
        let mut shown = false;
        loop {
            let want = DARK.load(Ordering::Relaxed) && hidden_from_capture;
            if DARK.load(Ordering::Relaxed) && !hidden_from_capture {
                karst::log!("no black screen: this Windows cannot keep a window out of the picture");
                DARK.store(false, Ordering::Relaxed);
            }
            if want {
                let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
                let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
                // Said again and again: other windows ask to be on top too, and screens change.
                SetWindowPos(window, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | if shown { 0 } else { SWP_SHOWWINDOW });
                shown = true;
            } else if shown {
                ShowWindow(window, SW_HIDE);
                shown = false;
            }
            DARKENED.store(shown, Ordering::Relaxed);
            pump(if shown { 250 } else { 100 });
        }
    }
}

pub fn set_dark(on: bool) {
    static START: Once = Once::new();
    START.call_once(|| {
        std::thread::Builder::new().name("curtain".into()).spawn(curtain_thread).ok();
    });
    if DARK.swap(on, Ordering::Relaxed) != on {
        karst::log!("the computer's own screen: {}", if on { "blacked out" } else { "showing" });
    }
}

pub fn darkened() -> bool {
    DARK.load(Ordering::Relaxed) && DARKENED.load(Ordering::Relaxed)
}

/// Gives the computer back as it was; at the end of every session.
pub fn release() {
    if BLOCK.load(Ordering::Relaxed) { set_block(false); }
    if DARK.load(Ordering::Relaxed) { set_dark(false); }
}
