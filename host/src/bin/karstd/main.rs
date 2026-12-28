//! karstd: shows this computer's screen to a paired phone and takes its mouse and keyboard.

// What differs between Windows and the Mac sits behind the same names: the Windows parts
// beside this file, the Mac's in the folder mac.
#[cfg_attr(target_os = "macos", path = "mac/capture.rs")]
mod capture;
#[cfg_attr(target_os = "macos", path = "mac/clip.rs")]
mod clip;
mod delay;
#[cfg_attr(target_os = "macos", path = "mac/desk.rs")]
mod desk;
mod feedback;
mod ffmpeg;
mod files;
#[cfg_attr(target_os = "macos", path = "mac/files_os.rs")]
#[cfg_attr(windows, path = "files_win.rs")]
mod files_os;
#[cfg_attr(target_os = "macos", path = "mac/guard.rs")]
mod guard;
#[cfg_attr(target_os = "macos", path = "mac/input.rs")]
mod input;
mod line;
#[cfg_attr(target_os = "macos", path = "mac/screens.rs")]
mod screens;
#[cfg_attr(target_os = "macos", path = "mac/service.rs")]
mod service;
mod sound;
#[cfg_attr(target_os = "macos", path = "mac/support.rs")]
mod support;
#[cfg_attr(target_os = "macos", path = "mac/update.rs")]
mod update;
mod video;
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
        // macOS wants the first thread for itself; karstd does its work on the others.
        extern "C" {
            fn karst_run_main(version: *const std::ffi::c_char, log: *const std::ffi::c_char, pair: extern "C" fn(*mut std::ffi::c_char, std::ffi::c_int) -> std::ffi::c_int, check: extern "C" fn(*mut std::ffi::c_char, std::ffi::c_int) -> std::ffi::c_int, tray: std::ffi::c_int);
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
        std::thread::spawn(|| {
            let result = tokio::runtime::Runtime::new().map_err(anyhow::Error::from).and_then(|r| r.block_on(serve()));
            if let Err(e) = result {
                log!("karstd stopped: {e:#}");
            }
            std::process::exit(1);
        });
        let version = std::ffi::CString::new(env!("CARGO_PKG_VERSION")).unwrap();
        let log = std::ffi::CString::new(data_dir().join("logs").join("karstd.log").to_string_lossy().into_owned()).unwrap_or_default();
        unsafe { karst_run_main(version.as_ptr(), log.as_ptr(), pair_code, check_update, !karst::at_sign_in() as std::ffi::c_int) };
    }
    tokio::runtime::Runtime::new()?.block_on(serve())
}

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
    service::die_together();
    input::init();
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
    screens::tidy_later(60);
    let ctx = Arc::new(Ctx {
        id,
        server: state.server.clone(),
        out: Mutex::new(None),
        ice_waiters: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
        active: Mutex::new(None),
    });
    // Karst Support leaves the door of an installed Karst alone.
    if !support::ON.load(Ordering::Relaxed) && !karst::at_sign_in() {
        tokio::spawn(local_requests());
    }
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
        _ => "error".to_string(),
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
            ServerOptions::new().first_pipe_instance(first).create_with_security_attributes_raw(PIPE, &mut attributes as *mut _ as *mut std::ffi::c_void)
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
    Ok(json!({ "t": "paired", "name": state.name, "mac": B64.encode(mac(&secret, &reply)) }))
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
}

fn ice_config(servers: &Value) -> Vec<RTCIceServer> {
    let mut out = Vec::new();
    for s in servers.as_array().into_iter().flatten() {
        let urls: Vec<String> = match &s["urls"] {
            Value::String(u) => vec![u.clone()],
            Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(String::from)).collect(),
            _ => vec![],
        };
        // The host keeps to plain UDP; the phone may also use the TCP and TLS addresses.
        let urls: Vec<String> = urls
            .into_iter()
            .filter(|u| (u.starts_with("stun:") || u.starts_with("turn:")) && !u.contains("transport=tcp"))
            .collect();
        if !urls.is_empty() {
            out.push(RTCIceServer {
                urls,
                username: s["username"].as_str().unwrap_or("").into(),
                credential: s["credential"].as_str().unwrap_or("").into(),
            });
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

async fn session(ctx: &Arc<Ctx>, cid: &str, device_pub: &[u8], nc: &str, mut rx: mpsc::UnboundedReceiver<Value>) -> Result<()> {
    let servers = ctx.ice_servers().await;

    let feedback = |typ: &str, parameter: &str| RTCPFeedback { typ: typ.into(), parameter: parameter.into() };
    let codec = RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90000,
        channels: 0,
        sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned(),
        rtcp_feedback: vec![feedback("goog-remb", ""), feedback("ccm", "fir"), feedback("nack", ""), feedback("nack", "pli")],
    };
    let mut media_engine = MediaEngine::default();
    media_engine.register_codec(
        RTCRtpCodecParameters { rtp_codec: codec.clone(), payload_type: PAYLOAD_TYPE, ..Default::default() },
        RtpCodecKind::Video,
    )?;
    // Sound has a track of its own. Nothing is sent on it until the phone asks for sound.
    let sound_codec = RTCRtpCodec {
        mime_type: MIME_TYPE_OPUS.to_owned(),
        clock_rate: sound::RATE,
        channels: 2,
        sdp_fmtp_line: sound::FMTP.to_owned(),
        rtcp_feedback: vec![],
    };
    media_engine.register_codec(
        RTCRtpCodecParameters { rtp_codec: sound_codec.clone(), payload_type: sound::PAYLOAD_TYPE, ..Default::default() },
        RtpCodecKind::Audio,
    )?;
    // With the built-in capture the phone reports on every packet, an estimator turns that
    // into what the connection carries, and the packets are let out at that pace.
    let mut registry = Registry::new();
    let mut estimate = None;
    if video::built_in() {
        let (estimator, published) = feedback::Published::new(Gcc::new(video::begin(&B64.encode(device_pub)), video::LEAST, video::MOST));
        registry = configure_congestion_control(registry, estimator, CongestionFeedback::Twcc, &mut media_engine)?;
        estimate = Some(published);
    }
    let registry = register_default_interceptors(registry, &mut media_engine)?;
    let registry = registry.with(Slot::from(14_000), feedback::KeyRequests::default());
    // For tests: a slow connection, right next to the wire.
    let registry = match line::Line::wanted() {
        Some(line) => registry.with(Slot::from(500), line),
        None => registry,
    };
    delay::clear();
    let ice = ice_config(&servers);
    let relay = ice.iter().any(|s| s.urls.iter().any(|u| u.starts_with("turn:")));
    log!("ways through: direct{}", if relay { " and by relay" } else { " only" });
    let mut config = RTCConfigurationBuilder::new().with_ice_servers(ice);
    // KARST_RELAY=1 allows nothing but the relay, to find out whether it works.
    if std::env::var("KARST_RELAY").is_ok() {
        config = config.with_ice_transport_policy(rtc::peer_connection::configuration::RTCIceTransportPolicy::Relay);
    }
    let config = config.build();

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let ssrc: u32 = rand::random();
    let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        "karst".into(),
        "screen".into(),
        "screen".into(),
        RtpCodecKind::Video,
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(ssrc), ..Default::default() },
            codec,
            ..Default::default()
        }],
    )));
    let sound_ssrc: u32 = rand::random();
    let sound_track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        "karst".into(),
        "sound".into(),
        "sound".into(),
        RtpCodecKind::Audio,
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(sound_ssrc), ..Default::default() },
            codec: sound_codec,
            ..Default::default()
        }],
    )));
    let pc = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(Handler(ev_tx)))
        // Sending a file waits when this much of it is still on its way.
        .with_data_channel_send_buffer_limit(128 * 1024)
        .with_udp_addrs(vec![format!("{}:0", local_ip())])
        .build()
        .await?;
    let pc = Arc::new(pc);
    let result = run(ctx, cid, device_pub, nc, &mut rx, &mut ev_rx, &*pc, track, ssrc, (sound_track, sound_ssrc), servers, estimate).await;
    let _ = pc.close().await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn run(
    ctx: &Arc<Ctx>,
    cid: &str,
    device_pub: &[u8],
    nc: &str,
    rx: &mut mpsc::UnboundedReceiver<Value>,
    ev_rx: &mut mpsc::UnboundedReceiver<Ev>,
    pc: &impl PeerConnection,
    track: Arc<TrackLocalStaticRTP>,
    ssrc: u32,
    sound_track: (Arc<TrackLocalStaticRTP>, u32),
    servers: Value,
    estimate: Option<Arc<feedback::Estimate>>,
) -> Result<()> {
    pc.add_track(track.clone() as Arc<dyn TrackLocal>).await?;
    pc.add_track(sound_track.0.clone() as Arc<dyn TrackLocal>).await?;
    let mut sound: Option<sound::Sound> = None;
    // Files travel on a channel of their own, so a large one never holds the mouse up. It is
    // made first: a phone that knows of one channel only keeps the last it hears of.
    let files = tokio::spawn(files::serve(pc.create_data_channel("files", None).await?));
    let channel = pc.create_data_channel("input", None).await?;

    let offer = pc.create_offer(None).await?;
    pc.set_local_description(offer).await?;
    // All addresses go into the offer itself, so that the signature covers them too.
    let gathered = async {
        while let Some(ev) = ev_rx.recv().await {
            if matches!(ev, Ev::Gathered) {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(1200), gathered).await;
    let offer = pc.local_description().await.ok_or_else(|| anyhow!("no offer"))?;
    // Which addresses the phone is offered says a lot when a connection cannot be made.
    let kinds = |t: &str| offer.sdp.lines().filter(|l| l.starts_with("a=candidate") && l.contains(&format!(" typ {t}"))).count();
    log!("offered: {} own address(es), {} public, {} by relay", kinds("host"), kinds("srflx"), kinds("relay"));
    let nh = hex::encode(rand::random::<[u8; 16]>());
    let text = format!("karst1|offer|{nc}|{nh}|{}", hex::encode(Sha256::digest(offer.sdp.as_bytes())));
    ctx.send_to(cid, json!({ "t": "offer", "sdp": offer.sdp, "ice": servers, "nh": nh, "sig": sign(&ctx.id.key, &text) }));

    let answer = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match rx.recv().await {
                Some(m) if m["t"] == "answer" => break Ok(m),
                Some(m) if m["t"] == "replaced" || m["t"] == "bye" => break Err(anyhow!("cancelled")),
                Some(_) => {}
                None => break Err(anyhow!("cancelled")),
            }
        }
    })
    .await
    .map_err(|_| anyhow!("the phone did not answer"))??;
    let sdp = answer["sdp"].as_str().unwrap_or("").to_string();
    let text = format!("karst1|answer|{nh}|{nc}|{}", hex::encode(Sha256::digest(sdp.as_bytes())));
    if !verify(device_pub, &text, answer["sig"].as_str().unwrap_or("")) {
        bail!("the answer was not signed by the paired phone");
    }
    pc.set_remote_description(RTCSessionDescription::answer(sdp)?).await?;

    // Input and screen information travel over the data channel.
    let (open_tx, mut open_rx) = mpsc::unbounded_channel::<()>();
    let (bye_tx, mut bye_rx) = mpsc::unbounded_channel::<()>();
    let (set_tx, mut set_rx) = mpsc::unbounded_channel::<Value>();
    let reader = {
        let channel = channel.clone();
        tokio::spawn(async move {
            while let Some(event) = channel.poll().await {
                match event {
                    DataChannelEvent::OnOpen => {
                        let _ = open_tx.send(());
                    }
                    DataChannelEvent::OnMessage(msg) => {
                        if let Ok(v) = serde_json::from_slice::<Value>(&msg.data) {
                            if v["t"] == "bye" {
                                let _ = bye_tx.send(());
                            } else if v["t"] == "ph" {
                                // The phone's own share of the delay.
                                delay::phone(v["held"].as_u64().unwrap_or(0) as u32, v["tap"].as_u64().unwrap_or(0) as u32, &v);
                            } else if v["t"] == "ping" {
                                // Sent straight back: the phone times the way there and back.
                                let _ = channel.send_text(&json!({ "t": "pong", "n": v["n"] }).to_string()).await;
                            } else if matches!(v["t"].as_str(), Some("set" | "clip" | "wins" | "win")) {
                                let _ = set_tx.send(v);
                            } else {
                                input::handle(&v);
                            }
                        }
                    }
                    DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
        })
    };

    let mut video: Option<video::Stream> = None;
    let mut quality = video::Quality::Auto;
    let key_wanted: video::KeyWanted = Default::default();
    let mut key_listener: Option<tokio::task::JoinHandle<()>> = None;
    let mut last_info = video::Info::default();
    let mut last_delays = delay::Delays::default();
    let mut busiest = 0u32;
    let mut slowest = delay::Delays::default();
    let mut key_frames = 0u32;
    let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<String>();
    let mut share = false;
    let mut last_on = (false, false);
    let mut on_due = 0u32;
    let mut cursor = tokio::time::interval(Duration::from_millis(50));
    let mut last_cursor = ((-1, -1), 0u8);
    screens::session(true);
    let mut last_screens = (String::new(), screens::shown());
    let mut display = input::has_display();
    let mut last_size = ((0, 0), display, (true, true));
    let mut ticks = 0u32;
    let mut desktop = input::desktop_generation();
    let mut is_open = false;
    let mut lost_since: Option<tokio::time::Instant> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut connected = false;
    let result = loop {
        tokio::select! {
            ev = ev_rx.recv() => match ev {
                Some(Ev::State(state)) => {
                    log!("connection: {state}");
                    match state {
                        RTCPeerConnectionState::Connected => {
                            connected = true;
                            lost_since = None;
                            if video.is_none() {
                                video = Some(video::Stream::start(track.clone(), ssrc, estimate.is_some()).await?);
                            }
                            if key_listener.is_none() {
                                // The phone says so when it has lost too much of the picture.
                                let (track, wanted) = (track.clone(), key_wanted.clone());
                                key_listener = Some(tokio::spawn(async move {
                                    while let Some(TrackLocalEvent::OnRtcpPacket(_)) = track.poll().await {
                                        wanted.store(true, Ordering::Relaxed);
                                    }
                                }));
                            }
                        }
                        RTCPeerConnectionState::Disconnected => lost_since = Some(tokio::time::Instant::now()),
                        RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => break Ok(()),
                        _ => {}
                    }
                }
                Some(_) => {}
                None => break Ok(()),
            },
            m = rx.recv() => match m {
                Some(m) if m["t"] == "replaced" => {
                    // The phone that is pushed aside hears why, so it does not try to come back.
                    let _ = channel.send_text(&json!({ "t": "end", "why": "replaced" }).to_string()).await;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    break Ok(());
                }
                Some(m) if m["t"] == "bye" => break Ok(()),
                Some(_) => {}
                None => break Ok(()),
            },
            Some(()) = open_rx.recv() => is_open = true,
            Some(()) = bye_rx.recv() => break Ok(()),
            Some(text) = clip_rx.recv() => {
                if share && is_open {
                    let _ = channel.send_text(&json!({ "t": "clip", "s": text }).to_string()).await;
                }
            }
            Some(v) = set_rx.recv() => {
                if v["t"] == "wins" {
                    let list: Vec<Value> = win::list().into_iter().map(|w| json!({ "id": w.id.to_string(), "n": w.title, "app": w.app })).collect();
                    let _ = channel.send_text(&json!({ "t": "wins", "list": list }).to_string()).await;
                    continue;
                }
                if v["t"] == "win" {
                    // One window alone, in the proportions of the phone; or back to everything.
                    let id = v["id"].as_str().and_then(|s| s.parse::<isize>().ok()).unwrap_or(0);
                    let shown = id != 0 && win::show(id, v["w"].as_i64().unwrap_or(9) as i32, v["h"].as_i64().unwrap_or(16) as i32);
                    if !shown { win::restore(); }
                    // The window needs a moment to arrive where it was sent.
                    if shown { tokio::time::sleep(Duration::from_millis(150)).await; }
                    input::set_view(if shown { win::area() } else { None });
                    if input::view().is_none() { win::restore(); }
                    let _ = channel.send_text(&json!({ "t": "win", "id": if input::view().is_some() { id.to_string() } else { "0".into() } }).to_string()).await;
                    log!("window mode: {}", if input::view().is_some() { "one window" } else { "the whole desktop" });
                    continue;
                }
                if v["t"] == "clip" {
                    if share { if let Some(s) = v["s"].as_str() { clip::set(s); } }
                    continue;
                }
                // Someone who is being helped keeps their own mouse, keyboard and screen.
                let helping = support::ON.load(Ordering::Relaxed);
                if let Some(on) = v["block"].as_bool() { if !helping { guard::set_block(on); on_due = ticks + 8; } }
                if let Some(on) = v["dark"].as_bool() { if !helping { guard::set_dark(on); on_due = ticks + 8; } }
                if let Some(on) = v["clip"].as_bool() {
                    share = on;
                    if on { clip::watch(clip_tx.clone()); } else { clip::unwatch(); }
                }
                if let Some(on) = v["sound"].as_bool() {
                    if on && sound::available() {
                        if sound.is_none() {
                            log!("sound: on");
                            sound = Some(sound::start(sound_track.0.clone(), sound_track.1));
                        }
                    } else if sound.take().is_some() {
                        log!("sound: off");
                    }
                }
                if let Some(q) = v["q"].as_str() {
                    quality = video::Quality::from(q);
                    log!("video: quality set to {}", quality.name());
                }
                if let Some(hide) = v["wall"].as_bool() {
                    desk::wallpaper(hide);
                }
                if let (Some(w), Some(h)) = (v["w"].as_u64(), v["h"].as_u64()) {
                    // The phone hears of the new size the same way it hears of any other.
                    desk::set_resolution(w as u32, h as u32);
                }
                if let Some(id) = v["screen"].as_u64() {
                    if screens::choose(id as u32) {
                        log!("screen: now showing screen {id}");
                        last_screens = (String::new(), id as u32);
                        if let Some(v) = video.as_mut() { v.restart(); }
                    }
                }
            }
            _ = cursor.tick() => {
                if !connected && tokio::time::Instant::now() > deadline { break Err(anyhow!("no connection could be made")); }
                if lost_since.is_some_and(|t| t.elapsed() > Duration::from_secs(12)) { break Ok(()); }
                // The sign-in screen and the normal desktop each need a capture of their own.
                if desktop != input::desktop_generation() {
                    desktop = input::desktop_generation();
                    if let Some(v) = video.as_mut() { v.restart(); }
                }
                if let Some(v) = video.as_mut() {
                    v.check().await;
                    if key_wanted.swap(false, Ordering::Relaxed) { v.key(); }
                    if let Some(e) = estimate.as_ref() {
                        // A key frame is a burst; what it does to the timing is not the connection's doing.
                        let keys = v.key_frames();
                        if keys != key_frames { key_frames = keys; e.burst(); }
                        v.steer(e.bitrate(), quality);
                    }
                }
                if !is_open { continue }
                ticks += 1;
                if ticks % 20 == 10 {
                    // Once a second: what is being sent, for the phone's session information.
                    if let Some(v) = video.as_mut() {
                        let info = v.info();
                        if let Some(e) = estimate.as_ref() { e.offer(info.kbps as f64 * 1000.0); }
                        let est = estimate.as_ref().map(|e| (e.bitrate() / 1000.0) as u32).unwrap_or(0);
                        // Once the estimate has had time to find its level, it is noted for next time.
                        if ticks > 300 && ticks % 100 == 10 {
                            if let Some(e) = estimate.as_ref() {
                                video::carried(e.bitrate());
                            }
                        }
                        // Every ten seconds the log says how the picture is doing, to look into a
                        // slow session afterwards.
                        busiest = busiest.max(info.kbps);
                        let delays = delay::take();
                        slowest.worst(&delays);
                        let trace = std::env::var("KARST_TRACE").ok();
                        let often = trace.as_deref() == Some("2");
                        if often || ticks % 200 == 10 {
                            let loss = estimate.as_ref().map(|e| e.loss() * 100.0).unwrap_or(0.0);
                            let largest = video::largest();
                            if often || trace.is_some() || busiest > 20 {
                                log!("video: {} x {}, up to {} kbit/s, {} fps, connection about {est} kbit/s, {loss:.1} % lost, largest picture {} kB{}", info.width, info.height, busiest, info.fps, largest.0 / 1000, if largest.1 { " (a key frame)" } else { "" });
                                log!("delay: at worst {} ms to make a picture, {} ms until it had left (a packet waited up to {} ms), {} ms to the phone and back, {} ms in the phone, {} ms for a tap to arrive", slowest.making, slowest.leaving, slowest.waiting, slowest.line, slowest.phone, slowest.tap);
                                if let Some(parts) = delay::phone_parts() { log!("phone: at worst {parts}"); }
                            }
                            busiest = 0;
                            slowest = delay::Delays::default();
                        }
                        if info != last_info || delays != last_delays {
                            let _ = channel.send_text(&json!({ "t": "st", "enc": info.encoder, "w": info.width, "h": info.height, "kbps": info.kbps, "fps": info.fps, "est": est, "q": quality.name(), "behind": delays.behind(), "dm": delays.making, "dl": delays.leaving, "dw": delays.waiting, "dn": delays.line, "dp": delays.phone, "dt": delays.tap }).to_string()).await;
                            last_info = info;
                            last_delays = delays;
                        }
                    }
                }
                // The switches on the phone show what is really so.
                let on = (guard::blocked(), guard::darkened());
                if on != last_on || ticks == on_due {
                    last_on = on;
                    let _ = channel.send_text(&json!({ "t": "on", "block": on.0, "dark": on.1 }).to_string()).await;
                }
                // In window mode the picture follows the window; when it is closed or put away,
                // the phone gets the whole desktop back.
                if win::shown().is_some() {
                    let area = win::area();
                    if area != input::view() {
                        input::set_view(area);
                        if area.is_none() {
                            win::restore();
                            let _ = channel.send_text(&json!({ "t": "win", "id": "0" }).to_string()).await;
                            log!("window mode: the window is gone, back to the whole desktop");
                        }
                    }
                }
                if ticks % 20 == 0 {
                    screens::keep();
                    display = input::has_display();
                    // A monitor that is switched on or off changes the choice the phone has,
                    // and may take away the screen it was showing.
                    let now = (serde_json::Value::from(screens::json()).to_string(), screens::shown());
                    if now != last_screens {
                        if now.1 != last_screens.1 { if let Some(v) = video.as_mut() { v.restart(); } }
                        last_screens = now;
                        last_size.0 = (0, 0);
                    }
                }
                if ticks % 100 == 1 { input::stay_awake(); }
                let size = (input::screen_size(), display, input::access());
                if size != last_size {
                    // A screen that appears or goes away changes how the capture has to be made.
                    if size.1 != last_size.1 { if let Some(v) = video.as_mut() { v.restart(); } }
                    last_size = size;
                    let (modes, _) = desk::resolutions();
                    let mut can = if support::ON.load(Ordering::Relaxed) { vec!["clip", "files"] } else { vec!["block", "dark", "clip", "files"] };
                    if video::built_in() && win::AVAILABLE { can.push("win"); }
                    if guard::can_sas() { can.push("cad"); }
                    if sound::available() { can.push("sound"); }
                    let _ = channel.send_text(&json!({ "t": "scr", "w": size.0.0, "h": size.0.1, "display": display, "modes": modes, "screens": screens::json(), "screen": screens::shown(), "can": can, "os": std::env::var("KARST_TEST_OS").unwrap_or_else(|_| std::env::consts::OS.to_string()), "mac": own_macs(), "net": network_id(), "relay": ctx.server, "noscreen": !size.2.0, "nokeys": !size.2.1 }).to_string()).await;
                }
                // The phone draws the pointer itself; it needs to know where it is and its shape.
                // The move number is read first: the position is then at least as new as it.
                let seen = input::last_move();
                let (left, top) = input::view().map(|v| (v.0, v.1)).unwrap_or_else(|| { let s = input::shown_screen(); (s.0, s.1) });
                let at = input::cursor_pos();
                let pos = ((at.0 - left, at.1 - top), input::cursor_kind());
                if pos != last_cursor {
                    last_cursor = pos;
                    let _ = channel.send_text(&json!({ "t": "cur", "x": pos.0.0, "y": pos.0.1, "k": pos.1, "n": seen }).to_string()).await;
                }
            }
        }
    };
    reader.abort();
    files.abort();
    if let Some(k) = key_listener { k.abort(); }
    win::restore();
    input::set_view(None);
    desk::restore();
    screens::session(false);
    guard::release();
    clip::unwatch();
    drop(video);
    result
}
