//! What the phone reports back about the picture, and what karstd makes of it.
//!
//! Two things matter to the capture. One is how much the connection carries: the phone
//! acknowledges every packet, and an estimator (Google's congestion control, from the WebRTC
//! library) turns that into a bitrate. The other is the phone saying that it has lost too much
//! to go on and needs a key frame.

use rtc::interceptor::{Attribute, BandwidthEstimator, EstimatorStats, Interceptor, Packet, PacketReport, StreamInfo, TaggedPacket};
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::sansio::Protocol;
use rtc::shared::error::Error;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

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

    fn in_burst(&self) -> bool {
        self.born.is_some_and(|born| (born.elapsed().as_millis() as u64) < self.burst_until.load(Ordering::Relaxed))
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

/// The estimator, steadied for a screen, with its result published each time it may have changed.
///
/// The estimator was made for video that flows all the time. When it sees delay build up it
/// falls back to a little under what is arriving at the phone. A screen that stands still
/// sends next to nothing, so one such moment would drop the estimate to the floor, and the
/// picture with it. A fall is therefore taken at once only when it says something about the
/// connection: when packets are being lost, or when enough was being sent to load it and
/// it was not a burst of karstd's own (a key frame) that caused the delay.
/// Otherwise the last good estimate is kept and only slowly let go.
pub struct Published<E: BandwidthEstimator> {
    inner: E,
    estimate: Arc<Estimate>,
    held: f64,
    /// How far the estimate may go: what the connection has been seen to carry in this session, and a little more.
    proven: f64,
    /// Where the estimate started: it may come back up to here without proof.
    start: f64,
    settled: Instant,
    /// When packets arrived at the phone lately, and how large they were.
    arrived: VecDeque<(Instant, usize)>,
}

const WINDOW: f64 = 1.5;

impl<E: BandwidthEstimator> Published<E> {
    pub fn new(inner: E) -> (Self, Arc<Estimate>) {
        let estimate = Arc::new(Estimate { born: Some(Instant::now()), ..Default::default() });
        let held = inner.target_bitrate();
        let this = Published { inner, estimate: estimate.clone(), held, proven: 0.0, start: held, settled: Instant::now(), arrived: VecDeque::new() };
        this.publish();
        (this, estimate)
    }

    fn settle(&mut self, now: Instant) {
        while self.arrived.front().is_some_and(|(at, _)| now.duration_since(*at).as_secs_f64() > WINDOW) {
            self.arrived.pop_front();
        }
        let received = self.arrived.iter().map(|(_, size)| *size as f64 * 8.0).sum::<f64>() / WINDOW;
        let target = self.inner.target_bitrate();
        let loss = self.inner.stats().packet_loss.unwrap_or(0.0);
        let passed = now.duration_since(self.settled).as_secs_f64();
        self.settled = now;
        // A screen sends in short bursts: a click, a window that opens. What arrived within
        // half a second of such a burst shows what the connection can carry.
        let lately = self.arrived.iter().filter(|(at, _)| now.duration_since(*at).as_secs_f64() <= 0.5).map(|(_, size)| *size as f64 * 8.0).sum::<f64>() / 0.5;
        // Reports can come in bunches, so such a short look is taken as it is and not stretched.
        self.proven = self.proven.max(received * 1.5).max(lately);
        // What counts is how much was sent, not only how much arrived: on a connection that
        // carries far less than the estimate, little arrives, and that is the very moment the
        // estimate has to come down. Mobile networks hold such packets back for seconds
        // instead of losing them.
        let offered = f64::from_bits(self.estimate.offered.load(Ordering::Relaxed));
        let loaded = received.max(offered) >= self.held * 0.4 && !self.estimate.in_burst();
        if target >= self.held {
            // The estimator also climbs while the screen stands still and nothing is tested.
            // The estimate only follows it as far as the connection has shown it can go.
            self.held = target.min(self.held.max(self.start).max(self.proven));
        } else if loss > 0.03 || loaded {
            self.held = target;
        } else {
            // About a twentieth a second: after half a minute of standing still, little is
            // left of what the connection once showed.
            self.held = (self.held * 0.95f64.powf(passed)).max(target);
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
        self.arrived.extend(reports.iter().filter(|r| r.arrived).map(|r| (now, r.size)));
        self.inner.on_reports(now, reports);
        self.settle(now);
    }

    fn target_bitrate(&self) -> f64 {
        self.held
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

impl Protocol<TaggedPacket, TaggedPacket, ()> for KeyRequests {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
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
