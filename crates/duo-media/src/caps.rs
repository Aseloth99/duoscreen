//! What this PC can encode (sender) and decode (receiver), reported to the other side after the handshake.
use duo_core::lang::t;
use duo_core::proto::{Codec, CodecSupport};

use crate::decode::{gpu_can_decode, Decoder};
use crate::encode::{hw_encoder_names, Encoder, EncoderConfig, SOFTWARE_MAX};
use crate::gfx::{Converter, Gfx, AYUV};

/// Encoders that really open at 1080p (listing alone is not enough: an AMD iGPU's HEVC MFT may be listed but refuse
/// 4:4:4): the graphics card's (NVIDIA, AMD, Intel) for H.264 and HEVC 4:4:4, and Microsoft's software H.264 encoder
/// (`hardware: false`; the sender uses it when the setting asks for it or no hardware H.264 encoder opens, see
/// [`session_encoders`]). Trying takes ~100-300 ms per codec; done once at start-up.
pub fn encoders(g: &Gfx) -> Vec<CodecSupport> {
    let mut out = vec![];
    for codec in [Codec::H264, Codec::Hevc444] {
        let names = hw_encoder_names(codec);
        if names.is_empty() {
            continue;
        }
        // 4:4:4 input (AYUV) comes from the video processor or, failing that, a pixel shader
        if codec == Codec::Hevc444 && !(crate::yuv::can_write_ayuv(g) || vp_supports(g, |c| c.supports_output(AYUV))) {
            continue;
        }
        let cfg = EncoderConfig { codec, width: 1920, height: 1080, fps: 60, bitrate: 20_000_000, software: false };
        if let Ok(e) = Encoder::new(g, &cfg) {
            out.push(CodecSupport { codec, hardware: true, max_width: 4096, max_height: 4096, name: e.name.clone() });
        }
    }
    // the GPU must still turn the picture into NV12 (its video processor; not on WARP)
    if !g.warp {
        let cfg = EncoderConfig { codec: Codec::H264, width: 1920, height: 1080, fps: 60, bitrate: 20_000_000, software: true };
        if let Ok(e) = Encoder::new(g, &cfg) {
            let (max_width, max_height) = SOFTWARE_MAX;
            out.push(CodecSupport { codec: Codec::H264, hardware: false, max_width, max_height, name: e.name.clone() });
        }
    }
    out
}

/// The encoders of `g` when it is not the card [`encoders`] ran on at start-up ([`Gfx::best`]): the picture of a
/// laptop's built-in GPU, or a virtual display drawn by another card than the strongest, is encoded on its own card,
/// whose encoders may differ (an AMD iGPU has no HEVC 4:4:4). None = the same card, or one of the same make and model
/// (the same driver: one card can show up twice with two LUIDs, and a card's LUID changes after a driver restart), or
/// WARP: the start-up list holds. Cached per card for the run (trying takes a few hundred ms).
pub fn encoders_on(g: &Gfx) -> Option<Vec<CodecSupport>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(u32, i32), Vec<CodecSupport>>>> = OnceLock::new();
    let luid = g.luid()?;
    if crate::gfx::best_adapter_info().is_some_and(|b| b.luid == luid || (b.vendor == g.vendor && b.name == g.name)) {
        return None;
    }
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = cache.lock().ok().and_then(|c| c.get(&luid).cloned()) {
        return Some(v);
    }
    let v = encoders(g);
    // a probe that met a passing failure (the card's encoder sessions used up by another program, a driver reset) is
    // not kept: the next session tries again instead of staying on the CPU for the rest of the run
    let passing = !v.iter().any(|e| e.hardware) && !crate::encode::hw_encoder_names_only_on(g, Codec::H264).is_empty();
    if !passing {
        if let Ok(mut c) = cache.lock() {
            c.insert(luid, v.clone());
        }
    }
    Some(v)
}

/// The encoders a session may use: with `software_only` ("Yazılımla Kodla", or the graphics card's encoder kept
/// failing in this run) only the software one; otherwise the hardware ones, and the software one only for a codec no
/// hardware encoder does (a PC without one, a virtual machine, a driver without the MFT). At most one per codec.
pub fn session_encoders(all: &[CodecSupport], software_only: bool) -> Vec<CodecSupport> {
    let mut out: Vec<CodecSupport> = vec![];
    for e in all {
        let take = if software_only { !e.hardware } else { e.hardware || !all.iter().any(|o| o.codec == e.codec && o.hardware) };
        if take && !out.iter().any(|o| o.codec == e.codec) {
            out.push(e.clone());
        }
    }
    out
}

/// Decoders: H.264 always (software at worst), HEVC / HEVC 4:4:4 when Windows has the HEVC decoder.
/// `hardware` says whether this GPU does it.
pub fn decoders(g: Option<&Gfx>, force_software: bool) -> Vec<CodecSupport> {
    let mut out = vec![];
    for codec in [Codec::H264, Codec::Hevc, Codec::Hevc444] {
        let hw = !force_software && g.is_some_and(|g| !g.warp && gpu_can_decode(g, codec));
        // the 4:4:4 mode is only offered with a GPU decoder (software HEVC 4:4:4 at 1080p60 is too slow)
        if codec == Codec::Hevc444 && !hw {
            continue;
        }
        match Decoder::new(if hw { g } else { None }, codec, 1920, 1080, 60, !hw) {
            // full-chroma pictures (AYUV) must be readable by the video processor that turns them into BGRA
            Ok(d) if d.full_chroma() && !g.is_some_and(|g| vp_supports(g, |c| c.supports_input(AYUV))) => continue,
            Ok(d) => out.push(CodecSupport { codec, hardware: d.hardware, max_width: 4096, max_height: 2304, name: d.name.clone() }),
            Err(_) => continue,
        }
    }
    out
}

fn vp_supports(g: &Gfx, f: impl Fn(&Converter) -> bool) -> bool {
    Converter::new(g, 1920, 1080, 1920, 1080, true).is_ok_and(|c| f(&c))
}

/// "NVIDIA GeForce RTX 4070" (or "Yazılım (WARP)").
pub fn gpu_label(g: Option<&Gfx>) -> String {
    match g {
        Some(g) if g.warp => t("Yazılım (WARP)", "Software (WARP)").into(),
        Some(g) => g.name.clone(),
        None => "?".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Creating and dropping hardware encoders and decoders over and over must not crash (run by hand:
    /// `cargo test -p duo-media codec_churn -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn codec_churn() {
        crate::init().unwrap();
        crate::crashlog::install(None);
        let g = Gfx::best().unwrap();
        for i in 0..40 {
            let e = encoders(&g);
            let d = decoders(Some(&g), false);
            if i == 0 {
                eprintln!("{} encoders, {} decoders", e.len(), d.len());
            }
        }
    }

    #[test]
    fn a_session_gets_one_encoder_per_codec_and_software_only_when_needed() {
        let e = |codec, hardware: bool, name: &str| CodecSupport { codec, hardware, max_width: 4096, max_height: 4096, name: name.into() };
        let all = vec![e(Codec::H264, true, "NVIDIA"), e(Codec::Hevc444, true, "NVIDIA HEVC"), e(Codec::H264, false, "Microsoft")];
        let names = |v: Vec<CodecSupport>| v.into_iter().map(|c| c.name).collect::<Vec<_>>();
        // a graphics card that encodes: its encoders only
        assert_eq!(names(session_encoders(&all, false)), ["NVIDIA", "NVIDIA HEVC"]);
        // "Yazılımla Kodla" (or the card kept failing): only the CPU one, so H.264
        assert_eq!(names(session_encoders(&all, true)), ["Microsoft"]);
        // no hardware H.264 (a virtual machine, an old card, a driver without the MFT): the CPU one fills in
        let no_h264 = vec![e(Codec::Hevc444, true, "NVIDIA HEVC"), e(Codec::H264, false, "Microsoft")];
        assert_eq!(names(session_encoders(&no_h264, false)), ["NVIDIA HEVC", "Microsoft"]);
        assert_eq!(names(session_encoders(&[e(Codec::H264, false, "Microsoft")], false)), ["Microsoft"]);
        // nothing at all (a Windows N edition without the Media Feature Pack and no GPU encoder)
        assert!(session_encoders(&[], false).is_empty() && session_encoders(&all[..2], true).is_empty());
        // two hardware entries of one codec (two cards): the first (the capture card's) only
        let two = vec![e(Codec::H264, true, "NVIDIA"), e(Codec::H264, true, "AMD")];
        assert_eq!(names(session_encoders(&two, false)), ["NVIDIA"]);
    }

    #[test]
    fn h264_decoding_is_always_possible() {
        crate::init().unwrap();
        let g = Gfx::best().ok();
        let d = decoders(g.as_ref(), true);
        assert!(d.iter().any(|c| c.codec == Codec::H264 && !c.hardware), "software H.264 decoder: {d:?}");
    }

    /// A card other than the strongest (on this PC the AMD iGPU next to the NVIDIA card) gets its own list: every
    /// hardware entry is one of that card's own encoders and really opens there; the strongest card keeps the
    /// start-up list (None); a second ask comes from the cache.
    #[test]
    fn a_card_other_than_the_strongest_lists_its_own_encoders() {
        crate::init().unwrap();
        if let Ok(g) = Gfx::best() {
            assert!(encoders_on(&g).is_none(), "the strongest card keeps the start-up list");
        }
        let best = crate::gfx::best_adapter_info();
        let same_model = |a: &crate::gfx::AdapterInfo| best.as_ref().is_some_and(|b| b.luid == a.luid || (b.vendor == a.vendor && b.name == a.name));
        let mut seen = std::collections::HashSet::new();
        for a in crate::gfx::list_adapters().unwrap_or_default().iter().filter(|a| !a.software) {
            if same_model(a) {
                // the same make and model as the strongest (here: one card listed twice) keeps the start-up list
                if let Ok(g) = Gfx::new(a.index) {
                    assert!(encoders_on(&g).is_none(), "{}", a.name);
                }
                continue;
            }
            if !seen.insert(a.luid) {
                continue;
            }
            let Ok(g) = Gfx::new(a.index) else { continue };
            let list = encoders_on(&g).expect("another card gets its own list");
            eprintln!("{}: {:?}", a.name, list.iter().map(|e| (e.codec, e.hardware, e.name.clone())).collect::<Vec<_>>());
            for e in list.iter().filter(|e| e.hardware) {
                // (strictly the card's own: the lenient listing falls back to every card's)
                let own = crate::encode::hw_encoder_names_only_on(&g, e.codec);
                assert!(own.contains(&e.name), "{}: {} is not one of its own {own:?}", a.name, e.name);
            }
            let again = encoders_on(&g).expect("cached");
            assert_eq!(again.len(), list.len());
        }
    }

    /// `MFTEnum2` is looked up at run time (no static import that would stop the program on Windows 10 before 1703);
    /// on this PC it is there, so the per-card listing works.
    #[test]
    fn the_per_card_listing_finds_mftenum2() {
        crate::init().unwrap();
        let Ok(g) = Gfx::best() else { return };
        if g.warp {
            return;
        }
        assert!(crate::encode::mft_enum2_present(), "MFTEnum2 not found in mfplat.dll");
        assert!(!crate::encode::hw_encoder_names_on(&g, Codec::H264).is_empty() || crate::encode::hw_encoder_names(Codec::H264).is_empty());
    }
}
