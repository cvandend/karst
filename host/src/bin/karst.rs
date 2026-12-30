//! karst: manage the phones that may reach this computer.
//!
//!   karst pair [M]   make a one-time pairing code for a new phone, valid for M minutes (15)
//!   karst devices    list the paired phones
//!   karst unpair N   remove a paired phone
//!   karst services                list what the paired devices may reach through this computer
//!   karst services add NAME URL [--in FOLDER]   add a service on this computer's network (http, https, ssh,
//!                                 tcp or terminal); --in is the folder a terminal starts in
//!   karst services remove N       remove one
//!   karst display install DIR   add a virtual screen, for a computer whose monitor is off
//!   karst display remove        take the virtual screen away again
//!
//!   karst service install      run Karst as a Windows service: it starts with the computer
//!                              and also shows the sign-in screen
//!   karst service remove       stop and remove the service
//!
//! The display and service commands need an administrator. DIR holds the files of the open-source
//! Virtual Display Driver (MttVDD.inf and what comes with it).

use anyhow::{anyhow, bail, Result};
use karst::*;

// ── Commands ──────────────────────────────────────────────────────────────────

fn cmd_pair(minutes: u64) -> Result<()> {
    // A running karstd makes the code itself; that also works where only the system may
    // write the list of phones. Without one, the code is written here.
    // A Karst that keeps its files somewhere of its own (KARST_DATA) is not the installed one.
    let running = if std::env::var_os("KARST_DATA").is_some() { None } else { ask_karstd("pair") };
    let code = match running.filter(|c| !c.starts_with("error")) {
        Some(code) if minutes == PAIRING_MINUTES => code,
        _ => new_pairing_code(minutes)?,
    };
    println!("Pairing code (works once, for {minutes} minutes):\n\n{code}\n");
    Ok(())
}

/// The paired devices: from the karstd that runs, which may read its files when this person may not.
fn devices() -> Result<(Vec<DeviceLine>, bool)> {
    Ok(match through_karstd("devices") {
        Some(reply) => (serde_json::from_str(&reply?)?, true),
        None => (device_lines(&load_state()?), false),
    })
}

fn cmd_devices() -> Result<()> {
    let (list, _) = devices()?;
    if list.is_empty() {
        println!("No phone is paired yet.");
    }
    for (i, d) in list.iter().enumerate() {
        match d.by.is_empty() {
            false => println!("{}  {}  {} (added by {})", i + 1, d.name, d.day, d.by),
            true => println!("{}  {}  {}", i + 1, d.name, d.day),
        }
    }
    Ok(())
}

fn cmd_unpair(n: usize) -> Result<()> {
    let (list, running) = devices()?;
    if n == 0 || n > list.len() {
        bail!("there is no device {n}");
    }
    if running {
        let reply = through_karstd(&format!("device-remove {}", list[n - 1].tag)).ok_or_else(|| anyhow!("karstd does not answer"))??;
        let names: Vec<String> = serde_json::from_str(&reply)?;
        println!("Removed {}. What it had open is ended.", names.join(", "));
        return Ok(());
    }
    let mut state = load_state()?;
    let gone = forget(&mut state, n - 1);
    save_state(&state)?;
    let names: Vec<&str> = gone.iter().map(|d| d.name.as_str()).collect();
    println!("Removed {}. Restart karstd to end a session it may have open.", names.join(", "));
    Ok(())
}

// ── Services ──────────────────────────────────────────────────────────────────
// What on this computer's network the paired devices may reach through it. karstd reads the
// list each time it is asked, so a change counts for the next connection.

/// Asks the karstd that runs on this computer, which may write its list where this person may
/// not. None when there is none to ask, or one from before it knew the question.
fn through_karstd(request: &str) -> Option<Result<String>> {
    // A Karst that keeps its files somewhere of its own (KARST_DATA) is not the installed one.
    if std::env::var_os("KARST_DATA").is_some() {
        return None;
    }
    match ask_karstd(request)? {
        reply if reply == "error" => None,
        reply => Some(match reply.strip_prefix("error ") {
            Some(why) => Err(anyhow!("{why}")),
            None => Ok(reply),
        }),
    }
}

fn cmd_services() -> Result<()> {
    let services: Vec<Service> = match through_karstd("services") {
        Some(reply) => serde_json::from_str(&reply?)?,
        None => load_state()?.services,
    };
    if services.is_empty() {
        println!("No services. Add one: karst services add \"Home Assistant\" http://192.168.1.10:8123");
    }
    for (i, s) in services.iter().enumerate() {
        println!("{}  {}  {}{}", i + 1, s.name, s.url, if s.dir.is_empty() { String::new() } else { format!("  in {}", s.dir) });
    }
    Ok(())
}

fn cmd_service_add(name: &str, url: &str, dir: &str) -> Result<()> {
    let added: Service = match through_karstd(&format!("service-add {}", serde_json::json!({ "name": name, "url": url, "dir": dir }))) {
        Some(reply) => serde_json::from_str(&reply?)?,
        None => service_add(name, url, dir)?,
    };
    println!("Added {} ({}). Paired devices see it the next time they connect.", added.name, added.url);
    Ok(())
}

fn cmd_service_drop(n: usize) -> Result<()> {
    let gone: Service = match through_karstd(&format!("service-remove {n}")) {
        Some(reply) => serde_json::from_str(&reply?)?,
        None => service_remove(n)?,
    };
    println!("Removed {}.", gone.name);
    Ok(())
}

// ── Virtual screen ────────────────────────────────────────────────────────────

#[cfg(windows)]
const DISPLAY_HWID: &str = "Root\\MttVDD";
#[cfg(windows)]
const DISPLAY_SETTINGS: &str = "C:\\VirtualDisplayDriver";

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn pnputil(args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("pnputil").args(args).output()?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(windows)]
fn display_exists() -> Result<bool> {
    Ok(pnputil(&["/enum-devices", "/deviceid", DISPLAY_HWID])?.to_uppercase().contains("ROOT\\"))
}

#[cfg(windows)]
fn cmd_display_install(dir: &str) -> Result<()> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;

    let dir = std::fs::canonicalize(dir)?;
    let inf = dir.join("MttVDD.inf");
    if !inf.exists() {
        bail!("there is no MttVDD.inf in {}", dir.display());
    }
    // The driver reads its settings (number of screens, resolutions) from a fixed folder.
    let settings = std::path::Path::new(DISPLAY_SETTINGS).join("vdd_settings.xml");
    if !settings.exists() {
        std::fs::create_dir_all(DISPLAY_SETTINGS)?;
        std::fs::copy(dir.join("vdd_settings.xml"), &settings)?;
        println!("settings: {}", settings.display());
    }
    // canonicalize gives a \\?\ path, which the installer does not take.
    let inf = wide(inf.to_string_lossy().trim_start_matches("\\\\?\\"));
    let hwid = wide(DISPLAY_HWID);
    unsafe {
        if display_exists()? {
            println!("the virtual screen is already there, updating its driver");
        } else {
            let mut class = std::mem::zeroed();
            let mut name = [0u16; 64];
            if SetupDiGetINFClassW(inf.as_ptr(), &mut class, name.as_mut_ptr(), name.len() as u32, null_mut()) == 0 {
                bail!("the driver file could not be read: {}", std::io::Error::last_os_error());
            }
            let set = SetupDiCreateDeviceInfoList(&class, null_mut());
            let mut dev: SP_DEVINFO_DATA = std::mem::zeroed();
            dev.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiCreateDeviceInfoW(set, name.as_ptr(), &class, null(), null_mut(), DICD_GENERATE_ID, &mut dev) == 0 {
                bail!("the device could not be made: {}", std::io::Error::last_os_error());
            }
            let mut ids = hwid.clone();
            ids.push(0); // a list of strings ends with an empty one
            let ok = SetupDiSetDeviceRegistryPropertyW(set, &mut dev, SPDRP_HARDWAREID, ids.as_ptr() as *const u8, (ids.len() * 2) as u32) != 0
                && SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, &mut dev) != 0;
            let err = std::io::Error::last_os_error();
            SetupDiDestroyDeviceInfoList(set);
            if !ok {
                bail!("the device could not be registered: {err}");
            }
            println!("device added");
        }
        let mut reboot = 0;
        if UpdateDriverForPlugAndPlayDevicesW(null_mut(), hwid.as_ptr(), inf.as_ptr(), INSTALLFLAG_FORCE, &mut reboot) == 0 {
            let err = std::io::Error::last_os_error();
            let _ = pnputil(&["/remove-device", "/deviceid", DISPLAY_HWID]);
            bail!("the driver could not be installed: {err}");
        }
        println!("driver installed{}", if reboot != 0 { ", Windows wants a restart" } else { "" });
    }
    Ok(())
}

#[cfg(windows)]
fn cmd_display_remove() -> Result<()> {
    print!("{}", pnputil(&["/remove-device", "/deviceid", DISPLAY_HWID])?);
    Ok(())
}

// ── Windows service ───────────────────────────────────────────────────────────

#[cfg(windows)]
const SERVICE: &str = "Karst";

#[cfg(windows)]
fn run(program: &str, args: &[&str]) -> Result<(bool, String)> {
    let out = std::process::Command::new(program).args(args).output()?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text.trim().to_string()))
}

#[cfg(windows)]
fn service_stop() -> Result<()> {
    let _ = run("sc", &["stop", SERVICE]);
    for _ in 0..40 {
        let (ok, text) = run("sc", &["query", SERVICE])?;
        if !ok || text.contains("STOPPED") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    // A karstd that was started by hand would be a second host with the same name.
    let _ = run("taskkill", &["/f", "/im", "karstd.exe"]);
    let _ = run("taskkill", &["/f", "/im", "karst-tray.exe"]);
    std::thread::sleep(std::time::Duration::from_millis(500));
    Ok(())
}

#[cfg(windows)]
fn cmd_service_install() -> Result<()> {
    use std::path::PathBuf;
    let from = std::env::current_exe()?.parent().map(PathBuf::from).unwrap_or_default();
    let programs = PathBuf::from(std::env::var("ProgramFiles")?).join("Karst");
    let data = PathBuf::from(std::env::var("ProgramData")?).join("Karst");
    if std::fs::create_dir_all(&programs).is_err() {
        bail!("this needs an administrator: start the terminal with \"Run as administrator\"");
    }
    service_stop()?;

    for name in ["karstd.exe", "karst.exe", "karst-tray.exe"] {
        if from != programs {
            // A program that is still running (the menu icon of another person) can be moved
            // aside but not written over.
            let _ = std::fs::rename(programs.join(name), programs.join(format!("{name}.old-0")));
            std::fs::copy(from.join(name), programs.join(name)).map_err(|e| anyhow::anyhow!("{name}: {e}"))?;
        }
    }
    // What is installed by hand counts as newer than every release so far, and is not on trial.
    let _ = std::fs::remove_file(programs.join("update-pending.json"));
    update::mark_installed_by_hand(&programs)?;
    // The service does not see the PATH of the person installing it, so ffmpeg moves in too.
    if !programs.join("ffmpeg.exe").exists() {
        let (ok, found) = run("where", &["ffmpeg"])?;
        // Karst does without it: ffmpeg only steps in where the built-in capture cannot work.
        match found.lines().next().filter(|_| ok) {
            Some(ffmpeg) => {
                std::fs::copy(ffmpeg.trim(), programs.join("ffmpeg.exe"))?;
            }
            None => println!("ffmpeg was not found on this computer. Karst works without it on most computers."),
        }
    }
    println!("programs: {}", programs.display());

    // Windows takes Ctrl+Alt+Del from a service only when this setting allows it.
    let policy = "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System";
    let (_, had) = run("reg", &["query", policy, "/v", "SoftwareSASGeneration"])?;
    let value = if had.contains("0x2") || had.contains("0x3") { "3" } else { "1" };
    let (ok, _) = run("reg", &["add", policy, "/v", "SoftwareSASGeneration", "/t", "REG_DWORD", "/d", value, "/f"])?;
    println!("Ctrl+Alt+Del from the phone: {}", if ok { "allowed" } else { "could not be allowed" });

    // Only the system and administrators may read the key. The folder is closed first, so
    // that what is put into it afterwards takes the same protection over.
    std::fs::create_dir_all(&data)?;
    let folder = data.to_string_lossy().into_owned();
    let (ok, text) = run("icacls", &[&folder, "/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F", "/q"])?;
    if !ok {
        bail!("the data folder could not be protected: {text}");
    }
    let _ = run("icacls", &[&format!("{folder}\\*"), "/reset", "/t", "/q"])?;
    // The key and the paired phones come along, so nothing has to be paired again. A state
    // without any phone is not worth keeping over one that has some.
    let old = from.join("data").join("state.json");
    let new = data.join("state.json");
    let phones = |p: &std::path::Path| std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str::<State>(&t).ok()).map(|s| s.devices.len());
    if old.exists() && phones(&new).unwrap_or(0) == 0 && (phones(&old).unwrap_or(0) > 0 || !new.exists()) {
        let _ = std::fs::remove_file(&new);
        std::fs::copy(&old, &new)?;
        println!("kept the paired phones from {}", old.display());
    }
    // The log holds no secrets and may be read by everyone on this computer.
    let logs = data.join("logs");
    std::fs::create_dir_all(&logs)?;
    let _ = run("icacls", &[&logs.to_string_lossy(), "/grant:r", "*S-1-5-32-545:(OI)(CI)RX", "/t", "/q"])?;
    println!("data: {}", data.display());

    let bin = format!("\"{}\" service", programs.join("karstd.exe").display());
    let (exists, _) = run("sc", &["query", SERVICE])?;
    let (ok, text) = if exists {
        run("sc", &["config", SERVICE, "binPath=", &bin, "start=", "auto", "obj=", "LocalSystem"])?
    } else {
        run("sc", &["create", SERVICE, "binPath=", &bin, "start=", "auto", "obj=", "LocalSystem", "DisplayName=", "Karst"])?
    };
    if !ok {
        bail!("the service could not be registered: {text}");
    }
    let _ = run("sc", &["description", SERVICE, "Lets your paired phones see and control this computer."]);
    let _ = run("sc", &["failure", SERVICE, "reset=", "86400", "actions=", "restart/5000/restart/5000/restart/60000"]);
    let (ok, text) = run("sc", &["start", SERVICE])?;
    if !ok {
        bail!("the service could not be started: {text}");
    }
    println!("service started");
    Ok(())
}

#[cfg(windows)]
fn cmd_service_remove() -> Result<()> {
    service_stop()?;
    let (ok, text) = run("sc", &["delete", SERVICE])?;
    if !ok {
        bail!("{text}");
    }
    println!("The service is removed. The programs and the paired phones are still there.");
    Ok(())
}

// ── Releases ──────────────────────────────────────────────────────────────────

/// `karst release publish` publishes the programs beside this one. With the kind of computer
/// and a folder, it publishes programs that were built elsewhere, as for a Mac.
/// `karst release make OUT` writes the programs beside this one as the files of a GitHub
/// release, into the folder OUT. With the kind of computer and a folder, it does that for
/// programs that were built elsewhere.
fn cmd_release_make(out: &str, target: Option<&str>, dir: Option<&str>) -> Result<()> {
    let target = target.unwrap_or(update::TARGET);
    let dir = match dir {
        Some(d) => std::path::PathBuf::from(d),
        None => std::env::current_exe()?.parent().map(std::path::PathBuf::from).unwrap_or_default(),
    };
    let m = update::write_files(&dir, target, std::path::Path::new(out))?;
    println!("release {} for {target} (number {}) is in {out}: {} and {} program(s).", m.v, m.n, update::list_name(target), m.files.len());
    println!("Add these files to the GitHub release with the tag v{}.", m.v);
    Ok(())
}

/// `karst release publish --from OUT [KIND]` puts a release that `make` wrote on the relay,
/// the very same one that goes to GitHub.
fn cmd_release_publish(target: Option<&str>, dir: Option<&str>) -> Result<()> {
    let from = target == Some("--from");
    let (target, dir) = if from { (None, dir) } else { (target, dir) };
    let made = std::env::args().nth(5);
    let target = if from { made.as_deref().unwrap_or(update::TARGET) } else { target.unwrap_or(update::TARGET) };
    let dir = match dir {
        Some(d) => std::path::PathBuf::from(d),
        None if from => bail!("karst release publish --from OUT [KIND]"),
        None => std::env::current_exe()?.parent().map(std::path::PathBuf::from).unwrap_or_default(),
    };
    let (envelope, parts) = if from { update::read_files(&dir, target)? } else { update::make(&dir, target)? };
    let m = update::open_for(&envelope, target)?;
    // To the relay named in KARST_SERVER, or else to the one this computer uses itself.
    let server = std::env::var("KARST_SERVER").ok().map(|s| tidy_relay(&s)).filter(|s| !s.is_empty()).or_else(|| load_state().ok().map(|s| s.server)).unwrap_or_default();
    if server.is_empty() {
        bail!("say which relay the release goes to: set KARST_SERVER, or karst relay wss://your-relay.example");
    }
    let base = update::http_base(&server);
    println!("release {} for {target} (number {}), {} parts, to {base}", m.v, m.n, parts.len());
    update::publish(&base, target, &envelope, &parts)?;
    println!("published. Every installed Karst takes it within six hours, when no phone is connected.");
    Ok(())
}

fn cmd_update() -> Result<()> {
    // On Windows what is installed is noted beside the programs, on a Mac with Karst's own files.
    let dir = if cfg!(windows) { std::env::current_exe()?.parent().map(std::path::PathBuf::from).unwrap_or_default() } else { data_dir() };
    let (found, text) = update::check(&dir);
    println!("{text}");
    if found && ask_karstd("update").as_deref() != Some("ok") {
        println!("Karst is not running here, so nothing is installed for now.");
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("version") => {
            println!("karst {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("update") => cmd_update(),
        // Shows which Karst Relay this computer waits at, or sets another one.
        Some("relay") => match args.get(1) {
            None => {
                match load_state()?.server {
                    s if s.is_empty() => println!("Karst has no relay yet. Set one with: karst relay wss://your-relay.example"),
                    // The key is not shown: it is as good as a password to the relay.
                    s => println!("{}{}", relay_parts(&s).0, if relay_parts(&s).1.is_some() { " (with a relay key)" } else { "" }),
                }
                Ok(())
            }
            Some(address) => {
                let mut state = load_state()?;
                state.server = tidy_relay(address);
                save_state(&state)?;
                // A running Karst notices by itself and moves over.
                let (address, key) = relay_parts(&state.server);
                println!("Karst now uses {address}{}.", if key.is_some() { " with a relay key" } else { "" });
                println!("Phones learn of it the next time they connect; after moving to another relay they have to be paired again.");
                Ok(())
            }
        },
        // Wakes a sleeping computer on this network by the address of its network card.
        Some("wake") => {
            let mac = args.get(1).and_then(|m| parse_mac(m)).ok_or_else(|| anyhow!("say which computer: karst wake c8:80:6d:00:00:00"))?;
            wake(mac)?;
            println!("The wake-up packet is sent.");
            Ok(())
        }
        // Makes Karst Support beside this program, to give to someone who wants help once.
        Some("support") => {
            let dir = std::env::current_exe()?.parent().map(std::path::PathBuf::from).unwrap_or_default();
            update::make_support(&dir)?;
            println!("Karst Support is ready: {}", dir.join(update::SUPPORT).display());
            Ok(())
        }
        Some("release") => match args.get(1).map(String::as_str) {
            Some("keygen") => {
                let public = update::keygen()?;
                println!("The release key is in {}. Keep a copy somewhere safe, and never in the repository.", update::key_path().display());
                println!("Its public half, for host/release-key.pub and the server:\n{public}");
                Ok(())
            }
            Some("pub") => {
                println!("{}", update::public_half()?);
                Ok(())
            }
            Some("make") => cmd_release_make(args.get(2).map(String::as_str).ok_or_else(|| anyhow!("karst release make OUT [KIND FOLDER]"))?, args.get(3).map(String::as_str), args.get(4).map(String::as_str)),
            Some("publish") => cmd_release_publish(args.get(2).map(String::as_str), args.get(3).map(String::as_str)),
            _ => bail!("karst release keygen | pub | make OUT | publish"),
        },
        Some("network") => {
            println!("{}", match network_id() { n if n.is_empty() => "not known".to_string(), n => n });
            Ok(())
        }
        Some("pair") => cmd_pair(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(PAIRING_MINUTES).clamp(1, 24 * 60)),
        Some("devices") => cmd_devices(),
        Some("unpair") => cmd_unpair(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0)),
        Some("services") => match (args.get(1).map(String::as_str), args.get(2), args.get(3)) {
            (None, _, _) => cmd_services(),
            (Some("add"), Some(name), Some(url)) => match (args.get(4).map(String::as_str), args.get(5), args.get(6)) {
                (None, _, _) => cmd_service_add(name, url, ""),
                (Some("--in"), Some(dir), None) => cmd_service_add(name, url, dir),
                _ => bail!("karst services add NAME URL [--in FOLDER]"),
            },
            (Some("remove"), Some(n), None) => cmd_service_drop(n.parse().unwrap_or(0)),
            _ => bail!("karst services | services add NAME URL [--in FOLDER] | services remove N"),
        },
        #[cfg(windows)]
        Some("display") => match (args.get(1).map(String::as_str), args.get(2)) {
            (Some("install"), Some(dir)) => cmd_display_install(dir),
            (Some("remove"), _) => cmd_display_remove(),
            _ => bail!("karst display install DIR | remove"),
        },
        #[cfg(windows)]
        Some("service") => match args.get(1).map(String::as_str) {
            Some("install") => cmd_service_install(),
            Some("remove") => cmd_service_remove(),
            _ => bail!("karst service install | remove"),
        },
        _ => {
            println!("karst service install | service remove");
            println!("karst pair | devices | unpair N | display install DIR | display remove");
            println!("karst services | services add NAME URL [--in FOLDER] | services remove N");
            println!("karst relay [ADDRESS] | version | update | release keygen | release publish");
            Ok(())
        }
    }
}
