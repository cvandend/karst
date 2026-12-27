//! Things a session may change about the desktop for as long as it lasts: the screen's
//! resolution and the wallpaper. Neither is saved; both are put back when the session ends.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_SETDESKWALLPAPER};

static RESOLUTION_CHANGED: AtomicBool = AtomicBool::new(false);
static WALLPAPER_HIDDEN: AtomicBool = AtomicBool::new(false);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The screen the session shows, by the name Windows knows it under.
fn shown() -> Option<Vec<u16>> {
    crate::screens::chosen().map(|s| wide(&s.device))
}

/// The resolutions the shown screen can be set to, largest first, and the one it has now.
pub fn resolutions() -> (Vec<(u32, u32)>, (u32, u32)) {
    crate::input::attach();
    let mut list: Vec<(u32, u32)> = Vec::new();
    let mut now = (0, 0);
    unsafe {
        let mut mode: DEVMODEW = zeroed();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        let device = shown();
        let device = device.as_ref().map_or(null(), |d| d.as_ptr());
        if EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &mut mode) != 0 {
            now = (mode.dmPelsWidth, mode.dmPelsHeight);
        }
        let mut i = 0;
        while EnumDisplaySettingsW(device, i, &mut mode) != 0 {
            i += 1;
            let size = (mode.dmPelsWidth, mode.dmPelsHeight);
            // Smaller ones leave no room for Windows itself.
            if mode.dmBitsPerPel >= 24 && size.0 >= 1024 && size.1 >= 720 && !list.contains(&size) {
                list.push(size);
            }
        }
    }
    list.sort_by_key(|&(w, h)| std::cmp::Reverse((w as u64 * h as u64, w)));
    list.truncate(14);
    (list, now)
}

/// Sets the shown screen to another resolution until `restore` is called. Not saved.
pub fn set_resolution(width: u32, height: u32) -> bool {
    crate::input::attach();
    if !resolutions().0.contains(&(width, height)) {
        return false;
    }
    unsafe {
        let mut mode: DEVMODEW = zeroed();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        mode.dmPelsWidth = width;
        mode.dmPelsHeight = height;
        mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        let device = shown();
        let ok = ChangeDisplaySettingsExW(device.as_ref().map_or(null(), |d| d.as_ptr()), &mode, null_mut(), CDS_FULLSCREEN, null()) == DISP_CHANGE_SUCCESSFUL;
        if ok {
            RESOLUTION_CHANGED.store(true, Ordering::Relaxed);
            karst::log!("screen: resolution set to {width} x {height} for this session");
        }
        ok
    }
}

/// Puts back what the session changed.
pub fn restore() {
    if RESOLUTION_CHANGED.swap(false, Ordering::Relaxed) {
        crate::input::attach();
        unsafe { ChangeDisplaySettingsExW(null(), null(), null_mut(), 0, null()) };
        karst::log!("screen: resolution put back");
    }
    if WALLPAPER_HIDDEN.load(Ordering::Relaxed) {
        wallpaper(false);
    }
}

/// Hides the wallpaper, or shows it again. A plain background takes fewer bits to send.
pub fn wallpaper(hide: bool) {
    if WALLPAPER_HIDDEN.swap(hide, Ordering::Relaxed) == hide {
        return;
    }
    // The wallpaper belongs to the person signed in. The service runs as the system, so it
    // has a small program run as that person do it.
    if crate::input::following() {
        unsafe { as_user(if hide { "wallpaper hide" } else { "wallpaper show" }) };
    } else {
        apply_wallpaper(hide);
    }
}

/// What `karstd wallpaper hide|show` does, as the person signed in.
pub fn apply_wallpaper(hide: bool) {
    unsafe {
        let mut path = [0u16; 520];
        if !hide {
            // Where the wallpaper is has stayed in the settings all along.
            let mut size = (path.len() * 2) as u32;
            let (key, value) = (wide("Control Panel\\Desktop"), wide("WallPaper"));
            if RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, null_mut(), path.as_mut_ptr() as *mut _, &mut size) != 0 {
                return;
            }
        }
        SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, path.as_mut_ptr() as *mut _, 0);
    }
}

unsafe fn as_user(arguments: &str) {
    let mut token: HANDLE = null_mut();
    if WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut token) == 0 {
        return; // nobody is signed in
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut line = wide(&format!("\"{}\" {arguments}", exe.to_string_lossy()));
    let desktop = wide("winsta0\\Default");
    let mut si: STARTUPINFOW = zeroed();
    si.cb = size_of::<STARTUPINFOW>() as u32;
    si.lpDesktop = desktop.as_ptr() as *mut u16;
    let mut pi: PROCESS_INFORMATION = zeroed();
    if CreateProcessAsUserW(token, null(), line.as_mut_ptr(), null(), null(), 0, CREATE_NO_WINDOW, null(), null(), &si, &mut pi) != 0 {
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    CloseHandle(token);
}
