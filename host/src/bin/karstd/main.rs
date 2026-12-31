//! karstd: shows this computer's screen to a paired phone and takes its mouse and keyboard.
#![cfg_attr(target_os = "linux", allow(unused_imports, dead_code))]

// What differs between Windows and the Mac sits behind the same names: the Windows parts
// beside this file, the Mac's in the folder mac.
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/capture.rs")]
mod capture;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/clip.rs")]
mod clip;
#[cfg(not(target_os = "linux"))]
mod delay;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/desk.rs")]
mod desk;
#[cfg(not(target_os = "linux"))]
mod feedback;
#[cfg(not(target_os = "linux"))]
mod ffmpeg;
#[cfg(not(target_os = "linux"))]
mod files;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/files_os.rs")]
#[cfg_attr(windows, path = "files_win.rs")]
mod files_os;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/guard.rs")]
mod guard;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/input.rs")]
mod input;
#[cfg(not(target_os = "linux"))]
mod line;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/screens.rs")]
mod screens;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/service.rs")]
mod service;
#[cfg(not(target_os = "linux"))]
mod sound;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/support.rs")]
mod support;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/update.rs")]
mod update;
#[cfg(not(target_os = "linux"))]
mod session;
mod term;
mod tunnel;
#[cfg(target_os = "linux")]
mod gate;
#[cfg(not(target_os = "linux"))]
use session::session;

/// Linux has Karst without a screen: it only passes the services of its network on (the
/// Home Assistant add-on). What the rest of this file asks of the screen's parts is nothing there.
#[cfg(target_os = "linux")]
mod input {
    pub fn stay_up(_seconds: i32) {}
    pub fn stay_awake_quietly() {}
}
#[cfg(target_os = "linux")]
mod update {
    pub const ONLINE: &str = "";
    pub const NOW: &str = "";
    pub fn signal(_name: &str, _on: bool) {}
}
#[cfg(target_os = "macos")]
#[path = "mac/setup.rs"]
mod mac_setup;
#[cfg(not(target_os = "linux"))]
mod video;
#[cfg(not(target_os = "linux"))]
#[cfg_attr(target_os = "macos", path = "mac/win.rs")]
mod win;

use anyhow::{anyhow, bail, Context, Result};
use karst::*;
use futures::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use p256::ecdsa::VerifyingKey;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PAYLOAD_TYPE: u8 = 102;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use rtc::interceptor::{Gcc, Registry, Slot};
use rtc::peer_connection::configuration::interceptor_registry::{configure_congestion_control, CongestionFeedback};
use webrtc::media_stream::track_local::TrackLocalEvent;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceServer;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use webrtc::data_channel::DataChannelEvent;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceGatheringState, RTCPeerConnectionState,
};

/// A crash that Rust knows nothing of, such as a read from memory that is not there, ends the
/// program without a word. This writes down where it happened first.
#[cfg(windows)]
unsafe extern "system" fn crashed(info: *const windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    let record = (*info).ExceptionRecord;
    let base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize;
    let at = (*record).ExceptionAddress as usize;
    let thread = std::thread::current();
    log!("crashed: code {:#x} at {:#x} (program + {:#x}), thread {}", (*record).ExceptionCode, at, at.wrapping_sub(base), thread.name().unwrap_or("without a name"));
    log!("{}", std::backtrace::Backtrace::force_capture());
    0 // EXCEPTION_CONTINUE_SEARCH: Windows ends the program as it would have.
}

/// Without a screen there is only the waiting for devices that want a service.
#[cfg(target_os = "linux")]
fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("version") {
        println!("karstd {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Two parts of Karst bring TLS along; this settles which arithmetic both use.
    let _ = rtc::turn::tls::rustls::crypto::aws_lc_rs::default_provider().install_default();
    gate::apply_options();
    tokio::runtime::Runtime::new()?.block_on(async {
        // In a container karstd is process 1, and the kernel only delivers a signal to
        // process 1 when it asked for it. Without this, `docker stop` waits and then kills.
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        let mut int = signal(SignalKind::interrupt())?;
        tokio::select! {
            done = serve() => done,
            _ = term.recv() => stopped("SIGTERM"),
            _ = int.recv() => stopped("SIGINT"),
        }
    })
}

/// Ends at once: nothing on Linux has state that needs a slow goodbye.
#[cfg(target_os = "linux")]
fn stopped(signal: &str) -> Result<()> {
    log!("stopping ({signal})");
    std::process::exit(0)
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<()> {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(Some(crashed));
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Under the name karst-support this is Karst Support: help for one time, nothing installed.
    let name = std::env::current_exe().ok().and_then(|e| e.file_stem().map(|s| s.to_string_lossy().to_lowercase())).unwrap_or_default();
    if name.starts_with("karst-support") || args.first().map(String::as_str) == Some("support") {
        return support::run();
    }
    match args.first().map(String::as_str) {
        Some("term") => term::host_main(&args[1..]),
        Some("service") => return service::run(),
        Some("version") => {
            println!("karstd {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        // What macOS allows this program right now, as a fresh start of it sees it.
        #[cfg(target_os = "macos")]
        Some("access") => {
            let (screen, keys) = input::access();
            println!("{}", screen as u8 + 2 * keys as u8);
            return Ok(());
        }
        Some("on-desktop") => service::on_desktop(&args[1..]),
        Some("wallpaper") => {
            desk::apply_wallpaper(args.get(1).map(String::as_str) == Some("hide"));
            return Ok(());
        }
        // The steps of an update one by one, in whatever folder this karstd is in. For trying
        // them without the service.
        #[cfg(target_os = "macos")]
        Some("update-watch") => return update::watch_command(args.get(1).map(String::as_str)),
        Some("update-test") => return update::test(args.get(1).map(String::as_str).unwrap_or("")),
        Some("capture-test") => return capture_test(args.get(1).map(String::as_str)),
        // KARST_FOLLOW=1 tries the desktop following without the service.
        Some("worker") => input::follow_desktop(),
        _ if std::env::var("KARST_FOLLOW").is_ok() => input::follow_desktop(),
        _ => {}
    }
    #[cfg(target_os = "macos")]
    {
        // Opened by a person, from an app that came from Karst.dmg: that start sets Karst
        // up and hands over to the one launchd starts.
        if let Some(app) = mac_setup::opened_app() {
            mac_setup::run(&app);
        }
        // macOS wants the first thread for itself; karstd does its work on the others.
        extern "C" {
            fn karst_run_main(version: *const std::ffi::c_char, log: *const std::ffi::c_char, pair: extern "C" fn(*mut std::ffi::c_char, std::ffi::c_int) -> std::ffi::c_int, check: extern "C" fn(*mut std::ffi::c_char, std::ffi::c_int) -> std::ffi::c_int, ask: extern "C" fn(*const std::ffi::c_char, *mut std::ffi::c_char, std::ffi::c_int) -> std::ffi::c_int, tray: std::ffi::c_int);
        }
        if karst::at_sign_in() {
            wait_for_sign_in_screen();
        }
        // "Pair a new phone" in the menu bar: writes a fresh code where the menu can read it.
        fn give(text: &str, out: *mut std::ffi::c_char, size: std::ffi::c_int) -> std::ffi::c_int {
            if text.len() + 1 > size as usize {
                return 0;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), out as *mut u8, text.len());
                *out.add(text.len()) = 0;
            }
            text.len() as std::ffi::c_int
        }
        extern "C" fn pair_code(out: *mut std::ffi::c_char, size: std::ffi::c_int) -> std::ffi::c_int {
            let code = local_answer("pair");
            if code.starts_with("error") { 0 } else { give(&code, out, size) }
        }
        // "Check for updates" in the menu bar: a sentence to show, and the release is fetched.
        extern "C" fn check_update(out: *mut std::ffi::c_char, size: std::ffi::c_int) -> std::ffi::c_int {
            let (found, text) = karst::update::check(&data_dir());
            if found {
                update::signal(update::NOW, true);
            }
            give(&text, out, size)
        }
        // "Services…" and "Paired devices…" in the menu bar: the lists, and adding to and
        // removing from them. Nothing else can be asked this way.
        extern "C" fn ask(request: *const std::ffi::c_char, out: *mut std::ffi::c_char, size: std::ffi::c_int) -> std::ffi::c_int {
            let request = unsafe { std::ffi::CStr::from_ptr(request) }.to_string_lossy();
            if !["services", "devices"].contains(&request.as_ref()) && !["service-add ", "service-change ", "service-move ", "service-remove ", "device-remove "].iter().any(|p| request.starts_with(p)) {
                return 0;
            }
            give(&local_answer(&request), out, size)
        }
        std::thread::spawn(|| {
            let result = tokio::runtime::Runtime::new().map_err(anyhow::Error::from).and_then(|r| r.block_on(serve()));
            if let Err(e) = result {
                log!("karstd stopped: {e:#}");
            }
            std::process::exit(1);
        });
        let version = std::ffi::CString::new(env!("CARGO_PKG_VERSION")).unwrap();
        let log = std::ffi::CString::new(data_dir().join("logs").join("karstd.log").to_string_lossy().into_owned()).unwrap_or_default();
        unsafe { karst_run_main(version.as_ptr(), log.as_ptr(), pair_code, check_update, ask, !karst::at_sign_in() as std::ffi::c_int) };
    }
    tokio::runtime::Runtime::new()?.block_on(serve())
}

#[cfg(not(target_os = "linux"))]
/// Tries the built-in capture for a few seconds and says what came out; with a file name the
/// H.264 stream is written there too. For finding out what a computer's encoder does.
fn capture_test(file: Option<&str>) -> Result<()> {
    use std::io::Write;
    let control = capture::Control::new(400_000);
    let (tx, mut rx) = mpsc::unbounded_channel();
    capture::start(control.clone(), tx);
    let mut out = file.map(std::fs::File::create).transpose()?;
    let begun = std::time::Instant::now();
    let (mut frames, mut keys, mut bytes, mut step) = (0u32, 0u32, 0usize, 0u32);
    loop {
        match rx.try_recv() {
            Ok(capture::Event::Started { encoder, width, height }) => println!("{:5} ms  {encoder}, {width} x {height}", begun.elapsed().as_millis()),
            Ok(capture::Event::Frame { data, key, time, .. }) => {
                if frames == 0 || key { println!("{:5} ms  picture {frames}: {} bytes, key {key}, time {time}", begun.elapsed().as_millis(), data.len()); }
                frames += 1;
                keys += key as u32;
                bytes += data.len();
                if let Some(f) = out.as_mut() { f.write_all(&data)?; }
            }
            Ok(capture::Event::Stopped(why)) => {
                println!("stopped: {why}");
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
        let s = begun.elapsed().as_secs() as u32;
        if s != step {
            step = s;
            println!("{s} s: {frames} pictures, {keys} key, {} kbit/s so far", bytes * 8 / 1000 / s as usize);
            // Each of these must show in the stream: more bits, a key frame, a smaller picture.
            if s == 3 { control.bitrate.store(3_000_000, Ordering::Relaxed); }
            if s == 5 { control.key.store(true, Ordering::Relaxed); }
            if s == 6 { control.max_height.store(720, Ordering::Relaxed); }
            if s == 8 { control.stop.store(true, Ordering::Relaxed); }
        }
    }
    Ok(())
}

/// A Mac tells a running program nothing when it is allowed to record the screen or to use
/// the mouse and keyboard; only a fresh start sees it. So while one of them is missing, a
/// fresh start is asked now and then, and when it is allowed more than this one, this one
/// ends: launchd starts Karst again at once. A phone that is connected finds it back by itself.
#[cfg(target_os = "macos")]
fn restart_when_allowed() {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(5));
        let (screen, keys) = input::access();
        if screen && keys {
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        let fresh = std::process::Command::new(exe).arg("access").output().ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u8>().ok()).unwrap_or(0);
        if (fresh & 1 != 0 && !screen) || (fresh & 2 != 0 && !keys) {
            log!("macOS now allows Karst more than before: starting again to use it");
            std::process::exit(0);
        }
    });
}

async fn serve() -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        service::die_together();
        input::init();
    }
    #[cfg(target_os = "macos")]
    if !karst::at_sign_in() {
        restart_when_allowed();
    }
    let mut state = load_state()?;
    // Without a relay there is nowhere to wait for a phone. Karst waits until it is given one.
    if state.server.is_empty() {
        log!("Karst has no relay yet. Set one with: karst relay wss://your-relay.example");
        tray_status("Karst needs a relay address");
        while state.server.is_empty() {
            tokio::time::sleep(Duration::from_secs(3)).await;
            state = load_state()?;
        }
    }
    let id = identity(&state)?;
    log!("{APP}d {} on {}, {} paired device(s)", env!("CARGO_PKG_VERSION"), state.name, state.devices.len());
    // Left on by an earlier run or by hand: outside a session the virtual screen is off.
    #[cfg(not(target_os = "linux"))]
    screens::tidy_later(60);
    let ctx = Arc::new(Ctx {
        id,
        server: state.server.clone(),
        out: Mutex::new(None),
        ice_waiters: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
        active: Mutex::new(None),
        tunnels: Mutex::new(HashMap::new()),
    });
    // Karst Support leaves the door of an installed Karst alone.
    #[cfg(not(target_os = "linux"))]
    let door = !support::ON.load(Ordering::Relaxed) && !karst::at_sign_in();
    #[cfg(target_os = "linux")]
    let door = true;
    if door {
        tokio::spawn(local_requests());
    }
    #[cfg(target_os = "linux")]
    tokio::spawn(gate::page());
    watch_for_waking();
    log!("this computer can be woken at: {}", match own_macs() { m if m.is_empty() => "(no address found)".to_string(), m => m.join(" ") });
    #[cfg(target_os = "macos")]
    if !karst::at_sign_in() {
        update::start();
    }
    loop {
        if let Err(e) = signalling(&ctx).await {
            log!("server connection lost: {e:#}");
            tray_status("Karst can't reach the server right now");
        }
        *ctx.out.lock().unwrap() = None;
        ONLINE.store(false, Ordering::Relaxed);
        // Another relay was set: a fresh start waits there.
        if load_state().is_ok_and(|s| s.server != ctx.server) {
            log!("the relay was changed, starting again");
            std::process::exit(0);
        }
        // Right after waking up the network may need a few tries, so they come quickly.
        let woke = now().saturating_sub(WOKE_AT.load(Ordering::Relaxed)) < 30;
        tokio::time::sleep(Duration::from_secs(if woke { 1 } else { 5 })).await;
    }
}

/// True while this computer waits at the relay.
static ONLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tells the connection to the server that the computer has been asleep.
static WOKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
static WOKE_AT: AtomicU64 = AtomicU64::new(0);

/// A computer that sleeps stops in the middle of everything, and when it wakes the connection
/// to the server looks alive for a long time although it is dead. A computer that a phone
/// had woken over the network would be asleep again before Karst noticed. So the clock is
/// watched: when it has jumped, the computer slept, and the connection is made anew at once.
fn watch_for_waking() {
    std::thread::spawn(|| {
        let mut last = std::time::SystemTime::now();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let time = std::time::SystemTime::now();
            if time.duration_since(last).is_ok_and(|gap| gap > Duration::from_secs(6)) {
                // Half awake, a Mac falls asleep again within seconds unless it is held.
                input::stay_up(45);
                WOKE_AT.store(now(), Ordering::Relaxed);
                log!("the computer was asleep, connecting to the server again");
                WOKE.notify_one();
            }
            last = time;
        }
    });
}

// ── The person at this computer ───────────────────────────────────────────────

/// What karstd answers to the person at this computer: "ping", and "pair" for a new code.
fn local_answer(request: &str) -> String {
    match request {
        "ping" => "ok".to_string(),
        "version" => env!("CARGO_PKG_VERSION").to_string(),
        // Looks for a new release now instead of at the next round.
        "update" => {
            update::signal(update::NOW, true);
            "ok".to_string()
        }
        "pair" => match new_pairing_code(PAIRING_MINUTES) {
            Ok(code) => {
                log!("a pairing code was asked for at this computer");
                code
            }
            Err(e) => format!("error {e}"),
        },
        // The pairing window, for the first start after an install. "wait" until a code can
        // be made: right after the install the relay may not be known yet.
        #[cfg(target_os = "macos")]
        "open-pair" => {
            extern "C" {
                fn karst_show_pair();
            }
            if load_state().map(|s| s.server.is_empty()).unwrap_or(true) {
                return "wait".to_string();
            }
            unsafe { karst_show_pair() };
            "ok".to_string()
        }
        // The paired devices, without their keys.
        "devices" => match load_state() {
            Ok(state) => serde_json::to_string(&device_lines(&state)).unwrap_or_else(|_| "[]".into()),
            Err(e) => format!("error {e}"),
        },
        // The list of services, for the karst command of a person who may not write it.
        "services" => match {
            // Asked at this computer: with the options as they are now.
            #[cfg(target_os = "linux")]
            gate::refresh_options_now();
            load_state()
        } {
            Ok(state) => serde_json::to_string(&state.services).unwrap_or_else(|_| "[]".into()),
            Err(e) => format!("error {e}"),
        },
        _ if request.starts_with("device-remove ") => {
            let tag = request["device-remove ".len()..].trim();
            let removed = load_state().and_then(|mut state| {
                let Some(at) = state.devices.iter().position(|d| device_tag(d) == tag) else { bail!("no such device") };
                let gone = forget(&mut state, at);
                save_state(&state)?;
                Ok(gone.into_iter().map(|d| d.name).collect::<Vec<_>>())
            });
            match removed {
                Ok(names) => {
                    log!("devices: {} removed at this computer", names.join(", "));
                    unpaired();
                    serde_json::to_string(&names).unwrap_or_else(|_| "[]".into())
                }
                Err(e) => format!("error {e}"),
            }
        }
        _ => {
            let done = if let Some(what) = request.strip_prefix("service-add ") {
                serde_json::from_str::<Value>(what)
                    .map_err(|_| anyhow!("not understood"))
                    .and_then(|v| service_add(v["name"].as_str().unwrap_or(""), v["url"].as_str().unwrap_or(""), v["dir"].as_str().unwrap_or("")))
                    .inspect(|s| log!("services: {} was added at this computer ({})", s.name, s.url))
            } else if let Some(what) = request.strip_prefix("service-change ") {
                serde_json::from_str::<serde_json::Value>(what)
                    .map_err(|_| anyhow!("not understood"))
                    .and_then(|v| service_change(v["id"].as_str().unwrap_or(""), v["name"].as_str().unwrap_or(""), v["url"].as_str().unwrap_or(""), v["dir"].as_str().unwrap_or("")))
                    .inspect(|s| log!("services: {} was changed at this computer", s.name))
            } else if let Some(what) = request.strip_prefix("service-move ") {
                serde_json::from_str::<serde_json::Value>(what)
                    .map_err(|_| anyhow!("not understood"))
                    .and_then(|v| service_move(v["id"].as_str().unwrap_or(""), v["by"].as_i64().unwrap_or(0)))
            } else if let Some(n) = request.strip_prefix("service-remove ") {
                n.trim().parse::<usize>().map_err(|_| anyhow!("not understood")).and_then(service_remove).inspect(|s| log!("services: {} was removed at this computer", s.name))
            } else {
                return "error".to_string();
            };
            match done {
                Ok(service) => serde_json::to_string(&service).unwrap_or_else(|_| "error".into()),
                Err(e) => format!("error {e}"),
            }
        }
    }
}

/// The Karst for the sign-in screen only works while nobody is signed in at the Mac: then the
/// screen belongs to the system. As soon as someone signs in, their own Karst takes over and
/// this one stops. launchd starts it again, and it waits here until the sign-in screen is back.
#[cfg(target_os = "macos")]
fn wait_for_sign_in_screen() {
    use std::os::unix::fs::MetadataExt;
    let nobody = || std::fs::metadata("/dev/console").map(|m| m.uid() == 0).unwrap_or(false);
    while !nobody() {
        std::thread::sleep(Duration::from_secs(2));
    }
    log!("karstd {} at the sign-in screen", env!("CARGO_PKG_VERSION"));
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        if !nobody() {
            log!("someone signed in, their own Karst takes over");
            std::process::exit(0);
        }
    });
}

/// Says in the Mac's menu bar what Karst is doing. On Windows the tray is a program of its own.
fn tray_status(_text: &str) {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn karst_tray_status(text: *const std::ffi::c_char);
        }
        if let Ok(text) = std::ffi::CString::new(_text) {
            unsafe { karst_tray_status(text.as_ptr()) };
        }
    }
}

/// How long a note that vouches for another device may be used: long enough to reach a
/// computer that is switched off for a few weeks.
const VOUCH_DAYS: u64 = 30;

/// Adds a device that an already paired device vouches for, when the note is in order.
/// The person paired the first device at this computer; the note carries that trust on to
/// their other devices, so they need not come back here with every one of them.
fn vouched(note: &Value, public: &[u8]) -> Option<Device> {
    #[cfg(not(target_os = "linux"))]
    if support::ON.load(Ordering::Relaxed) {
        return None;
    }
    let (by, sig) = (note["by"].as_str()?, note["sig"].as_str()?);
    let exp = note["exp"].as_u64()?;
    let name: String = note["name"].as_str().unwrap_or("Device").chars().filter(|c| !c.is_control()).take(60).collect();
    let pubkey = B64.encode(public);
    if exp < now() || exp > now() + (VOUCH_DAYS + 1) * 86400 {
        return None;
    }
    let mut state = load_state().ok()?;
    let voucher = state.devices.iter().find(|x| x.pubkey == by)?.clone();
    if !verify(&B64.decode(by).ok()?, &format!("karst1|vouch|{pubkey}|{exp}|{name}"), sig) {
        return None;
    }
    let device = Device { name, pubkey, added: now(), by: voucher.pubkey.clone() };
    state.devices.push(device.clone());
    if let Err(e) = save_state(&state) {
        log!("a vouched device could not be added: {e}");
        return None;
    }
    log!("{} was added, because {} vouches for it", device.name, voucher.name);
    Some(device)
}

/// Answers the karst command through a socket that only this person can open.
#[cfg(unix)]
async fn local_requests() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = match tokio::net::UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            log!("no pairing from the karst command: {e}");
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(stream);
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            if !matches!(tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await, Ok(Ok(_))) {
                return;
            }
            let _ = writer.write_all(format!("{}\n", local_answer(line.trim())).as_bytes()).await;
            let _ = writer.flush().await;
        });
    }
}

/// Answers the menu in the taskbar and the karst command.
#[cfg(windows)]
async fn local_requests() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::ServerOptions;
    let mut first = true;
    loop {
        let made = unsafe {
            let mut attributes = service::pipe_security();
            ServerOptions::new().first_pipe_instance(first).create_with_security_attributes_raw(pipe_name(), &mut attributes as *mut _ as *mut std::ffi::c_void)
        };
        let server = match made {
            Ok(server) => server,
            Err(e) if first => {
                log!("no pairing from the taskbar menu: {e}");
                return;
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        first = false;
        if server.connect().await.is_err() {
            continue;
        }
        tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            if !matches!(tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await, Ok(Ok(_))) {
                return;
            }
            let reply = local_answer(line.trim());
            let _ = writer.write_all(format!("{reply}\n").as_bytes()).await;
            let _ = writer.flush().await;
            // The answer is only safe once the other side has read it and hung up.
            let _ = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line)).await;
        });
    }
}

// ── Connection to the rendezvous server ───────────────────────────────────────

/// False where Karst only passes services on.
pub const HAS_SCREEN: bool = cfg!(not(target_os = "linux"));

/// Counts up whenever a device is taken off the list.
static UNPAIRED: std::sync::LazyLock<tokio::sync::watch::Sender<u64>> = std::sync::LazyLock::new(|| tokio::sync::watch::channel(0).0);

/// Says that the list of devices has lost one: what such a device has open is ended.
fn unpaired() {
    UNPAIRED.send_modify(|n| *n += 1);
}

/// Ends a session or a tunnel when its device is taken off the list while it runs. [tx] is
/// where that session or tunnel listens; the watch ends with it.
fn end_when_unpaired(public: &[u8], name: &str, tx: mpsc::UnboundedSender<Value>) {
    let (key, name) = (B64.encode(public), name.to_string());
    let mut changed = UNPAIRED.subscribe();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => return,
                r = changed.changed() => if r.is_err() { return },
            }
            if load_state().is_ok_and(|s| !s.devices.iter().any(|d| d.pubkey == key)) {
                log!("{name} is no longer paired: its connection is ended");
                let _ = tx.send(json!({ "t": "bye" }));
                return;
            }
        }
    });
}

struct Active {
    cid: String,
    tx: mpsc::UnboundedSender<Value>,
}

struct Ctx {
    id: Identity,
    server: String,
    out: Mutex<Option<mpsc::UnboundedSender<String>>>,
    ice_waiters: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    next_id: AtomicU64,
    active: Mutex<Option<Active>>,
    /// Devices that use the services, by their name at the relay. They run beside a session.
    tunnels: Mutex<HashMap<String, mpsc::UnboundedSender<Value>>>,
}

impl Ctx {
    fn send(&self, v: Value) {
        if let Some(tx) = self.out.lock().unwrap().as_ref() {
            let _ = tx.send(v.to_string());
        }
    }
    fn send_to(&self, cid: &str, d: Value) {
        self.send(json!({ "t": "msg", "to": cid, "d": d }));
    }
    async fn ice_servers(&self) -> Value {
        // For tests: these servers instead of the relay's, as JSON.
        if let Some(v) = std::env::var("KARST_TEST_ICE").ok().and_then(|t| serde_json::from_str(&t).ok()) {
            return v;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.ice_waiters.lock().unwrap().insert(id, tx);
        self.send(json!({ "t": "ice", "id": id }));
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(v)) => v,
            _ => json!([{ "urls": ["stun:stun.cloudflare.com:3478"] }]),
        }
    }
}

async fn signalling(ctx: &Arc<Ctx>) -> Result<()> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let (address, key) = relay_parts(&ctx.server);
    let mut request = format!("{address}/v1/host/{}", ctx.id.host_id).into_client_request().context("the relay's address cannot be right")?;
    if let Some(key) = key {
        request.headers_mut().insert("Authorization", format!("Bearer {key}").parse().context("the relay key cannot be right")?);
    }
    let (ws, _) = tokio_tungstenite::connect_async(request).await.map_err(|e| match e {
        tokio_tungstenite::tungstenite::Error::Http(r) if r.status() == 401 => anyhow!("the relay did not accept the relay key: karst relay ADDRESS#KEY"),
        e => anyhow::Error::from(e).context("cannot reach the server"),
    })?;
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    *ctx.out.lock().unwrap() = Some(tx);
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    let mut last_seen = tokio::time::Instant::now();
    loop {
        tokio::select! {
            _ = WOKE.notified() => bail!("the computer was asleep"),
            _ = ping.tick() => {
                if last_seen.elapsed() > Duration::from_secs(80) { bail!("no answer from the server"); }
                if load_state().is_ok_and(|s| s.server != ctx.server) { bail!("another relay was set"); }
                sink.send(Message::Text("ping".into())).await?;
            }
            Some(text) = rx.recv() => sink.send(Message::Text(text.into())).await?,
            frame = stream.next() => {
                let frame = frame.ok_or_else(|| anyhow!("closed"))??;
                last_seen = tokio::time::Instant::now();
                let Message::Text(text) = frame else { continue };
                if text.as_str() == "pong" { continue }
                let Ok(msg) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                match msg["t"].as_str().unwrap_or("") {
                    "challenge" => {
                        let nonce = msg["nonce"].as_str().unwrap_or("");
                        let text = format!("karst1|host-auth|{}|{}", ctx.id.host_id, nonce);
                        ctx.send(json!({ "t": "auth", "pub": B64.encode(&ctx.id.public), "sig": sign(&ctx.id.key, &text) }));
                    }
                    "ready" => {
                        ONLINE.store(true, Ordering::Relaxed);
                        log!("online, waiting for a phone");
                        tray_status("Karst is online");
                        input::stay_up(45);
                        update::signal(update::ONLINE, true);
                    }
                    "ice" => {
                        if let Some(tx) = msg["id"].as_u64().and_then(|id| ctx.ice_waiters.lock().unwrap().remove(&id)) {
                            let _ = tx.send(msg["servers"].clone());
                        }
                    }
                    "msg" => on_client(ctx, msg["from"].as_str().unwrap_or(""), &msg["d"]),
                    "gone" => {
                        let from = msg["from"].as_str().unwrap_or("");
                        let mut active = ctx.active.lock().unwrap();
                        // The phone only needs the server to set a session up. Once the session
                        // runs directly, losing the server connection must not end it.
                        if let Some(a) = active.as_mut().filter(|a| a.cid == from) {
                            let _ = a.tx.send(json!({ "t": "gone" }));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn on_client(ctx: &Arc<Ctx>, cid: &str, d: &Value) {
    match d["t"].as_str().unwrap_or("") {
        "pair" => {
            let reply = match pair(ctx, d) {
                Ok(v) => v,
                Err(e) => {
                    log!("pairing refused: {e}");
                    json!({ "t": "error", "code": "pair" })
                }
            };
            ctx.send_to(cid, reply);
        }
        // A paired phone asks this computer to wake another one on its network.
        "wake" => {
            let public = B64.decode(d["pub"].as_str().unwrap_or("")).unwrap_or_default();
            let nc = d["nc"].as_str().unwrap_or("");
            let macs: Vec<&str> = d["macs"].as_array().map(|a| a.iter().filter_map(Value::as_str).take(4).collect()).unwrap_or_default();
            let known = load_state().ok().and_then(|s| s.devices.into_iter().find(|x| x.pubkey == B64.encode(&public)));
            let text = format!("karst1|wake|{}|{}|{}", ctx.id.host_id, nc, macs.join(","));
            let Some(device) = known.filter(|_| nc.len() >= 16 && verify(&public, &text, d["sig"].as_str().unwrap_or(""))) else {
                ctx.send_to(cid, json!({ "t": "error", "code": "unknown-device" }));
                return;
            };
            // Only for a computer on this same network: anywhere else the packet would go to strangers.
            let net = network_id();
            if net.is_empty() || d["net"].as_str() != Some(net.as_str()) {
                log!("{} asked to wake a computer that is not on this network, so nothing was sent", device.name);
                ctx.send_to(cid, json!({ "t": "woke", "n": 0 }));
                return;
            }
            let mut sent = 0;
            for mac in macs.iter().filter_map(|m| parse_mac(m)) {
                match wake(mac) {
                    Ok(()) => sent += 1,
                    Err(e) => log!("the wake-up packet could not be sent: {e}"),
                }
            }
            log!("{} asked to wake a computer on this network, {sent} packet(s) sent ({})", device.name, macs.join(" "));
            ctx.send_to(cid, json!({ "t": "woke", "n": sent }));
        }
        // A paired device takes itself off the list: a browser on a shared computer that logs out.
        "forget" => {
            let public = B64.decode(d["pub"].as_str().unwrap_or("")).unwrap_or_default();
            let nc = d["nc"].as_str().unwrap_or("");
            let text = format!("karst1|forget|{}|{}", ctx.id.host_id, nc);
            if nc.len() < 16 || !verify(&public, &text, d["sig"].as_str().unwrap_or("")) {
                ctx.send_to(cid, json!({ "t": "error", "code": "unknown-device" }));
                return;
            }
            let key = B64.encode(&public);
            let removed = load_state().and_then(|mut state| {
                let Some(at) = state.devices.iter().position(|x| x.pubkey == key) else { return Ok(None) };
                let device = state.devices.remove(at);
                save_state(&state)?;
                Ok(Some(device.name))
            });
            unpaired();
            match removed {
                Ok(Some(name)) => log!("{name} logged out and was removed"),
                Ok(None) => {}
                Err(e) => {
                    log!("a device could not be removed: {e:#}");
                    ctx.send_to(cid, json!({ "t": "error", "code": "forget" }));
                    return;
                }
            }
            // Also when it was not on the list: what the device wanted is true either way.
            ctx.send_to(cid, json!({ "t": "forgotten" }));
        }
        // A paired device wants what is on this computer's network, not its screen.
        "tunnel" => {
            let public = B64.decode(d["pub"].as_str().unwrap_or("")).unwrap_or_default();
            let nc = d["nc"].as_str().unwrap_or("").to_string();
            let known = load_state().ok().and_then(|s| s.devices.into_iter().find(|x| x.pubkey == B64.encode(&public)));
            let text = format!("karst1|tunnel|{}|{}", ctx.id.host_id, nc);
            let proven = nc.len() >= 16 && verify(&public, &text, d["sig"].as_str().unwrap_or(""));
            let known = if proven { known.or_else(|| vouched(&d["vouch"], &public)) } else { None };
            let Some(device) = known else {
                ctx.send_to(cid, json!({ "t": "error", "code": "unknown-device" }));
                return;
            };
            let (tx, rx) = mpsc::unbounded_channel();
            {
                let mut tunnels = ctx.tunnels.lock().unwrap();
                if tunnels.len() >= tunnel::MOST_TUNNELS && !tunnels.contains_key(cid) {
                    ctx.send_to(cid, json!({ "t": "error", "code": "busy" }));
                    return;
                }
                // Asking again on the same connection ends what was there before.
                tunnels.insert(cid.to_string(), tx.clone());
            }
            end_when_unpaired(&public, &device.name, tx.clone());
            input::stay_awake_quietly();
            let (ctx, cid) = (ctx.clone(), cid.to_string());
            tokio::spawn(async move {
                if let Err(e) = tunnel::session(&ctx, &cid, &device.name, &public, &nc, rx).await {
                    log!("services: {} left: {e:#}", device.name);
                    ctx.send_to(&cid, json!({ "t": "error", "code": "session", "detail": format!("{e:#}") }));
                }
                let mut tunnels = ctx.tunnels.lock().unwrap();
                if tunnels.get(&cid).is_some_and(|mine| mine.same_channel(&tx)) {
                    tunnels.remove(&cid);
                }
            });
        }
        // There is no screen here to show.
        #[cfg(target_os = "linux")]
        "hello" => ctx.send_to(cid, json!({ "t": "error", "code": "no-screen" })),
        #[cfg(not(target_os = "linux"))]
        "hello" => {
            // A computer that has only just been woken goes back to sleep unless told otherwise.
            input::stay_awake();
            let public = B64.decode(d["pub"].as_str().unwrap_or("")).unwrap_or_default();
            let nc = d["nc"].as_str().unwrap_or("").to_string();
            let known = load_state().ok().and_then(|s| s.devices.into_iter().find(|x| x.pubkey == B64.encode(&public)));
            let text = format!("karst1|hello|{}|{}", ctx.id.host_id, nc);
            let proven = nc.len() >= 16 && verify(&public, &text, d["sig"].as_str().unwrap_or(""));
            // A device nobody paired here may come with a note from one that was: "this one is mine too".
            let known = if proven { known.or_else(|| vouched(&d["vouch"], &public)) } else { None };
            let Some(device) = known else {
                ctx.send_to(cid, json!({ "t": "error", "code": "unknown-device" }));
                return;
            };
            let (tx, rx) = mpsc::unbounded_channel();
            end_when_unpaired(&public, &device.name, tx.clone());
            // One session at a time: a new one takes over from the old one.
            if let Some(old) = ctx.active.lock().unwrap().replace(Active { cid: cid.to_string(), tx }) {
                let _ = old.tx.send(json!({ "t": "replaced" }));
            }
            let (ctx, cid) = (ctx.clone(), cid.to_string());
            tokio::spawn(async move {
                log!("{} is connecting", device.name);
                tray_status(&format!("{} is connected", device.name));
                *support::HELPER.lock().unwrap() = Some(device.name.clone());
                // No update while a phone is here.
                update::signal(update::BUSY, true);
                input::in_session(true);
                let ended = session(&ctx, &cid, &public, &nc, rx).await;
                tray_status("Karst is online");
                video::keep_carried();
                if let Err(e) = ended {
                    log!("session ended: {e:#}");
                    ctx.send_to(&cid, json!({ "t": "error", "code": "session", "detail": format!("{e:#}") }));
                } else {
                    log!("session ended");
                }
                input::release_all();
                let mut active = ctx.active.lock().unwrap();
                if active.as_ref().is_some_and(|a| a.cid == cid) {
                    *active = None;
                    *support::HELPER.lock().unwrap() = None;
                    update::signal(update::BUSY, false);
                    input::in_session(false);
                }
            });
        }
        _ => {
            if let Some(a) = ctx.active.lock().unwrap().as_ref().filter(|a| a.cid == cid) {
                let _ = a.tx.send(d.clone());
            }
            if let Some(tx) = ctx.tunnels.lock().unwrap().get(cid) {
                let _ = tx.send(d.clone());
            }
        }
    }
}

fn pair(ctx: &Ctx, d: &Value) -> Result<Value> {
    let phone_pub = d["pub"].as_str().unwrap_or("");
    let public = B64.decode(phone_pub)?;
    VerifyingKey::from_sec1_bytes(&public).map_err(|_| anyhow!("not a valid key"))?;
    let given = B64.decode(d["mac"].as_str().unwrap_or(""))?;
    let name: String = d["name"].as_str().unwrap_or("Phone").chars().take(40).collect();
    let mut state = load_state()?;
    state.pending.retain(|p| p.expires > now() && p.tries < 5);
    let text = format!("karst1|pair|{}|{}", ctx.id.host_id, phone_pub);
    let mut found = None;
    for (i, p) in state.pending.iter().enumerate() {
        let secret = B64.decode(&p.secret)?;
        let mut m = Hmac::<Sha256>::new_from_slice(&secret).expect("any key length works");
        m.update(text.as_bytes());
        if m.verify_slice(&given).is_ok() {
            found = Some((i, secret));
            break;
        }
    }
    let Some((i, secret)) = found else {
        // A wrong code counts against every open pairing, so codes cannot be guessed at leisure.
        for p in state.pending.iter_mut() {
            p.tries += 1;
        }
        save_state(&state)?;
        bail!("no pairing code matches");
    };
    state.pending.remove(i);
    state.devices.retain(|x| x.pubkey != phone_pub);
    state.devices.push(Device { name: name.clone(), pubkey: phone_pub.to_string(), added: now(), by: String::new() });
    save_state(&state)?;
    log!("paired with {name}");
    let reply = format!("karst1|paired|{}|{}", ctx.id.host_id, phone_pub);
    // "screen" tells the device whether there is one to look at here, or only services.
    Ok(json!({ "t": "paired", "name": state.name, "mac": B64.encode(mac(&secret, &reply)), "screen": HAS_SCREEN }))
}

// ── One remote session ────────────────────────────────────────────────────────

enum Ev {
    Gathered,
    State(RTCPeerConnectionState),
}

struct Handler(mpsc::UnboundedSender<Ev>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.0.send(Ev::Gathered);
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.0.send(Ev::State(state));
    }
    // Says where a connection that does not come about got stuck: finding a way, or the handshake after it.
    async fn on_ice_connection_state_change(&self, state: rtc::peer_connection::state::RTCIceConnectionState) {
        log!("way to the device: {state}");
    }
    async fn on_ice_candidate_error(&self, event: webrtc::peer_connection::RTCPeerConnectionIceErrorEvent) {
        let server = event.url.split('?').next().unwrap_or("").to_string();
        log!("no address from {server}: {} {}", event.error_code, event.error_text);
    }
}

/// A device that wants the quantum-safe key exchange says so at the start of its nonce. The
/// nonce is signed by the device and again by this computer in the offer, so nobody on the
/// way can take the wish out, and a computer that does not know it reads a nonce as before.
pub const QUANTUM_SAFE: &str = "pq.";

/// What the offer is signed over. With the quantum-safe exchange it says so, which tells
/// the device that this computer allows nothing else.
pub fn offer_text(nc: &str, nh: &str, sdp: &str) -> String {
    let text = format!("karst1|offer|{nc}|{nh}|{}", hex::encode(Sha256::digest(sdp.as_bytes())));
    if nc.starts_with(QUANTUM_SAFE) {
        text + "|pq"
    } else {
        text
    }
}

/// The version of the handshake a connection came about with, for the log.
pub async fn handshake(pc: &impl PeerConnection) -> &'static str {
    let version = pc.get_stats(rtc::statistics::StatsSelector::None).await.ok().and_then(|report| report.transport().and_then(|t| t.tls_version.clone()));
    match version.as_deref() {
        Some("FEFC") => "DTLS 1.3",
        Some("FEFD") => "DTLS 1.2",
        _ => "an unknown handshake",
    }
}

/// How this computer gets out to the relay of last resort.
pub struct Ways {
    pub ice: Vec<RTCIceServer>,
    /// True where UDP gets no answer: then the relay is reached over TCP and TLS, at the ports
    /// of the web, which every network lets through.
    pub streams: bool,
}

impl Ways {
    /// How long the offer waits for its addresses. A relay reached over TLS takes a moment
    /// longer, and without it there would be nothing to offer.
    pub fn patience(&self) -> Duration {
        Duration::from_millis(if self.streams { 4000 } else { 1200 })
    }

    /// `quantum_safe`: the device asked for a key exchange that a quantum computer cannot undo
    /// later. Then nothing else is allowed, so a connection that comes about has it. Without
    /// it (a browser, an older app) the library takes the best both sides have.
    pub fn setting_engine(&self, quantum_safe: bool) -> rtc::peer_connection::configuration::setting_engine::SettingEngine {
        use webrtc::peer_connection::{DtlsVersion, NamedCurve, SrtpProfileSelection};
        // Picture and sound are encrypted with the first profile of this side's list that the
        // device offers too: AES-128-GCM. By the device's list it would be AES-CM with HMAC-SHA1.
        let mut builder = rtc::peer_connection::configuration::setting_engine::SettingEngineBuilder::new().with_srtp_profile_selection(SrtpProfileSelection::ServerPreference);
        if quantum_safe {
            builder = builder.with_dtls_version_range(DtlsVersion::V1_3, DtlsVersion::V1_3).with_dtls_named_curves(vec![NamedCurve::X25519MlKem768]);
        }
        match turn_tls() {
            Some(tls) => builder.with_turn_tls(tls).build(),
            None => builder.build(),
        }
    }
}

/// What a relay reached over TLS is checked against: the certificate authorities of the web.
fn turn_tls() -> Option<rtc::turn::tls::TurnTlsConfig> {
    use rtc::turn::tls::rustls::{self, client::WebPkiServerVerifier, RootCertStore};
    use rtc::turn::tls::{TurnTlsConfig, TurnTlsTrust};
    static CONFIG: std::sync::OnceLock<Option<TurnTlsConfig>> = std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            // Only checks the signatures of the certificate. The key exchange is the library's.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|e| log!("no relay over TLS: {e}"))
                .ok()?;
            TurnTlsConfig::new(TurnTlsTrust::Verifier(verifier)).map_err(|e| log!("no relay over TLS: {e}")).ok()
        })
        .clone()
}

/// Asks a STUN server one question over UDP. No answer within a second means UDP does not get
/// out of this network. KARST_NO_UDP says so without asking, to try the other way.
async fn udp_works(servers: &Value) -> bool {
    if std::env::var("KARST_NO_UDP").is_ok() {
        return false;
    }
    let urls = servers.as_array().into_iter().flatten().flat_map(|s| match &s["urls"] {
        Value::String(u) => vec![u.clone()],
        Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(String::from)).collect(),
        _ => vec![],
    });
    // Nobody to ask, or no network at all: then nothing is known, and nothing changes.
    let Some(target) = urls.filter_map(|u| u.strip_prefix("stun:").map(|t| t.split('?').next().unwrap_or(t).to_string())).next() else { return true };
    let target = if target.contains(':') { target } else { format!("{target}:3478") };
    let Ok(socket) = tokio::net::UdpSocket::bind(format!("{}:0", local_ip())).await else { return true };
    let Some(server) = tokio::net::lookup_host(&target).await.ok().and_then(|mut found| found.find(|a| a.is_ipv4())) else { return true };
    // A STUN binding request: its kind, no content, the magic number, and a number of our own.
    let id: [u8; 12] = rand::random();
    let mut ask = vec![0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xA4, 0x42];
    ask.extend_from_slice(&id);
    let mut buf = [0u8; 512];
    for _ in 0..3 {
        if socket.send_to(&ask, server).await.is_err() {
            // Refused on the spot: that is an answer too.
            return false;
        }
        let answered = tokio::time::timeout(Duration::from_millis(330), async {
            loop {
                match socket.recv_from(&mut buf).await {
                    Ok((n, from)) if from == server && n >= 20 && buf[8..20] == id => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
        })
        .await;
        if answered == Ok(true) {
            return true;
        }
    }
    false
}

/// The servers a connection may use, picked for the network this computer is on.
pub async fn ways(servers: &Value) -> Ways {
    let streams = !udp_works(servers).await;
    Ways { ice: ice_config(servers, streams), streams }
}

fn ice_config(servers: &Value, streams: bool) -> Vec<RTCIceServer> {
    let tls = turn_tls().is_some();
    let mut out = Vec::new();
    for s in servers.as_array().into_iter().flatten() {
        let urls: Vec<String> = match &s["urls"] {
            Value::String(u) => vec![u.clone()],
            Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(String::from)).collect(),
            _ => vec![],
        };
        // Plain UDP wherever it gets through: nothing is quicker. Where it does not, the
        // relay's TCP and TLS addresses are the only ones worth asking, and the rest would
        // only be waited for. (The phone uses all of them by itself.)
        let urls: Vec<String> = urls
            .into_iter()
            .filter(|u| {
                let stream = u.starts_with("turns:") || (u.starts_with("turn:") && u.contains("transport=tcp"));
                if streams {
                    // For tests, KARST_NO_UDP=tls or =tcp keeps to the one kind.
                    let only = std::env::var("KARST_NO_UDP").unwrap_or_default();
                    let secure = u.starts_with("turns:");
                    stream && (tls || !secure) && !(only == "tls" && !secure) && !(only == "tcp" && secure)
                } else {
                    (u.starts_with("stun:") || u.starts_with("turn:")) && !stream
                }
            })
            .collect();
        if !urls.is_empty() {
            out.push(
                RTCIceServer::default()
                    .with_urls(urls)
                    .with_username(s["username"].as_str().unwrap_or("").into())
                    .with_credential(s["credential"].as_str().unwrap_or("").into()),
            );
        }
    }
    out
}

fn local_ip() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("1.1.1.1:80").and_then(|_| s.local_addr()))
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "0.0.0.0".into())
}
