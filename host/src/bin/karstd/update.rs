//! Updating an installed Karst by itself.
//!
//! The service looks for a new release now and then. It fetches one into a folder of its own,
//! checks it against the release key, tries the new program once, and then waits until no
//! session is open. Only then are the programs changed and the service started again.
//!
//! Nobody may be at the computer when this happens, so a release that does not work must not
//! be the end of it. The old programs are kept until the new ones have come online once. A
//! new Karst that fails to start three times, or that is not online within a few minutes, is
//! taken out again and the old one put back; that release is then never tried again.

use anyhow::{anyhow, bail, Result};
use karst::update::{self, Manifest};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateEventW, OpenEventW, ResetEvent, SetEvent, WaitForSingleObject};

/// Raised by the worker while a phone is in a session: no update then.
pub const BUSY: &str = "Global\\KarstBusy";
/// Raised by the worker once the server has taken it: this Karst works.
pub const ONLINE: &str = "Global\\KarstOnline";
/// Raised to look for a release right now.
pub const NOW: &str = "Global\\KarstUpdateNow";

const PENDING: &str = "update-pending.json";
const SKIP: &str = "update-skip.txt";
const EVERY: Duration = Duration::from_secs(6 * 3600);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Made by the service, which starts first; the worker only opens them.
pub fn make_event(name: &str, manual: bool) -> HANDLE {
    unsafe { CreateEventW(null(), manual as i32, 0, wide(name).as_ptr()) }
}

/// Raises or lowers one of the events from the worker. Without the service there is nothing
/// to tell, and nothing happens.
pub fn signal(name: &str, on: bool) {
    unsafe {
        let event = OpenEventW(0x0002 /* EVENT_MODIFY_STATE */, 0, wide(name).as_ptr());
        if event.is_null() {
            return;
        }
        if on { SetEvent(event) } else { ResetEvent(event) };
        CloseHandle(event);
    }
}

pub fn is_set(event: HANDLE) -> bool {
    !event.is_null() && unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0
}

/// Renames a file the plain way. Rust's own rename asks Windows for more than it grants on
/// a program that is running, and that is exactly what has to be moved aside here.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let w = |p: &Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
    // A virus scanner may hold a file for a moment; that is no reason to give the update up.
    let mut tries = 0;
    loop {
        if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileExW(w(from).as_ptr(), w(to).as_ptr(), 0) } != 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        tries += 1;
        if e.raw_os_error() != Some(32) || tries > 40 {
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn programs() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default()
}

fn skipped(dir: &Path) -> Vec<u64> {
    std::fs::read_to_string(dir.join(SKIP)).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).collect()
}

fn old_name(name: &str, n: u64) -> String {
    format!("{name}.old-{n}")
}

// ── Fetching ──────────────────────────────────────────────────────────────────

/// Looks for a release newer than what is installed and fetches it into `update\`. Gives its
/// manifest when everything is there and checked.
fn fetch(dir: &Path, server: &str) -> Result<Option<Manifest>> {
    let base = update::http_base(server);
    let Some((envelope, m)) = update::latest(&base)? else { return Ok(None) };
    if m.n <= update::installed(dir) || skipped(dir).contains(&m.n) {
        return Ok(None);
    }
    let fresh = dir.join("update");
    let _ = std::fs::remove_dir_all(&fresh);
    std::fs::create_dir_all(&fresh)?;
    for f in &m.files {
        let mut data = Vec::with_capacity(f.size as usize);
        for hash in &f.parts {
            data.extend_from_slice(&update::get_part(&base, hash)?);
        }
        if data.len() as u64 != f.size || update::sha(&data) != f.sha256 {
            bail!("{} of the release arrived damaged", f.name);
        }
        std::fs::write(fresh.join(&f.name), data)?;
    }
    std::fs::write(fresh.join(update::INSTALLED), envelope)?;
    // A program that cannot even say its name on this computer is not let in.
    let out = std::process::Command::new(fresh.join("karstd.exe")).arg("version").output()?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || said.trim() != format!("karstd {}", m.v) {
        skip(dir, m.n);
        bail!("the new karstd did not start here (it said: {})", said.trim());
    }
    Ok(Some(m))
}

fn skip(dir: &Path, n: u64) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(SKIP)) {
        let _ = writeln!(f, "{n}");
    }
}

/// Runs in the service for as long as it lives. `ready` is raised when a release waits in
/// `update\` to be put in place; that is done by the service's own loop.
pub fn watch(ready: Arc<AtomicBool>, now: HANDLE, note: fn(&str)) {
    if update::release_pub().is_none() {
        note("updates are off: this Karst was built without a release key");
        return;
    }
    let dir = programs();
    let now = now as usize;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(45));
        let mut last_error = String::new();
        loop {
            if !ready.load(Ordering::Relaxed) {
                let server = karst::load_state().map(|s| s.server).unwrap_or_default();
                match fetch(&dir, &server) {
                    Ok(Some(m)) => {
                        note(&format!("release {} is here, waiting for a quiet moment", m.v));
                        ready.store(true, Ordering::Relaxed);
                    }
                    Ok(None) => last_error.clear(),
                    // The same trouble is written down once, not every six hours.
                    Err(e) => {
                        let text = format!("{e:#}");
                        if text != last_error {
                            note(&format!("no update this time: {text}"));
                            last_error = text;
                        }
                    }
                }
            }
            unsafe { WaitForSingleObject(now as HANDLE, EVERY.as_millis() as u32) };
        }
    });
}

pub fn test(step: &str) -> Result<()> {
    fn say(text: &str) {
        println!("{text}");
    }
    let dir = programs();
    match step {
        "fetch" => {
            let server = karst::load_state()?.server;
            match fetch(&dir, &server)? {
                Some(m) => println!("fetched {} ({})", m.v, m.n),
                None => println!("nothing newer than {}", update::installed(&dir)),
            }
        }
        "install" => println!("in place: {}", install()?.v),
        "trial" => println!("on trial: {}", on_trial(say)),
        "works" => works(say),
        "rollback" => roll_back(say, "asked for"),
        _ => bail!("fetch | install | trial | works | rollback"),
    }
    Ok(())
}

// ── Changing the programs ─────────────────────────────────────────────────────

/// Puts the fetched release in place. The old programs stay beside the new ones under another
/// name: Windows lets a running program be renamed, not replaced.
pub fn install() -> Result<Manifest> {
    let dir = programs();
    let fresh = dir.join("update");
    let envelope = std::fs::read_to_string(fresh.join(update::INSTALLED))?;
    let m = update::open(&envelope)?;
    let from = update::installed(&dir);
    let names: Vec<String> = m.files.iter().map(|f| f.name.clone()).chain([update::INSTALLED.to_string()]).collect();
    let mut moved: Vec<&String> = Vec::new();
    let result = (|| -> Result<()> {
        for name in &names {
            let now = dir.join(name);
            if now.exists() {
                rename(&now, &dir.join(old_name(name, m.n))).map_err(|e| anyhow!("{name} could not be moved aside: {e}"))?;
            }
            moved.push(name);
            rename(&fresh.join(name), &now).map_err(|e| anyhow!("the new {name} could not be put in place: {e}"))?;
        }
        std::fs::write(dir.join(PENDING), serde_json::json!({ "n": m.n, "v": m.v, "from": from, "tries": 0, "names": names }).to_string())?;
        Ok(())
    })();
    if let Err(e) = result {
        // Half a change is worse than none: everything goes back.
        for name in moved {
            let old = dir.join(old_name(name, m.n));
            if old.exists() {
                let _ = std::fs::remove_file(dir.join(name));
                let _ = rename(&old, &dir.join(name));
            }
        }
        skip(&dir, m.n);
        return Err(e);
    }
    Ok(m)
}

fn pending(dir: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(PENDING)).ok()?).ok()
}

fn names_of(p: &serde_json::Value) -> Vec<String> {
    p["names"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// Called first thing when the service starts. True when a new release is on trial; the
/// service then has to call `works` or `roll_back`.
pub fn on_trial(note: fn(&str)) -> bool {
    let dir = programs();
    let Some(mut p) = pending(&dir) else {
        tidy(&dir);
        return false;
    };
    let tries = p["tries"].as_u64().unwrap_or(0) + 1;
    if tries > 3 {
        roll_back(note, "it did not stay up");
    }
    p["tries"] = tries.into();
    let _ = std::fs::write(dir.join(PENDING), p.to_string());
    true
}

/// The new release has come online: the old programs can go.
pub fn works(note: fn(&str)) {
    let dir = programs();
    if let Some(p) = pending(&dir) {
        let _ = std::fs::remove_file(dir.join(PENDING));
        note(&format!("updated to {}", p["v"].as_str().unwrap_or("?")));
    }
    tidy(&dir);
}

/// Old programs that are no longer needed. One that is still running stays until next time.
fn tidy(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir.join("update"));
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".old-") || name.contains(".bad-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Puts the previous programs back and starts the service again with them.
pub fn roll_back(note: fn(&str), why: &str) -> ! {
    let dir = programs();
    if let Some(p) = pending(&dir) {
        let n = p["n"].as_u64().unwrap_or(0);
        for name in names_of(&p) {
            let old = dir.join(old_name(&name, n));
            if let Err(e) = rename(&dir.join(&name), &dir.join(format!("{name}.bad-{n}"))) {
                note(&format!("{name} could not be taken out: {e}"));
            }
            // What was not there before the release is simply gone again.
            if old.exists() {
                if let Err(e) = rename(&old, &dir.join(&name)) {
                    note(&format!("the earlier {name} could not be put back: {e}"));
                }
            }
        }
        skip(&dir, n);
        let _ = std::fs::remove_file(dir.join(PENDING));
        note(&format!("release {} was taken out again ({why}); the one before is back", p["v"].as_str().unwrap_or("?")));
    }
    // Ending without a word makes Windows start the service again, now with the old program.
    std::process::exit(1)
}
