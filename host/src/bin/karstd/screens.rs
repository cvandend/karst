//! The screens of this computer: which there are, which one a session shows, and the virtual
//! screen, which is switched on only for a session on a computer whose monitor is off.

use serde_json::{json, Value};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Graphics::Gdi::*;

#[derive(Clone, PartialEq, Debug)]
pub struct Screen {
    /// The number in the name Windows gives it, as in \\.\DISPLAY3.
    pub id: u32,
    pub device: String,
    /// Where it is on the desktop, which spans all screens.
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub main: bool,
    /// Not a monitor: a driver that stands in for one.
    pub made_up: bool,
}

fn text(wide: &[u16]) -> String {
    String::from_utf16_lossy(&wide[..wide.iter().position(|&c| c == 0).unwrap_or(wide.len())])
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read() -> Vec<Screen> {
    crate::input::attach();
    let mut list = Vec::new();
    let mut i = 0;
    loop {
        let mut d: DISPLAY_DEVICEW = unsafe { zeroed() };
        d.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        if unsafe { EnumDisplayDevicesW(null(), i, &mut d, 0) } == 0 {
            break;
        }
        i += 1;
        if d.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 || d.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER != 0 {
            continue;
        }
        let mut mode: DEVMODEW = unsafe { zeroed() };
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        if unsafe { EnumDisplaySettingsExW(d.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode, 0) } == 0 {
            continue;
        }
        let device = text(&d.DeviceName);
        let at = unsafe { mode.Anonymous1.Anonymous2.dmPosition };
        list.push(Screen {
            id: device.trim_start_matches(|c: char| !c.is_ascii_digit()).parse().unwrap_or(i),
            device,
            left: at.x,
            top: at.y,
            width: mode.dmPelsWidth as i32,
            height: mode.dmPelsHeight as i32,
            main: d.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0,
            made_up: text(&d.DeviceString).to_lowercase().contains("virtual"),
        });
    }
    // From left to right, as they stand on the desk.
    list.sort_by_key(|s| (s.left, s.top));
    list
}

/// The screens that are on. Asked for with every move of the pointer, so the answer is kept
/// for half a second.
pub fn list() -> Vec<Screen> {
    static KEPT: Mutex<Option<(Instant, Vec<Screen>)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap();
    match kept.as_ref() {
        Some((when, list)) if when.elapsed() < Duration::from_millis(500) => list.clone(),
        _ => {
            let list = read();
            *kept = Some((Instant::now(), list.clone()));
            list
        }
    }
}

static CHOSEN: Mutex<Option<u32>> = Mutex::new(None);

/// The screen the session shows: the one that was chosen, or the main one.
pub fn chosen() -> Option<Screen> {
    let list = list();
    let wanted = *CHOSEN.lock().unwrap();
    list.iter().find(|s| Some(s.id) == wanted).or_else(|| list.iter().find(|s| s.main)).or(list.first()).cloned()
}

/// The number of the screen the session shows; 0 when there is none.
pub fn shown() -> u32 {
    chosen().map_or(0, |s| s.id)
}

pub fn choose(id: u32) -> bool {
    if !list().iter().any(|s| s.id == id) {
        return false;
    }
    *CHOSEN.lock().unwrap() = Some(id);
    true
}

/// What the phone is told: the screens from left to right.
pub fn json() -> Vec<Value> {
    list().iter().enumerate().map(|(n, s)| json!({ "id": s.id, "n": n + 1, "w": s.width, "h": s.height, "main": s.main, "virt": s.made_up })).collect()
}

// ── The virtual screen ───────────────────────────────────────────────────────
//
// Windows treats it as a monitor that is always on: windows open on it and the pointer goes
// there, where nobody at the desk can see them. So it is on only while a session needs it.

/// The driver's place in the device tree, when it is installed.
fn virtual_node() -> Option<u32> {
    unsafe {
        let class = wide("{4d36e968-e325-11ce-bfc1-08002be10318}"); // display adapters
        let flags = 0x200 | 0x100; // of this class, and present
        let mut length = 0u32;
        if CM_Get_Device_ID_List_SizeW(&mut length, class.as_ptr(), flags) != 0 || length == 0 {
            return None;
        }
        let mut ids = vec![0u16; length as usize];
        if CM_Get_Device_ID_ListW(class.as_ptr(), ids.as_mut_ptr(), length, flags) != 0 {
            return None;
        }
        for id in ids.split(|&c| c == 0).filter(|id| !id.is_empty()) {
            let id: Vec<u16> = id.iter().copied().chain(std::iter::once(0)).collect();
            let mut node = 0u32;
            if CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0) != 0 {
                continue;
            }
            let mut name = [0u16; 256];
            let mut size = (name.len() * 2) as u32;
            if CM_Get_DevNode_Registry_PropertyW(node, 1 /* its description */, null_mut(), name.as_mut_ptr() as *mut _, &mut size, 0) != 0 {
                continue;
            }
            let name = text(&name).to_lowercase();
            // Other programs bring a virtual screen of their own, which is theirs to switch.
            if name.contains("virtual display") && !name.contains("teamviewer") {
                return Some(node);
            }
        }
        None
    }
}

/// Whether the virtual screen is switched on; None without the driver.
pub fn virtual_on() -> Option<bool> {
    let node = virtual_node()?;
    let (mut status, mut problem) = (0u32, 0u32);
    if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) } != 0 {
        return None;
    }
    Some(problem != 22 /* switched off */)
}

fn set_virtual(on: bool) -> bool {
    let Some(node) = virtual_node() else { return false };
    // Switching off holds until Windows restarts, not for good: should Karst ever be gone,
    // the screen comes back by itself.
    let result = unsafe { if on { CM_Enable_DevNode(node, 0) } else { CM_Disable_DevNode(node, 0) } };
    if result != 0 {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            karst::log!("screen: the virtual screen could not be switched {} (code {result})", if on { "on" } else { "off" });
        }
    }
    result == 0
}

static SESSIONS: AtomicU32 = AtomicU32::new(0);

/// A session begins or ends.
pub fn session(on: bool) {
    if on {
        SESSIONS.fetch_add(1, Ordering::Relaxed);
        keep();
    } else {
        *CHOSEN.lock().unwrap() = None;
        if SESSIONS.fetch_sub(1, Ordering::Relaxed) == 1 {
            // Not at once: a phone that lost its connection is back within seconds.
            tidy_later(60);
        }
    }
}

/// Called every second of a session: with no monitor on, the virtual screen takes its place.
pub fn keep() {
    if virtual_on() == Some(false) && !list().iter().any(|s| !s.made_up) && set_virtual(true) {
        karst::log!("screen: no monitor is on, the virtual screen is switched on for this session");
    }
}

/// Switches the virtual screen off after a while, unless a session has begun by then.
pub fn tidy_later(seconds: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(seconds));
        if SESSIONS.load(Ordering::Relaxed) == 0 && virtual_on() == Some(true) && set_virtual(false) {
            karst::log!("screen: the virtual screen is switched off");
        }
    });
}
