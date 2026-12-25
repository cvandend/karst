//! Where files are on Windows, and who may see them.

use std::ffi::c_void;
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows_sys::Win32::UI::Shell::{
    SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Videos,
};

const HIDDEN: u32 = 0x2;
const LINK: u32 = 0x400;
type Code = &'static str;

/// While this lives, the thread acts as the person who is signed in.
pub struct AsUser(HANDLE);

impl AsUser {
    pub fn new() -> Result<AsUser, Code> {
        if !crate::input::following() {
            // Not the service: the program already runs as the person at the computer.
            return Ok(AsUser(null_mut()));
        }
        unsafe {
            let mut token: HANDLE = null_mut();
            if WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut token) == 0 {
                return Err("nobody");
            }
            if crate::service::input_desktop().as_deref() != Some("Default") {
                CloseHandle(token);
                return Err("locked");
            }
            if ImpersonateLoggedOnUser(token) == 0 {
                CloseHandle(token);
                return Err("failed");
            }
            Ok(AsUser(token))
        }
    }

    fn folder(&self, id: &GUID) -> Option<PathBuf> {
        unsafe {
            let mut p: *mut u16 = null_mut();
            let hr = SHGetKnownFolderPath(id, 0, self.0, &mut p);
            let out = (hr >= 0 && !p.is_null()).then(|| {
                let len = (0..).take_while(|&i| *p.add(i) != 0).count();
                PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)))
            });
            CoTaskMemFree(p as *const c_void);
            out
        }
    }
}

impl AsUser {
    /// The places somebody looks first.
    pub fn places(&self) -> Vec<PathBuf> {
        [&FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Downloads, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos].into_iter().filter_map(|id| self.folder(id)).collect()
    }

    pub fn downloads(&self) -> Option<PathBuf> {
        self.folder(&FOLDERID_Downloads)
    }
}

impl Drop for AsUser {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RevertToSelf();
                CloseHandle(self.0);
            }
        }
    }
}


/// The drives: a name to show and where each begins.
pub fn drives() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let drives = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if drives & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
        let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
        if kind < 2 {
            continue;
        }
        // Only a disk inside the computer is asked for its name; the others can take long to answer.
        let mut label = [0u16; 64];
        if kind == 3 {
            unsafe { GetVolumeInformationW(wide.as_ptr(), label.as_mut_ptr(), 64, null_mut(), null_mut(), null_mut(), null_mut(), 0) };
        }
        let len = label.iter().position(|&c| c == 0).unwrap_or(0);
        let label = String::from_utf16_lossy(&label[..len]);
        out.push((if label.is_empty() { format!("{letter}:") } else { format!("{label} ({letter}:)") }, root));
    }
    out
}

pub fn hidden(meta: &fs::Metadata, _name: &std::ffi::OsStr) -> bool {
    meta.file_attributes() & HIDDEN != 0
}

pub fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & LINK != 0
}
