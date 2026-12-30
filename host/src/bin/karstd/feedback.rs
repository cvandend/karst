//! What the phone reports back about the picture, and what karstd makes of it.
//!
//! Two things matter to the capture. One is how much the connection carries: the phone
//! acknowledges every packet, and an estimator (Google's congestion control, from the WebRTC
//! library) turns that into a bitrate. The other is the phone saying that it has lost too much
//! to go on and needs a key frame.

use rtc::interceptor::{Attribute, BandwidthEstimator, EstimatorStats, Interceptor, Packet, PacketReport, StreamInfo, TaggedInterceptorEvent, TaggedPacket};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::sansio::Protocol;
use rtc::shared::error::Error;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Where the session reads the estimate: bits per second, and the share of packets lost.
#[derive(Default)]
pub struct Estimate {
    bits: AtomicU64,
    loss: AtomicU64,
    /// Until when a burst of our own making (a key frame, a new picture size) is on its way,
    /// in milliseconds since the estimate was made.
    burst_until: AtomicU64,
    /// What karstd was sending over the last second, in bits per second.
    offered: AtomicU64,
    born: Option<Instant>,
}

impl Estimate {
    /// Says that a burst is being sent. The delay it causes is ours, not the connection's.
    pub fn burst(&self) {
        if let Some(born) = self.born {
            self.burst_until.store(born.elapsed().as_millis() as u64 + 2500, Ordering::Relaxed);
        }
    }

    /// Says how much is being sent, so that a fall of the estimate can be told from a still screen.
    pub fn offer(&self, bits: f64) {
        self.offered.store(bits.to_bits(), Ordering::Relaxed);
    }

    pub fn bitrate(&self) -> f64 {
        f64::from_bits(self.bits.load(Ordering::Relaxed))
    }

    pub fn loss(&self) -> f64 {
        f64::from_bits(self.loss.load(Ordering::Relaxed))
    }
}

/// What the connection carries, measured on the pictures themselves.
///
/// The library's estimator was made for video that flows all the time: it only finds out what
/// a connection carries while that much is being sent. A screen is still for seconds and then
/// sends one picture, so with that estimator the estimate stayed low, the picture small and
/// coarse, and little was sent to prove otherwise.
///
/// Here the packets of a picture leave together, as a train. However fast they leave, they
/// reach the phone no faster than the connection carries them, and the phone reports when
/// each one arrived. The bits of a train divided by the time its arrival took is what the
/// connection carried just then. The estimate is a cautious share of the middle of the last
/// few trains: it rises within a picture or two on a fast connection and falls with the next
/// train on a slow one. Two things lower it besides: packets getting lost, and the way to
/// the phone and back getting much longer than it was, which is a queue building somewhere.
///
/// The library's estimator still runs, for its count of lost packets.
pub struct Published<E: BandwidthEstimator> {
    inner: E,
    estimate: Arc<Estimate>,
    held: f64,
    /// The train being reported on: when each packet left, when it arrived, its bits.
    train: Vec<(Instant, Duration, f64)>,
    /// What the last trains showed, in bits per second.
    shown: VecDeque<f64>,
    /// The shortest and the latest time to the phone and back, in seconds.
    least_way: f64,
    long_way: u32,
    lowered: Instant,
    /// When the train last grew.
    added: Instant,
    asked: AtomicU64,
}

/// Packets that left within this of each other belong to one train.
const TRAIN_GAP: Duration = Duration::from_millis(8);
/// The share of the measured speed that is used: the rest is room for what else uses the
/// connection, and for a measurement that came out too high.
const SHARE: f64 = 0.6;

impl<E: BandwidthEstimator> Published<E> {
    pub fn new(inner: E) -> (Self, Arc<Estimate>) {
        let estimate = Arc::new(Estimate { born: Some(Instant::now()), ..Default::default() });
        let held = inner.target_bitrate();
        let this = Published { inner, estimate: estimate.clone(), held, train: Vec::new(), shown: VecDeque::new(), least_way: f64::MAX, long_way: 0, lowered: Instant::now(), added: Instant::now(), asked: AtomicU64::new(0) };
        this.publish();
        (this, estimate)
    }

    /// A train is complete: what did it show?
    fn close(&mut self) {
        let train = std::mem::take(&mut self.train);
        // A short train says little: a few packets arrive in one piece on any connection.
        if train.len() < 6 {
            return;
        }
        let first = train.iter().map(|t| t.1).min().unwrap_or_default();
        let last = train.iter().map(|t| t.1).max().unwrap_or_default();
        let took = (last - first).as_secs_f64().max(0.001);
        let left = (train[train.len() - 1].0 - train[0].0).as_secs_f64();
        // The first packet only starts the clock.
        let bits: f64 = train.iter().skip(1).map(|t| t.2).sum();
        // No faster than the train left: beyond that it shows nothing.
        let speed = bits / took.max(left);
        if self.shown.len() >= 5 {
            self.shown.pop_front();
        }
        self.shown.push_back(speed);
        let mut sorted: Vec<f64> = self.shown.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        // With an even number the lower of the two in the middle: the cautious one.
        let middle = sorted[(sorted.len() - 1) / 2];
        let wanted = (middle * SHARE).clamp(crate::video::LEAST, crate::video::MOST);
        // Down at once, up no more than double with each train.
        self.held = wanted.min(self.held * 2.0);
        if std::env::var("KARST_TRACE").as_deref() == Ok("3") {
            karst::log!("train: {} packets, {:.0} kbit/s shown, estimate {:.0} kbit/s", train.len(), speed / 1000.0, self.held / 1000.0);
        }
    }

    fn settle(&mut self, now: Instant) {
        // A train is over when nothing more of it has been reported for a while. On a slow
        // connection its packets arrive, and are reported, over many reports.
        if !self.train.is_empty() && now.saturating_duration_since(self.added) > Duration::from_millis(400) {
            self.close();
        }
        // Not more often than once a second: each lowering needs time to show.
        if now.saturating_duration_since(self.lowered) > Duration::from_secs(1) {
            let loss = self.inner.stats().packet_loss.unwrap_or(0.0);
            if loss > 0.05 || self.long_way >= 3 {
                self.held = (self.held * 0.75).max(crate::video::LEAST);
                self.lowered = now;
                self.long_way = 0;
            }
        }
        self.publish();
    }

    fn publish(&self) {
        self.estimate.bits.store(self.held.to_bits(), Ordering::Relaxed);
        self.estimate.loss.store(self.inner.stats().packet_loss.unwrap_or(0.0).to_bits(), Ordering::Relaxed);
    }
}

impl<E: BandwidthEstimator> BandwidthEstimator for Published<E> {
    fn on_reports(&mut self, now: Instant, reports: &[PacketReport]) {
        self.inner.on_reports(now, reports);
        crate::delay::reported(reports, self.inner.stats().round_trip_time);
        for r in reports {
            // A train is the packets of one picture. A sound packet leaves on its own every
            // 20 ms, and one counted in would stretch the train by the gap before it.
            if crate::sound::mine(r.rtp_sequence_number, r.size as usize) {
                continue;
            }
            let Some(arrival) = r.arrival.filter(|_| r.arrived) else { continue };
            if self.train.last().is_some_and(|t| r.departure.saturating_duration_since(t.0) > TRAIN_GAP) {
                self.close();
            }
            self.train.push((r.departure, arrival, r.size as f64 * 8.0));
            self.added = now;
        }
        // The newest packet that arrived left this long ago, and its report is only now here.
        if let Some(left) = reports.iter().filter(|r| r.arrived).map(|r| r.departure).max() {
            let way = now.saturating_duration_since(left).as_secs_f64();
            self.least_way = self.least_way.min(way);
            self.long_way = if way > self.least_way + 0.3 { self.long_way + 1 } else { 0 };
        }
        self.settle(now);
    }

    /// What the library paces the packets at. Not the estimate: a picture that is made has to
    /// leave at once, or a wrong estimate turns into waiting, and only packets that leave
    /// together show what the connection carries. How much is made is what follows the
    /// estimate (see video.rs), and what is on its way (see delay.rs).
    fn target_bitrate(&self) -> f64 {
        // The library only passes this on to its pacing when it differs from the last time,
        // and its pacing starts far lower. So it differs each time, by one bit a second.
        let turn = self.asked.fetch_add(1, Ordering::Relaxed) % 2;
        (self.held * 4.0).max(20_000_000.0) + turn as f64
    }

    fn handle_timeout(&mut self, now: Instant) {
        self.inner.handle_timeout(now);
        self.settle(now);
    }

    fn poll_timeout(&self) -> Option<Instant> {
        self.inner.poll_timeout()
    }

    fn stats(&self) -> EstimatorStats {
        self.inner.stats()
    }
}

/// Lets the phone's requests for a key frame through to karstd. Everything else the phone
/// reports is for the library's own parts and stops there, as it does without this.
#[derive(Default)]
pub struct KeyRequests {
    read: VecDeque<TaggedPacket>,
    write: VecDeque<TaggedPacket>,
}

impl Protocol<TaggedPacket, TaggedPacket, TaggedInterceptorEvent> for KeyRequests {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = TaggedInterceptorEvent;
    type Error = Error;
    type Time = Instant;

    fn handle_read(&mut self, mut msg: TaggedPacket) -> Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &msg.message.packet {
            let requests: Vec<Box<dyn rtc::rtcp::Packet>> = packets
                .iter()
                .filter(|p| p.as_any().is::<PictureLossIndication>() || p.as_any().is::<FullIntraRequest>())
                .cloned()
                .collect();
            if requests.is_empty() {
                return Ok(());
            }
            msg.message.packet = Packet::Rtcp(requests);
            msg.message.add(Attribute::DeliverToApplication);
        }
        self.read.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.write.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write.pop_front()
    }
}

impl Interceptor for KeyRequests {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}
