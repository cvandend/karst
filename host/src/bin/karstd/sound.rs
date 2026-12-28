//! Sound: what the computer plays goes to the phone, as a track of its own next to the
//! picture. Opus, 48 kHz stereo, a packet every 20 ms. Nothing is sent while nothing plays.

use bytes::Bytes;
use rtc::rtp::header::Header;
use rtc::rtp::packet::Packet;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tokio::sync::mpsc;
use unsafe_libopus::{opus_encode, opus_encoder_create, opus_encoder_ctl, opus_encoder_destroy, OpusEncoder, OPUS_APPLICATION_AUDIO, OPUS_SET_BITRATE_REQUEST};
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::TrackLocal;

pub const PAYLOAD_TYPE: u8 = 111;
pub const RATE: u32 = 48_000;
pub const FMTP: &str = "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1";
/// Whether this computer's sound can be read at all.
pub fn available() -> bool {
    os::available()
}
/// Samples of one channel in a packet: 20 ms.
const FRAME: usize = 960;
const BITS_PER_SECOND: i32 = 64_000;
/// This many silent packets in a row, half a second, and sending stops until there is sound.
const QUIET: u32 = 25;

/// The sound packets sent lately: their number and size. The phone reports on every packet
/// without saying which track it was of, and the picture's measurements must leave these out.
static SENT: Mutex<VecDeque<(u16, usize)>> = Mutex::new(VecDeque::new());
/// Both go on across a switch off and on, so the phone hears one unbroken track.
static SEQUENCE: AtomicU16 = AtomicU16::new(0);
static AT: AtomicU64 = AtomicU64::new(0);

/// Whether a packet report is about a sound packet. A report gives the size on the wire,
/// which is some bytes more than what was handed over.
pub fn mine(sequence: u16, size: usize) -> bool {
    SENT.lock().unwrap().iter().any(|s| s.0 == sequence && size >= s.1 && size <= s.1 + 24)
}

/// Sound being sent. It stops when this is dropped.
pub struct Sound {
    stop: Arc<AtomicBool>,
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn start(track: Arc<TrackLocalStaticRTP>, ssrc: u32) -> Sound {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = mpsc::unbounded_channel::<Part>();
    let stopping = stop.clone();
    std::thread::spawn(move || {
        if let Some(feed) = Feed::new(tx) {
            os::capture(feed, stopping);
        }
    });
    tokio::spawn(async move {
        let trace = std::env::var("KARST_TRACE").is_ok();
        let (mut packets, mut bytes) = (0u32, 0usize);
        while let Some(part) = rx.recv().await {
            if packets == 0 {
                karst::log!("sound: sending");
            }
            let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            (packets, bytes) = (packets + 1, bytes + part.data.len());
            if trace && packets % 250 == 0 {
                karst::log!("sound: {packets} packets, {} kbit/s", bytes * 8 / 5000);
                bytes = 0;
            }
            {
                let mut sent = SENT.lock().unwrap();
                if sent.len() >= 150 {
                    sent.pop_front();
                }
                sent.push_back((sequence, part.data.len() + 12));
            }
            let header = Header {
                version: 2,
                // Marks the first packet after a silence.
                marker: part.first,
                payload_type: PAYLOAD_TYPE,
                sequence_number: sequence,
                timestamp: part.time,
                ssrc,
                ..Default::default()
            };
            let _ = track.write_rtp(Packet { header, payload: Bytes::from(part.data) }).await;
        }
    });
    Sound { stop }
}

struct Part {
    data: Vec<u8>,
    time: u32,
    first: bool,
}

struct Encoder(*mut OpusEncoder);

impl Encoder {
    fn new() -> Option<Encoder> {
        unsafe {
            let mut error = 0;
            let encoder = opus_encoder_create(RATE as i32, 2, OPUS_APPLICATION_AUDIO, &mut error);
            if encoder.is_null() || error != 0 {
                karst::log!("sound: the encoder could not be made ({error})");
                return None;
            }
            opus_encoder_ctl!(encoder, OPUS_SET_BITRATE_REQUEST, BITS_PER_SECOND);
            Some(Encoder(encoder))
        }
    }

    fn encode(&mut self, samples: &[i16]) -> Option<Vec<u8>> {
        let mut data = vec![0u8; 1000];
        let size = unsafe { opus_encode(self.0, samples.as_ptr(), FRAME as i32, data.as_mut_ptr(), data.len() as i32) };
        if size <= 0 {
            return None;
        }
        data.truncate(size as usize);
        Some(data)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { opus_encoder_destroy(self.0) }
    }
}

/// Takes the samples as the computer gives them, left and right in turn, and sends them on
/// in packets.
pub struct Feed {
    tx: mpsc::UnboundedSender<Part>,
    encoder: Encoder,
    waiting: Vec<i16>,
    quiet: u32,
    going: bool,
}

impl Feed {
    fn new(tx: mpsc::UnboundedSender<Part>) -> Option<Feed> {
        Some(Feed { tx, encoder: Encoder::new()?, waiting: Vec::new(), quiet: QUIET, going: false })
    }

    /// False when nobody is listening any more.
    pub fn push(&mut self, samples: &[i16]) -> bool {
        self.waiting.extend_from_slice(samples);
        while self.waiting.len() >= FRAME * 2 {
            let frame: Vec<i16> = self.waiting.drain(..FRAME * 2).collect();
            self.quiet = if frame.iter().all(|s| *s == 0) { self.quiet.saturating_add(1) } else { 0 };
            if self.quiet >= QUIET {
                self.going = false;
                continue;
            }
            // The track's clock is the real one: after a silence it has moved on by as much.
            static BEGAN: OnceLock<Instant> = OnceLock::new();
            let real = (BEGAN.get_or_init(Instant::now).elapsed().as_secs_f64() * RATE as f64) as u64;
            let next = AT.load(Ordering::Relaxed) + FRAME as u64;
            let at = if self.going { next } else { next.max(real) };
            AT.store(at, Ordering::Relaxed);
            let Some(data) = self.encoder.encode(&frame) else { continue };
            if self.tx.send(Part { data, time: at as u32, first: !self.going }).is_err() {
                return false;
            }
            self.going = true;
        }
        true
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod os {
    pub fn available() -> bool {
        false
    }

    pub fn capture(_feed: super::Feed, _stop: std::sync::Arc<std::sync::atomic::AtomicBool>) {}
}

/// macOS hands over what the Mac plays through the same door as the picture of the screen
/// (native.m), already as 48 kHz stereo.
#[cfg(target_os = "macos")]
mod os {
    use super::Feed;
    use std::ffi::{c_char, c_int, c_void, CStr};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    extern "C" {
        fn karst_sound_available() -> c_int;
        fn karst_sound_start(ctx: *mut c_void, heard: extern "C" fn(*mut c_void, *const i16, c_int), stop: extern "C" fn(*mut c_void, *const c_char)) -> *mut c_void;
        fn karst_sound_stop(handle: *mut c_void);
    }

    struct Ctx {
        feed: Mutex<Feed>,
        stop: Arc<AtomicBool>,
        ended: AtomicBool,
        why: Mutex<String>,
    }

    pub fn available() -> bool {
        unsafe { karst_sound_available() != 0 }
    }

    extern "C" fn heard(ctx: *mut c_void, samples: *const i16, count: c_int) {
        let ctx = unsafe { &*(ctx as *const Ctx) };
        let samples = unsafe { std::slice::from_raw_parts(samples, count.max(0) as usize) };
        if !ctx.feed.lock().unwrap().push(samples) {
            ctx.stop.store(true, Ordering::Relaxed);
        }
    }

    extern "C" fn ended(ctx: *mut c_void, why: *const c_char) {
        let ctx = unsafe { &*(ctx as *const Ctx) };
        *ctx.why.lock().unwrap() = if why.is_null() { String::new() } else { unsafe { CStr::from_ptr(why) }.to_string_lossy().into_owned() };
        ctx.ended.store(true, Ordering::Relaxed);
    }

    pub fn capture(feed: Feed, stop: Arc<AtomicBool>) {
        let ctx = Box::into_raw(Box::new(Ctx { feed: Mutex::new(feed), stop: stop.clone(), ended: AtomicBool::new(false), why: Mutex::new(String::new()) }));
        let state = unsafe { &*ctx };
        let mut said = String::new();
        while !stop.load(Ordering::Relaxed) {
            state.ended.store(false, Ordering::Relaxed);
            let handle = unsafe { karst_sound_start(ctx as *mut c_void, heard, ended) };
            if handle.is_null() {
                break;
            }
            while !stop.load(Ordering::Relaxed) && !state.ended.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
            }
            unsafe { karst_sound_stop(handle) };
            if stop.load(Ordering::Relaxed) {
                break;
            }
            // The capture ended by itself: say why once, and try again with what there is now.
            let why = state.why.lock().unwrap().clone();
            if why != said {
                karst::log!("sound: this computer's sound cannot be read ({})", why.trim());
                said = why;
            }
            for _ in 0..20 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        unsafe { drop(Box::from_raw(ctx)) };
    }
}

/// Windows hands over what goes to the speakers ("loopback"), already as 48 kHz stereo.
#[cfg(windows)]
mod os {
    use super::Feed;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

    /// AUDCLNT_BUFFERFLAGS_SILENT: the buffer holds nothing worth reading.
    const SILENT: u32 = 2;

    pub fn available() -> bool {
        true
    }

    pub fn capture(mut feed: Feed, stop: Arc<AtomicBool>) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut said = String::new();
            while !stop.load(Ordering::Relaxed) {
                // It comes back when the speakers were changed, and with an error when there
                // are none or they went away. Either way: try again with what there is now.
                if let Err(e) = read(&mut feed, &stop) {
                    let why = e.message().to_string();
                    if why != said {
                        karst::log!("sound: this computer's sound cannot be read ({})", why.trim());
                        said = why;
                    }
                    for _ in 0..20 {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            CoUninitialize();
        }
    }

    unsafe fn name(device: &IMMDevice) -> String {
        let Ok(id) = device.GetId() else { return String::new() };
        let name = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as *const _));
        name
    }

    unsafe fn read(feed: &mut Feed, stop: &AtomicBool) -> windows::core::Result<()> {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let speakers = all.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let which = name(&speakers);
        let client: IAudioClient = speakers.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX { wFormatTag: 1, nChannels: 2, nSamplesPerSec: super::RATE, nAvgBytesPerSec: super::RATE * 4, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // Room for a fifth of a second, in units of 100 ns.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let reader: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let mut checked = Instant::now();
        let result = (|| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
                while reader.GetNextPacketSize()? > 0 {
                    let mut data = std::ptr::null_mut();
                    let (mut frames, mut flags) = (0u32, 0u32);
                    reader.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let count = frames as usize * 2;
                    let heard = if flags & SILENT != 0 || data.is_null() {
                        feed.push(&vec![0i16; count])
                    } else {
                        feed.push(std::slice::from_raw_parts(data as *const i16, count))
                    };
                    reader.ReleaseBuffer(frames)?;
                    if !heard {
                        stop.store(true, Ordering::Relaxed);
                        return Ok(());
                    }
                }
                // Other speakers chosen, or headphones plugged in: the old ones go quiet
                // without a word.
                if checked.elapsed() > Duration::from_secs(2) {
                    checked = Instant::now();
                    if name(&all.GetDefaultAudioEndpoint(eRender, eConsole)?) != which {
                        return Ok(());
                    }
                }
            }
            Ok(())
        })();
        let _ = client.Stop();
        result
    }
}
