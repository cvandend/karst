//! A slow connection on the desk, for tests: KARST_TEST_LINE=KBIT[,MS] lets the packets of
//! the picture through at no more than that many kbit/s, each MS milliseconds late.
//!
//! It behaves like a mobile network: what does not fit waits in a buffer instead of being
//! lost, up to two seconds' worth, and only then packets are dropped. It sits next to the
//! wire, below the pacing and the estimator, so both see it as the connection itself.

use rtc::interceptor::{Interceptor, Packet, StreamInfo, TaggedInterceptorEvent, TaggedPacket};
use rtc::sansio::Protocol;
use rtc::shared::error::Error;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub struct Line {
    rate: f64,
    delay: Duration,
    /// Until when the line is busy with what was sent before.
    busy: Option<Instant>,
    held: VecDeque<(Instant, TaggedPacket)>,
    read: VecDeque<TaggedPacket>,
    write: VecDeque<TaggedPacket>,
}

impl Line {
    /// What KARST_TEST_LINE asks for, if it is set.
    pub fn wanted() -> Option<Line> {
        let text = std::env::var("KARST_TEST_LINE").ok()?;
        let mut parts = text.split(',');
        let kbit: f64 = parts.next()?.trim().parse().ok()?;
        let late: u64 = parts.next().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
        if kbit <= 0.0 {
            return None;
        }
        karst::log!("test: the line carries {kbit} kbit/s, {late} ms late");
        Some(Line { rate: kbit * 1000.0, delay: Duration::from_millis(late), busy: None, held: VecDeque::new(), read: VecDeque::new(), write: VecDeque::new() })
    }

    fn release(&mut self, now: Instant) {
        while self.held.front().is_some_and(|(at, _)| *at <= now) {
            if let Some((_, packet)) = self.held.pop_front() {
                self.write.push_back(packet);
            }
        }
    }
}

impl Protocol<TaggedPacket, TaggedPacket, TaggedInterceptorEvent> for Line {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = TaggedInterceptorEvent;
    type Error = Error;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.read.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        let Packet::Rtp(rtp) = &msg.message.packet else {
            self.write.push_back(msg);
            return Ok(());
        };
        let now = msg.now;
        let bits = (rtp.payload.len() + 12 + 28) as f64 * 8.0;
        let from = self.busy.map_or(now, |b| b.max(now));
        if from.duration_since(now) > Duration::from_secs(2) {
            // The buffer of the network is full: this one is lost.
            return Ok(());
        }
        let done = from + Duration::from_secs_f64(bits / self.rate);
        self.busy = Some(done);
        self.held.push_back((done + self.delay, msg));
        self.release(now);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write.pop_front()
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), Self::Error> {
        self.release(now);
        Ok(())
    }

    fn poll_timeout(&mut self) -> Option<Instant> {
        self.held.front().map(|(at, _)| *at)
    }
}

impl Interceptor for Line {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}
