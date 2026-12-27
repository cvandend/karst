//! The screen of a Mac as a compressed stream: ScreenCaptureKit reads it and the Mac's own
//! encoder compresses it (see native.m). This is the same door as the Windows capture.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

/// What the rest of karstd asks of the capture while it runs.
pub struct Control {
    /// Bits per second the encoder should produce.
    pub bitrate: AtomicU32,
    /// The picture is made no higher than this many lines; 0 is the screen's own size.
    pub max_height: AtomicU32,
    /// Pictures per second while the screen is changing.
    pub fps: AtomicU32,
    /// Set to ask for a key frame: a picture that needs none before it.
    pub key: AtomicBool,
    pub stop: AtomicBool,
}

impl Control {
    pub fn new(bitrate: u32) -> Arc<Control> {
        Arc::new(Control {
            bitrate: AtomicU32::new(bitrate),
            max_height: AtomicU32::new(0),
            fps: AtomicU32::new(30),
            key: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        })
    }
}

pub enum Event {
    /// The encoder is running: its name, and the size of the picture it makes.
    Started { encoder: String, width: u32, height: u32 },
    /// One compressed picture. `time` counts in 1/90000 s from the start of the capture.
    /// `made` is when it came out of the encoder, `took` the milliseconds from the screen to there.
    Frame { data: Vec<u8>, key: bool, time: u32, made: std::time::Instant, took: u32 },
    /// The capture has ended; the text says why if it was not asked to.
    Stopped(String),
}

extern "C" {
    fn karst_capture_start(
        ctx: *mut c_void,
        frame: extern "C" fn(*mut c_void, *const u8, usize, c_int, u32, c_int, c_int, c_int),
        stop: extern "C" fn(*mut c_void, *const c_char),
        max_height: c_int,
        bitrate: c_int,
        fps: c_int,
    ) -> *mut c_void;
    fn karst_capture_update(handle: *mut c_void, max_height: c_int, bitrate: c_int, fps: c_int, key: c_int);
    fn karst_capture_stop(handle: *mut c_void);
}

struct Ctx {
    out: UnboundedSender<Event>,
    size: (AtomicU32, AtomicU32),
    ended: AtomicBool,
}

extern "C" fn on_frame(ctx: *mut c_void, data: *const u8, len: usize, key: c_int, time: u32, width: c_int, height: c_int, took: c_int) {
    let ctx = unsafe { &*(ctx as *const Ctx) };
    let (w, h) = (width as u32, height as u32);
    if ctx.size.0.swap(w, Ordering::Relaxed) != w || ctx.size.1.swap(h, Ordering::Relaxed) != h {
        let _ = ctx.out.send(Event::Started { encoder: "VideoToolbox H.264".into(), width: w, height: h });
    }
    let data = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    crate::delay::produced(len as u64 * 8);
    let _ = ctx.out.send(Event::Frame { data, key: key != 0, time, made: std::time::Instant::now(), took: took.max(0) as u32 });
}

/// For native.m: the bits that are on their way to the phone.
#[no_mangle]
extern "C" fn karst_in_flight() -> f64 {
    crate::delay::in_flight()
}

extern "C" fn on_stop(ctx: *mut c_void, why: *const c_char) {
    let ctx = unsafe { &*(ctx as *const Ctx) };
    let why = if why.is_null() { String::new() } else { unsafe { CStr::from_ptr(why) }.to_string_lossy().into_owned() };
    ctx.ended.store(true, Ordering::Relaxed);
    let _ = ctx.out.send(Event::Stopped(why));
}

pub fn start(control: Arc<Control>, out: UnboundedSender<Event>) {
    std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            let ctx = Box::into_raw(Box::new(Ctx { out, size: (AtomicU32::new(0), AtomicU32::new(0)), ended: AtomicBool::new(false) }));
            let read = |c: &Control| (c.max_height.load(Ordering::Relaxed) as c_int, c.bitrate.load(Ordering::Relaxed) as c_int, c.fps.load(Ordering::Relaxed).max(1) as c_int);
            let mut now = read(&control);
            // The first picture of a capture is a key frame anyway.
            control.key.store(false, Ordering::Relaxed);
            let handle = unsafe { karst_capture_start(ctx as *mut c_void, on_frame, on_stop, now.0, now.1, now.2) };
            loop {
                std::thread::sleep(Duration::from_millis(10));
                if control.stop.load(Ordering::Relaxed) || unsafe { &*ctx }.ended.load(Ordering::Relaxed) {
                    break;
                }
                let wanted = read(&control);
                let key = control.key.swap(false, Ordering::Relaxed);
                if wanted != now || key {
                    now = wanted;
                    unsafe { karst_capture_update(handle, now.0, now.1, now.2, key as c_int) };
                }
            }
            unsafe {
                karst_capture_stop(handle);
                let ctx = Box::from_raw(ctx);
                if !ctx.ended.load(Ordering::Relaxed) {
                    let _ = ctx.out.send(Event::Stopped(String::new()));
                }
            }
        })
        .ok();
}
