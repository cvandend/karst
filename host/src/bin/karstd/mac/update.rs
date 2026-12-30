//! Karst updating itself on a Mac.
//!
//! A release is fetched and checked as on Windows. Putting it in place is different: the
//! programs live in Karst.app, and macOS only keeps the permissions of an app whose signature
//! stays the same. There are two kinds of install:
//!
//! - From Karst.dmg: the app carries the signature it was shipped with (Developer ID). It
//!   takes releases of its own kind (`update::MAC_APP`), which bring the programs together
//!   with the app's Info.plist, file list and icon, all from one signed app. They go in as
//!   they are.
//! - From mac-install.sh: the new programs are signed here, with the signature this Mac made
//!   for Karst when it was installed.
//!
//! Then Karst stops and launchd starts the new one.
//!
//! The old programs are kept. One of them stays behind as a watcher: when the new Karst is not
//! online within three minutes, it puts the old ones back and that release is never tried again.

use anyhow::{anyhow, bail, Result};
use karst::log;
use karst::update::{self, Manifest};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

pub const BUSY: &str = "busy";
pub const ONLINE: &str = "online";
pub const NOW: &str = "now";

const PENDING: &str = "update-pending.json";
const SKIP: &str = "update-skip.txt";
const EVERY: Duration = Duration::from_secs(6 * 3600);
const TRIAL: Duration = Duration::from_secs(180);
const SIGNATURE: &str = "Karst Local Signing";
/// The app's identifier, which is also the name launchd knows it by.
const LABEL: &str = "net.getkarst.app";

static BUSY_NOW: AtomicBool = AtomicBool::new(false);
static LOOK: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

pub fn signal(name: &str, on: bool) {
    match name {
        BUSY => BUSY_NOW.store(on, Ordering::Relaxed),
        // Online: a release that was on trial has shown that it works.
        ONLINE if on => {
            let pending = karst::data_dir().join(PENDING);
            if let Ok(text) = std::fs::read_to_string(&pending) {
                let _ = std::fs::remove_file(&pending);
                let v = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
                log!("updated to {}", v["v"].as_str().unwrap_or("a new release"));
            }
        }
        NOW if on => {
            *LOOK.0.lock().unwrap() = true;
            LOOK.1.notify_all();
        }
        _ => {}
    }
}

/// Karst.app, when this program runs from inside it.
fn app() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let macos = exe.parent()?;
    let app = macos.parent()?.parent()?;
    (macos.ends_with("Contents/MacOS") && app.extension().is_some_and(|e| e == "app")).then(|| app.to_path_buf())
}

fn skipped(dir: &Path) -> Vec<u64> {
    std::fs::read_to_string(dir.join(SKIP)).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).collect()
}

fn skip(dir: &Path, n: u64) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(SKIP)) {
        let _ = writeln!(f, "{n}");
    }
}

fn run(program: &str, args: &[&str]) -> Result<()> {
    let out = std::process::Command::new(program).args(args).output().map_err(|e| anyhow!("{program}: {e}"))?;
    if !out.status.success() {
        bail!("{program} {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// True for an app that keeps the signature it was shipped with: the packaging wrote that
/// into its Info.plist.
pub fn shipped_signed(app: &Path) -> bool {
    plist_value(app, "KarstSigned").is_some_and(|v| v == "1")
}

pub fn plist_value(app: &Path, key: &str) -> Option<String> {
    std::process::Command::new("/usr/bin/plutil").args(["-extract", key, "raw", "-o", "-"]).arg(app.join("Contents/Info.plist")).output().ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Puts files of a release into the app. A program that is running is not written over: the
/// new one takes its name, and the old one lives on until it stops.
fn place(from: &Path, app: &Path, names: &[String]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for name in names {
        let to = app.join(update::mac_place(name));
        let dir = to.parent().ok_or_else(|| anyhow!("odd folder name"))?;
        std::fs::create_dir_all(dir)?;
        let part = dir.join(format!(".{name}.new"));
        std::fs::copy(from.join(name), &part)?;
        let mode = if update::MAC_PROGRAMS.contains(&name.as_str()) { 0o755 } else { 0o644 };
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(mode))?;
        std::fs::rename(&part, &to)?;
    }
    Ok(())
}

/// The identifier this app was installed under. macOS ties the permissions it gave to it, so
/// an update signs with the one that is there, also when a newer installer uses another.
fn identity(app: &Path) -> String {
    let plist = app.join("Contents/Info.plist");
    std::process::Command::new("/usr/bin/plutil").args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"]).arg(&plist).output().ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .unwrap_or_else(|| LABEL.to_string())
}

/// Signs the app with this Mac's own signature for Karst, as the installer did. An app that
/// was shipped signed is only checked: its files came signed, and they belong together.
fn sign(app: &Path, data: &Path, version: &str) -> Result<()> {
    if shipped_signed(app) {
        return run("/usr/bin/codesign", &["--verify", "--strict", app.to_str().ok_or_else(|| anyhow!("odd folder name"))?]);
    }
    let keychain = data.join("signing.keychain-db");
    let keychain = keychain.to_str().ok_or_else(|| anyhow!("odd folder name"))?;
    let pass = std::fs::read_to_string(data.join("signing.pass")).map_err(|_| anyhow!("this Mac's signature for Karst is missing"))?;
    let app_text = app.to_str().ok_or_else(|| anyhow!("odd folder name"))?;
    let plist = app.join("Contents/Info.plist");
    let plist = plist.to_str().unwrap_or_default();
    run("/usr/bin/plutil", &["-replace", "CFBundleShortVersionString", "-string", version, plist])?;
    run("/usr/bin/plutil", &["-replace", "CFBundleVersion", "-string", version, plist])?;
    run("/usr/bin/security", &["unlock-keychain", "-p", pass.trim(), keychain])?;
    let cli = app.join("Contents/MacOS/karst");
    let id = identity(app);
    run("/usr/bin/codesign", &["--force", "--sign", SIGNATURE, "--keychain", keychain, "--identifier", &format!("{id}.cli"), cli.to_str().unwrap_or_default()])?;
    run("/usr/bin/codesign", &["--force", "--sign", SIGNATURE, "--keychain", keychain, "--identifier", &id, app_text])?;
    run("/usr/bin/codesign", &["--verify", "--strict", app_text])
}

/// Looks for a release newer than what is installed and fetches it. Gives its manifest when
/// everything is there and checked.
fn fetch(data: &Path) -> Result<Option<Manifest>> {
    let server = karst::load_state().map(|s| s.server).unwrap_or_default();
    let Some(found) = update::newest(&server)? else { return Ok(None) };
    let m = found.m.clone();
    if m.n <= update::installed(data) || skipped(data).contains(&m.n) {
        return Ok(None);
    }
    let fresh = data.join("update/fresh");
    let _ = std::fs::remove_dir_all(&fresh);
    std::fs::create_dir_all(&fresh)?;
    for f in &m.files {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(fresh.join(&f.name), update::get_file(&found, f)?)?;
        std::fs::set_permissions(fresh.join(&f.name), std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(fresh.join(update::INSTALLED), &found.envelope)?;
    // A program that cannot even say its name on this Mac is not let in.
    let out = std::process::Command::new(fresh.join("karstd")).arg("version").output()?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || said.trim() != format!("karstd {}", m.v) {
        skip(data, m.n);
        bail!("the new karstd did not start here (it said: {})", said.trim());
    }
    Ok(Some(m))
}

/// Puts the fetched release in place and stops, so that launchd starts the new Karst.
fn install(app: &Path, data: &Path, m: &Manifest) -> Result<()> {
    let fresh = data.join("update/fresh");
    let old = data.join("update/old");
    let names: Vec<String> = m.files.iter().map(|f| f.name.clone()).collect();
    let _ = std::fs::remove_dir_all(&old);
    std::fs::create_dir_all(&old)?;
    for name in &names {
        std::fs::copy(app.join(update::mac_place(name)), old.join(name))?;
    }
    let before = std::fs::read_to_string(data.join(update::INSTALLED)).unwrap_or_default();
    std::fs::write(old.join(update::INSTALLED), &before)?;
    let from = env!("CARGO_PKG_VERSION");
    let back = |why: &str| {
        let _ = place(&old, app, &names);
        let _ = sign(app, data, from);
        skip(data, m.n);
        anyhow!("{why}; the old Karst is back")
    };
    place(&fresh, app, &names).map_err(|e| back(&format!("{e:#}")))?;
    sign(app, data, &m.v).map_err(|e| back(&format!("{e:#}")))?;
    std::fs::write(data.join(update::INSTALLED), std::fs::read_to_string(fresh.join(update::INSTALLED))?)?;
    std::fs::write(data.join(PENDING), serde_json::json!({ "n": m.n, "v": m.v, "from": from, "files": names }).to_string())?;
    // The old karstd watches over the new one. It gets a group of its own, so that it stays
    // when this Karst stops.
    use std::os::unix::process::CommandExt;
    std::process::Command::new(old.join("karstd")).arg("update-watch").arg(app).process_group(0).stdin(std::process::Stdio::null()).spawn()?;
    log!("release {} is in place, starting again", m.v);
    std::process::exit(0);
}

/// Runs for as long as Karst lives: looks for a release every six hours, and when asked.
pub fn start() {
    let Some(app) = app() else { return };
    if update::release_pub().is_none() {
        log!("updates are off: this Karst was built without a release key");
        return;
    }
    std::thread::spawn(move || {
        let data = karst::data_dir();
        std::thread::sleep(Duration::from_secs(45));
        let mut last_error = String::new();
        loop {
            // Nothing new is fetched while the last release is still on trial.
            let waiting = if data.join(PENDING).exists() { Ok(None) } else { fetch(&data) };
            match waiting {
                Ok(Some(m)) => {
                    if BUSY_NOW.load(Ordering::Relaxed) {
                        log!("release {} is here, waiting for a quiet moment", m.v);
                        while BUSY_NOW.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_secs(10));
                        }
                    }
                    if let Err(e) = install(&app, &data, &m) {
                        log!("the update to {} did not work: {e:#}", m.v);
                    }
                }
                Ok(None) => last_error.clear(),
                // The same trouble is written down once, not every six hours.
                Err(e) => {
                    let text = format!("{e:#}");
                    if text != last_error {
                        log!("no update this time: {text}");
                        last_error = text;
                    }
                }
            }
            let mut look = LOOK.0.lock().unwrap();
            if !*look {
                look = LOOK.1.wait_timeout(look, EVERY).unwrap().0;
            }
            *look = false;
        }
    });
}

/// `karstd update-watch <app>`: the old karstd, watching over a release on trial.
fn watch(app: &Path) -> Result<()> {
    let data = karst::data_dir();
    let old = data.join("update/old");
    let started = std::time::Instant::now();
    while started.elapsed() < TRIAL {
        std::thread::sleep(Duration::from_secs(2));
        if !data.join(PENDING).exists() {
            let _ = std::fs::remove_dir_all(data.join("update/fresh"));
            return Ok(());
        }
    }
    let text = std::fs::read_to_string(data.join(PENDING))?;
    let p: serde_json::Value = serde_json::from_str(&text)?;
    let names: Vec<String> = p["files"].as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(String::from)).collect()).unwrap_or_default();
    log!("release {} did not come online, putting {} back", p["v"].as_str().unwrap_or("?"), p["from"].as_str().unwrap_or("the old Karst"));
    place(&old, app, &names)?;
    sign(app, &data, p["from"].as_str().unwrap_or("0"))?;
    std::fs::write(data.join(update::INSTALLED), std::fs::read_to_string(old.join(update::INSTALLED)).unwrap_or_default())?;
    skip(&data, p["n"].as_u64().unwrap_or(0));
    std::fs::remove_file(data.join(PENDING))?;
    let uid = String::from_utf8_lossy(&std::process::Command::new("/usr/bin/id").arg("-u").output()?.stdout).trim().to_string();
    run("/bin/launchctl", &["kickstart", "-k", &format!("gui/{uid}/{}", identity(app))])
}

/// For trying the update out: `fetch` only fetches and says what it found.
pub fn test(step: &str) -> Result<()> {
    match step {
        "fetch" => match fetch(&karst::data_dir())? {
            Some(m) => println!("fetched release {} (number {})", m.v, m.n),
            None => println!("nothing newer than {}", update::installed(&karst::data_dir())),
        },
        _ => bail!("karstd update-test fetch"),
    }
    Ok(())
}

pub fn watch_command(app: Option<&str>) -> Result<()> {
    let result = watch(Path::new(app.ok_or_else(|| anyhow!("karstd update-watch <app>"))?));
    if let Err(e) = &result {
        log!("putting the old Karst back did not work: {e:#}");
    }
    result
}
