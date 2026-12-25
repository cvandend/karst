//! Window mode: one window of the computer, shaped like the phone's screen.
//!
//! The phone picks a window. It is moved to the top left of the screen and given the
//! proportions of the phone, and from then on only that part of the screen is sent. When the
//! phone goes back to the whole desktop, or leaves, the window gets its old place and size back.

use std::sync::Mutex;
use windows_sys::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const AVAILABLE: bool = true;

pub struct Window {
    pub id: isize,
    pub title: String,
    pub app: String,
}

/// The window that is shown alone, and where it was before.
static SHOWN: Mutex<Option<(isize, WINDOWPLACEMENT)>> = Mutex::new(None);

fn text_of(window: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(window, buf.as_mut_ptr(), buf.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn app_of(window: HWND) -> (u32, String) {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return (pid, String::new());
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 {
            return (pid, String::new());
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let name = path.rsplit('\\').next().unwrap_or("").to_string();
        (pid, name.strip_suffix(".exe").or_else(|| name.strip_suffix(".EXE")).unwrap_or(&name).to_string())
    }
}

/// A window a person would call a window: on screen, with a name, and not a helper of another.
fn is_real(window: HWND) -> bool {
    unsafe {
        if IsWindowVisible(window) == 0 || GetWindowTextLengthW(window) == 0 {
            return false;
        }
        let ex = GetWindowLongW(window, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW != 0 || (!GetWindow(window, GW_OWNER).is_null() && ex & WS_EX_APPWINDOW == 0) {
            return false;
        }
        // Windows keeps some windows of store apps around that nobody can see.
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(window, DWMWA_CLOAKED as u32, &mut cloaked as *mut u32 as *mut _, 4);
        cloaked == 0
    }
}

unsafe extern "system" fn each(window: HWND, list: LPARAM) -> BOOL {
    let list = &mut *(list as *mut Vec<Window>);
    if is_real(window) {
        let (pid, app) = app_of(window);
        let title = text_of(window);
        // Not Karst's own windows, and not the desktop itself.
        if pid != GetCurrentProcessId() && title != "Program Manager" {
            list.push(Window { id: window as isize, title, app });
        }
    }
    1
}

/// The open windows, the one in front first.
pub fn list() -> Vec<Window> {
    crate::input::attach();
    let mut list: Vec<Window> = Vec::new();
    unsafe { EnumWindows(Some(each), &mut list as *mut _ as LPARAM) };
    list.truncate(60);
    list
}

fn frame(window: HWND) -> Option<RECT> {
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        // What can be seen of the window; its own rectangle has a border nobody sees around it.
        if DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS as u32, &mut r as *mut RECT as *mut _, size_of::<RECT>() as u32) != 0 && GetWindowRect(window, &mut r) == 0 {
            return None;
        }
        Some(r)
    }
}

/// Where the shown window is now, as far as it is on the main screen: left, top, width, height.
/// None when it was closed or put away.
pub fn area() -> Option<(i32, i32, i32, i32)> {
    crate::input::attach();
    let window = SHOWN.lock().unwrap().as_ref()?.0 as HWND;
    unsafe {
        if IsWindow(window) == 0 || IsWindowVisible(window) == 0 || IsIconic(window) != 0 {
            return None;
        }
    }
    let r = frame(window)?;
    let (sw, sh) = crate::input::whole_screen();
    let (left, top) = (r.left.clamp(0, sw - 1), r.top.clamp(0, sh - 1));
    let (right, bottom) = (r.right.clamp(left + 1, sw), r.bottom.clamp(top + 1, sh));
    // A sliver is no use to anyone, and the encoder wants even sizes of some substance.
    if right - left < 120 || bottom - top < 120 {
        return None;
    }
    Some((left, top, (right - left) & !1, (bottom - top) & !1))
}

pub fn shown() -> Option<isize> {
    SHOWN.lock().unwrap().as_ref().map(|s| s.0)
}

/// Shows one window alone, in the proportions `wide` : `high` of the phone's screen.
pub fn show(id: isize, wide: i32, high: i32) -> bool {
    crate::input::attach();
    restore();
    let window = id as HWND;
    unsafe {
        if IsWindow(window) == 0 || !is_real(window) {
            return false;
        }
        let mut place: WINDOWPLACEMENT = std::mem::zeroed();
        place.length = size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(window, &mut place) == 0 {
            return false;
        }
        *SHOWN.lock().unwrap() = Some((id, place));
        // A window that fills the screen or sits in the taskbar cannot be given a size.
        ShowWindow(window, SW_RESTORE);
        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut _, 0);
        let (room_w, room_h) = (work.right - work.left, work.bottom - work.top);
        let (wide, high) = (wide.max(1) as i64, high.max(1) as i64);
        // As large as fits, in the phone's proportions; never so narrow that programs break.
        let mut h = room_h as i64;
        let mut w = h * wide / high;
        if w > room_w as i64 {
            w = room_w as i64;
            h = w * high / wide;
        }
        let w = (w as i32).clamp(360.min(room_w), room_w);
        let h = (h as i32).clamp(300.min(room_h), room_h);
        // The unseen border is counted in, so that what is seen starts at the corner.
        let (mut dx, mut dy, mut dw, mut dh) = (0, 0, 0, 0);
        let mut own: RECT = std::mem::zeroed();
        if let (Some(seen), true) = (frame(window), GetWindowRect(window, &mut own) != 0) {
            dx = seen.left - own.left;
            dy = seen.top - own.top;
            dw = (own.right - own.left) - (seen.right - seen.left);
            dh = (own.bottom - own.top) - (seen.bottom - seen.top);
        }
        SetWindowPos(window, HWND_TOP, work.left - dx, work.top - dy, w + dw, h + dh, SWP_SHOWWINDOW);
        crate::input::to_front(window);
    }
    true
}

/// Gives the shown window its old place back.
pub fn restore() {
    crate::input::attach();
    if let Some((id, place)) = SHOWN.lock().unwrap().take() {
        unsafe {
            if IsWindow(id as HWND) != 0 {
                SetWindowPlacement(id as HWND, &place);
            }
        }
    }
}
