//! Link measurements: RTT, jitter, clock offset between the two PCs, loss, the link grade and the weak-link warning.
use std::collections::VecDeque;

use serde::Serialize;

use crate::Micros;

/// Smoothed RTT (RFC 6298 style) plus the minimum over a sliding window.
#[derive(Debug, Clone)]
pub struct RttEstimator {
    srtt: f64,
    rttvar: f64,
    samples: VecDeque<(Micros, Micros)>,
    window_us: Micros,
    has: bool,
}

impl Default for RttEstimator {
    fn default() -> Self {
        RttEstimator { srtt: 0.0, rttvar: 0.0, samples: VecDeque::new(), window_us: 10_000_000, has: false }
    }
}

impl RttEstimator {
    pub fn add(&mut self, now: Micros, rtt: Micros) {
        let r = rtt as f64;
        if !self.has {
            self.srtt = r;
            self.rttvar = r / 2.0;
            self.has = true;
        } else {
            self.rttvar = 0.75 * self.rttvar + 0.25 * (self.srtt - r).abs();
            self.srtt = 0.875 * self.srtt + 0.125 * r;
        }
        self.samples.push_back((now, rtt));
        while self.samples.front().is_some_and(|(t, _)| now.saturating_sub(*t) > self.window_us) {
            self.samples.pop_front();
        }
        while self.samples.len() > 512 {
            self.samples.pop_front();
        }
    }
    /// Smoothed RTT (µs); `fallback` until the first sample.
    pub fn srtt(&self, fallback: Micros) -> Micros {
        if self.has {
            self.srtt as Micros
        } else {
            fallback
        }
    }
    pub fn rttvar(&self) -> Micros {
        self.rttvar as Micros
    }
    pub fn min(&self) -> Option<Micros> {
        self.samples.iter().map(|s| s.1).min()
    }
    pub fn has_samples(&self) -> bool {
        self.has
    }
    /// p95 of the window.
    pub fn p95(&self) -> Option<Micros> {
        if self.samples.is_empty() {
            return None;
        }
        let mut v: Vec<Micros> = self.samples.iter().map(|s| s.1).collect();
        v.sort_unstable();
        Some(v[((v.len() - 1) as f64 * 0.95).round() as usize])
    }
}

/// RFC 3550 interarrival jitter from (send time on the sender's clock, arrival on ours) pairs. Clock offset
/// cancels out because only differences are used.
#[derive(Debug, Clone, Default)]
pub struct JitterEstimator {
    last: Option<(i64, i64)>,
    jitter: f64,
}

impl JitterEstimator {
    pub fn add(&mut self, sent: Micros, arrived: Micros) {
        let (s, a) = (sent as i64, arrived as i64);
        if let Some((ls, la)) = self.last {
            let d = ((a - la) - (s - ls)).abs() as f64;
            self.jitter += (d - self.jitter) / 16.0;
        }
        self.last = Some((s, a));
    }
    pub fn jitter_us(&self) -> Micros {
        self.jitter as Micros
    }
}

/// Queuing delay: one-way delay (arrival - send, offset included) minus its minimum over a window. A growing
/// value means a queue is filling somewhere on the path (the bitrate is above what the link carries).
#[derive(Debug, Clone, Default)]
pub struct QueueDelay {
    window: VecDeque<(Micros, i64)>,
    recent: VecDeque<i64>,
}

impl QueueDelay {
    pub fn add(&mut self, now: Micros, sent: Micros, arrived: Micros) {
        let owd = arrived as i64 - sent as i64;
        self.window.push_back((now, owd));
        while self.window.front().is_some_and(|(t, _)| now.saturating_sub(*t) > 5_000_000) {
            self.window.pop_front();
        }
        while self.window.len() > 2000 {
            self.window.pop_front();
        }
        self.recent.push_back(owd);
        while self.recent.len() > 8 {
            self.recent.pop_front();
        }
    }
    pub fn queue_us(&self) -> Micros {
        let Some(min) = self.window.iter().map(|w| w.1).min() else { return 0 };
        if self.recent.is_empty() {
            return 0;
        }
        let avg = self.recent.iter().sum::<i64>() / self.recent.len() as i64;
        (avg - min).max(0) as Micros
    }
}

/// Clock offset to the other PC (their clock minus ours) from ping/pong pairs: the sample with the smallest RTT
/// among the recent ones wins (its offset error is at most RTT/2).
#[derive(Debug, Clone, Default)]
pub struct ClockOffset {
    samples: VecDeque<(Micros, Micros, i64)>,
}

impl ClockOffset {
    /// `t_send`/`t_recv` on our clock, `t_peer` on theirs (when they answered).
    pub fn add(&mut self, t_send: Micros, t_peer: Micros, t_recv: Micros) {
        let rtt = t_recv.saturating_sub(t_send);
        let offset = t_peer as i64 - (t_send + rtt / 2) as i64;
        self.samples.push_back((t_recv, rtt, offset));
        while self.samples.len() > 64 {
            self.samples.pop_front();
        }
    }
    /// Their clock minus ours (µs).
    pub fn offset(&self) -> Option<i64> {
        self.samples.iter().min_by_key(|s| s.1).map(|s| s.2)
    }
    /// A time on their clock as a time on ours.
    pub fn to_local(&self, t_peer: Micros) -> Option<Micros> {
        self.offset().map(|o| (t_peer as i64 - o).max(0) as Micros)
    }
}

/// Loss from packet counters: the sender numbers every packet, so the highest counter seen minus the number
/// received is what got lost (late packets are counted once they show up).
#[derive(Debug, Clone, Default)]
pub struct LossCounter {
    base: Option<u64>,
    highest: u64,
    received: u64,
    last_expected: u64,
    last_received: u64,
}

impl LossCounter {
    pub fn add(&mut self, counter: u64) {
        if self.base.is_none() {
            self.base = Some(counter.saturating_sub(1));
        }
        self.highest = self.highest.max(counter);
        self.received += 1;
    }
    /// (expected, received) since the previous call.
    pub fn take_interval(&mut self) -> (u64, u64) {
        let expected_total = self.highest.saturating_sub(self.base.unwrap_or(self.highest));
        let e = expected_total.saturating_sub(self.last_expected);
        let r = self.received.saturating_sub(self.last_received);
        self.last_expected = expected_total;
        self.last_received = self.received;
        (e, r)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LinkGrade {
    #[default]
    Unknown,
    Excellent,
    Good,
    Fair,
    Poor,
}

/// Matches `LinkWarning` in api.ts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkWarning {
    #[default]
    None,
    /// Jitter and loss typical of 2.4 GHz Wi-Fi or a far-away router.
    Weak24,
    HighLoss,
    HighJitter,
    LowBandwidth,
}

impl LinkWarning {
    pub fn key(self) -> &'static str {
        match self {
            LinkWarning::None => "",
            LinkWarning::Weak24 => "weak24",
            LinkWarning::HighLoss => "highLoss",
            LinkWarning::HighJitter => "highJitter",
            LinkWarning::LowBandwidth => "lowBandwidth",
        }
    }
}

/// One measurement of the link.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinkSample {
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    /// Loss before repair (%).
    pub loss_pct: f64,
    /// The bitrate controller has been stuck at its minimum.
    pub starved: bool,
}

/// Grade of a single sample. Ethernet is "excellent"; good 5 GHz Wi-Fi is "good"; "fair" works with visible
/// hiccups; "poor" is what 2.4 GHz or a distant router looks like.
pub fn grade(s: &LinkSample) -> LinkGrade {
    if s.rtt_ms <= 3.0 && s.jitter_ms <= 1.0 && s.loss_pct <= 0.1 {
        LinkGrade::Excellent
    } else if s.rtt_ms <= 8.0 && s.jitter_ms <= 3.0 && s.loss_pct <= 1.0 {
        LinkGrade::Good
    } else if s.rtt_ms <= 20.0 && s.jitter_ms <= 8.0 && s.loss_pct <= 3.0 {
        LinkGrade::Fair
    } else {
        LinkGrade::Poor
    }
}

/// The warning a single sample would raise.
pub fn warning_for(s: &LinkSample) -> LinkWarning {
    let jittery = s.jitter_ms >= 6.0;
    let lossy = s.loss_pct >= 1.0;
    let slow = s.rtt_ms >= 15.0;
    if jittery && (lossy || slow) {
        LinkWarning::Weak24
    } else if s.loss_pct >= 5.0 {
        LinkWarning::HighLoss
    } else if s.jitter_ms >= 10.0 {
        LinkWarning::HighJitter
    } else if s.starved {
        LinkWarning::LowBandwidth
    } else {
        LinkWarning::None
    }
}

/// Grade and warning with hysteresis: a warning shows after it held for `raise_us`, and clears after `clear_us`
/// without it (a single bad second must not flash a banner).
#[derive(Debug, Clone)]
pub struct LinkQuality {
    raise_us: Micros,
    clear_us: Micros,
    pending: Option<(LinkWarning, Micros)>,
    shown: LinkWarning,
    last_bad_us: Micros,
    grades: VecDeque<LinkGrade>,
}

impl Default for LinkQuality {
    fn default() -> Self {
        LinkQuality::new(3_000_000, 5_000_000)
    }
}

impl LinkQuality {
    pub fn new(raise_us: Micros, clear_us: Micros) -> Self {
        LinkQuality { raise_us, clear_us, pending: None, shown: LinkWarning::None, last_bad_us: 0, grades: VecDeque::new() }
    }

    pub fn update(&mut self, now: Micros, s: &LinkSample) -> (LinkGrade, LinkWarning) {
        self.grades.push_back(grade(s));
        while self.grades.len() > 5 {
            self.grades.pop_front();
        }
        let w = warning_for(s);
        if w != LinkWarning::None {
            self.last_bad_us = now;
            match self.pending {
                Some((pw, since)) if pw == w => {
                    if now.saturating_sub(since) >= self.raise_us {
                        self.shown = w;
                    }
                }
                _ => self.pending = Some((w, now)),
            }
            if self.shown != LinkWarning::None && self.shown != w {
                // already warning: switch to the more specific text at once
                self.shown = w;
            }
        } else {
            self.pending = None;
            if now.saturating_sub(self.last_bad_us) >= self.clear_us {
                self.shown = LinkWarning::None;
            }
        }
        // the grade shown is the worst of the last few samples, so it does not flicker
        let g = self.grades.iter().copied().max_by_key(|g| *g as u8).unwrap_or_default();
        (g, self.shown)
    }
}

/// What the connect-time probe train showed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ProbeAnalysis {
    pub sent: u32,
    pub received: u32,
    /// bits/s the train arrived at; 0 if fewer than 2 packets came.
    pub capacity_bps: u64,
    pub jitter_us: u32,
}

/// `arrivals` = (packet index, arrival µs, bytes), in arrival order. The train was sent back to back, so its
/// arrival spread shows how fast the narrowest link on the path drains it.
pub fn analyze_probe(count: u32, arrivals: &[(u16, Micros, usize)]) -> ProbeAnalysis {
    let received = arrivals.len() as u32;
    if arrivals.len() < 2 {
        return ProbeAnalysis { sent: count, received, capacity_bps: 0, jitter_us: 0 };
    }
    let first = arrivals.iter().map(|a| a.1).min().unwrap_or(0);
    let last = arrivals.iter().map(|a| a.1).max().unwrap_or(0);
    let bytes: usize = arrivals.iter().skip(1).map(|a| a.2).sum();
    let span = last.saturating_sub(first).max(1);
    let capacity_bps = (bytes as f64 * 8.0 * 1e6 / span as f64) as u64;
    let gaps: Vec<f64> = arrivals.windows(2).map(|w| w[1].1.saturating_sub(w[0].1) as f64).collect();
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    let var = gaps.iter().map(|g| (g - mean) * (g - mean)).sum::<f64>() / gaps.len() as f64;
    ProbeAnalysis { sent: count, received, capacity_bps, jitter_us: var.sqrt() as u32 }
}

/// "Bağlantıyı Test Et": RTT samples (µs) -> (p50 ms, p99 ms, jitter ms). Jitter is the mean difference between
/// consecutive samples (RFC 3550 style, unsmoothed).
pub fn rtt_stats(samples_us: &[u64]) -> (f64, f64, f64) {
    if samples_us.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mut v = samples_us.to_vec();
    v.sort_unstable();
    let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize] as f64 / 1000.0;
    let jitter = if samples_us.len() > 1 {
        samples_us.windows(2).map(|w| w[1].abs_diff(w[0]) as f64).sum::<f64>() / (samples_us.len() - 1) as f64 / 1000.0
    } else {
        0.0
    };
    (q(0.5), q(0.99), jitter)
}

/// "Bağlantıyı Test Et": the limits of the verdict. The UI's reasons name them (src/lib/i18n.ts, "ltWhy..."; a test
/// keeps the numbers the same).
pub const POOR_LOSS_PCT: f64 = 5.0;
pub const POOR_MBPS: f64 = 20.0;
pub const POOR_P99_MS: f64 = 100.0;
pub const FAIR_LOSS_PCT: f64 = 2.0;
pub const FAIR_MBPS: f64 = 60.0;
pub const FAIR_P99_MS: f64 = 40.0;
pub const FAIR_JITTER_MS: f64 = 10.0;

/// "Bağlantıyı Test Et": the verdict and the quality preset that suits it.
/// - poor (Metin): over 5 % loss, under 20 Mbps or p99 over 100 ms; the picture will stutter;
/// - fair (Metin): over 2 % loss, under 60 Mbps, p99 over 40 ms or jitter over 10 ms; Keskin Yazı needs the
///   fewest bits for desktop work;
/// - excellent (Hareket): under 0.5 % loss, 200 Mbps or more, p99 under 10 ms, jitter under 2 ms; room for 120 fps;
/// - good (Dengeli): everything else.
///
/// The UI adds what the numbers ask for on top of the preset (error correction, a lower bitrate cap, fewer frames:
/// `recommend` in src/lib/options.ts).
pub fn link_verdict(throughput_mbps: f64, loss_pct: f64, rtt_p99_ms: f64, jitter_ms: f64) -> (&'static str, &'static str) {
    if loss_pct > POOR_LOSS_PCT || throughput_mbps < POOR_MBPS || rtt_p99_ms > POOR_P99_MS {
        ("poor", "text")
    } else if loss_pct > FAIR_LOSS_PCT || throughput_mbps < FAIR_MBPS || rtt_p99_ms > FAIR_P99_MS || jitter_ms > FAIR_JITTER_MS {
        ("fair", "text")
    } else if loss_pct < 0.5 && throughput_mbps >= 200.0 && rtt_p99_ms < 10.0 && jitter_ms < 2.0 {
        ("excellent", "motion")
    } else {
        ("good", "balanced")
    }
}

/// Why a test came out "fair" or "poor": every limit of [`link_verdict`] the numbers crossed, the ones that make it
/// poor first. Shown in plain words with the number and the limit, so a link that is "fair" in one test and "poor"
/// in the next says which number moved (Wi-Fi's loss and delay spikes change from test to test). Keys:
/// "spikesPoor" / "spikesFair" (p99), "lossPoor" / "lossFair", "slowPoor" / "slowFair" (throughput), "jitterFair".
/// Empty for "good" and "excellent".
pub fn verdict_reasons(throughput_mbps: f64, loss_pct: f64, rtt_p99_ms: f64, jitter_ms: f64) -> Vec<&'static str> {
    let mut poor = vec![];
    let mut fair = vec![];
    if rtt_p99_ms > POOR_P99_MS {
        poor.push("spikesPoor");
    } else if rtt_p99_ms > FAIR_P99_MS {
        fair.push("spikesFair");
    }
    if loss_pct > POOR_LOSS_PCT {
        poor.push("lossPoor");
    } else if loss_pct > FAIR_LOSS_PCT {
        fair.push("lossFair");
    }
    if throughput_mbps < POOR_MBPS {
        poor.push("slowPoor");
    } else if throughput_mbps < FAIR_MBPS {
        fair.push("slowFair");
    }
    if jitter_ms > FAIR_JITTER_MS {
        fair.push("jitterFair");
    }
    poor.extend(fair);
    poor
}

/// First bitrate for a session from the probe: half of the measured capacity, inside [min, cap].
pub fn initial_bitrate(p: &ProbeAnalysis, min_bps: u32, cap_bps: u32) -> u32 {
    if p.capacity_bps == 0 || p.received * 10 < p.sent * 7 {
        // nothing useful (or very lossy): start low and let the controller climb
        return (cap_bps / 4).max(min_bps).min(cap_bps);
    }
    ((p.capacity_bps / 2).min(cap_bps as u64) as u32).max(min_bps).min(cap_bps.max(min_bps))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_test_numbers_and_verdicts() {
        let (p50, p99, j) = rtt_stats(&[1000, 3000, 1000, 3000, 2000]);
        assert_eq!((p50, p99), (2.0, 3.0));
        assert!((j - 1.75).abs() < 1e-9, "{j}");
        assert_eq!(rtt_stats(&[]), (0.0, 0.0, 0.0));
        // wired gigabit
        assert_eq!(link_verdict(900.0, 0.0, 1.2, 0.2), ("excellent", "motion"));
        // good 5 GHz Wi-Fi
        assert_eq!(link_verdict(180.0, 0.3, 12.0, 2.5), ("good", "balanced"));
        // busy 2.4 GHz
        assert_eq!(link_verdict(45.0, 1.0, 25.0, 6.0), ("fair", "text"));
        assert_eq!(link_verdict(300.0, 3.0, 5.0, 1.0), ("fair", "text"));
        // unusable
        assert_eq!(link_verdict(12.0, 0.0, 5.0, 1.0), ("poor", "text"));
        assert_eq!(link_verdict(500.0, 8.0, 5.0, 1.0), ("poor", "text"));
        assert_eq!(link_verdict(500.0, 0.0, 150.0, 1.0), ("poor", "text"));
    }

    #[test]
    fn the_reasons_say_which_number_made_the_verdict() {
        // the user's 5 GHz laptop: 4 % loss and 519 ms spikes -> poor because of the spikes, the loss alone is fair
        assert_eq!(link_verdict(87.0, 4.0, 519.0, 6.0).0, "poor");
        assert_eq!(verdict_reasons(87.0, 4.0, 519.0, 6.0), ["spikesPoor", "lossFair"]);
        // the next test of the same link, without a big spike: fair, and it says it is the loss
        assert_eq!(link_verdict(87.0, 4.0, 35.0, 6.0).0, "fair");
        assert_eq!(verdict_reasons(87.0, 4.0, 35.0, 6.0), ["lossFair"]);
        assert_eq!(verdict_reasons(12.0, 8.0, 150.0, 14.0), ["spikesPoor", "lossPoor", "slowPoor", "jitterFair"]);
        assert_eq!(verdict_reasons(45.0, 1.0, 25.0, 6.0), ["slowFair"]);
        // good and excellent links have nothing to explain
        assert!(verdict_reasons(180.0, 0.3, 12.0, 2.5).is_empty());
        assert!(verdict_reasons(900.0, 0.0, 1.2, 0.2).is_empty());
        // every fair / poor verdict has at least one reason, and none of a good one is missed
        for mbps in [5.0, 19.0, 21.0, 59.0, 61.0, 250.0] {
            for loss in [0.0, 1.0, 2.5, 6.0] {
                for p99 in [5.0, 39.0, 41.0, 99.0, 101.0] {
                    for jitter in [1.0, 11.0] {
                        let (grade, _) = link_verdict(mbps, loss, p99, jitter);
                        let r = verdict_reasons(mbps, loss, p99, jitter);
                        assert_eq!(matches!(grade, "fair" | "poor"), !r.is_empty(), "{mbps} {loss} {p99} {jitter}: {grade} {r:?}");
                        assert_eq!(grade == "poor", r.first().is_some_and(|k| k.ends_with("Poor")), "{mbps} {loss} {p99} {jitter}");
                    }
                }
            }
        }
    }

    #[test]
    fn rtt_smoothing_and_window() {
        let mut r = RttEstimator::default();
        assert_eq!(r.srtt(7), 7);
        r.add(0, 1000);
        assert_eq!(r.srtt(0), 1000);
        for i in 1..=50 {
            r.add(i * 100_000, 3000);
        }
        assert!((2900..=3000).contains(&r.srtt(0)), "{}", r.srtt(0));
        assert_eq!(r.min(), Some(1000));
        // 12 s later the 1 ms sample left the window
        r.add(12_000_000, 3000);
        assert_eq!(r.min(), Some(3000));
        assert_eq!(r.p95(), Some(3000));
    }

    #[test]
    fn jitter_ignores_a_constant_offset() {
        let mut j = JitterEstimator::default();
        for i in 0..100u64 {
            j.add(i * 50_000, 9_000_000_000 + i * 50_000);
        }
        assert_eq!(j.jitter_us(), 0);
        let mut j = JitterEstimator::default();
        for i in 0..400u64 {
            let wobble = if i % 2 == 0 { 0 } else { 4_000 };
            j.add(i * 50_000, i * 50_000 + wobble);
        }
        assert!((3_500..=4_100).contains(&j.jitter_us()), "{}", j.jitter_us());
    }

    #[test]
    fn queue_delay_rises_when_a_queue_builds() {
        let mut q = QueueDelay::default();
        for i in 0..50u64 {
            q.add(i * 10_000, i * 10_000, i * 10_000 + 1_000);
        }
        assert_eq!(q.queue_us(), 0);
        for i in 50..60u64 {
            q.add(i * 10_000, i * 10_000, i * 10_000 + 1_000 + (i - 49) * 1_000);
        }
        assert!(q.queue_us() >= 5_000, "{}", q.queue_us());
    }

    #[test]
    fn clock_offset_uses_the_fastest_sample() {
        let mut c = ClockOffset::default();
        // their clock is 1 s ahead; the slow sample has an asymmetric delay
        c.add(1_000, 1_000_000 + 1_500 + 9_000, 1_000 + 12_000);
        c.add(50_000, 1_000_000 + 50_500, 51_000);
        assert_eq!(c.offset(), Some(1_000_000));
        assert_eq!(c.to_local(1_060_000), Some(60_000));
        assert_eq!(ClockOffset::default().offset(), None);
    }

    #[test]
    fn loss_counter_intervals() {
        let mut l = LossCounter::default();
        for c in [1u64, 2, 3, 5, 6, 8, 9, 10] {
            l.add(c);
        }
        assert_eq!(l.take_interval(), (10, 8));
        for c in 11..=20u64 {
            l.add(c);
        }
        assert_eq!(l.take_interval(), (10, 10));
        // a late packet from before counts in the interval it arrived in
        l.add(4);
        assert_eq!(l.take_interval(), (0, 1));
    }

    #[test]
    fn grades() {
        let s = |rtt, jit, loss| LinkSample { rtt_ms: rtt, jitter_ms: jit, loss_pct: loss, starved: false };
        assert_eq!(grade(&s(0.4, 0.1, 0.0)), LinkGrade::Excellent, "Ethernet");
        assert_eq!(grade(&s(4.0, 1.5, 0.3)), LinkGrade::Good, "good 5 GHz");
        assert_eq!(grade(&s(12.0, 5.0, 2.0)), LinkGrade::Fair);
        assert_eq!(grade(&s(35.0, 15.0, 4.0)), LinkGrade::Poor, "2.4 GHz-like");
        assert_eq!(warning_for(&s(35.0, 15.0, 4.0)), LinkWarning::Weak24);
        assert_eq!(warning_for(&s(3.0, 1.0, 6.0)), LinkWarning::HighLoss);
        assert_eq!(warning_for(&s(3.0, 12.0, 0.0)), LinkWarning::HighJitter);
        assert_eq!(warning_for(&s(3.0, 1.0, 0.0)), LinkWarning::None);
        assert_eq!(warning_for(&LinkSample { starved: true, ..s(1.0, 0.5, 0.0) }), LinkWarning::LowBandwidth);
        assert_eq!(LinkWarning::Weak24.key(), "weak24");
    }

    #[test]
    fn warnings_need_to_persist_and_clear_slowly() {
        let mut q = LinkQuality::new(3_000_000, 5_000_000);
        let bad = LinkSample { rtt_ms: 30.0, jitter_ms: 12.0, loss_pct: 3.0, starved: false };
        let ok = LinkSample { rtt_ms: 2.0, jitter_ms: 0.5, loss_pct: 0.0, starved: false };
        assert_eq!(q.update(0, &bad).1, LinkWarning::None, "one bad second is not enough");
        assert_eq!(q.update(1_000_000, &ok).1, LinkWarning::None);
        for t in 2..=5u64 {
            q.update(t * 1_000_000, &bad);
        }
        assert_eq!(q.update(6_000_000, &bad).1, LinkWarning::Weak24);
        assert_eq!(q.update(7_000_000, &ok).1, LinkWarning::Weak24, "still shown right after");
        assert_eq!(q.update(12_000_000, &ok).1, LinkWarning::None);
        // the grade shows the worst of the last five samples
        assert_eq!(q.update(13_000_000, &ok).0, LinkGrade::Poor);
        for t in 14..=16u64 {
            q.update(t * 1_000_000, &ok);
        }
        assert_eq!(q.update(17_000_000, &ok).0, LinkGrade::Excellent);
    }

    #[test]
    fn probe_analysis_and_first_bitrate() {
        // 100 packets of 1250 bytes arriving 25 µs apart = 400 Mbps
        let arr: Vec<(u16, Micros, usize)> = (0..100u16).map(|i| (i, 1_000 + i as u64 * 25, 1250)).collect();
        let p = analyze_probe(100, &arr);
        assert_eq!(p.received, 100);
        assert!((390_000_000..=410_000_000).contains(&p.capacity_bps), "{}", p.capacity_bps);
        assert_eq!(p.jitter_us, 0);
        assert_eq!(initial_bitrate(&p, 5_000_000, 40_000_000), 40_000_000, "capped");
        let slow = ProbeAnalysis { sent: 100, received: 100, capacity_bps: 30_000_000, jitter_us: 0 };
        assert_eq!(initial_bitrate(&slow, 5_000_000, 40_000_000), 15_000_000);
        let lossy = ProbeAnalysis { sent: 100, received: 50, capacity_bps: 300_000_000, jitter_us: 0 };
        assert_eq!(initial_bitrate(&lossy, 5_000_000, 40_000_000), 10_000_000);
        assert_eq!(analyze_probe(100, &[]).capacity_bps, 0);
    }
}
