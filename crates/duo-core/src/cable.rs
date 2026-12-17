//! "Kablolu bağlantı": both computers reach each other through a wired network card of at least 1 Gbit/s (Ethernet,
//! a USB Ethernet adapter, Thunderbolt / USB4 networking). Then the link is not what limits the picture: the bitrate
//! ceiling goes up (up to 150 Mbit/s for 4K), a 60 fps stream may go to 120 fps on a fast screen, and the waits that
//! are there for Wi-Fi (the pacing spread, the receiver's loss deadlines, the sound's jitter buffer) get shorter.
//!
//! Each side finds the card its route to the other one goes through (`GetBestInterface`) and says its speed in its
//! capabilities (`PeerCaps::cable_mbps`, absent = 0 = not wired or not known: older versions are never in cable
//! mode). Wi-Fi always stays on the normal path.
use crate::config::MAX_MBPS;
use crate::frame::AssemblerConfig;

/// A wired card counts from this speed on (bit/s).
pub const MIN_BPS: u64 = 1_000_000_000;
/// IF_TYPE_ETHERNET_CSMACD: Ethernet, USB Ethernet adapters, Thunderbolt and USB4 networking.
pub const IF_ETHERNET: u32 = 6;
/// The default bitrate cap: a user cap below it is a deliberate choice and is kept on a cable too.
pub const DEFAULT_MBPS: u32 = 40;
/// Bits per pixel per frame the cable ceiling allows (4K60 → 150 Mbit/s, 1440p60 → 69, 1080p60 → 40).
const CABLE_BPP: f64 = 0.31;
/// A 60 fps stream goes to 120 fps on a cable only up to this many pixels (2560 × 1600): 4K at 120 fps is too much
/// for most laptops' decoders.
const FAST_FPS_MAX_PIXELS: u64 = 2560 * 1600;

/// Mbit/s of a card when it counts as a cable (else 0): Ethernet type, a real card (or Thunderbolt / USB4 networking,
/// which Windows may not mark as hardware), not a virtual switch or a VPN, and at least 1 Gbit/s both ways. A speed
/// Windows does not know (0 or all ones) does not count.
pub fn wired_mbps(if_type: u32, hardware: bool, description: &str, tx_bps: u64, rx_bps: u64) -> u32 {
    let d = description.to_ascii_lowercase();
    let virtual_card = ["hyper-v", "vethernet", "virtual", "vmware", "virtualbox", "tap-", "wireguard", "wintun", "npcap", "loopback", "vpn", "tunnel"]
        .iter()
        .any(|w| d.contains(w));
    let fast_bus = d.contains("thunderbolt") || d.contains("usb4");
    if if_type != IF_ETHERNET || virtual_card || !(hardware || fast_bus) {
        return 0;
    }
    let known = |b: u64| b != 0 && b != u64::MAX;
    let speed = match (known(tx_bps), known(rx_bps)) {
        (true, true) => tx_bps.min(rx_bps),
        (true, false) => tx_bps,
        (false, true) => rx_bps,
        (false, false) => return 0,
    };
    if speed < MIN_BPS {
        return 0;
    }
    (speed / 1_000_000).min(u32::MAX as u64) as u32
}

/// Cable mode for a session: both sides wired at ≥ 1 Gbit/s. The speed shown is the slower side's (Mbit/s).
pub fn session_cable(local_mbps: u32, remote_mbps: u32) -> Option<u32> {
    let min = (MIN_BPS / 1_000_000) as u32;
    (local_mbps >= min && remote_mbps >= min).then(|| local_mbps.min(remote_mbps))
}

/// The limits of a session (bitrate cap in Mbit/s, frame rate) from the user's and, on a cable, raised:
/// - the bitrate: by the picture's size and frame rate, up to [`MAX_MBPS`] (4K60 → 150), never below the user's cap;
///   a user cap below the default (40) is a choice and is kept;
/// - the frame rate: a 60 fps stream goes to 120 when the receiver's screen shows 100 Hz or more and the picture is
///   at most 2560 × 1600; a deliberate 30 stays 30, 120 stays 120.
pub fn session_limits(cable: bool, user_mbps: u32, user_fps: u32, pixels: u64, display_hz: u32) -> (u32, u32) {
    if !cable {
        return (user_mbps, user_fps);
    }
    let fps = if user_fps == 60 && display_hz >= 100 && pixels <= FAST_FPS_MAX_PIXELS { 120 } else { user_fps };
    let mbps = if user_mbps < DEFAULT_MBPS {
        user_mbps
    } else {
        let by_size = (pixels as f64 * fps.max(1) as f64 * CABLE_BPP / 1e6).round() as u32;
        user_mbps.max(by_size.clamp(DEFAULT_MBPS, MAX_MBPS)).min(MAX_MBPS)
    };
    (mbps, fps)
}

/// How fast the sender's pacing lets a frame out (× the bitrate): on a cable the frame leaves sooner.
pub fn pace_factor(cable: bool) -> f32 {
    if cable {
        3.0
    } else {
        2.0
    }
}

/// The receiver's frame assembly: on a cable, gaps count as lost sooner (shards do not reorder and an RTT is well
/// under a millisecond), so a repair is asked for and a hopeless frame is given up earlier.
pub fn assembler_config(cable: bool) -> AssemblerConfig {
    let d = AssemblerConfig::default();
    if cable {
        AssemblerConfig { reorder_us: 1_000, min_deadline_us: 12_000, max_deadline_us: 60_000, ..d }
    } else {
        d
    }
}

/// What the UI shows: "2,5 Gbit/sn" (Turkish) / "2.5 Gbit/s"; whole numbers without a decimal ("1 Gbit/sn").
pub fn speed_text(mbps: u32, turkish: bool) -> String {
    let g = mbps as f64 / 1000.0;
    let s = if (g - g.round()).abs() < 0.05 { format!("{:.0}", g) } else { format!("{:.1}", g) };
    if turkish {
        format!("{} Gbit/sn", s.replace('.', ","))
    } else {
        format!("{s} Gbit/s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1_000_000_000;

    #[test]
    fn only_a_real_wired_card_of_a_gigabit_or_more_is_a_cable() {
        assert_eq!(wired_mbps(6, true, "Intel(R) Ethernet Controller I225-V", 2_500_000_000, 2_500_000_000), 2500);
        assert_eq!(wired_mbps(6, true, "Realtek PCIe GbE Family Controller", G, G), 1000);
        assert_eq!(wired_mbps(6, true, "Realtek USB GbE Family Controller", G, G), 1000, "a USB Ethernet adapter");
        // 100 Mbit/s (an old switch, a bad cable): the normal path
        assert_eq!(wired_mbps(6, true, "Realtek PCIe GbE Family Controller", 100_000_000, 100_000_000), 0);
        // Wi-Fi, even a fast one
        assert_eq!(wired_mbps(71, true, "Intel(R) Wi-Fi 6E AX211 160MHz", 2_400_000_000, 2_400_000_000), 0);
        // Thunderbolt / USB4 networking: counted even when Windows does not mark it as hardware
        assert_eq!(wired_mbps(6, false, "Thunderbolt(TM) Networking", 10 * G, 10 * G), 10_000);
        assert_eq!(wired_mbps(6, false, "USB4(TM) P2P Network Adapter", 20 * G, 20 * G), 20_000);
        // virtual switches, VPNs, loopback: never
        assert_eq!(wired_mbps(6, false, "Hyper-V Virtual Ethernet Adapter", 10 * G, 10 * G), 0);
        assert_eq!(wired_mbps(6, true, "vEthernet (WSL)", 10 * G, 10 * G), 0);
        assert_eq!(wired_mbps(6, false, "Realtek PCIe GbE Family Controller", G, G), 0, "not a hardware card");
        assert_eq!(wired_mbps(53, true, "WireGuard Tunnel", 10 * G, 10 * G), 0);
        assert_eq!(wired_mbps(24, true, "Software Loopback Interface 1", 1_073_741_824, 1_073_741_824), 0);
        // the slower direction counts; an unknown one is left out; nothing known: no
        assert_eq!(wired_mbps(6, true, "Ethernet", 2_500_000_000, G), 1000);
        assert_eq!(wired_mbps(6, true, "Ethernet", u64::MAX, G), 1000);
        assert_eq!(wired_mbps(6, true, "Ethernet", 0, u64::MAX), 0);
    }

    #[test]
    fn cable_mode_needs_both_sides() {
        assert_eq!(session_cable(2500, 1000), Some(1000));
        assert_eq!(session_cable(10_000, 2500), Some(2500));
        assert_eq!(session_cable(2500, 0), None, "the other side on Wi-Fi, or an older version");
        assert_eq!(session_cable(0, 0), None);
        assert_eq!(session_cable(999, 1000), None);
    }

    #[test]
    fn a_cable_raises_the_ceiling_by_the_size_and_keeps_deliberate_choices() {
        const P4K: u64 = 3840 * 2160;
        const P1440: u64 = 2560 * 1440;
        const P1080: u64 = 1920 * 1080;
        // Wi-Fi / no cable: exactly the user's
        assert_eq!(session_limits(false, 40, 60, P4K, 144), (40, 60));
        // 4K60 on a cable: 150 Mbit/s, the frame rate kept (4K120 is too much for a laptop decoder)
        assert_eq!(session_limits(true, 40, 60, P4K, 144), (150, 60));
        // 1440p on a 144 Hz screen: 120 fps and a ceiling for it
        assert_eq!(session_limits(true, 40, 60, P1440, 144), (137, 120));
        // 1440p on a 60 Hz screen: 60 fps, ~69 Mbit/s
        assert_eq!(session_limits(true, 40, 60, P1440, 60), (69, 60));
        // 1080p60: the default is already enough
        assert_eq!(session_limits(true, 40, 60, P1080, 60), (40, 60));
        // the user's own higher cap stays when it is above what the size needs
        assert_eq!(session_limits(true, 80, 60, P1080, 60), (80, 60));
        assert_eq!(session_limits(true, 150, 120, P1080, 60), (150, 120));
        // deliberate low choices are kept: 20 Mbit/s, 30 fps
        assert_eq!(session_limits(true, 20, 60, P4K, 60), (20, 60));
        assert_eq!(session_limits(true, 40, 30, P1440, 144), (40, 30));
        // never above the app's maximum
        for (px, hz) in [(P4K, 240), (7680 * 4320, 60), (P1440, 240)] {
            let (m, f) = session_limits(true, 150, 120, px, hz);
            assert!(m <= MAX_MBPS && f <= 120, "{m} {f}");
        }
    }

    #[test]
    fn a_cable_shortens_the_waits() {
        assert!(pace_factor(true) > pace_factor(false));
        let (c, w) = (assembler_config(true), assembler_config(false));
        assert_eq!(w, AssemblerConfig::default(), "Wi-Fi stays on the normal path");
        assert!(c.reorder_us < w.reorder_us && c.min_deadline_us < w.min_deadline_us && c.max_deadline_us < w.max_deadline_us);
        assert!(c.nack && c.max_frames == w.max_frames);
    }

    #[test]
    fn speed_texts() {
        assert_eq!(speed_text(2500, true), "2,5 Gbit/sn");
        assert_eq!(speed_text(2500, false), "2.5 Gbit/s");
        assert_eq!(speed_text(1000, true), "1 Gbit/sn");
        assert_eq!(speed_text(10_000, false), "10 Gbit/s");
    }
}
