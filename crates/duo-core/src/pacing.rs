//! Packet pacing: a frame's packets leave in small bursts spread over time instead of at line rate.
//!
//! Wi-Fi access points and switches have small queues; a 100-packet burst at 1 Gbps into a 5 GHz link that runs
//! at 300-600 Mbps overflows them and loses the tail. The pacer sends at a rate a few times the video bitrate
//! (so a normal frame still leaves in a fraction of the frame interval) and never faster than `max_rate`.
//! Packets are grouped in bursts of up to `burst` packets so the sender thread sleeps a few times per frame, not
//! once per packet.
use crate::Micros;

/// Pacing rate for a stream: `factor` x bitrate, but fast enough that an average frame leaves within 60 % of the
/// frame interval, and within [min, max].
pub fn pace_rate_bps(target_bps: u32, fps: u32, factor: f32, min_bps: u64, max_bps: u64) -> u64 {
    let fps = fps.max(1) as f64;
    let by_factor = target_bps as f64 * factor as f64;
    let avg_frame_bits = target_bps as f64 / fps;
    let by_interval = avg_frame_bits / (0.6 / fps);
    (by_factor.max(by_interval) as u64).clamp(min_bps, max_bps.max(min_bps))
}

/// Token bucket over time: [`Pacer::next_send`] says when the next burst may leave.
#[derive(Debug, Clone)]
pub struct Pacer {
    rate_bps: u64,
    burst_bytes: usize,
    /// Time at which the bucket is empty again (µs, fractional).
    free_at: f64,
}

impl Pacer {
    pub fn new(rate_bps: u64, burst_bytes: usize) -> Self {
        Pacer { rate_bps: rate_bps.max(1), burst_bytes: burst_bytes.max(1), free_at: 0.0 }
    }

    pub fn set_rate(&mut self, rate_bps: u64) {
        self.rate_bps = rate_bps.max(1);
    }

    pub fn rate(&self) -> u64 {
        self.rate_bps
    }

    fn us_for(&self, bytes: usize) -> f64 {
        bytes as f64 * 8.0 * 1e6 / self.rate_bps as f64
    }

    /// When a packet of `len` bytes may be sent (>= now). About `burst_bytes` may go at once after an idle time.
    /// (Generic cell rate algorithm: `free_at` is the theoretical arrival time, the burst is its tolerance.)
    pub fn next_send(&mut self, now: Micros, len: usize) -> Micros {
        let now_f = now as f64;
        let send_at = now_f.max(self.free_at - self.us_for(self.burst_bytes));
        self.free_at = self.free_at.max(send_at) + self.us_for(len);
        send_at.ceil() as Micros
    }

    /// Plans a whole frame starting at `now`: the send time of each packet.
    pub fn plan(&mut self, now: Micros, lens: &[usize]) -> Vec<Micros> {
        lens.iter().map(|&l| self.next_send(now, l)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_choice() {
        // 40 Mbps at 60 fps, factor 3 -> 120 Mbps
        assert_eq!(pace_rate_bps(40_000_000, 60, 3.0, 20_000_000, 800_000_000), 120_000_000);
        // a low bitrate still gets the minimum
        assert_eq!(pace_rate_bps(2_000_000, 60, 3.0, 20_000_000, 800_000_000), 20_000_000);
        // factor 1 would take a whole interval per frame: the 60 % rule wins
        let r = pace_rate_bps(30_000_000, 30, 1.0, 1, u64::MAX);
        assert!((r as f64 - 50_000_000.0).abs() < 2.0, "{r}");
        assert_eq!(pace_rate_bps(500_000_000, 60, 3.0, 1, 800_000_000), 800_000_000);
    }

    #[test]
    fn a_frame_is_spread_at_the_rate() {
        // 100 Mbps, bursts of 8 packets: 100 packets of 1250 bytes = 1 Mbit -> ~10 ms
        let mut p = Pacer::new(100_000_000, 8 * 1250);
        let t = p.plan(1_000_000, &[1250; 100]);
        assert_eq!(t[0], 1_000_000, "the first burst leaves at once");
        assert!(t[7] == 1_000_000, "a whole burst goes together");
        let span = t[99] - t[0];
        assert!((9_000..=10_100).contains(&span), "span {span} µs");
        assert!(t.windows(2).all(|w| w[1] >= w[0]), "monotonic");
        // after an idle time the next frame starts at once again
        let t2 = p.plan(2_000_000, &[1250; 3]);
        assert_eq!(t2, vec![2_000_000; 3]);
    }

    #[test]
    fn back_to_back_frames_queue_behind_each_other() {
        let mut p = Pacer::new(10_000_000, 1250);
        let a = p.plan(0, &[1250; 10]);
        let b = p.plan(a[9], &[1250; 1]);
        assert!(b[0] >= a[9] + 900, "{a:?} {b:?}");
        p.set_rate(1_000_000_000);
        assert_eq!(p.rate(), 1_000_000_000);
    }
}
