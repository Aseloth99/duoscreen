//! Codec and size choice from both sides' capabilities.
use crate::config::CodecPref;
use crate::proto::{Codec, CodecSupport};

/// i18n keys the UI translates (`session.codecNote`).
pub const NOTE_SHARP_ACTIVE: &str = "sharpActive";
pub const NOTE_SHARP_PEER_CANNOT: &str = "sharpPeerCannot";
pub const NOTE_SHARP_LOCAL_CANNOT: &str = "sharpLocalCannot";
pub const NOTE_SHARP_OFF: &str = "sharpOff";
/// "Automatic" chose Keskin Yazı: both sides do HEVC 4:4:4 in hardware.
pub const NOTE_SHARP_AUTO: &str = "sharpAuto";
/// "Automatic" went back to H.264: HEVC 4:4:4 failed on the other computer earlier in this run.
pub const NOTE_SHARP_AUTO_FAILED: &str = "sharpAutoFailed";
/// The user chose H.264.
pub const NOTE_H264_CHOSEN: &str = "h264Chosen";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecChoice {
    pub codec: Codec,
    pub note: &'static str,
    /// The receiver decodes it on its GPU.
    pub hardware_decode: bool,
}

fn find(list: &[CodecSupport], c: Codec) -> Option<&CodecSupport> {
    // a hardware entry wins over a software one
    list.iter().filter(|s| s.codec == c).max_by_key(|s| s.hardware)
}

/// "Keskin Yazı" (HEVC 4:4:4) when the user wants it and both sides can, or by itself ("Automatic") when both sides
/// do it in hardware (a software 4:4:4 decoder is too slow to pick unasked); otherwise H.264 (every Windows PC
/// decodes it). `auto_sharp_failed`: 4:4:4 already failed on this receiver in this run, so "Automatic" stays on
/// H.264. Returns None when no common codec exists (the receiver has no H.264 decoder at all).
pub fn choose_codec(pref: CodecPref, encoders: &[CodecSupport], decoders: &[CodecSupport]) -> Option<CodecChoice> {
    choose_codec_with(pref, encoders, decoders, false)
}

pub fn choose_codec_with(pref: CodecPref, encoders: &[CodecSupport], decoders: &[CodecSupport], auto_sharp_failed: bool) -> Option<CodecChoice> {
    let h264 = |note: &'static str| {
        let d = find(decoders, Codec::H264)?;
        find(encoders, Codec::H264)?;
        Some(CodecChoice { codec: Codec::H264, note, hardware_decode: d.hardware })
    };
    match pref {
        CodecPref::H264 => return h264(NOTE_H264_CHOSEN),
        CodecPref::Auto => {
            let enc = find(encoders, Codec::Hevc444).filter(|e| e.hardware);
            let dec = find(decoders, Codec::Hevc444).filter(|d| d.hardware);
            if enc.is_some() && dec.is_some() && !auto_sharp_failed {
                return Some(CodecChoice { codec: Codec::Hevc444, note: NOTE_SHARP_AUTO, hardware_decode: true });
            }
            return h264(if auto_sharp_failed && enc.is_some() && dec.is_some() { NOTE_SHARP_AUTO_FAILED } else { NOTE_SHARP_OFF });
        }
        CodecPref::Sharp => {}
    }
    if pref == CodecPref::Sharp {
        let enc = find(encoders, Codec::Hevc444);
        let dec = find(decoders, Codec::Hevc444);
        match (enc, dec) {
            (Some(_), Some(d)) => {
                return Some(CodecChoice { codec: Codec::Hevc444, note: NOTE_SHARP_ACTIVE, hardware_decode: d.hardware })
            }
            (None, _) => {
                return find(decoders, Codec::H264).filter(|_| find(encoders, Codec::H264).is_some()).map(|d| CodecChoice {
                    codec: Codec::H264,
                    note: NOTE_SHARP_LOCAL_CANNOT,
                    hardware_decode: d.hardware,
                })
            }
            (Some(_), None) => {
                return find(decoders, Codec::H264).filter(|_| find(encoders, Codec::H264).is_some()).map(|d| CodecChoice {
                    codec: Codec::H264,
                    note: NOTE_SHARP_PEER_CANNOT,
                    hardware_decode: d.hardware,
                })
            }
        }
    }
    let d = find(decoders, Codec::H264)?;
    find(encoders, Codec::H264)?;
    Some(CodecChoice { codec: Codec::H264, note: NOTE_SHARP_OFF, hardware_decode: d.hardware })
}

/// Stream size: the source scaled down (never up) to fit the user's cap and the decoder's limit, aspect kept,
/// even numbers (4:2:0 needs them).
pub fn stream_size(src: (u32, u32), user_cap: (u32, u32), decoder_max: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (src.0.max(2), src.1.max(2));
    let cap_w = [user_cap.0, decoder_max.0].into_iter().filter(|v| *v > 0).min().unwrap_or(sw);
    let cap_h = [user_cap.1, decoder_max.1].into_iter().filter(|v| *v > 0).min().unwrap_or(sh);
    let scale = (cap_w as f64 / sw as f64).min(cap_h as f64 / sh as f64).min(1.0);
    let w = ((sw as f64 * scale).round() as u32).max(2) & !1;
    let h = ((sh as f64 * scale).round() as u32).max(2) & !1;
    (w, h)
}

/// "Ekran Boyutu": the extended screen a receiver with a `native` monitor asks for when its user chose `size` (the
/// shorter side, see `config::SCREEN_SIZES`): the monitor's aspect ratio at that size, even numbers. None = the
/// monitor's own size (0, or a choice not smaller than the monitor).
pub fn sized_screen(native: (u32, u32), size: u32) -> Option<(u32, u32)> {
    let (w, h) = native;
    let short = w.min(h);
    if size == 0 || w == 0 || h == 0 || size >= short {
        return None;
    }
    let s = size as f64 / short as f64;
    let even = |v: u32| ((v as f64 * s).round() as u32).max(2) & !1;
    Some((even(w), even(h)))
}

/// The screen a sender makes and sizes the stream for: the receiver's monitor, or the smaller screen its user asked
/// for ("Ekran Boyutu", `want`), never larger than the monitor and with its refresh rate. `display` = (w, h, hz).
pub fn target_screen(display: Option<(u32, u32, u32)>, want: (u32, u32)) -> Option<(u32, u32, u32)> {
    let (w, h, hz) = display?;
    if want.0 >= 640 && want.1 >= 360 && want.0 <= w && want.1 <= h && (want.0, want.1) != (w, h) {
        return Some((want.0 & !1, want.1 & !1, hz));
    }
    Some((w, h, hz))
}

/// The steps the stream's size may go down to when the link is bad ("Bağlantı kötüyse çözünürlüğü düşür").
pub const LADDER_STEPS: [u32; 3] = [2160, 1440, 1080];

/// Stream sizes for a bad link, largest first: the negotiated size, then 2160p, 1440p and 1080p below it, each
/// at least 10 % smaller than the one before (2304p -> 1440p, not 2160p). "1080p" counts by the shorter side (a
/// portrait monitor too); the aspect ratio is kept and both numbers are even. Never below 1080p: a stream at or
/// below 1080p has only itself.
pub fn resolution_ladder(full: (u32, u32)) -> Vec<(u32, u32)> {
    let (w, h) = (full.0.max(2) & !1, full.1.max(2) & !1);
    let short = w.min(h);
    let mut out = vec![(w, h)];
    let mut last = short;
    for p in LADDER_STEPS {
        if p as f64 <= last as f64 * 0.9 {
            let s = p as f64 / short as f64;
            let even = |v: u32| ((v as f64 * s).round() as u32).max(2) & !1;
            out.push((even(w), even(h)));
            last = p;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(codec: Codec, hw: bool) -> CodecSupport {
        CodecSupport { codec, hardware: hw, max_width: 4096, max_height: 2304, name: String::new() }
    }

    #[test]
    fn a_smaller_screen_keeps_the_monitors_shape() {
        // a 2880x1620 laptop asking for 1080p: 1920x1080
        assert_eq!(sized_screen((2880, 1620), 1080), Some((1920, 1080)));
        assert_eq!(sized_screen((2880, 1620), 1440), Some((2560, 1440)));
        // 16:10 and a portrait monitor keep their shape (by the shorter side)
        assert_eq!(sized_screen((2560, 1600), 1200), Some((1920, 1200)));
        assert_eq!(sized_screen((2560, 1600), 1080), Some((1728, 1080)));
        assert_eq!(sized_screen((1600, 2560), 1200), Some((1200, 1920)));
        // its own size, or not smaller: nothing to ask for
        assert_eq!(sized_screen((1920, 1080), 0), None);
        assert_eq!(sized_screen((1920, 1080), 1080), None);
        assert_eq!(sized_screen((1920, 1080), 1440), None);
        assert_eq!(sized_screen((0, 0), 1080), None);
        // odd results become even (4:2:0)
        let (w, h) = sized_screen((1366, 768), 720).unwrap();
        assert!(w % 2 == 0 && h % 2 == 0 && h == 720, "{w}x{h}");
    }

    #[test]
    fn the_sender_follows_the_asked_size_only_within_the_monitor() {
        let d = Some((2880, 1620, 120));
        assert_eq!(target_screen(d, (1920, 1080)), Some((1920, 1080, 120)));
        // nothing asked (an older receiver, or its own size): the monitor
        assert_eq!(target_screen(d, (0, 0)), Some((2880, 1620, 120)));
        assert_eq!(target_screen(d, (2880, 1620)), Some((2880, 1620, 120)));
        // nonsense is not followed: larger than the monitor, tiny, or no monitor at all
        assert_eq!(target_screen(d, (3840, 2160)), Some((2880, 1620, 120)));
        assert_eq!(target_screen(d, (320, 200)), Some((2880, 1620, 120)));
        assert_eq!(target_screen(None, (1920, 1080)), None);
        assert_eq!(target_screen(d, (1921, 1081)), Some((1920, 1080, 120)), "even");
    }

    #[test]
    fn automatic_picks_sharp_text_only_when_both_sides_do_it_in_hardware() {
        let enc = [s(Codec::H264, true), s(Codec::Hevc444, true)];
        let dec = [s(Codec::H264, true), s(Codec::Hevc444, true)];
        let c = choose_codec(CodecPref::Auto, &enc, &dec).unwrap();
        assert_eq!((c.codec, c.note, c.hardware_decode), (Codec::Hevc444, NOTE_SHARP_AUTO, true));
        // a software 4:4:4 decoder on the other side: H.264 (it would not keep up)
        let c = choose_codec(CodecPref::Auto, &enc, &[s(Codec::H264, true), s(Codec::Hevc444, false)]).unwrap();
        assert_eq!((c.codec, c.note), (Codec::H264, NOTE_SHARP_OFF));
        // no 4:4:4 decoder, or a software-only encoder here
        assert_eq!(choose_codec(CodecPref::Auto, &enc, &[s(Codec::H264, true)]).unwrap().codec, Codec::H264);
        assert_eq!(choose_codec(CodecPref::Auto, &[s(Codec::H264, true), s(Codec::Hevc444, false)], &dec).unwrap().codec, Codec::H264);
        // 4:4:4 failed on that receiver earlier: back to H.264, and the note says why
        let c = choose_codec_with(CodecPref::Auto, &enc, &dec, true).unwrap();
        assert_eq!((c.codec, c.note), (Codec::H264, NOTE_SHARP_AUTO_FAILED));
        // "Keskin Yazı" chosen by the user is not overruled by that
        assert_eq!(choose_codec_with(CodecPref::Sharp, &enc, &dec, true).unwrap().codec, Codec::Hevc444);
    }

    #[test]
    fn h264_when_chosen() {
        let enc = [s(Codec::H264, true), s(Codec::Hevc444, true)];
        let dec = [s(Codec::H264, true), s(Codec::Hevc444, true)];
        let c = choose_codec(CodecPref::H264, &enc, &dec).unwrap();
        assert_eq!((c.codec, c.note), (Codec::H264, NOTE_H264_CHOSEN));
        assert!(choose_codec(CodecPref::H264, &enc, &[s(Codec::Hevc444, true)]).is_none(), "no common codec");
    }

    #[test]
    fn sharp_text_only_when_both_sides_can() {
        let enc = [s(Codec::H264, true), s(Codec::Hevc444, true)];
        let dec = [s(Codec::H264, true), s(Codec::Hevc444, false)];
        let c = choose_codec(CodecPref::Sharp, &enc, &dec).unwrap();
        assert_eq!((c.codec, c.note, c.hardware_decode), (Codec::Hevc444, NOTE_SHARP_ACTIVE, false));
        // receiver (e.g. AMD) cannot decode 4:4:4
        let c = choose_codec(CodecPref::Sharp, &enc, &[s(Codec::H264, true)]).unwrap();
        assert_eq!((c.codec, c.note), (Codec::H264, NOTE_SHARP_PEER_CANNOT));
        // sender cannot encode it
        let c = choose_codec(CodecPref::Sharp, &[s(Codec::H264, true)], &dec).unwrap();
        assert_eq!((c.codec, c.note), (Codec::H264, NOTE_SHARP_LOCAL_CANNOT));
    }

    #[test]
    fn software_decoding_is_a_valid_fallback_and_hardware_wins() {
        let enc = [s(Codec::H264, true)];
        let c = choose_codec(CodecPref::Auto, &enc, &[s(Codec::H264, false)]).unwrap();
        assert!(!c.hardware_decode);
        let c = choose_codec(CodecPref::Auto, &enc, &[s(Codec::H264, false), s(Codec::H264, true)]).unwrap();
        assert!(c.hardware_decode);
        assert_eq!(choose_codec(CodecPref::Auto, &enc, &[]), None);
        assert_eq!(choose_codec(CodecPref::Auto, &[], &[s(Codec::H264, true)]), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(stream_size((1920, 1080), (0, 0), (4096, 2304)), (1920, 1080));
        assert_eq!(stream_size((3840, 2160), (1920, 1080), (0, 0)), (1920, 1080));
        assert_eq!(stream_size((3440, 1440), (2560, 0), (0, 0)), (2560, 1072));
        assert_eq!(stream_size((1920, 1080), (0, 0), (1280, 720)), (1280, 720));
        assert_eq!(stream_size((1280, 720), (1920, 1080), (0, 0)), (1280, 720), "never upscaled");
        assert_eq!(stream_size((1367, 769), (0, 0), (0, 0)), (1366, 768), "even");
    }

    #[test]
    fn the_resolution_ladder_stops_at_1080p() {
        assert_eq!(resolution_ladder((3840, 2160)), [(3840, 2160), (2560, 1440), (1920, 1080)]);
        assert_eq!(resolution_ladder((2560, 1440)), [(2560, 1440), (1920, 1080)]);
        assert_eq!(resolution_ladder((5120, 2880)), [(5120, 2880), (3840, 2160), (2560, 1440), (1920, 1080)]);
        // ultrawide and 16:10: the aspect kept, even numbers
        assert_eq!(resolution_ladder((3440, 1440)), [(3440, 1440), (2580, 1080)]);
        assert_eq!(resolution_ladder((2560, 1600)), [(2560, 1600), (2304, 1440), (1728, 1080)]);
        assert_eq!(resolution_ladder((1920, 1200)), [(1920, 1200), (1728, 1080)]);
        // a step that would save too little is skipped (2304p -> 1440p, not 2160p)
        assert_eq!(resolution_ladder((4096, 2304)), [(4096, 2304), (2560, 1440), (1920, 1080)]);
        // portrait: by the shorter side
        assert_eq!(resolution_ladder((1440, 2560)), [(1440, 2560), (1080, 1920)]);
        // at or below 1080p: never scaled
        for s in [(1920, 1080), (1280, 720), (1366, 768), (1080, 1920), (1920, 1104)] {
            assert_eq!(resolution_ladder(s), [s], "{s:?}");
        }
        for full in [(3840, 2160), (3440, 1440), (2560, 1600), (5120, 2880), (3000, 2000), (2736, 1824)] {
            for (w, h) in resolution_ladder(full) {
                assert!(w % 2 == 0 && h % 2 == 0, "{full:?} -> {w}x{h}");
                assert!(w.min(h) >= 1080, "{full:?} -> {w}x{h}");
            }
        }
    }
}
