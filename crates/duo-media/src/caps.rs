//! What this PC can encode (sender) and decode (receiver), reported to the other side after the handshake.
use duo_core::lang::t;
use duo_core::proto::{Codec, CodecSupport};

use crate::decode::{gpu_can_decode, Decoder};
use crate::encode::{hw_encoder_names, Encoder, EncoderConfig};
use crate::gfx::{Converter, Gfx, AYUV};

/// Hardware encoders that really open at 1080p (listing alone is not enough: an AMD iGPU's HEVC MFT may be listed
/// but refuse 4:4:4). Trying takes ~100-300 ms per codec; done once per session start.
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
        let cfg = EncoderConfig { codec, width: 1920, height: 1080, fps: 60, bitrate: 20_000_000 };
        if let Ok(e) = Encoder::new(g, &cfg) {
            out.push(CodecSupport { codec, hardware: true, max_width: 4096, max_height: 4096, name: e.name.clone() });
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
    fn h264_decoding_is_always_possible() {
        crate::init().unwrap();
        let g = Gfx::best().ok();
        let d = decoders(g.as_ref(), true);
        assert!(d.iter().any(|c| c.codec == Codec::H264 && !c.hardware), "software H.264 decoder: {d:?}");
    }
}
