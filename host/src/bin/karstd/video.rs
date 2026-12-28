//! The picture of the screen, as the session sees it.
//!
//! Normally the built-in capture makes it (see capture.rs) and this module steers it: how many
//! bits, how large a picture. It begins small and coarse, so that the first picture is there at
//! once on any connection, and grows as the connection shows what it carries. Where the
//! built-in capture cannot work, ffmpeg takes over at a fixed quality.

use crate::{capture, ffmpeg, PAYLOAD_TYPE};
use anyhow::Result;
use bytes::Bytes;
use karst::log;
use rtc::rtp::codec::h264::H264Payloader;
use rtc::rtp::header::Header;
use rtc::rtp::packet::Packet;
use rtc::rtp::packetizer::Payloader;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::TrackLocal;

/// What the phone's user chose in the session settings.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Quality {
    /// Follows the connection: size and sharpness go up and down with it.
    Auto,
    /// Always the screen's own size; a slow connection costs smoothness instead.
    Sharp,
    /// A smaller picture and fewer bits, for the quickest response.
    Fast,
}

impl Quality {
    pub fn from(name: &str) -> Quality {
        match name {
            "sharp" => Quality::Sharp,
            "fast" => Quality::Fast,
            _ => Quality::Auto,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Quality::Auto => "auto",
            Quality::Sharp => "sharp",
            Quality::Fast => "fast",
        }
    }

    /// The most bits per second worth spending on a screen picture.
    fn most(self) -> f64 {
        match self {
            Quality::Auto => 6_000_000.0,
            Quality::Sharp => 10_000_000.0,
            Quality::Fast => 1_500_000.0,
        }
    }
}

/// Where the estimate of the connection starts, and its limits, in bits per second.
pub const START: f64 = 700_000.0;
pub const LEAST: f64 = 150_000.0;
pub const MOST: f64 = 12_000_000.0;

/// What each device's connection carried the last time, so that the next session need not
/// begin at the bottom again: (the device now connected, what every device's connection carried).
static CARRIED: Mutex<(String, Option<std::collections::HashMap<String, f64>>)> = Mutex::new((String::new(), None));

fn carried_file() -> std::path::PathBuf {
    karst::data_dir().join("carried.json")
}

/// Where the estimate starts for this device: well below what its connection carried last
/// time, because it may be on a slower network today. Too high costs a second or two of
/// stutter until the estimate has come down; too low costs a blurred picture for much longer.
pub fn begin(device: &str) -> f64 {
    let mut all = CARRIED.lock().unwrap();
    all.0 = device.to_string();
    let known = all.1.get_or_insert_with(|| std::fs::read(carried_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default());
    known.get(device).map(|last| (last * 0.6).clamp(START, 4_000_000.0)).unwrap_or(START)
}

/// Notes what the connection of the device now connected carries.
pub fn carried(bits: f64) {
    let mut all = CARRIED.lock().unwrap();
    let device = all.0.clone();
    if let (false, Some(known)) = (device.is_empty(), all.1.as_mut()) {
        known.insert(device, bits);
    }
}

/// Keeps the notes for after a restart.
pub fn keep_carried() {
    let all = CARRIED.lock().unwrap();
    if let Some(known) = all.1.as_ref() {
        let _ = std::fs::write(carried_file(), serde_json::to_vec(known).unwrap_or_default());
        karst::keep_owner(&carried_file());
    }
}

/// The largest picture sent since this was last asked: twice its bytes, plus one for a key
/// frame, so that both fit in one number.
static LARGEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// In bytes, and whether it was a key frame.
pub fn largest() -> (usize, bool) {
    let both = LARGEST.swap(0, Ordering::Relaxed);
    (both / 2, both % 2 == 1)
}

/// Whether the built-in capture works on this computer: 0 not known yet, 1 yes, 2 no.
static BUILT_IN: AtomicU8 = AtomicU8::new(0);

/// Whether the next session should count on the built-in capture, and so on its pacing.
pub fn built_in() -> bool {
    BUILT_IN.load(Ordering::Relaxed) != 2 && std::env::var("KARST_TEST").is_err() && std::env::var("KARST_VIDEO").as_deref() != Ok("ffmpeg")
}

/// What is being sent right now, for the phone's session information.
#[derive(Default, Clone, PartialEq)]
pub struct Info {
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub kbps: u32,
    pub fps: u32,
}

#[derive(Default)]
struct Shared {
    bytes: AtomicU64,
    frames: AtomicU32,
    width: AtomicU32,
    height: AtomicU32,
    encoder: Mutex<String>,
    /// Why the capture ended, once it has.
    stopped: Mutex<Option<String>>,
    /// The numbering of the stream goes on when the capture is started again.
    sequence: AtomicU16,
    time: AtomicU32,
    key_frames: AtomicU32,
}

struct Own {
    control: Arc<capture::Control>,
    forward: JoinHandle<()>,
}

impl Drop for Own {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Relaxed);
        self.forward.abort();
    }
}

pub struct Stream {
    track: Arc<TrackLocalStaticRTP>,
    ssrc: u32,
    paced: bool,
    own: Option<Own>,
    old: Option<ffmpeg::Stream>,
    shared: Arc<Shared>,
    restarts: u32,
    /// When a capture that stopped for good is tried once more.
    again: Option<Instant>,
    again_said: String,
    // Steering.
    budget: u32,
    level: usize,
    settled: bool,
    other_since: Option<Instant>,
    up_patience: Duration,
    last_up: Option<Instant>,
    begun: Instant,
    last_key: Instant,
    // For the numbers shown on the phone.
    seen: (Instant, u64, u32),
}

/// The picture sizes to choose from, as a share of the screen's height, smallest first.
const LEVELS: [(u32, u32); 3] = [(1, 2), (2, 3), (1, 1)];
/// Bits per second that a picture needs for each of its pixels before a smaller one serves
/// better. A screen is mostly text and mostly still: a smaller picture blurs the text for
/// good, while a full one on too few bits is only coarse for a moment after a change and
/// then sharpens. So the full size is kept down to quite a slow connection.
const BITS_PER_PIXEL: f64 = 0.25;

impl Stream {
    /// `paced` says that this session's packets are held to the estimated speed of the connection.
    pub async fn start(track: Arc<TrackLocalStaticRTP>, ssrc: u32, paced: bool) -> Result<Stream> {
        let shared = Arc::new(Shared::default());
        shared.sequence.store(rand::random(), Ordering::Relaxed);
        shared.time.store(rand::random(), Ordering::Relaxed);
        let mut stream = Stream {
            track,
            ssrc,
            paced,
            own: None,
            old: None,
            shared,
            restarts: 0,
            again: None,
            again_said: String::new(),
            budget: (START * 0.85) as u32,
            level: 0,
            settled: false,
            other_since: None,
            up_patience: Duration::from_secs(4),
            last_up: None,
            begun: Instant::now(),
            last_key: Instant::now(),
            seen: (Instant::now(), 0, 0),
        };
        if built_in() {
            // The first size is chosen straight from where the estimate starts.
            let budget = stream.budget as f64;
            stream.level = (0..LEVELS.len()).rev().find(|&l| budget >= stream.need(l)).unwrap_or(0);
            stream.settled = true;
            stream.start_own();
        } else {
            stream.old = Some(ffmpeg::Stream::start(stream.track.clone(), ssrc, paced).await?);
        }
        Ok(stream)
    }

    fn start_own(&mut self) {
        let control = capture::Control::new(self.budget);
        control.max_height.store(self.height_for(self.level), Ordering::Relaxed);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        capture::start(control.clone(), tx);
        let (track, ssrc, shared) = (self.track.clone(), self.ssrc, self.shared.clone());
        let forward = tokio::spawn(async move {
            let mut payloader = H264Payloader::default();
            // The capture's clock starts at nought; the stream's goes on from where it was.
            let base = shared.time.load(Ordering::Relaxed).wrapping_add(3000);
            while let Some(event) = rx.recv().await {
                match event {
                    capture::Event::Started { encoder, width, height } => {
                        let was = (shared.width.swap(width, Ordering::Relaxed), shared.height.swap(height, Ordering::Relaxed));
                        let mut name = shared.encoder.lock().unwrap();
                        if *name != encoder || was != (width, height) {
                            log!("video: {encoder}, {width} x {height}");
                        }
                        *name = encoder;
                    }
                    capture::Event::Frame { data, key, time, made, took } => {
                        crate::delay::made(took);
                        let data_bits = data.len() as u64 * 8;
                        BUILT_IN.store(1, Ordering::Relaxed);
                        shared.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                        LARGEST.fetch_max(data.len() * 2 + key as usize, Ordering::Relaxed);
                        shared.frames.fetch_add(1, Ordering::Relaxed);
                        if key {
                            shared.key_frames.fetch_add(1, Ordering::Relaxed);
                        }
                        let time = base.wrapping_add(time);
                        shared.time.store(time, Ordering::Relaxed);
                        let Ok(parts) = payloader.payload(1200, &Bytes::from(data)) else { continue };
                        let count = parts.len();
                        let whole = data_bits;
                        for (i, payload) in parts.into_iter().enumerate() {
                            let sequence = shared.sequence.fetch_add(1, Ordering::Relaxed);
                            crate::delay::queued(sequence, made, i + 1 == count, (payload.len() as u64 + 12) * 8);
                            let header = Header {
                                version: 2,
                                marker: i + 1 == count,
                                payload_type: PAYLOAD_TYPE,
                                sequence_number: sequence,
                                timestamp: time,
                                ssrc,
                                ..Default::default()
                            };
                            let _ = track.write_rtp(Packet { header, payload }).await;
                        }
                        crate::delay::handed(whole);
                    }
                    capture::Event::Stopped(why) => {
                        *shared.stopped.lock().unwrap() = Some(why);
                        break;
                    }
                }
            }
        });
        self.own = Some(Own { control, forward });
    }

    /// The most lines the picture may have at a level; 0 is the screen's own size.
    fn height_for(&self, level: usize) -> u32 {
        let (n, d) = LEVELS[level];
        if n == d {
            return 0;
        }
        let screen = crate::input::screen_size().1.max(480) as u32;
        (screen * n / d).max(480).min(screen)
    }

    /// Bits per second that a level needs.
    fn need(&self, level: usize) -> f64 {
        let (w, h) = crate::input::screen_size();
        let (n, d) = LEVELS[level];
        let share = n as f64 / d as f64;
        (w.max(640) as f64 * share) * (h.max(480) as f64 * share) * BITS_PER_PIXEL
    }

    /// Fits the picture to what the connection is estimated to carry and to the chosen quality.
    pub fn steer(&mut self, estimate: f64, quality: Quality) {
        let Some(own) = self.own.as_ref() else { return };
        // Some room is left for the packets' own overhead and for sending lost ones again.
        let budget = (estimate * 0.85).clamp(LEAST, quality.most());
        self.budget = budget as u32;
        own.control.bitrate.store(self.budget, Ordering::Relaxed);
        own.control.fps.store(if budget < 300_000.0 { 15 } else { 30 }, Ordering::Relaxed);

        let top = match quality {
            Quality::Fast => 1,
            _ => LEVELS.len() - 1,
        };
        let mut want = self.level.min(top);
        if quality == Quality::Sharp {
            want = top;
        } else if !self.settled {
            // After a new start the choice is made straight from the estimate.
            want = (0..=top).rev().find(|&l| budget >= self.need(l)).unwrap_or(0);
        } else if self.level < top && budget > self.need(self.level + 1) * 1.2 {
            want = self.level + 1;
        } else if self.level > 0 && budget < self.need(self.level) * 0.75 {
            want = self.level - 1;
        }
        if want == self.level {
            // Said again each time: the screen itself may have got another resolution.
            own.control.max_height.store(self.height_for(self.level), Ordering::Relaxed);
            self.other_since = None;
            self.settled = true;
            return;
        }
        // Each change of size costs a key frame, so it has to be wanted for a while first:
        // longer to grow than to shrink.
        let patience = if !self.settled || quality == Quality::Sharp || self.level > top {
            Duration::ZERO
        } else if want > self.level {
            self.up_patience
        } else {
            Duration::from_millis(2500)
        };
        let since = *self.other_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= patience {
            if self.settled && want > self.level {
                self.last_up = Some(Instant::now());
            } else if self.settled && want < self.level {
                // Growing that had to be taken back soon after was too eager: wait longer next
                // time. A size that held is a reason to be quicker again.
                let soon = self.last_up.is_some_and(|at| at.elapsed() < Duration::from_secs(20));
                self.up_patience = if soon { (self.up_patience * 2).min(Duration::from_secs(60)) } else { Duration::from_secs(4) };
            }
            self.level = want;
            self.settled = true;
            self.other_since = None;
            own.control.max_height.store(self.height_for(want), Ordering::Relaxed);
        }
    }

    /// The phone has lost too much of the picture to go on: the next one is made a key frame.
    pub fn key(&mut self) {
        if self.last_key.elapsed() < Duration::from_millis(700) {
            return;
        }
        self.last_key = Instant::now();
        if let Some(own) = self.own.as_ref() {
            own.control.key.store(true, Ordering::Relaxed);
        }
    }

    /// How many key frames have been sent so far.
    pub fn key_frames(&self) -> u32 {
        self.shared.key_frames.load(Ordering::Relaxed)
    }

    /// What was sent since this was last asked.
    pub fn info(&mut self) -> Info {
        let (at, bytes, frames) = self.seen;
        let now = (Instant::now(), self.shared.bytes.load(Ordering::Relaxed), self.shared.frames.load(Ordering::Relaxed));
        self.seen = now;
        let seconds = (now.0 - at).as_secs_f64().max(0.1);
        Info {
            encoder: if self.own.is_some() { self.shared.encoder.lock().unwrap().clone() } else { "ffmpeg".into() },
            width: self.shared.width.load(Ordering::Relaxed),
            height: self.shared.height.load(Ordering::Relaxed),
            kbps: ((now.1 - bytes) as f64 * 8.0 / 1000.0 / seconds) as u32,
            fps: ((now.2 - frames) as f64 / seconds).round() as u32,
        }
    }

    /// Starts the capture again where it has to be: the built-in one finds its own way to a new
    /// desktop or screen, ffmpeg has to be started on it.
    pub fn restart(&mut self) {
        if let Some(old) = self.old.as_mut() {
            old.restart();
        }
    }

    /// Keeps the capture going; called a few times a second.
    pub async fn check(&mut self) {
        if let Some(old) = self.old.as_mut() {
            old.check().await;
            return;
        }
        if let Some(at) = self.again {
            if Instant::now() >= at {
                self.again = None;
                self.settled = false;
                self.start_own();
            }
            return;
        }
        let mut ended = self.shared.stopped.lock().unwrap().take();
        // A capture that neither gives a picture nor gives up must not leave the phone in the dark.
        if ended.is_none() && self.own.is_some() && self.shared.frames.load(Ordering::Relaxed) == 0 && self.begun.elapsed() > Duration::from_secs(8) {
            ended = Some("no picture came".into());
        }
        let Some(why) = ended else { return };
        self.own = None;
        let worked = self.shared.frames.load(Ordering::Relaxed) > 0;
        if worked && self.restarts < 3 {
            // It worked before, so whatever stopped it may well be over.
            self.restarts += 1;
            log!("video: the capture stopped ({why}), starting it again");
            self.settled = false;
            self.start_own();
            return;
        }
        if cfg!(target_os = "macos") {
            // A Mac has no second way to its screen: the person there has to allow the first.
            if worked {
                // Its screen comes and goes while a monitor wakes up or looks at another
                // computer: the capture is tried again until the screen is back.
                if self.again_said != why {
                    log!("video: no picture ({why}), trying again every two seconds");
                    self.again_said = why;
                }
                self.again = Some(Instant::now() + Duration::from_secs(2));
            } else {
                log!("video: no picture ({why})");
            }
            return;
        }
        if !worked {
            BUILT_IN.store(2, Ordering::Relaxed);
        }
        log!("video: the built-in capture cannot be used ({why}), using ffmpeg");
        match ffmpeg::Stream::start(self.track.clone(), self.ssrc, self.paced).await {
            Ok(old) => self.old = Some(old),
            Err(e) => log!("video: ffmpeg did not start either: {e}"),
        }
    }
}

/// Set by the part that hears the phone ask for a key frame, read by the session.
pub type KeyWanted = Arc<AtomicBool>;
