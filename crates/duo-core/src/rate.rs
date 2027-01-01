//! Bitrate, frame rate, FEC and stream size adaptation from the receiver's reports (about four per second).
//!
//! The controller tells two kinds of trouble apart:
//! - **congestion** (the queue delay grows, or loss is heavy): the path cannot carry the rate, so the bitrate is
//!   cut by 15 % (at most once per RTT + 150 ms), towards what actually arrived;
//! - **random loss** (Wi-Fi retries that ran out, interference) without a growing queue: cutting the bitrate would
//!   not help, so the parity share goes up instead.
//!
//! On a clean link that carries the current rate, it climbs by 4 % per report up to the user's cap (an idle stream,
//! e.g. a static desktop, holds it: silence proves nothing about the path). When the bitrate is so low that the
//! picture would turn to mush at the full frame rate, the frame rate drops to the minimum (sharper frames, fewer
//! of them) and comes back once there is room again.
//!
//! **The last step: the stream's size** ("Bağlantı kötüyse çözünürlüğü düşür", only with a receiver that follows a
//! size change, see `PeerCaps::stream_resize`). When the frame rate is already at its minimum and the picture is
//! still mush (bits per pixel, from the bitrate averaged over a few seconds) or the rate has been stuck at its floor,
//! for [`RES_DOWN_AFTER`] in a row, the size goes one step down the ladder (`negotiate::resolution_ladder`: e.g.
//! 2160p -> 1440p -> 1080p, never below 1080p). It goes one step up once the averaged bitrate would give the bigger
//! size a clearly sharp picture ([`BPP_UP`], well above the mush line) with little loss for [`RES_UP_AFTER`]. Each
//! change opens the encoder again at the new size (a keyframe), so changes are at least [`RES_MIN_GAP`] apart, and
//! an up-step that had to come back down within [`RES_UP_FAILED_WITHIN`] makes the next one wait three times as long
//! (at most [`RES_UP_AFTER_MAX`]).
use crate::Micros;

#[derive(Debug, Clone)]
pub struct RateConfig {
    pub min_bps: u32,
    pub max_bps: u32,
    pub max_fps: u32,
    pub min_fps: u32,
    /// Some(ratio) = fixed FEC from Settings; None = automatic.
    pub fec_fixed: Option<f32>,
    /// Width x height of the stream (for the bits-per-pixel rule) when there is no ladder.
    pub pixels: u32,
    /// The sizes the stream may take, largest (the negotiated size) first; empty or one size = it never changes.
    pub ladder: Vec<(u32, u32)>,
}

/// What a receiver report means for the sender (computed from [`crate::proto::Report`] + the sender's RTT).
#[derive(Debug, Clone, Copy, Default)]
pub struct Feedback {
    pub interval_us: u32,
    /// Lost packets / expected, before repair.
    pub loss_frac: f64,
    /// Frames that could not be repaired in this interval.
    pub frames_lost: u32,
    pub queue_us: u32,
    pub jitter_us: u32,
    /// What arrived (bits/s).
    pub recv_bps: u64,
    pub rtt_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decision {
    /// For the encoder (the FEC share is already taken off).
    pub bitrate: u32,
    pub fps: u32,
    pub fec_ratio: f32,
    /// The rate is stuck at the minimum (shown as "lowBandwidth").
    pub starved: bool,
    /// The stream's size now (a step of the ladder); 0 x 0 without a ladder.
    pub width: u32,
    pub height: u32,
}

pub struct RateController {
    cfg: RateConfig,
    /// The configured limits (max bps, max fps, min fps) a power-saving cap is taken from.
    base: (u32, u32, u32),
    /// Frame rate and total rate just before a power-saving cap came on: they come back when it goes (a static
    /// desktop under the cap sends too little to earn them back by the usual rules).
    before_cap: Option<(u32, f64)>,
    /// The power cap in force (see `set_power_cap`).
    power: Option<(u32, u32)>,
    /// The lowest bitrate the session started with.
    base_min: u32,
    /// Total send rate incl. parity (bits/s).
    total: f64,
    fps: u32,
    fec: f32,
    loss_ewma: f64,
    good_streak: u32,
    last_decrease: Option<Micros>,
    low_since: Option<Micros>,
    high_since: Option<Micros>,
    floor_since: Option<Micros>,
    /// The encoder's bitrate averaged over a few seconds (the size steps look at this, not at each 15 % cut).
    smooth_bps: f64,
    /// Index into `cfg.ladder`.
    level: usize,
    trouble_since: Option<Micros>,
    room_since: Option<Micros>,
    last_size_change: Option<Micros>,
    /// The last up-step, while it has not yet held for [`RES_UP_HELD`].
    last_up: Option<Micros>,
    /// Up-steps in a row that had to come back down soon.
    up_fails: u32,
    /// Tests: the size is set from outside and the controller leaves it alone.
    size_pinned: bool,
    /// The encoder could not open a size: no more size changes in this session.
    size_off: bool,
    /// Bits per second the sound takes ("Sesi Diğer Bilgisayarda Çal"): the video's cap is that much lower.
    reserved: u32,
}

/// Below this many bits per pixel per frame the frame rate is lowered.
const BPP_LOW: f64 = 0.035;
/// Above this (at the full frame rate) it comes back.
const BPP_HIGH: f64 = 0.07;
/// A size step up needs this many bits per pixel per frame at the bigger size (well above `BPP_LOW`, so the frame
/// rate rule and the step down never answer it at once).
pub const BPP_UP: f64 = 0.06;
/// Trouble at the frame-rate floor must last this long before the size goes down.
pub const RES_DOWN_AFTER: Micros = 4_000_000;
/// At least this long between two size changes (each opens the encoder again and sends a keyframe).
pub const RES_MIN_GAP: Micros = 8_000_000;
/// Room for the bigger size must last this long before the size goes up ...
pub const RES_UP_AFTER: Micros = 15_000_000;
/// ... three times as long after each up-step that failed, at most this long.
pub const RES_UP_AFTER_MAX: Micros = 120_000_000;
/// An up-step followed by a step down within this time counts as failed.
pub const RES_UP_FAILED_WITHIN: Micros = 30_000_000;
/// An up-step that held this long counts as a success (the next one waits the usual time again).
pub const RES_UP_HELD: Micros = 60_000_000;
/// Time constant of the averaged bitrate.
const SMOOTH_US: f64 = 3_000_000.0;

impl RateController {
    pub fn new(cfg: RateConfig, start_bps: u32) -> Self {
        let fec = cfg.fec_fixed.unwrap_or(0.05);
        let start = start_bps.clamp(cfg.min_bps, cfg.max_bps.max(cfg.min_bps)) as f64;
        let total = start * (1.0 + fec as f64);
        RateController {
            fps: cfg.max_fps,
            base: (cfg.max_bps, cfg.max_fps, cfg.min_fps),
            before_cap: None,
            power: None,
            base_min: cfg.min_bps,
            cfg,
            total,
            fec,
            loss_ewma: 0.0,
            good_streak: 0,
            last_decrease: None,
            low_since: None,
            high_since: None,
            floor_since: None,
            smooth_bps: start,
            level: 0,
            trouble_since: None,
            room_since: None,
            last_size_change: None,
            last_up: None,
            up_fails: 0,
            size_pinned: false,
            size_off: false,
            reserved: 0,
        }
    }

    /// The video's cap: the configured one less what the sound takes (never below the minimum).
    fn video_max(&self) -> u32 {
        self.cfg.max_bps.saturating_sub(self.reserved).max(self.cfg.min_bps)
    }

    fn max_total(&self) -> f64 {
        self.video_max() as f64 * (1.0 + self.fec as f64)
    }

    fn min_total(&self) -> f64 {
        self.cfg.min_bps as f64 * (1.0 + self.fec as f64)
    }

    /// Pixels of the stream now.
    fn pixels(&self) -> f64 {
        match self.cfg.ladder.get(self.level) {
            Some((w, h)) => (*w as f64 * *h as f64).max(1.0),
            None => self.cfg.pixels.max(1) as f64,
        }
    }

    pub fn decision(&self, now: Micros) -> Decision {
        let bitrate = (self.total / (1.0 + self.fec as f64)) as u32;
        let (width, height) = self.cfg.ladder.get(self.level).copied().unwrap_or((0, 0));
        Decision {
            bitrate: bitrate.clamp(self.cfg.min_bps, self.video_max()),
            fps: self.fps,
            fec_ratio: self.fec,
            starved: self.floor_since.is_some_and(|t| now.saturating_sub(t) >= 5_000_000),
            width,
            height,
        }
    }

    /// Tests (the loopback check): set the size to step `level` of the ladder and keep it there; None = the
    /// controller decides again.
    pub fn force_level(&mut self, level: Option<usize>) {
        match level {
            Some(l) => {
                self.level = l.min(self.cfg.ladder.len().saturating_sub(1));
                self.size_pinned = true;
            }
            None => self.size_pinned = false,
        }
        self.trouble_since = None;
        self.room_since = None;
    }

    /// The encoder could not open the new size and stayed at `kept`: the stream keeps that size for the rest of
    /// the session.
    pub fn resize_failed(&mut self, kept: (u32, u32)) {
        if let Some(i) = self.cfg.ladder.iter().position(|s| *s == kept) {
            self.level = i;
        }
        self.size_off = true;
    }

    /// The sound takes `bps` of the link from now on (0 = no sound): the video's cap is that much lower.
    pub fn set_reserved(&mut self, bps: u32) {
        self.reserved = bps;
        self.total = self.total.min(self.max_total());
    }

    /// Power saving ("Pilde Tasarruf"): at most `cap` frames per second, and the bitrate cap scaled down with them
    /// (the same bits per frame); None = the configured limits again (the frame rate climbs back by the usual rule).
    pub fn set_fps_cap(&mut self, cap: Option<u32>) {
        self.set_power_cap(cap.map(|c| (c, 0)));
    }

    /// Power saving with a bitrate cap of its own: (frames per second, bit/s); a bitrate of 0 = scaled with the frame
    /// rate only (an older receiver's request). The lower of the two caps wins.
    pub fn set_power_cap(&mut self, cap: Option<(u32, u32)>) {
        self.power = cap;
        let (max_bps, max_fps, min_fps) = self.base;
        let m = cap.map_or(max_fps, |c| c.0.clamp(1, max_fps.max(1)));
        if cap.is_some() && self.before_cap.is_none() {
            self.before_cap = Some((self.fps, self.total));
        }
        self.cfg.max_fps = m;
        self.cfg.min_fps = min_fps.min(m);
        let scaled = (max_bps as u64 * m as u64 / max_fps.max(1) as u64) as u32;
        let explicit = cap.map(|c| c.1).filter(|b| *b > 0).unwrap_or(u32::MAX);
        self.cfg.max_bps = scaled.min(explicit).max(self.cfg.min_bps);
        self.fps = self.fps.min(m);
        if cap.is_none() {
            // back to where it was before the cap (within the configured limits)
            if let Some((fps, total)) = self.before_cap.take() {
                self.fps = self.fps.max(fps);
                self.total = self.total.max(total);
            }
            self.fps = self.fps.clamp(self.cfg.min_fps, self.cfg.max_fps);
        }
        self.total = self.total.min(self.max_total());
    }

    /// The user changed the bitrate cap or the error correction (Settings) while streaming: the session goes on with
    /// the new ones. A higher cap is climbed to by the usual rule, a lower one holds at once; a power cap stays.
    pub fn set_user_limits(&mut self, max_bps: u32, fec_fixed: Option<f32>) {
        self.cfg.min_bps = self.base_min.min(max_bps);
        self.base.0 = max_bps;
        self.cfg.fec_fixed = fec_fixed;
        if let Some(f) = fec_fixed {
            // the repair data comes on top: the picture keeps its bits
            self.total *= (1.0 + f as f64) / (1.0 + self.fec as f64);
            self.fec = f;
        }
        self.set_power_cap(self.power);
    }

    pub fn on_feedback(&mut self, f: &Feedback, now: Micros) -> Decision {
        let loss = f.loss_frac.clamp(0.0, 1.0);
        self.loss_ewma = 0.8 * self.loss_ewma + 0.2 * loss;

        // FEC first: it changes the share of the total that is parity
        self.fec = match self.cfg.fec_fixed {
            Some(r) => r,
            None => {
                let want = if self.loss_ewma < 0.001 { 0.03 } else { (3.0 * self.loss_ewma + 0.03).clamp(0.05, 0.5) };
                let want = (want * 100.0).round() / 100.0;
                if (want - self.fec as f64).abs() >= 0.02 || want < 0.04 && self.fec as f64 >= 0.04 {
                    want as f32
                } else {
                    self.fec
                }
            }
        };

        let queue_limit = 8_000.0 + 2.0 * f.jitter_us as f64;
        let congested = f.queue_us as f64 > queue_limit || loss > 0.10 || (f.frames_lost > 0 && loss > 0.03);
        if congested {
            self.good_streak = 0;
            let gap = f.rtt_us + 150_000;
            if self.last_decrease.is_none_or(|t| now.saturating_sub(t) >= gap) {
                let base = if f.recv_bps > 0 { self.total.min(f.recv_bps as f64 * 1.05) } else { self.total };
                self.total = (base * 0.85).max(self.min_total());
                self.last_decrease = Some(now);
            }
        } else {
            self.good_streak += 1;
            let calm = (f.queue_us as f64) < queue_limit / 2.0;
            // climb only towards what the link has shown it carries: on a static desktop next to nothing is encoded,
            // and climbing on that silence would send the next screen change at a rate the path never carried (a
            // loss burst on Wi-Fi). Up to 1.5x what arrived leaves the encoder room to reach its target; when less
            // than about 70 % of the rate is used, it holds.
            let room = f.recv_bps as f64 * 1.5;
            if self.good_streak >= 3 && calm && self.total < room {
                self.total = (self.total * 1.04).min(room).min(self.max_total());
            }
        }
        self.total = self.total.clamp(self.min_total(), self.max_total());

        // frame rate from bits per pixel
        let bitrate = self.total / (1.0 + self.fec as f64);
        let a = 1.0 - (-(f.interval_us.clamp(10_000, 1_000_000) as f64) / SMOOTH_US).exp();
        self.smooth_bps += a * (bitrate - self.smooth_bps);
        let pixels = self.pixels();
        let bpp_now = bitrate / (pixels * self.fps.max(1) as f64);
        let bpp_full = bitrate / (pixels * self.cfg.max_fps.max(1) as f64);
        if self.fps > self.cfg.min_fps && bpp_now < BPP_LOW {
            self.high_since = None;
            let since = *self.low_since.get_or_insert(now);
            if now.saturating_sub(since) >= 2_000_000 {
                self.fps = self.cfg.min_fps;
                self.low_since = None;
            }
        } else if self.fps < self.cfg.max_fps && bpp_full > BPP_HIGH {
            self.low_since = None;
            let since = *self.high_since.get_or_insert(now);
            if now.saturating_sub(since) >= 5_000_000 {
                self.fps = self.cfg.max_fps;
                self.high_since = None;
            }
        } else {
            self.low_since = None;
            self.high_since = None;
        }

        if self.total <= self.min_total() * 1.5 {
            self.floor_since.get_or_insert(now);
        } else {
            self.floor_since = None;
        }
        self.step_size(now);
        self.decision(now)
    }

    /// The last step of the ladder: the stream's size (see the module notes).
    fn step_size(&mut self, now: Micros) {
        if self.cfg.ladder.len() < 2 || self.size_pinned || self.size_off {
            self.trouble_since = None;
            self.room_since = None;
            return;
        }
        // an up-step that held long enough was right: the next one waits the usual time again
        if self.last_up.is_some_and(|t| now.saturating_sub(t) >= RES_UP_HELD) {
            self.last_up = None;
            self.up_fails = 0;
        }
        let px = |l: usize| (self.cfg.ladder[l].0 as f64 * self.cfg.ladder[l].1 as f64).max(1.0);
        let starved = self.floor_since.is_some_and(|t| now.saturating_sub(t) >= 5_000_000);
        let mush = self.smooth_bps / (px(self.level) * self.cfg.min_fps.max(1) as f64) < BPP_LOW;
        let trouble = self.fps <= self.cfg.min_fps && (mush || starved);
        let gap_ok = self.last_size_change.is_none_or(|t| now.saturating_sub(t) >= RES_MIN_GAP);
        if trouble {
            self.room_since = None;
            if self.level + 1 < self.cfg.ladder.len() {
                let since = *self.trouble_since.get_or_insert(now);
                if now.saturating_sub(since) >= RES_DOWN_AFTER && gap_ok {
                    if self.last_up.is_some_and(|t| now.saturating_sub(t) < RES_UP_FAILED_WITHIN) {
                        self.up_fails += 1;
                    }
                    self.last_up = None;
                    self.level += 1;
                    self.last_size_change = Some(now);
                    self.trouble_since = None;
                }
            }
            return;
        }
        self.trouble_since = None;
        if self.level == 0 {
            self.room_since = None;
            return;
        }
        let room = !starved
            && self.floor_since.is_none()
            && self.loss_ewma < 0.03
            && self.smooth_bps / (px(self.level - 1) * self.fps.max(1) as f64) >= BPP_UP;
        if !room {
            self.room_since = None;
            return;
        }
        let since = *self.room_since.get_or_insert(now);
        if now.saturating_sub(since) >= self.up_wait() && gap_ok {
            self.level -= 1;
            self.last_size_change = Some(now);
            self.last_up = Some(now);
            self.room_since = None;
        }
    }

    /// How long room must last before the next size step up.
    pub fn up_wait(&self) -> Micros {
        (RES_UP_AFTER * 3u64.pow(self.up_fails.min(4))).min(RES_UP_AFTER_MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RateConfig {
        RateConfig { min_bps: 3_000_000, max_bps: 40_000_000, max_fps: 60, min_fps: 30, fec_fixed: None, pixels: 1920 * 1080, ladder: vec![] }
    }

    #[test]
    fn a_power_saving_cap_lowers_frames_and_bits_and_lifts_again() {
        let mut rc = RateController::new(RateConfig { max_fps: 120, min_fps: 60, ..cfg() }, 40_000_000);
        assert_eq!(rc.decision(0).fps, 120);
        rc.set_fps_cap(Some(30));
        let d = rc.decision(0);
        assert_eq!(d.fps, 30);
        assert!(d.bitrate <= 10_000_000, "a quarter of the frames, a quarter of the bits: {}", d.bitrate);
        // good reports do not climb over the cap
        let good = Feedback { interval_us: 1_000_000, recv_bps: 9_000_000, rtt_us: 2_000, ..Default::default() };
        for i in 0..20 {
            let d = rc.on_feedback(&good, i * 1_000_000);
            assert!(d.fps <= 30 && d.bitrate <= 10_000_000, "{d:?}");
        }
        rc.set_fps_cap(None);
        let d = rc.decision(0);
        assert_eq!(d.fps, 120, "back to the frame rate before the cap");
        assert!(d.bitrate >= 38_000_000, "and the rate: {}", d.bitrate);
        // a cap above the configured maximum changes nothing
        let mut rc = RateController::new(cfg(), 20_000_000);
        rc.set_fps_cap(Some(240));
        assert_eq!(rc.decision(0).fps, 60);
    }

    #[test]
    fn a_power_cap_with_its_own_bitrate_and_the_sound_s_share() {
        // 1440p120 at 80 Mbit/s; the receiver's battery is low: 30 fps and at most 20 Mbit/s
        let mut rc = RateController::new(RateConfig { max_bps: 80_000_000, max_fps: 120, min_fps: 60, ..cfg() }, 80_000_000);
        rc.set_power_cap(Some((30, 20_000_000)));
        let d = rc.decision(0);
        assert_eq!(d.fps, 30);
        assert!(d.bitrate <= 20_000_000, "{d:?}");
        // a scaled cap that is lower than the explicit one wins (120 -> 30 fps of 40 Mbit/s = 10)
        let mut rc = RateController::new(RateConfig { max_bps: 40_000_000, max_fps: 120, min_fps: 60, ..cfg() }, 40_000_000);
        rc.set_power_cap(Some((30, 20_000_000)));
        assert!(rc.decision(0).bitrate <= 10_000_000);
        rc.set_power_cap(None);
        assert_eq!(rc.decision(0).fps, 120);
        // the sound's share comes off the video's cap, also when the link would carry more
        let mut rc = RateController::new(cfg(), 40_000_000);
        rc.set_reserved(400_000);
        let mut p = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.0 };
        let (d, _) = run(&mut rc, &mut p, 6, 0);
        assert_eq!(d.bitrate, 40_000_000 - 400_000, "{d:?}");
        rc.set_reserved(0);
        let (d, _) = run(&mut rc, &mut p, 6, 10_000_000);
        assert_eq!(d.bitrate, 40_000_000);
        // never below the minimum
        let mut rc = RateController::new(RateConfig { max_bps: 3_000_000, ..cfg() }, 3_000_000);
        rc.set_reserved(1_000_000);
        assert_eq!(rc.decision(0).bitrate, 3_000_000);
    }

    #[test]
    fn after_power_saving_a_static_desktop_gets_its_frame_rate_back() {
        // 60 fps (min 30), a static desktop: next to nothing is encoded, so the rate never climbs by itself
        let mut rc = RateController::new(cfg(), 40_000_000);
        assert_eq!(rc.decision(0).fps, 60);
        rc.set_fps_cap(Some(30));
        rc.set_fps_cap(Some(30)); // told again every second: the "before" stays the first one
        let quiet = Feedback { interval_us: 250_000, recv_bps: 200_000, rtt_us: 2_000, ..Default::default() };
        let mut now = 0;
        for _ in 0..200 {
            now += 250_000;
            let d = rc.on_feedback(&quiet, now);
            assert!(d.fps <= 30, "{d:?}");
        }
        rc.set_fps_cap(None);
        for _ in 0..40 {
            now += 250_000;
            rc.on_feedback(&quiet, now);
        }
        let d = rc.decision(now);
        assert_eq!(d.fps, 60, "the frame rate came back: {d:?}");
        assert!(d.bitrate >= 30_000_000, "the rate came back too: {d:?}");
        // a cap that was never there leaves everything alone
        let mut rc = RateController::new(cfg(), 20_000_000);
        rc.set_fps_cap(None);
        assert_eq!(rc.decision(0).fps, 60);
    }

    /// A simulated path: `capacity` bits/s; above it a queue builds (and overflows into loss), plus random loss.
    struct Path {
        capacity: f64,
        queue_bits: f64,
        random_loss: f64,
    }

    impl Path {
        fn report(&mut self, send_bps: f64, interval: f64) -> Feedback {
            let incoming = send_bps * interval;
            self.queue_bits = (self.queue_bits + incoming - self.capacity * interval).max(0.0);
            let max_queue = self.capacity * 0.05; // 50 ms of buffer
            let mut overflow = 0.0;
            if self.queue_bits > max_queue {
                overflow = self.queue_bits - max_queue;
                self.queue_bits = max_queue;
            }
            let delivered = (incoming - overflow) * (1.0 - self.random_loss);
            let loss = 1.0 - delivered / incoming.max(1.0);
            Feedback {
                interval_us: (interval * 1e6) as u32,
                loss_frac: loss,
                // random loss is repaired by FEC; a queue overflow loses runs of packets that it cannot repair
                frames_lost: if overflow > 0.0 { 1 } else { 0 },
                queue_us: (self.queue_bits / self.capacity * 1e6) as u32,
                jitter_us: 500,
                recv_bps: (delivered / interval) as u64,
                rtt_us: 3_000,
            }
        }
    }

    fn run(c: &mut RateController, path: &mut Path, seconds: u32, t0: Micros) -> (Decision, Micros) {
        let mut now = t0;
        let mut d = c.decision(now);
        for _ in 0..seconds * 10 {
            now += 100_000;
            let send = d.bitrate as f64 * (1.0 + d.fec_ratio as f64);
            let f = path.report(send, 0.1);
            d = c.on_feedback(&f, now);
        }
        (d, now)
    }

    #[test]
    fn a_clean_link_climbs_to_the_cap() {
        let mut c = RateController::new(cfg(), 10_000_000);
        let mut p = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.0 };
        let (d, _) = run(&mut c, &mut p, 6, 0);
        assert_eq!(d.bitrate, 40_000_000);
        assert_eq!(d.fps, 60);
        assert!(d.fec_ratio <= 0.05, "{}", d.fec_ratio);
        assert!(!d.starved);
    }

    /// A static desktop: nothing is encoded, only pings arrive. Silence must not raise the rate to the cap (the next
    /// screen change would go out at a rate the link never carried); once the link carries it, it climbs as before.
    #[test]
    fn an_idle_stream_holds_the_rate() {
        let mut c = RateController::new(cfg(), 10_000_000);
        let mut now = 0;
        let mut d = c.decision(now);
        for _ in 0..80 {
            // 20 s of reports, 4 per second
            now += 250_000;
            let f = Feedback {
                interval_us: 250_000,
                loss_frac: 0.0,
                frames_lost: 0,
                queue_us: 0,
                jitter_us: 300,
                recv_bps: 50_000,
                rtt_us: 3_000,
            };
            d = c.on_feedback(&f, now);
        }
        assert!((9_000_000..=11_000_000).contains(&d.bitrate), "{d:?}");
        let mut p = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.0 };
        let (d, _) = run(&mut c, &mut p, 6, now);
        assert_eq!(d.bitrate, 40_000_000);
    }

    #[test]
    fn congestion_brings_the_rate_under_the_capacity() {
        let mut c = RateController::new(cfg(), 40_000_000);
        let mut p = Path { capacity: 20e6, queue_bits: 0.0, random_loss: 0.0 };
        let (_, t) = run(&mut c, &mut p, 10, 0);
        // average over the next 5 s: around the capacity, not far above or below
        let mut sum = 0.0;
        let mut now = t;
        let mut d = c.decision(now);
        for _ in 0..50 {
            now += 100_000;
            let send = d.bitrate as f64 * (1.0 + d.fec_ratio as f64);
            d = c.on_feedback(&p.report(send, 0.1), now);
            sum += d.bitrate as f64 * (1.0 + d.fec_ratio as f64);
        }
        let avg = sum / 50.0;
        assert!((12e6..=21e6).contains(&avg), "average send rate {avg}");
        assert!(p.queue_bits / p.capacity < 0.03, "the queue stays short");
    }

    #[test]
    fn random_loss_raises_fec_not_the_cut() {
        let mut c = RateController::new(cfg(), 40_000_000);
        let mut p = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.03 };
        let (d, _) = run(&mut c, &mut p, 5, 0);
        assert!(d.fec_ratio >= 0.1, "fec {}", d.fec_ratio);
        assert!(d.bitrate >= 30_000_000, "bitrate {}", d.bitrate);
    }

    #[test]
    fn fixed_fec_is_kept() {
        let mut c = RateController::new(RateConfig { fec_fixed: Some(0.2), ..cfg() }, 20_000_000);
        let mut p = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.08 };
        let (d, _) = run(&mut c, &mut p, 3, 0);
        assert_eq!(d.fec_ratio, 0.2);
        let mut c = RateController::new(RateConfig { fec_fixed: Some(0.0), ..cfg() }, 20_000_000);
        let (d, _) = run(&mut c, &mut p, 3, 0);
        assert_eq!(d.fec_ratio, 0.0);
    }

    #[test]
    fn a_starved_link_drops_the_frame_rate_and_recovers() {
        let mut c = RateController::new(cfg(), 10_000_000);
        let mut p = Path { capacity: 4e6, queue_bits: 0.0, random_loss: 0.0 };
        let (d, t) = run(&mut c, &mut p, 10, 0);
        assert_eq!(d.fps, 30, "{d:?}");
        assert!(d.starved, "{d:?}");
        let mut p2 = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.0 };
        let (d, _) = run(&mut c, &mut p2, 15, t);
        assert_eq!(d.fps, 60);
        assert!(!d.starved);
        assert_eq!(d.bitrate, 40_000_000);
    }

    // ------------------------------------------------------------------ the size ladder

    fn cfg_4k() -> RateConfig {
        RateConfig {
            min_bps: 5_000_000,
            max_bps: 40_000_000,
            max_fps: 60,
            min_fps: 30,
            fec_fixed: None,
            pixels: 3840 * 2160,
            ladder: crate::negotiate::resolution_ladder((3840, 2160)),
        }
    }

    /// Runs `seconds` of reports over `path` (10 per second) and writes down every size change: (time, height).
    fn run_sizes(c: &mut RateController, path: &mut Path, seconds: u32, t0: Micros, log: &mut Vec<(Micros, u32)>) -> (Decision, Micros) {
        let mut now = t0;
        let mut d = c.decision(now);
        for _ in 0..seconds * 10 {
            now += 100_000;
            let send = d.bitrate as f64 * (1.0 + d.fec_ratio as f64);
            let f = path.report(send, 0.1);
            let before = d.height;
            d = c.on_feedback(&f, now);
            if d.height != before {
                log.push((now, d.height));
            }
        }
        (d, now)
    }

    #[test]
    fn a_bad_link_lowers_the_size_last_and_never_below_1080p() {
        let mut c = RateController::new(cfg_4k(), 20_000_000);
        assert_eq!((c.decision(0).width, c.decision(0).height), (3840, 2160));
        let mut p = Path { capacity: 6e6, queue_bits: 0.0, random_loss: 0.0 };
        let mut log = vec![];
        // the bitrate and the frame rate go first; the size holds a while after that
        let (d, t) = run_sizes(&mut c, &mut p, 4, 0, &mut log);
        assert_eq!(d.fps, 30, "the frame rate went down first: {d:?}");
        assert_eq!(d.height, 2160, "too early for the size: {log:?}");
        let (d, t) = run_sizes(&mut c, &mut p, 120, t, &mut log);
        assert_eq!((d.width, d.height), (1920, 1080), "{log:?}");
        assert_eq!(log.iter().map(|l| l.1).collect::<Vec<_>>(), [1440, 1080], "one step at a time, never below 1080p");
        // the first step only after the frame rate sat at its floor with a mushy picture for a while
        assert!(log[0].0 >= RES_DOWN_AFTER + 2_000_000, "{log:?}");
        assert!(log[1].0 - log[0].0 >= RES_MIN_GAP, "{log:?}");
        // bits per pixel are fine again at 1080p: the frame rate comes back
        let (d, _) = run_sizes(&mut c, &mut p, 10, t, &mut log);
        assert_eq!(d.height, 1080);
        assert!(d.bitrate >= 5_000_000);
    }

    #[test]
    fn the_size_comes_back_only_after_a_long_stretch_with_room() {
        let mut c = RateController::new(cfg_4k(), 20_000_000);
        let mut bad = Path { capacity: 6e6, queue_bits: 0.0, random_loss: 0.0 };
        let mut log = vec![];
        let (_, t) = run_sizes(&mut c, &mut bad, 60, 0, &mut log);
        assert_eq!(c.decision(t).height, 1080);
        log.clear();
        let mut good = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.0 };
        // the bitrate climbs in seconds, but the size waits for room to last
        let (d, t2) = run_sizes(&mut c, &mut good, 15, t, &mut log);
        assert_eq!(d.height, 1080, "not yet: {log:?}");
        assert_eq!(d.bitrate, 40_000_000);
        let (d, _) = run_sizes(&mut c, &mut good, 60, t2, &mut log);
        assert_eq!((d.width, d.height, d.fps), (3840, 2160, 60), "{log:?}");
        assert_eq!(log.iter().map(|l| l.1).collect::<Vec<_>>(), [1440, 2160]);
        assert!(log[0].0 - t >= RES_UP_AFTER, "{log:?}");
        assert!(log[1].0 - log[0].0 >= RES_UP_AFTER, "{log:?}");
    }

    #[test]
    fn a_link_on_the_edge_does_not_flap() {
        // links around the lines where 4K, 1440p and 1080p stop or start being good enough (with the congestion
        // sawtooth that probing a full link brings): at most one way down, and no going back and forth
        for mbps in [7.0, 8.0, 9.0, 10.0, 12.0, 16.0, 20.0, 30.0] {
            let mut c = RateController::new(cfg_4k(), 20_000_000);
            let mut p = Path { capacity: mbps * 1e6, queue_bits: 0.0, random_loss: 0.0 };
            let mut log = vec![];
            let (d, _) = run_sizes(&mut c, &mut p, 600, 0, &mut log);
            eprintln!("{mbps} Mbps: {log:?} -> {d:?}");
            assert!(log.len() <= 2, "{mbps} Mbps: {log:?}");
            assert!(log.windows(2).all(|w| w[1].1 < w[0].1), "{mbps} Mbps, only down: {log:?}");
            for w in log.windows(2) {
                assert!(w[1].0 - w[0].0 >= RES_MIN_GAP, "{log:?}");
            }
        }
        // a link that swings between bad and good every 20 s: the up-steps get rarer instead of following it
        let mut c = RateController::new(cfg_4k(), 20_000_000);
        let mut log = vec![];
        let mut t = 0;
        for i in 0..30 {
            let mut p = Path { capacity: if i % 2 == 0 { 6e6 } else { 900e6 }, queue_bits: 0.0, random_loss: 0.0 };
            t = run_sizes(&mut c, &mut p, 20, t, &mut log).1;
        }
        eprintln!("swinging: {log:?}");
        assert!(log.len() <= 8, "{log:?}");
        for w in log.windows(2) {
            assert!(w[1].0 - w[0].0 >= RES_MIN_GAP, "{log:?}");
        }
    }

    #[test]
    fn a_failed_up_step_makes_the_next_one_wait_longer() {
        let mut c = RateController::new(cfg_4k(), 20_000_000);
        let mut bad = Path { capacity: 6e6, queue_bits: 0.0, random_loss: 0.0 };
        let mut good = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.0 };
        let mut log = vec![];
        let (_, mut t) = run_sizes(&mut c, &mut bad, 40, 0, &mut log);
        assert_eq!(c.decision(t).height, 1080);
        assert_eq!(c.up_wait(), RES_UP_AFTER);
        // room for a while (one step up), then the link falls back right away: that up-step failed
        let mut cycles = vec![];
        for _ in 0..3 {
            log.clear();
            let start = t;
            loop {
                let (d, t2) = run_sizes(&mut c, &mut good, 1, t, &mut log);
                t = t2;
                if d.height > 1080 || t - start > 400_000_000 {
                    break;
                }
            }
            cycles.push(t - start);
            assert!(c.decision(t).height > 1080, "it went up: {log:?}");
            good.queue_bits = 0.0;
            bad.queue_bits = 0.0;
            let (_, t2) = run_sizes(&mut c, &mut bad, 25, t, &mut log);
            t = t2;
            assert_eq!(c.decision(t).height, 1080, "and down again: {log:?}");
        }
        // 15 s, then 45 s, then 120 s (the cap) of room before each up-step
        assert!(cycles[1] >= 3 * RES_UP_AFTER && cycles[1] > cycles[0], "{cycles:?}");
        assert!(cycles[2] >= RES_UP_AFTER_MAX && cycles[2] > cycles[1], "{cycles:?}");
        assert_eq!(c.up_wait(), RES_UP_AFTER_MAX);
        // an up-step that holds a minute is a success: the wait is back to normal
        let (_, t2) = run_sizes(&mut c, &mut good, 200, t, &mut log);
        assert_eq!(c.decision(t2).height, 2160);
        assert_eq!(c.up_wait(), RES_UP_AFTER);
    }

    #[test]
    fn a_stream_at_or_below_1080p_is_never_scaled() {
        for full in [(1920, 1080), (1280, 720), (1366, 768)] {
            let ladder = crate::negotiate::resolution_ladder(full);
            let mut c = RateController::new(RateConfig { ladder, pixels: full.0 * full.1, ..cfg_4k() }, 20_000_000);
            let mut p = Path { capacity: 5.5e6, queue_bits: 0.0, random_loss: 0.0 };
            let mut log = vec![];
            let (d, _) = run_sizes(&mut c, &mut p, 90, 0, &mut log);
            assert!(log.is_empty(), "{full:?}: {log:?}");
            assert_eq!((d.width, d.height), full);
        }
        // and without a ladder (an older receiver, or the setting off) the size is not even named
        let mut c = RateController::new(cfg(), 20_000_000);
        let mut p = Path { capacity: 4e6, queue_bits: 0.0, random_loss: 0.0 };
        let (d, _) = run(&mut c, &mut p, 60, 0);
        assert_eq!((d.width, d.height), (0, 0));
    }

    #[test]
    fn a_forced_size_is_kept_and_a_size_the_encoder_refused_ends_the_steps() {
        let mut c = RateController::new(cfg_4k(), 40_000_000);
        c.force_level(Some(2));
        let mut good = Path { capacity: 900e6, queue_bits: 0.0, random_loss: 0.0 };
        let mut log = vec![];
        let (d, t) = run_sizes(&mut c, &mut good, 60, 0, &mut log);
        assert_eq!(d.height, 1080, "pinned: {log:?}");
        c.force_level(Some(9));
        assert_eq!(c.decision(t).height, 1080, "the last step at most");
        c.force_level(Some(0));
        assert_eq!(c.decision(t).height, 2160);
        c.force_level(None);
        // the encoder could not open 1440p and stayed at 4K: no more steps, even on a bad link
        c.resize_failed((3840, 2160));
        let mut bad = Path { capacity: 6e6, queue_bits: 0.0, random_loss: 0.0 };
        let (d, _) = run_sizes(&mut c, &mut bad, 60, t, &mut log);
        assert_eq!(d.height, 2160);
        assert!(log.is_empty(), "{log:?}");
    }

    #[test]
    fn changing_the_cap_applies_at_once() {
        let mut c = RateController::new(cfg(), 40_000_000);
        c.set_user_limits(10_000_000, None);
        assert_eq!((c.decision(0).bitrate, c.decision(0).fps), (10_000_000, 60));
        // a fixed error correction, and automatic again
        c.set_user_limits(10_000_000, Some(0.2));
        assert_eq!((c.decision(0).bitrate, c.decision(0).fec_ratio), (10_000_000, 0.2));
        // a higher cap is not jumped to: the climb needs good reports
        c.set_user_limits(40_000_000, None);
        assert!(c.decision(0).bitrate <= 12_000_000);
        for i in 1..400u64 {
            c.on_feedback(&Feedback { interval_us: 250_000, recv_bps: 40_000_000, rtt_us: 2_000, ..Default::default() }, i * 250_000);
        }
        assert!(c.decision(100_000_000).bitrate > 30_000_000, "{:?}", c.decision(100_000_000));
        // on a battery's cap the new limit waits behind it and holds when the cap goes
        c.set_power_cap(Some((30, 8_000_000)));
        c.set_user_limits(20_000_000, None);
        assert_eq!((c.decision(0).bitrate, c.decision(0).fps), (8_000_000, 30));
        c.set_power_cap(None);
        assert_eq!((c.decision(0).bitrate, c.decision(0).fps), (20_000_000, 60));
        // below the lowest bitrate there was: that low
        c.set_user_limits(2_000_000, None);
        assert_eq!(c.decision(0).bitrate, 2_000_000);
    }
}
