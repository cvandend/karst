//! Where the time goes between the screen and the phone: measured, so that a slow session
//! can be explained instead of guessed at.
//!
//! A picture is made (read from the screen and compressed), cut into packets, held until the
//! pacing lets them out, carried by the connection, and held and decoded by the phone. Each
//! stretch is timed here. The phone reports its own part.

use rtc::interceptor::PacketReport;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Sent {
    seq: u16,
    queued: Instant,
    made: Instant,
    last: bool,
    bits: u64,
}

/// All in milliseconds; the first three are the worst seen since they were last taken.
#[derive(Default, Clone, Copy, PartialEq)]
pub struct Delays {
    /// From the screen to the compressed picture.
    pub making: u32,
    /// How long a packet waited before it was let out.
    pub waiting: u32,
    /// From the compressed picture until its last packet was let out.
    pub leaving: u32,
    /// To the phone and back.
    pub line: u32,
    /// How long the phone holds a picture before showing it, decoding included.
    pub phone: u32,
    /// How long a tap or a key takes from the phone to this computer.
    pub tap: u32,
}

impl Delays {
    /// Roughly how far the picture on the phone is behind the screen.
    pub fn behind(&self) -> u32 {
        self.making + self.leaving + self.line / 2 + self.phone + self.tap
    }

    pub fn worst(&mut self, other: &Delays) {
        self.making = self.making.max(other.making);
        self.waiting = self.waiting.max(other.waiting);
        self.leaving = self.leaving.max(other.leaving);
        self.line = self.line.max(other.line);
        self.phone = self.phone.max(other.phone);
        self.tap = self.tap.max(other.tap);
    }
}

struct All {
    sent: VecDeque<Sent>,
    /// The bits of all packets in `sent`.
    out: u64,
    now: Delays,
}

/// Bits of pictures that came out of the encoder and are not cut into packets yet.
static PENDING: AtomicU64 = AtomicU64::new(0);

static ALL: Mutex<All> = Mutex::new(All { sent: VecDeque::new(), out: 0, now: Delays { making: 0, waiting: 0, leaving: 0, line: 0, phone: 0, tap: 0 } });

fn ms(d: Duration) -> u32 {
    d.as_millis().min(600_000) as u32
}

/// A picture took this long from the screen to its compressed form.
pub fn made(took: u32) {
    let mut all = ALL.lock().unwrap();
    all.now.making = all.now.making.max(took);
}

/// A packet of a picture was handed over for sending.
pub fn queued(seq: u16, made: Instant, last: bool, bits: u64) {
    let mut all = ALL.lock().unwrap();
    if all.sent.len() >= 16_384 {
        if let Some(old) = all.sent.pop_front() {
            all.out -= old.bits;
        }
    }
    all.out += bits;
    all.sent.push_back(Sent { seq, queued: Instant::now(), made, last, bits });
}

/// A picture of this many bits came out of the encoder.
pub fn produced(bits: u64) {
    PENDING.fetch_add(bits, Ordering::Relaxed);
}

/// That picture has been cut into packets, which are counted from here on.
pub fn handed(bits: u64) {
    let _ = PENDING.try_update(Ordering::Relaxed, Ordering::Relaxed, |p| Some(p.saturating_sub(bits)));
}

/// How many bits are on their way: made, but not yet reported by the phone as having left
/// this computer. This is what stands in the way of the next picture, whatever the estimate
/// of the connection says. A packet nothing was heard of for two seconds no longer counts:
/// it is lost, or the phone's reports are.
pub fn in_flight() -> f64 {
    let mut all = ALL.lock().unwrap();
    while all.sent.front().is_some_and(|s| s.queued.elapsed() > Duration::from_secs(2)) {
        if let Some(old) = all.sent.pop_front() {
            all.out -= old.bits;
        }
    }
    (all.out + PENDING.load(Ordering::Relaxed)) as f64
}

/// The phone has reported on packets: each report says when the packet really left.
pub fn reported(reports: &[PacketReport], line: Option<Duration>) {
    let mut all = ALL.lock().unwrap();
    for r in reports {
        if crate::sound::mine(r.rtp_sequence_number, r.size as usize) {
            continue;
        }
        let Some(i) = all.sent.iter().position(|s| s.seq == r.rtp_sequence_number) else { continue };
        let gone: u64 = all.sent.iter().take(i + 1).map(|s| s.bits).sum();
        all.out -= gone;
        let Some(s) = all.sent.drain(..=i).last() else { continue };
        let waited = ms(r.departure.saturating_duration_since(s.queued));
        all.now.waiting = all.now.waiting.max(waited);
        if s.last {
            let left = ms(r.departure.saturating_duration_since(s.made));
            all.now.leaving = all.now.leaving.max(left);
        }
    }
    // Where the estimator gives no figure: the newest packet that arrived left this long ago,
    // and its report has only now come back.
    let rough = reports.iter().filter(|r| r.arrived).map(|r| r.departure).max().map(|left| left.elapsed());
    if let Some(line) = line.filter(|l| !l.is_zero()).or(rough) {
        all.now.line = ms(line);
    }
}

/// The phone says how long it holds a picture.
pub fn phone(held: u32, tap: u32, parts: &serde_json::Value) {
    // The second in which the phone held its pictures longest is kept in parts, for the log.
    let mut worst = PARTS.lock().unwrap();
    if worst.as_ref().is_none_or(|w| w.0 <= held) && parts.get("buf").is_some() {
        let n = |k: &str| parts[k].as_u64().unwrap_or(0);
        *worst = Some((held, format!("{held} ms a picture: {} ms waiting its turn (the phone aimed at {} ms, at least {} ms), {} ms decoding, {} ms putting it together; {} pictures in that second, {} dropped; decoder {}", n("buf"), n("want"), n("least"), n("dec"), n("asm"), n("n"), n("drop"), parts["by"].as_str().unwrap_or("unknown"))));
    }
    drop(worst);
    let mut all = ALL.lock().unwrap();
    all.now.phone = held.min(600_000);
    all.now.tap = tap.min(600_000);
}

static PARTS: Mutex<Option<(u32, String)>> = Mutex::new(None);

/// The phone's slowest second since this was last asked, in its parts.
pub fn phone_parts() -> Option<String> {
    PARTS.lock().unwrap().take().map(|p| p.1)
}

/// A new session starts from nothing.
pub fn clear() {
    let mut all = ALL.lock().unwrap();
    all.sent.clear();
    all.out = 0;
    PENDING.store(0, Ordering::Relaxed);
    all.now = Delays::default();
}

/// What was measured since this was last asked.
pub fn take() -> Delays {
    let mut all = ALL.lock().unwrap();
    let now = all.now;
    // A packet that has been waiting for long and still has not left counts already.
    let stuck = all.sent.front().map(|s| ms(s.queued.elapsed())).unwrap_or(0);
    all.now.making = 0;
    all.now.waiting = 0;
    all.now.leaving = 0;
    Delays { waiting: now.waiting.max(if stuck > 500 { stuck } else { 0 }), ..now }
}
