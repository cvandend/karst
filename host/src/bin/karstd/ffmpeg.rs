//! Screen capture and encoding by ffmpeg, the way it was done before karstd had its own.
//!
//! It is still used where the built-in capture cannot work (a graphics card without an H.264
//! encoder) and for the test picture. ffmpeg grabs the screen, encodes it, and sends RTP
//! packets to a local port, which are passed on to the phone.

use crate::PAYLOAD_TYPE;
use anyhow::{bail, Result};
use bytes::BytesMut;
use karst::log;
use rtc::shared::marshal::Unmarshal;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::TrackLocal;

const FPS: &str = "30";
static QUIET: AtomicBool = AtomicBool::new(false);
const RETRY: Duration = Duration::from_secs(2);
/// A key frame every second and a half: ffmpeg cannot be asked for one when a packet is lost,
/// so this is how long the picture can stay frozen after a loss, or black at the start.
const GOP: &str = "45";

struct Recipe {
    name: &'static str,
    input: &'static [&'static str],
    encode: &'static [&'static str],
}

const DDA: &[&str] = &["-f", "lavfi", "-i", "ddagrab=framerate=30:draw_mouse=0"];
const GDI: &[&str] = &["-f", "gdigrab", "-framerate", FPS, "-draw_mouse", "0", "-i", "desktop"];
// The bitrate is fixed for now and has to pass a phone on a mobile network. The small buffer
// keeps key frames small, so that they are not lost in one burst.
const NVENC: &[&str] = &[
    "-c:v", "h264_nvenc", "-preset", "p3", "-tune", "ull", "-profile:v", "high", "-bf", "0", "-rc", "vbr", "-cq", "30",
    "-b:v", "2500k", "-maxrate", "4M", "-bufsize", "2M",
];

const RECIPES: &[Recipe] = &[
    Recipe { name: "desktop duplication + NVIDIA", input: DDA, encode: NVENC },
    Recipe { name: "desktop duplication + AMD", input: DDA, encode: &["-c:v", "h264_amf", "-usage", "ultralowlatency", "-bf", "0", "-b:v", "2500k"] },
    Recipe { name: "desktop duplication + software", input: DDA, encode: &["-vf", "hwdownload,format=bgra,format=yuv420p", "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-b:v", "2500k", "-maxrate", "4M", "-bufsize", "2M"] },
    Recipe { name: "GDI + NVIDIA", input: GDI, encode: &["-pix_fmt", "yuv420p", "-c:v", "h264_nvenc", "-preset", "p3", "-tune", "ull", "-profile:v", "high", "-bf", "0", "-rc", "vbr", "-cq", "30", "-b:v", "2500k", "-maxrate", "4M", "-bufsize", "2M"] },
    Recipe { name: "GDI + software", input: GDI, encode: &["-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-b:v", "2500k", "-maxrate", "4M", "-bufsize", "2M"] },
];

/// A moving test picture instead of the screen, for testing without a display: KARST_TEST=1.
const TEST: Recipe = Recipe {
    name: "test picture",
    input: &["-re", "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=30"],
    encode: &["-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-b:v", "4M"],
};

pub struct Stream {
    /// None while the screen cannot be captured, as during a Windows permission prompt.
    child: Option<Child>,
    retry: tokio::time::Instant,
    lost: Arc<AtomicU32>,
    lost_seen: u32,
    forward: JoinHandle<()>,
    socket: Arc<UdpSocket>,
    seen: Arc<AtomicBool>,
    low: bool,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.forward.abort();
        if let Some(c) = self.child.as_mut() { let _ = c.start_kill(); }
    }
}

fn spawn(recipe: &Recipe, port: u16, low: bool) -> Result<Child> {
    // An installed Karst has its own ffmpeg next to it.
    let own = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("ffmpeg.exe"))).filter(|f| f.exists());
    let ffmpeg = match (std::env::var("KARST_FFMPEG"), own) {
        (Ok(f), _) => f,
        (_, Some(f)) => f.to_string_lossy().into_owned(),
        _ => "ffmpeg".into(),
    };
    // A program captures the desktop it was started on. When the sign-in screen has to be
    // followed, ffmpeg is therefore started on whichever desktop is showing right now.
    let mut cmd = if crate::input::following() {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("on-desktop").arg(ffmpeg);
        cmd
    } else {
        Command::new(ffmpeg)
    };
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    // For pictures of the app: KARST_TEST_PICTURE names a still picture to show in place of the test picture.
    match std::env::var("KARST_TEST_PICTURE") {
        Ok(picture) if recipe.name == TEST.name => cmd.args(["-re", "-loop", "1", "-framerate", "30", "-i", &picture, "-vf", "scale=1920:1080"]),
        _ => cmd.args(recipe.input),
    };
    // ffmpeg cannot follow the connection's speed. Beside the built-in capture's pacing it is
    // therefore held to a rate that any connection takes.
    for arg in recipe.encode {
        cmd.arg(match (low, *arg) {
            (true, "2500k") | (true, "2M") => "500k",
            (true, "4M") => "700k",
            (_, other) => other,
        });
    }
    cmd.args(["-g", GOP, "-f", "rtp", "-payload_type", &PAYLOAD_TYPE.to_string(), "-pkt_size", "1200"]);
    cmd.arg(format!("rtp://127.0.0.1:{port}"));
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // no console window
    Ok(cmd.spawn()?)
}

impl Stream {
    pub async fn start(track: Arc<TrackLocalStaticRTP>, ssrc: u32, low: bool) -> Result<Stream> {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
        // A key frame arrives as one burst of packets; the usual buffer is too small for it.
        let _ = socket2::SockRef::from(&*socket).set_recv_buffer_size(8 << 20);
        let seen = Arc::new(AtomicBool::new(false));
        let lost = Arc::new(AtomicU32::new(0));
        let forward = {
            let (socket, seen, lost) = (socket.clone(), seen.clone(), lost.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 2000];
                let mut next: Option<u16> = None;
                // Each start of ffmpeg begins a stream of its own, with its own numbering and
                // clock. The phone must see one unbroken stream, or it throws the new packets
                // away as too old and the picture freezes. So both are continued here.
                let mut source: Option<u32> = None;
                let mut out_seq: u16 = rand::random();
                let mut out_time: u32 = rand::random();
                let mut shift: u32 = 0;
                let mut last = std::time::Instant::now();
                while let Ok((n, _)) = socket.recv_from(&mut buf).await {
                    let mut bytes = BytesMut::from(&buf[..n]);
                    if let Ok(mut packet) = rtc::rtp::packet::Packet::unmarshal(&mut bytes) {
                        let seq = packet.header.sequence_number;
                        if source != Some(packet.header.ssrc) {
                            source = Some(packet.header.ssrc);
                            next = None;
                            let pause = (last.elapsed().as_millis() as u32).clamp(33, 60_000) * 90;
                            shift = out_time.wrapping_add(pause).wrapping_sub(packet.header.timestamp);
                        }
                        last = std::time::Instant::now();
                        if let Some(want) = next {
                            let gap = seq.wrapping_sub(want);
                            if gap > 0 && gap < 1000 { lost.fetch_add(gap as u32, Ordering::Relaxed); }
                        }
                        next = Some(seq.wrapping_add(1));
                        out_seq = out_seq.wrapping_add(1);
                        out_time = packet.header.timestamp.wrapping_add(shift);
                        packet.header.sequence_number = out_seq;
                        packet.header.timestamp = out_time;
                        packet.header.ssrc = ssrc;
                        seen.store(true, Ordering::Relaxed);
                        let _ = track.write_rtp(packet).await;
                    }
                }
            })
        };
        let child = match Self::launch(&socket, &seen, low).await {
            Ok(child) => Some(child),
            Err(e) => {
                let _ = e;
                None
            }
        };
        Ok(Stream { child, retry: tokio::time::Instant::now() + RETRY, lost, lost_seen: 0, forward, socket, seen, low })
    }

    async fn launch(socket: &UdpSocket, seen: &AtomicBool, low: bool) -> Result<Child> {
        let port = socket.local_addr()?.port();
        let test = std::env::var("KARST_TEST").is_ok();
        for recipe in RECIPES {
            let recipe = if test { &TEST } else { recipe };
            seen.store(false, Ordering::Relaxed);
            let Ok(mut child) = spawn(recipe, port, low) else { bail!("ffmpeg was not found") };
            for i in 0..40 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                // Windows only hands out a picture when something on the screen changes. On a
                // computer that nobody is using nothing does, so the pointer is moved a hair.
                if i % 5 == 3 && !test { crate::input::nudge(); }
                if seen.load(Ordering::Relaxed) {
                    QUIET.store(false, Ordering::Relaxed);
                    log!("video: {}", recipe.name);
                    return Ok(child);
                }
                if child.try_wait()?.is_some() {
                    break;
                }
            }
            // Why it did not work goes into the log; the next recipe may still do.
            let _ = child.start_kill();
            if let Some(mut err) = child.stderr.take() {
                use tokio::io::AsyncReadExt;
                let mut text = String::new();
                let _ = tokio::time::timeout(Duration::from_secs(1), err.read_to_string(&mut text)).await;
                let line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no picture within four seconds");
                if !QUIET.load(Ordering::Relaxed) { log!("video: {} did not start: {}", recipe.name, line.trim()); }
            }
            if test { break }
        }
        // Said once; while it lasts (a locked computer, a permission prompt) the log stays quiet.
        if !QUIET.swap(true, Ordering::Relaxed) { log!("video: the screen cannot be captured right now, trying again every two seconds"); }
        bail!("the screen cannot be captured")
    }

    /// Stops the capture; the next check starts it again with whatever works now.
    pub fn restart(&mut self) {
        if let Some(c) = self.child.as_mut() { let _ = c.start_kill(); }
        self.retry = tokio::time::Instant::now();
    }

    /// Starts the capture again if it stopped, for example after a change of resolution.
    /// While the screen cannot be captured at all, it keeps trying.
    pub async fn check(&mut self) {
        let lost = self.lost.load(Ordering::Relaxed);
        if lost != self.lost_seen {
            log!("video: {} packet(s) from the encoder were lost on this computer", lost - self.lost_seen);
            self.lost_seen = lost;
        }
        if let Some(c) = self.child.as_mut() {
            if matches!(c.try_wait(), Ok(None)) { return }
            log!("video: capture stopped, starting it again");
            self.child = None;
            self.retry = tokio::time::Instant::now();
        }
        if tokio::time::Instant::now() < self.retry { return }
        match Self::launch(&self.socket, &self.seen, self.low).await {
            Ok(child) => self.child = Some(child),
            Err(_) => self.retry = tokio::time::Instant::now() + RETRY,
        }
    }
}
