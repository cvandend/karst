//! The first start of a Karst.app that came from Karst.dmg.
//!
//! Someone dragged the app to Applications and opened it. That start is not the Karst that
//! stays: it writes the entry that lets macOS start Karst at every sign-in, names the relay
//! the app was packaged for, hands over to launchd, and opens the pairing window of the Karst
//! that launchd started. Opened again later, it only brings that window up when no device is
//! paired yet.

use karst::log;
use std::path::{Path, PathBuf};

extern "C" {
    fn karst_alert(title: *const std::ffi::c_char, text: *const std::ffi::c_char);
}

fn alert(title: &str, text: &str) {
    let (title, text) = (std::ffi::CString::new(title).unwrap_or_default(), std::ffi::CString::new(text).unwrap_or_default());
    unsafe { karst_alert(title.as_ptr(), text.as_ptr()) };
}

/// Karst.app, when this program was opened by a person (Finder, Launchpad, `open`) and the app
/// is one that was shipped signed. launchd names what it starts for a sign-in entry by that
/// entry's label; what a person opens gets a name that begins with "application.".
pub fn opened_app() -> Option<PathBuf> {
    let name = std::env::var("XPC_SERVICE_NAME").unwrap_or_default();
    if !name.starts_with("application.") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let app = exe.parent()?.parent()?.parent()?.to_path_buf();
    (app.extension().is_some_and(|e| e == "app") && super::update::shipped_signed(&app)).then_some(app)
}

fn launchctl(args: &[&str]) -> bool {
    std::process::Command::new("/bin/launchctl").args(args).output().map(|o| o.status.success()).unwrap_or(false)
}

fn agent_text(label: &str, app: &Path, data: &Path) -> String {
    let esc = |p: &Path| p.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key><array><string>{}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>AbandonProcessGroup</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict></plist>
"#,
        esc(&app.join("Contents/MacOS/karstd")),
        log = esc(&data.join("logs/karstd.log")),
    )
}

pub fn run(app: &Path) -> ! {
    let shown = app.to_string_lossy();
    // Opened straight from the disk image or the Downloads folder, macOS runs the app from a
    // place that is gone afterwards. The entry for sign-in must not point there.
    if shown.contains("/AppTranslocation/") || shown.starts_with("/Volumes/") {
        alert("Move Karst to Applications first", "Drag Karst into the Applications folder, then open it from there.");
        std::process::exit(0);
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { std::process::exit(1) };
    let label = super::update::plist_value(app, "CFBundleIdentifier").filter(|l| !l.is_empty()).unwrap_or_else(|| "net.getkarst.app".into());
    let data = karst::data_dir();
    let agents = home.join("Library/LaunchAgents");
    let agent = agents.join(format!("{label}.plist"));
    let uid = String::from_utf8_lossy(&std::process::Command::new("/usr/bin/id").arg("-u").output().map(|o| o.stdout).unwrap_or_default()).trim().to_string();
    let wanted = agent_text(&label, app, &data);

    let in_place = std::fs::read_to_string(&agent).is_ok_and(|t| t == wanted) && karst::ask_karstd("ping").is_some();
    if !in_place {
        let _ = std::fs::create_dir_all(data.join("logs"));
        let _ = std::fs::create_dir_all(&agents);
        // An entry of an earlier Karst (another folder, another identifier) would start a
        // second one: it goes.
        for old in std::fs::read_dir(&agents).into_iter().flatten().flatten().map(|e| e.path()) {
            let ours = old.extension().is_some_and(|e| e == "plist") && std::fs::read_to_string(&old).is_ok_and(|t| t.contains("Karst.app/Contents/MacOS/karstd"));
            if ours {
                if let Some(name) = old.file_stem() {
                    launchctl(&["bootout", &format!("gui/{uid}/{}", name.to_string_lossy())]);
                }
                let _ = std::fs::remove_file(&old);
            }
        }
        // What is installed by hand counts as newer than every release so far.
        let _ = std::fs::write(data.join(karst::update::INSTALLED), serde_json::json!({ "n": karst::now(), "v": env!("CARGO_PKG_VERSION"), "by": "hand" }).to_string());
        let _ = std::fs::remove_file(data.join("update-pending.json"));
        // The relay this app was packaged for, unless this Mac has one already.
        let relay = super::update::plist_value(app, "KarstRelay").unwrap_or_default();
        if !relay.is_empty() && karst::load_state().map(|s| s.server.is_empty()).unwrap_or(true) {
            let _ = std::process::Command::new(app.join("Contents/MacOS/karst")).args(["relay", &relay]).output();
        }
        if std::fs::write(&agent, &wanted).is_err() || !launchctl(&["bootstrap", &format!("gui/{uid}"), &agent.to_string_lossy()]) {
            alert("Karst could not start", "macOS did not accept Karst's entry for starting at sign-in. Open Karst again; if this stays, restart the Mac.");
            std::process::exit(1);
        }
        log!("set up from {shown}");
        for _ in 0..60 {
            if karst::ask_karstd("ping").is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
    // Nothing paired yet: straight to the code for the phone. Otherwise Karst is in the menu
    // bar, and opening it again has nothing to add.
    let paired = karst::ask_karstd("devices").is_some_and(|d| d.trim() != "[]" && !d.starts_with("error"));
    if !paired {
        // The relay may still be on its way in.
        for _ in 0..40 {
            if karst::ask_karstd("open-pair").as_deref() == Some("ok") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    std::process::exit(0)
}
