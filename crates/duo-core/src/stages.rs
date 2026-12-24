//! Where the picture's delay comes from: preparing it (capture, encoding), the network, decoding, and waiting for the
//! screen. Each side measures its own half on its own clock; the two halves meet in the once-a-second statistics.
use serde::Serialize;

use crate::Micros;

/// The parts of the delay from capture to screen, averaged over the last second with a moving picture.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stages {
    /// Both halves arrived (an older version on the other side sends none).
    pub known: bool,
    /// The sharing computer: from the new image to the encoded frame.
    pub prepare_ms: f64,
    /// Sending, travelling and repairing: from the encoded frame to its last packet over there.
    pub network_ms: f64,
    /// The second computer: waiting for the decoder and decoding.
    pub decode_ms: f64,
    /// Waiting for the screen's next refresh.
    pub show_ms: f64,
}

impl Stages {
    /// `encode_ms` is the sender's, the others the receiver's (`arrive_ms` counts from the capture, with the clocks
    /// matched). A clock offset that is a little off must not give a negative network time.
    pub fn new(encode_ms: f64, arrive_ms: f64, decode_ms: f64, show_ms: f64) -> Stages {
        if !(encode_ms > 0.0 && arrive_ms > 0.0) {
            return Stages::default();
        }
        Stages {
            known: true,
            prepare_ms: encode_ms.min(arrive_ms),
            network_ms: (arrive_ms - encode_ms).max(0.0),
            decode_ms: decode_ms.max(0.0),
            show_ms: show_ms.max(0.0),
        }
    }

    pub fn total_ms(&self) -> f64 {
        self.prepare_ms + self.network_ms + self.decode_ms + self.show_ms
    }

    pub fn rounded(self) -> Stages {
        let r = |v: f64| (v * 10.0).round() / 10.0;
        Stages { known: self.known, prepare_ms: r(self.prepare_ms), network_ms: r(self.network_ms), decode_ms: r(self.decode_ms), show_ms: r(self.show_ms) }
    }
}

/// Finds pictures that came late enough to see it as a hitch: 100 ms or more, and well above what is usual on this
/// connection (an internet path is always slower than the one at home).
#[derive(Debug, Clone, Copy, Default)]
pub struct LateWatch {
    usual_us: f64,
}

const LATE_MIN_US: f64 = 100_000.0;
const LATE_FACTOR: f64 = 2.5;

impl LateWatch {
    pub fn is_late(&mut self, latency: Micros) -> bool {
        let l = latency as f64;
        if self.usual_us <= 0.0 {
            self.usual_us = l;
            return false;
        }
        let late = l >= LATE_MIN_US.max(self.usual_us * LATE_FACTOR);
        // a late one moves the usual value only a little: a run of them is still a run of late pictures
        self.usual_us += (l - self.usual_us) * if late { 0.002 } else { 0.02 };
        late
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_halves_make_the_whole_delay() {
        let s = Stages::new(6.0, 10.5, 4.0, 7.5);
        assert!(s.known);
        assert_eq!((s.prepare_ms, s.network_ms, s.decode_ms, s.show_ms), (6.0, 4.5, 4.0, 7.5));
        assert!((s.total_ms() - 22.0).abs() < 1e-9);
        // the clocks of the two computers are matched to about half a round trip: never a negative network
        let s = Stages::new(6.0, 5.2, 4.0, 7.5);
        assert_eq!((s.prepare_ms, s.network_ms), (5.2, 0.0));
        // an older version on the other side: nothing is made up
        assert_eq!(Stages::new(0.0, 10.0, 4.0, 7.5), Stages::default());
        assert_eq!(Stages::new(6.0, 0.0, 4.0, 7.5), Stages::default());
        assert_eq!(Stages::new(6.04, 10.55, 4.0, 7.449).rounded().show_ms, 7.4);
    }

    #[test]
    fn a_late_picture_is_late_for_its_own_connection() {
        let mut w = LateWatch::default();
        for _ in 0..200 {
            assert!(!w.is_late(20_000));
        }
        assert!(!w.is_late(80_000), "under 100 ms nobody sees it");
        assert!(w.is_late(130_000));
        for _ in 0..30 {
            assert!(w.is_late(400_000), "a run of them stays late");
        }
        // over the internet 110 ms is normal
        let mut w = LateWatch::default();
        for _ in 0..200 {
            assert!(!w.is_late(110_000));
        }
        assert!(!w.is_late(200_000) && w.is_late(320_000));
    }
}
