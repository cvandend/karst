//! KarstSetup.exe is this program with a package behind it, put there by tools/package.py:
//!
//!   program | "KARSTPK1" | u32 length | index (JSON) | file, file, …  (each zlib)
//!
//! The package starts where the last section of the program ends, so a code signature, which
//! Windows puts at the very end, does not move it.
//!
//! Without a package it is the uninstaller: a copy of the program part alone is left in the
//! Karst folder for that. Started there, it runs from a copy in the temp folder, so that the
//! Karst folder can go.
//!
//! The person's own start shows the question and the pairing code. The work that takes an
//! administrator runs in a second start of this file, with `--install` or `--remove`, for
//! which Windows asks once.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows_sys::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDOK, IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_OKCANCEL, MB_YESNO, SW_HIDE};

const MAGIC: &[u8; 8] = b"KARSTPK1";
/// Shown next to Karst in the list of installed apps.
const ICON: &[u8] = include_bytes!("../../../../assets/icon/windows/karst.ico");
const NO_WINDOW: u32 = 0x0800_0000;
const UNINSTALL_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Karst";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const SETUP: &str = "karst-setup.exe";
/// Where the package is unpacked: inside the Karst folder, which only administrators write.
const UNPACKED: &str = "setup-files";

#[derive(Deserialize)]
struct Index {
    version: String,
    /// The relay a new install uses. Empty: the person names one, on the command line.
    #[serde(default)]
    relay: String,
    files: Vec<Packed>,
}

#[derive(Deserialize)]
struct Packed {
    name: String,
    /// Bytes in the package (zlib).
    packed: usize,
    sha256: String,
}

struct Package {
    index: Index,
    /// The whole file, and where the first packed file starts in it.
    bytes: Vec<u8>,
    files_at: usize,
    program_len: usize,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ask(text: &str, flags: u32) -> i32 {
    unsafe { MessageBoxW(null_mut(), wide(text).as_ptr(), wide("Karst Setup").as_ptr(), flags) }
}

fn programs() -> PathBuf {
    PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into())).join("Karst")
}

fn data() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into())).join("Karst")
}

/// What an elevated start wrote down for the person's own start to show.
fn log_file() -> PathBuf {
    std::env::temp_dir().join("karst-setup.log")
}

/// Where the program ends in its own file: the end of the last section.
fn program_end(bytes: &[u8]) -> Option<usize> {
    let u16_at = |at: usize| bytes.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let pe = u32_at(0x3c)?;
    if bytes.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let sections = u16_at(pe + 6)?;
    let table = pe + 24 + u16_at(pe + 20)?;
    (0..sections).filter_map(|i| Some(u32_at(table + 40 * i + 20)? + u32_at(table + 40 * i + 16)?)).max()
}

fn package() -> Option<Package> {
    let bytes = std::fs::read(std::env::current_exe().ok()?).ok()?;
    let end = program_end(&bytes)?;
    if bytes.get(end..end + 8)? != MAGIC {
        return None;
    }
    let len = u32::from_le_bytes(bytes.get(end + 8..end + 12)?.try_into().ok()?) as usize;
    let index: Index = serde_json::from_slice(bytes.get(end + 12..end + 12 + len)?).ok()?;
    Some(Package { index, files_at: end + 12 + len, program_len: end, bytes })
}

fn run(program: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(program).args(args).creation_flags(NO_WINDOW).output().map_err(|e| format!("{}: {e}", program.display()))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_string();
    if out.status.success() { Ok(text) } else { Err(text) }
}

/// Starts this file again as an administrator and waits for it. Windows asks the person.
fn elevated(args: &str) -> Result<(), String> {
    let exe = wide(&std::env::current_exe().map_err(|e| e.to_string())?.to_string_lossy());
    let (verb, args) = (wide("runas"), wide(args));
    let _ = std::fs::remove_file(log_file());
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = exe.as_ptr();
        info.lpParameters = args.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            return Err("Windows did not give permission.".into());
        }
        let mut code = 1u32;
        if WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0 {
            GetExitCodeProcess(info.hProcess, &mut code);
        }
        CloseHandle(info.hProcess);
        if code == 0 {
            return Ok(());
        }
    }
    Err(std::fs::read_to_string(log_file()).unwrap_or_default().trim().to_string())
}

fn set_text(root: windows_sys::Win32::System::Registry::HKEY, key: &str, name: &str, value: &str) {
    let value = wide(value);
    unsafe { RegSetKeyValueW(root, wide(key).as_ptr(), wide(name).as_ptr(), REG_SZ, value.as_ptr() as *const _, (value.len() * 2) as u32) };
}

fn set_number(root: windows_sys::Win32::System::Registry::HKEY, key: &str, name: &str, value: u32) {
    unsafe { RegSetKeyValueW(root, wide(key).as_ptr(), wide(name).as_ptr(), REG_DWORD, &value as *const u32 as *const _, 4) };
}

// ── Installing ────────────────────────────────────────────────────────────────

/// The person's own start.
fn install(package: &Package, relay: Option<&str>) {
    let installed = programs().join("karstd.exe").exists();
    let question = if installed {
        format!("Update Karst on this computer to version {}?", package.index.version)
    } else {
        format!("Install Karst {} on this computer?", package.index.version)
    };
    if ask(&question, MB_OKCANCEL | MB_ICONQUESTION) != IDOK {
        return;
    }
    let args = match relay {
        Some(relay) => format!("--install \"{relay}\""),
        None => "--install".to_string(),
    };
    if let Err(why) = elevated(&args) {
        ask(&format!("Karst was not installed.\n\n{why}"), MB_OK | MB_ICONERROR);
        return;
    }
    // The icon next to the clock belongs to the person, not to the administrator: it starts
    // here, and with Windows from now on.
    let tray = programs().join("karst-tray.exe");
    set_text(HKEY_CURRENT_USER, RUN_KEY, "Karst", &format!("\"{}\"", tray.display()));
    let mut start = std::process::Command::new(&tray);
    if !installed {
        // A new install: straight to the code for the phone.
        start.arg("--pair");
    }
    if start.spawn().is_err() {
        ask("Karst is installed, but its icon could not be started. Sign out and in again.", MB_OK | MB_ICONINFORMATION);
    } else if installed {
        ask(&format!("Karst {} is installed.", package.index.version), MB_OK | MB_ICONINFORMATION);
    }
}

/// Unpacks every file of the package into a folder, checked against the index.
fn unpack(package: &Package, to: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut at = package.files_at;
    for file in &package.index.files {
        // Only plain names: nothing in the package may land outside the folder.
        if file.name.contains(['/', '\\', ':']) || file.name.starts_with('.') {
            return Err(format!("unexpected file in the package: {}", file.name));
        }
        let packed = package.bytes.get(at..at + file.packed).ok_or("the package is cut short")?;
        at += file.packed;
        let mut plain = Vec::new();
        flate2::read::ZlibDecoder::new(packed).read_to_end(&mut plain).map_err(|e| format!("{}: {e}", file.name))?;
        if hex::encode(Sha256::digest(&plain)) != file.sha256 {
            return Err(format!("{} is damaged. Download Karst Setup again.", file.name));
        }
        std::fs::write(to.join(&file.name), plain).map_err(|e| format!("{}: {e}", file.name))?;
    }
    Ok(())
}

/// The administrator's start: unpacks, installs the service, names the relay.
fn install_elevated(package: &Package, relay: Option<&str>) -> Result<(), String> {
    let programs = programs();
    let unpacked = programs.join(UNPACKED);
    unpack(package, &unpacked)?;
    // karst.exe knows the rest: the programs, the service, the protected data folder.
    run(&unpacked.join("karst.exe"), &["service", "install"])?;
    // The service install takes the three programs it starts; the others come along here.
    for file in &package.index.files {
        let to = programs.join(&file.name);
        if !["karstd.exe", "karst.exe", "karst-tray.exe"].contains(&file.name.as_str()) {
            let _ = std::fs::rename(&to, programs.join(format!("{}.old-0", file.name)));
            std::fs::copy(unpacked.join(&file.name), &to).map_err(|e| format!("{}: {e}", file.name))?;
        }
    }
    let _ = std::fs::remove_dir_all(&unpacked);

    // A relay that is already set stays, unless the person names another one.
    let karst = programs.join("karst.exe");
    let has_relay = run(&karst, &["relay"]).map(|t| !t.contains("no relay yet")).unwrap_or(false);
    match relay.or(if has_relay || package.index.relay.is_empty() { None } else { Some(package.index.relay.as_str()) }) {
        Some(relay) => {
            run(&karst, &["relay", relay])?;
        }
        None if !has_relay => return Err("No relay is set. Start again with the relay address: KarstSetup.exe wss://your-relay.example".into()),
        None => {}
    }

    // The uninstaller is the program part of this file, without the package.
    let setup = programs.join(SETUP);
    std::fs::write(&setup, &package.bytes[..package.program_len]).map_err(|e| format!("{SETUP}: {e}"))?;
    set_text(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "DisplayName", "Karst");
    set_text(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "DisplayVersion", &package.index.version);
    set_text(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "Publisher", "Karst");
    set_text(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "URLInfoAbout", "https://getkarst.net");
    set_text(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "InstallLocation", &programs.to_string_lossy());
    let icon = programs.join("karst.ico");
    let _ = std::fs::write(&icon, ICON);
    set_text(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "DisplayIcon", &icon.to_string_lossy());
    set_text(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "UninstallString", &format!("\"{}\"", setup.display()));
    set_number(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "NoModify", 1);
    set_number(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "NoRepair", 1);
    set_number(HKEY_LOCAL_MACHINE, UNINSTALL_KEY, "EstimatedSize", (package.bytes.len() / 1024 * 3) as u32);
    Ok(())
}

// ── Removing ──────────────────────────────────────────────────────────────────

fn remove() {
    if ask("Remove Karst from this computer?\n\nPaired devices are removed too.", MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) != IDYES {
        return;
    }
    match elevated("--remove") {
        Ok(()) => {
            let _ = run(Path::new("reg"), &["delete", &format!("HKCU\\{RUN_KEY}"), "/v", "Karst", "/f"]);
            ask("Karst is removed.", MB_OK | MB_ICONINFORMATION);
        }
        Err(why) => {
            ask(&format!("Karst was not removed.\n\n{why}"), MB_OK | MB_ICONERROR);
        }
    }
}

fn remove_elevated() -> Result<(), String> {
    let programs = programs();
    // Stops the service, karstd and the icons, then takes the service away. A Karst without
    // a service (started by its icon only) has nothing to delete there.
    if let Err(why) = run(&programs.join("karst.exe"), &["service", "remove"]) {
        let _ = run(Path::new("taskkill"), &["/f", "/im", "karstd.exe"]);
        let _ = run(Path::new("taskkill"), &["/f", "/im", "karst-tray.exe"]);
        if run(Path::new("sc"), &["query", "Karst"]).is_ok() {
            return Err(why);
        }
    }
    unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, wide(UNINSTALL_KEY).as_ptr()) };
    let _ = std::fs::remove_dir_all(data());
    // Nothing in the folder runs any more: the uninstaller itself was started from a copy
    // outside it (see main).
    let folder = programs.to_string_lossy().into_owned();
    if !folder.to_lowercase().ends_with("\\karst") {
        return Err(format!("unexpected folder: {folder}"));
    }
    for _ in 0..20 {
        if std::fs::remove_dir_all(&programs).is_ok() || !programs.exists() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Err(format!("Some files in {folder} are in use. Delete the folder by hand."))
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let package = package();
    let first = args.first().map(String::as_str);
    let second = args.get(1).map(String::as_str);
    let done = match (first, &package) {
        (Some("--install"), Some(package)) => Some(install_elevated(package, second)),
        (Some("--remove"), _) => Some(remove_elevated()),
        // For the release steps: unpacks into a folder and installs nothing.
        (Some("--unpack"), Some(package)) => Some(second.ok_or("--unpack FOLDER".to_string()).and_then(|to| unpack(package, Path::new(to)))),
        _ => None,
    };
    // An elevated start has no window: what went wrong goes to the start that has one.
    if let Some(done) = done {
        if let Err(why) = done {
            let _ = std::fs::write(log_file(), why);
            std::process::exit(1);
        }
        return;
    }
    match package {
        Some(package) => install(&package, first.filter(|a| a.starts_with("ws"))),
        // Windows does not delete a program that runs, so the uninstaller in the Karst
        // folder hands over to a copy of itself outside it.
        None if std::env::current_exe().map(|e| e.starts_with(programs())).unwrap_or(false) => {
            let copy = std::env::temp_dir().join("karst-uninstall.exe");
            // A copy that is already there and running (a second click) cannot be written over,
            // and need not be.
            let _ = std::env::current_exe().and_then(|e| std::fs::copy(e, &copy));
            let started = std::process::Command::new(&copy).spawn();
            if started.is_err() {
                ask("The uninstaller could not start.", MB_OK | MB_ICONERROR);
            }
        }
        None => remove(),
    }
}
