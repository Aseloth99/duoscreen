//! "Sesi Diğer Bilgisayarda Çal": the sound's rules that do not touch Windows.
//!
//! The sender captures what its speakers play (WASAPI loopback), cuts it into 10 ms frames of 48 kHz stereo, encodes
//! each with Opus (~128 kbit/s) and sends it over the session's encrypted media channel (`proto::Media::Audio`).
//! Every packet also carries the frame before it, so a single lost packet (Wi-Fi) costs nothing; the receiver keeps a
//! small jitter buffer ([`JitterBuffer`], 40-80 ms, shorter on a cable) and plays it on its default device. Its
//! depth follows the picture's delay roughly ([`target_ms`]), so the sound does not run ahead of the picture.
use std::collections::BTreeMap;

use crate::crypto::MEDIA_OVERHEAD;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
pub const FRAME_MS: u32 = 10;
/// Samples per channel in a frame.
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE / 1000 * FRAME_MS) as usize;
/// Opus bitrate (stereo).
pub const BITRATE: u32 = 128_000;
/// Largest encoded frame (bytes): a packet with two frames stays well inside one media packet.
pub const MAX_FRAME_BYTES: usize = 480;
/// Header of an audio packet after the kind byte: flags, sequence, capture time, the first frame's length.
pub const AUDIO_HDR: usize = 1 + 4 + 8 + 2;

/// What the sound takes on the wire (bit/s): two copies of every frame, 100 packets a second with their headers. The
/// rate controller keeps it out of the video's budget.
pub fn reserved_bps() -> u32 {
    let pps = 1000 / FRAME_MS;
    let per_packet = 28 + 1 + AUDIO_HDR + MEDIA_OVERHEAD;
    2 * BITRATE + pps * per_packet as u32 * 8
}

/// The jitter buffer's depth (ms): enough for the network's jitter, at least `min` (40 ms; 20 on a cable), and towards
/// the picture's delay so the sound does not run ahead of it (the rest of the sound's way, capture, encoding and the
/// device, takes about [`PIPE_MS`]); at most `max` (80 ms; 50 on a cable): a slow picture is not waited for at any price.
pub fn target_ms(video_latency_ms: f64, jitter_ms: f64, cable: bool) -> u32 {
    let (min, max) = if cable { (20.0, 50.0) } else { (40.0, 80.0) };
    let need = 3.0 * jitter_ms.max(0.0) + 10.0;
    let lip = if video_latency_ms > 0.0 { video_latency_ms - PIPE_MS } else { 0.0 };
    need.max(lip).max(min).min(max).round() as u32
}

/// The sound's own delay besides the jitter buffer: a capture period, the frame, the device's buffer.
pub const PIPE_MS: f64 = 25.0;

/// Frames for a depth in ms (at least one).
pub fn frames_for_ms(ms: u32) -> usize {
    (ms.div_ceil(FRAME_MS)).max(1) as usize
}

/// What the player gets for the next 10 ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pull {
    /// The frame (Opus bytes).
    Frame(Vec<u8>),
    /// It is missing but the stream goes on: the decoder fills the gap (packet loss concealment).
    Conceal,
    /// Nothing to play (not started, or the stream stopped): silence while the buffer fills again.
    Silence,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitterStats {
    /// Frames that arrived (once each, from either copy).
    pub received: u64,
    /// ... of them from the copy in the next packet (the first was lost).
    pub recovered: u64,
    pub played: u64,
    /// Frames the decoder had to make up.
    pub concealed: u64,
    /// Arrived after their turn.
    pub late: u64,
    /// Dropped to keep the delay down (the two computers' clocks drift apart, or a burst came in).
    pub trimmed: u64,
    /// The buffer ran dry and filled up again.
    pub underruns: u64,
    /// The newest frame number seen + 1 (how many the sender sent, as far as is known here).
    pub newest: u32,
}

/// A missing frame is made up this many times in a row at most; then the stream counts as stopped.
const MAX_CONCEAL_RUN: u32 = 3;
/// The buffer may hold this many frames above its depth before the oldest are dropped.
const SLACK_FRAMES: usize = 3;

/// The receiver's jitter buffer, in frames of 10 ms numbered by the sender.
#[derive(Debug, Clone)]
pub struct JitterBuffer {
    frames: BTreeMap<u32, Vec<u8>>,
    /// The frame to play next; None = waiting for the buffer to fill.
    next: Option<u32>,
    target: usize,
    conceal_run: u32,
    pub stats: JitterStats,
}

impl JitterBuffer {
    pub fn new(target_frames: usize) -> JitterBuffer {
        JitterBuffer { frames: BTreeMap::new(), next: None, target: target_frames.max(1), conceal_run: 0, stats: JitterStats::default() }
    }

    pub fn target(&self) -> usize {
        self.target
    }

    pub fn set_target(&mut self, frames: usize) {
        self.target = frames.max(1);
    }

    /// Frames waiting.
    pub fn buffered(&self) -> usize {
        self.frames.len()
    }

    /// A frame from its own packet (`redundant` = false) or the copy in the packet after it (true).
    pub fn push(&mut self, seq: u32, data: &[u8], redundant: bool) {
        if data.is_empty() {
            return;
        }
        self.stats.newest = self.stats.newest.max(seq.saturating_add(1));
        if self.next.is_some_and(|n| seq < n) {
            if !redundant {
                self.stats.late += 1;
            }
            return;
        }
        if self.frames.contains_key(&seq) {
            return;
        }
        // far away from what is playing (the sender started anew): a new start
        if let Some(n) = self.next {
            if seq > n.saturating_add(1000) {
                self.frames.clear();
                self.next = None;
            }
        }
        self.frames.insert(seq, data.to_vec());
        self.stats.received += 1;
        if redundant {
            self.stats.recovered += 1;
        }
        // memory bound: never more than a second
        while self.frames.len() > 100 {
            self.frames.pop_first();
            self.stats.trimmed += 1;
        }
    }

    /// The next 10 ms.
    pub fn pull(&mut self) -> Pull {
        let n = match self.next {
            Some(n) => n,
            None => {
                if self.frames.len() < self.target {
                    return Pull::Silence;
                }
                let Some((&first, _)) = self.frames.first_key_value() else { return Pull::Silence };
                first
            }
        };
        if let Some(d) = self.frames.remove(&n) {
            self.next = Some(n.wrapping_add(1));
            self.conceal_run = 0;
            self.stats.played += 1;
            // the delay must not grow: drop the oldest frames above the depth (+ slack)
            if self.frames.len() > self.target + SLACK_FRAMES {
                while self.frames.len() > self.target {
                    if let Some((k, _)) = self.frames.pop_first() {
                        self.next = Some(k.wrapping_add(1));
                        self.stats.trimmed += 1;
                    }
                }
            }
            return Pull::Frame(d);
        }
        match self.frames.first_key_value().map(|(k, _)| *k) {
            // later frames are here: this one is lost
            Some(first) if first > n => {
                if first - n > 2 * self.target as u32 + MAX_CONCEAL_RUN {
                    // a long gap (the sender had nothing to send for a while): go on from what is here
                    self.next = Some(first);
                    self.conceal_run = 0;
                    return self.pull();
                }
                self.next = Some(n.wrapping_add(1));
                self.conceal_run += 1;
                self.stats.concealed += 1;
                Pull::Conceal
            }
            _ => {
                // nothing after it: made up a few times (a late packet), then the buffer fills again
                self.conceal_run += 1;
                if self.conceal_run > MAX_CONCEAL_RUN {
                    self.next = None;
                    self.conceal_run = 0;
                    self.stats.underruns += 1;
                    return Pull::Silence;
                }
                self.next = Some(n.wrapping_add(1));
                self.stats.concealed += 1;
                Pull::Conceal
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------ format conversion

/// Turns a device's format (any rate, any channel count, interleaved f32) into 48 kHz stereo and back, for devices
/// that refuse the automatic conversion. Channels: mono is doubled, more than two keep the front left and right.
/// Linear interpolation (good enough for a monitor's speakers; the usual case needs no conversion at all).
#[derive(Debug, Clone)]
pub struct Converter {
    in_rate: u32,
    in_ch: usize,
    out_rate: u32,
    out_ch: usize,
    /// Position of the next output frame in input frames (fraction kept across calls).
    pos: f64,
    /// The last input frame of the previous call (interpolation across calls), as stereo.
    last: [f32; 2],
}

impl Converter {
    pub fn new(in_rate: u32, in_ch: usize, out_rate: u32, out_ch: usize) -> Converter {
        Converter { in_rate: in_rate.max(1), in_ch: in_ch.max(1), out_rate: out_rate.max(1), out_ch: out_ch.max(1), pos: 0.0, last: [0.0; 2] }
    }

    pub fn is_identity(&self) -> bool {
        self.in_rate == self.out_rate && self.in_ch == self.out_ch
    }

    fn stereo(frame: &[f32]) -> [f32; 2] {
        match frame.len() {
            0 => [0.0; 2],
            1 => [frame[0]; 2],
            _ => [frame[0], frame[1]],
        }
    }

    /// Converts interleaved `input`; appends to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        let frames: Vec<[f32; 2]> = input.chunks_exact(self.in_ch).map(Self::stereo).collect();
        let step = self.in_rate as f64 / self.out_rate as f64;
        // input frame i is at position i; `last` (the previous call's final frame) is at -1
        let at = |i: isize, frames: &[[f32; 2]], last: [f32; 2]| if i < 0 { last } else { frames[i as usize] };
        let n = frames.len() as f64;
        while self.pos < n - 1.0 + 1e-9 || (frames.len() == 1 && self.pos <= 0.0) {
            let i = self.pos.floor() as isize;
            let f = (self.pos - i as f64) as f32;
            let a = at(i, &frames, self.last);
            let b = at((i + 1).min(frames.len() as isize - 1), &frames, self.last);
            let s = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];
            match self.out_ch {
                1 => out.push((s[0] + s[1]) * 0.5),
                c => {
                    out.push(s[0]);
                    out.push(s[1]);
                    out.extend(std::iter::repeat_n(0.0, c - 2));
                }
            }
            self.pos += step;
            if frames.len() == 1 {
                break;
            }
        }
        if let Some(l) = frames.last() {
            self.last = *l;
            self.pos -= n;
        }
    }
}

// ------------------------------------------------------------------------------------------------ test signals

/// A stereo sine (interleaved): left at `freq`, right at `freq` too (same phase), level `amp` (0..1).
pub fn sine(freq: f64, amp: f32, frames: usize, start_frame: u64) -> Vec<f32> {
    let mut v = Vec::with_capacity(frames * CHANNELS);
    for i in 0..frames as u64 {
        let t = (start_frame + i) as f64 / SAMPLE_RATE as f64;
        let s = (2.0 * std::f64::consts::PI * freq * t).sin() as f32 * amp;
        v.push(s);
        v.push(s);
    }
    v
}

/// Root mean square of one channel of interleaved stereo.
pub fn rms(interleaved: &[f32], channel: usize) -> f64 {
    let xs: Vec<f64> = interleaved.iter().skip(channel).step_by(CHANNELS).map(|s| *s as f64).collect();
    if xs.is_empty() {
        return 0.0;
    }
    (xs.iter().map(|x| x * x).sum::<f64>() / xs.len() as f64).sqrt()
}

/// The frequency of a sine in one channel, from its upward zero crossings (interpolated); 0 when there are none.
pub fn frequency(interleaved: &[f32], channel: usize) -> f64 {
    let xs: Vec<f64> = interleaved.iter().skip(channel).step_by(CHANNELS).map(|s| *s as f64).collect();
    let mut crossings = vec![];
    for i in 1..xs.len() {
        if xs[i - 1] < 0.0 && xs[i] >= 0.0 {
            let f = xs[i - 1] / (xs[i - 1] - xs[i]);
            crossings.push(i as f64 - 1.0 + f);
        }
    }
    if crossings.len() < 2 {
        return 0.0;
    }
    let periods = (crossings.len() - 1) as f64;
    SAMPLE_RATE as f64 * periods / (crossings[crossings.len() - 1] - crossings[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_and_the_depths() {
        assert_eq!(FRAME_SAMPLES, 480);
        let r = reserved_bps();
        assert!((256_000..400_000).contains(&r), "{r}");
        // a clean LAN: the minimum; a slow picture pulls the sound back, up to the maximum
        assert_eq!(target_ms(0.0, 1.0, false), 40);
        assert_eq!(target_ms(30.0, 1.0, false), 40);
        assert_eq!(target_ms(90.0, 1.0, false), 65);
        assert_eq!(target_ms(400.0, 1.0, false), 80);
        // a jittery Wi-Fi needs more
        assert_eq!(target_ms(30.0, 20.0, false), 70);
        // a cable: shorter both ways
        assert_eq!(target_ms(0.0, 0.2, true), 20);
        assert_eq!(target_ms(400.0, 0.2, true), 50);
        assert_eq!(frames_for_ms(40), 4);
        assert_eq!(frames_for_ms(45), 5);
        assert_eq!(frames_for_ms(0), 1);
    }

    fn fill(j: &mut JitterBuffer, seqs: impl IntoIterator<Item = u32>) {
        for s in seqs {
            j.push(s, &[s as u8, 1], false);
        }
    }

    fn played(p: Pull) -> Option<u8> {
        match p {
            Pull::Frame(d) => Some(d[0]),
            _ => None,
        }
    }

    #[test]
    fn waits_for_its_depth_then_plays_in_order() {
        let mut j = JitterBuffer::new(4);
        fill(&mut j, [10, 11, 12]);
        assert_eq!(j.pull(), Pull::Silence, "not yet four frames");
        // out of order arrival is fine
        fill(&mut j, [14, 13]);
        for want in 10..=14 {
            assert_eq!(played(j.pull()), Some(want));
        }
        assert_eq!(j.stats.played, 5);
    }

    #[test]
    fn a_lost_frame_is_concealed_and_the_copy_in_the_next_packet_saves_it() {
        let mut j = JitterBuffer::new(2);
        fill(&mut j, [0, 1, 3, 4]);
        assert_eq!(played(j.pull()), Some(0));
        assert_eq!(played(j.pull()), Some(1));
        assert_eq!(j.pull(), Pull::Conceal, "2 never came");
        assert_eq!(played(j.pull()), Some(3));
        // 6 lost, its copy rides in 7's packet
        j.push(5, &[5], false);
        j.push(7, &[7], false);
        j.push(6, &[6], true);
        assert_eq!(played(j.pull()), Some(4));
        assert_eq!(played(j.pull()), Some(5));
        assert_eq!(played(j.pull()), Some(6));
        assert_eq!(played(j.pull()), Some(7));
        assert_eq!((j.stats.concealed, j.stats.recovered), (1, 1));
        // a copy of a frame already here changes nothing; a frame after its turn is late
        j.push(7, &[9], true);
        j.push(3, &[3], false);
        assert_eq!(j.stats.late, 1);
    }

    #[test]
    fn a_dry_buffer_conceals_a_little_then_fills_again() {
        let mut j = JitterBuffer::new(3);
        fill(&mut j, [0, 1, 2]);
        for _ in 0..3 {
            assert!(played(j.pull()).is_some());
        }
        // the sender stops (nothing plays on it)
        for _ in 0..MAX_CONCEAL_RUN {
            assert_eq!(j.pull(), Pull::Conceal);
        }
        assert_eq!(j.pull(), Pull::Silence);
        assert_eq!(j.stats.underruns, 1);
        // the sound comes back (numbers go on): the buffer fills to its depth first
        fill(&mut j, [3, 4]);
        assert_eq!(j.pull(), Pull::Silence);
        fill(&mut j, [5]);
        assert_eq!(played(j.pull()), Some(3));
    }

    #[test]
    fn the_delay_never_grows_past_its_depth() {
        // the sender's clock runs a little fast: frames pile up; the buffer drops the oldest to stay near its depth
        let mut j = JitterBuffer::new(4);
        let mut seq = 0u32;
        let mut max_buffered = 0;
        for tick in 0..2000u32 {
            j.push(seq, &[1], false);
            seq += 1;
            if tick % 50 == 0 {
                j.push(seq, &[1], false);
                seq += 1;
            }
            let _ = j.pull();
            max_buffered = max_buffered.max(j.buffered());
        }
        assert!(max_buffered <= 4 + SLACK_FRAMES + 1, "{max_buffered}");
        assert!(j.stats.trimmed > 0);
        assert_eq!(j.stats.concealed, 0);
        // a long silence on the sender (numbers jump): it goes on from what came
        let mut j = JitterBuffer::new(2);
        fill(&mut j, [0, 1]);
        assert!(played(j.pull()).is_some());
        fill(&mut j, [500, 501]);
        assert_eq!(played(j.pull()), Some(1));
        assert_eq!(played(j.pull()), Some((500 % 256) as u8));
    }

    #[test]
    fn conversion_keeps_the_tone() {
        // 44.1 kHz 6-channel device -> 48 kHz stereo: the frequency and the level stay
        let mut c = Converter::new(44_100, 6, 48_000, 2);
        let mut out = vec![];
        let mut t = 0u64;
        for _ in 0..50 {
            let mut chunk = Vec::with_capacity(441 * 6);
            for i in 0..441u64 {
                let s = (2.0 * std::f64::consts::PI * 1000.0 * (t + i) as f64 / 44_100.0).sin() as f32 * 0.5;
                chunk.extend_from_slice(&[s, s, 0.0, 0.0, 0.0, 0.0]);
            }
            t += 441;
            c.process(&chunk, &mut out);
        }
        let frames = out.len() / 2;
        assert!((frames as i64 - 24_000).abs() <= 2, "{frames}");
        assert!((frequency(&out, 0) - 1000.0).abs() < 2.0, "{}", frequency(&out, 0));
        assert!((rms(&out, 1) - 0.5 / 2f64.sqrt()).abs() < 0.01);
        // and back: 48 kHz stereo -> a 44.1 kHz mono device
        let mut back = Converter::new(48_000, 2, 44_100, 1);
        let mut m = vec![];
        back.process(&sine(500.0, 0.25, 4800, 0), &mut m);
        assert!((m.len() as i64 - 4410).abs() <= 2, "{}", m.len());
        let as_stereo: Vec<f32> = m.iter().flat_map(|s| [*s, *s]).collect();
        let f = frequency(&as_stereo, 0) * 44_100.0 / 48_000.0;
        assert!((f - 500.0).abs() < 2.0, "{f}");
        assert!(Converter::new(48_000, 2, 48_000, 2).is_identity());
    }

    #[test]
    fn the_test_signal_measures_itself() {
        let s = sine(1000.0, 0.5, 4800, 0);
        assert!((frequency(&s, 0) - 1000.0).abs() < 0.5);
        assert!((rms(&s, 0) - 0.5 / 2f64.sqrt()).abs() < 0.001);
        assert_eq!(frequency(&[0.0; 100], 0), 0.0);
    }
}
