//! The two GPU halves of the pipeline, ready for the engine:
//! - [`EncodeStage`]: captured BGRA texture -> (scale + colour convert) -> pool texture -> encoder;
//! - [`DecodeStage`]: access unit -> decoder -> (colour convert + crop padding) -> free [`FrameSlots`] slot.
use duo_core::lang::t;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use duo_core::proto::Codec;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM};

use crate::decode::{texture_format, Decoder, Surface, Uploader};
use crate::encode::{Encoder, EncoderConfig};
use crate::gfx::{Converter, Gfx, BIND_RT};
use crate::present::{FrameSlots, SlotMeta};
use crate::yuv::AyuvWriter;

/// Input textures in flight: an asynchronous encoder may still read a texture after `ProcessInput` returned.
const POOL: usize = 8;

/// What turns the captured BGRA picture into the encoder's input format.
enum Conv {
    /// The GPU's video processor (BGRA -> NV12 / AYUV, scaling).
    Vp(Converter),
    /// A pixel shader (BGRA -> AYUV), when the video processor cannot write AYUV.
    Shader(AyuvWriter),
}

pub struct EncodeStage {
    pub enc: Encoder,
    conv: Option<Conv>,
    pool: Vec<ID3D11Texture2D>,
    next: usize,
    g: Arc<Gfx>,
}

unsafe impl Send for EncodeStage {}

impl EncodeStage {
    pub fn new(g: Arc<Gfx>, src_w: u32, src_h: u32, cfg: &EncoderConfig) -> Result<EncodeStage> {
        let enc = Encoder::new(&g, cfg)?;
        let fmt = enc.input_format;
        let same_size = (src_w, src_h) == (cfg.width, cfg.height);
        // BGRA input of the same size needs no processing (a copy into the pool); everything else goes through
        // the video processor (BGRA -> NV12 / AYUV, and scaling)
        let conv = if fmt == DXGI_FORMAT_B8G8R8A8_UNORM && same_size {
            None
        } else {
            let c = Converter::new(&g, src_w, src_h, cfg.width, cfg.height, fmt != DXGI_FORMAT_B8G8R8A8_UNORM)?;
            if fmt == DXGI_FORMAT_AYUV && !c.supports_output(fmt) {
                // the video processor reads AYUV but cannot write it on some GPUs: a pixel shader does it
                Some(Conv::Shader(AyuvWriter::new(&g, cfg.width, cfg.height)?))
            } else {
                Some(Conv::Vp(c))
            }
        };
        let bind = if fmt == DXGI_FORMAT_B8G8R8A8_UNORM && conv.is_none() { 0 } else { BIND_RT };
        let pool = (0..POOL).map(|_| g.tex(cfg.width, cfg.height, fmt, bind)).collect::<Result<Vec<_>>>()?;
        Ok(EncodeStage { enc, conv, pool, next: 0, g })
    }

    /// Converts `src` and feeds it to the encoder. `t_cap_us` travels with the frame (sample time).
    pub fn submit(&mut self, src: &ID3D11Texture2D, t_cap_us: u64, force_key: bool) -> Result<()> {
        let dst = self.pool[self.next].clone();
        self.next = (self.next + 1) % self.pool.len();
        match &mut self.conv {
            Some(Conv::Vp(c)) => c.blt(src, 0, &dst)?,
            Some(Conv::Shader(c)) => c.blt(&self.g, src, &dst)?,
            None => unsafe { self.g.ctx.CopyResource(&dst, src) },
        }
        self.enc.encode(&dst, (t_cap_us * 10) as i64, force_key)
    }
}

/// Decodes into the presenter's triple buffer. The slots keep the offered size; a stream sent smaller (a bad link,
/// see `duo_core::rate`) is scaled back up to it by the GPU's video processor, so the presenter never sees a size
/// change and the screen keeps the last picture while the decoder for the new size starts.
pub struct DecodeStage {
    pub dec: Decoder,
    g: Arc<Gfx>,
    conv: Option<(Converter, [u32; 6])>,
    upload: Option<Uploader>,
    pub slots: Arc<FrameSlots>,
    /// The slots' size (the offered stream size).
    pub width: u32,
    pub height: u32,
    /// The size of the pictures in the stream now (at most the slots' size).
    pub pic_w: u32,
    pub pic_h: u32,
    fps: u32,
}

unsafe impl Send for DecodeStage {}

impl DecodeStage {
    pub fn new(g: Arc<Gfx>, codec: Codec, width: u32, height: u32, fps: u32, force_software: bool) -> Result<DecodeStage> {
        DecodeStage::with_picture(g, codec, (width, height), (width, height), fps, force_software)
    }

    /// Pictures of `pic` size into slots of `slot` size.
    pub fn with_picture(g: Arc<Gfx>, codec: Codec, pic: (u32, u32), slot: (u32, u32), fps: u32, force_software: bool) -> Result<DecodeStage> {
        let dec = Decoder::new(Some(&g), codec, pic.0, pic.1, fps, force_software)?;
        let slots = Arc::new(FrameSlots::new(&g, slot.0, slot.1)?);
        Ok(DecodeStage { dec, g, conv: None, upload: None, slots, width: slot.0, height: slot.1, pic_w: pic.0, pic_h: pic.1, fps })
    }

    /// The stream changed size (its keyframe at the new size is next): a decoder for it. The slots, and with them
    /// the picture on screen, stay. On an error the old decoder stays too.
    pub fn set_picture(&mut self, w: u32, h: u32, force_software: bool) -> Result<()> {
        let dec = Decoder::new(Some(&self.g), self.dec.codec, w, h, self.fps, force_software || !self.dec.hardware)?;
        self.dec = dec;
        (self.pic_w, self.pic_h) = (w, h);
        self.conv = None;
        Ok(())
    }

    fn converter(&mut self) -> Result<&mut Converter> {
        let key = [self.dec.out_w, self.dec.out_h, self.pic_w, self.pic_h, self.width, self.height];
        if self.conv.as_ref().map(|c| c.1) != Some(key) {
            let [ow, oh, pw, ph, sw, sh] = key;
            let c = Converter::new(&self.g, ow, oh, sw, sh, false)?;
            // decoders pad (1080 -> 1088): only the real picture is used, scaled to the slot
            if (ow, oh) != (pw, ph) {
                c.set_source_rect(pw.min(ow), ph.min(oh));
            }
            self.conv = Some((c, key));
        }
        Ok(&mut self.conv.as_mut().ok_or_else(|| anyhow!(t("dönüştürücü yok", "no converter")))?.0)
    }

    /// Decodes one frame; every picture that comes out is converted into a slot and published with
    /// `meta(picture sample time)` (`t_decoded` is filled in; a decoder may hand out a picture one call later,
    /// so the meta comes from the picture's own time). Returns how many pictures were published.
    pub fn decode(&mut self, data: &[u8], sample_time: i64, meta: impl Fn(i64) -> SlotMeta) -> Result<usize> {
        let pics = self.dec.decode(data, sample_time)?;
        let mut n = 0;
        for p in pics {
            let slot = self.slots.begin_write();
            let dst = self.slots.tex[slot].clone();
            match &p.surface {
                Surface::Gpu(tex, sub) => {
                    let (tex, sub) = (tex.clone(), *sub);
                    self.converter()?.blt(&tex, sub, &dst)?;
                }
                Surface::Cpu { data, pitch } => {
                    let fmt = texture_format(self.dec.out_subtype);
                    let (w, h) = (self.dec.out_w, self.dec.out_h);
                    if !self.upload.as_ref().is_some_and(|u| u.matches(w, h, fmt)) {
                        self.upload = Some(Uploader::new(&self.g, w, h, fmt)?);
                    }
                    let up = self.upload.as_ref().ok_or_else(|| anyhow!(t("yükleyici yok", "no uploader")))?;
                    up.upload(&self.g, data, *pitch)?;
                    let target = up.target.clone();
                    self.converter()?.blt(&target, 0, &dst)?;
                }
            }
            self.slots.publish(slot, SlotMeta { t_decoded: crate::clock::now_us(), ..meta(p.sample_time) });
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::SynthSource;

    /// A still synthetic picture through an encoder (`software` or the graphics card's of `g`) and the software H.264
    /// decoder: (the encoder's name, mean difference per colour channel 0..255, ms per frame from submit to output).
    fn roundtrip(g: Arc<Gfx>, software: bool) -> Result<(String, f64, f64)> {
        let (w, h) = (1280u32, 720u32);
        let mut src = SynthSource::new(&g, w, h, false)?;
        src.produce()?;
        let cfg = EncoderConfig { codec: Codec::H264, width: w, height: h, fps: 60, bitrate: 12_000_000, software };
        let mut stage = EncodeStage::new(g.clone(), w, h, &cfg)?;
        assert_eq!(stage.enc.software, software);
        let rx = stage.enc.take_output().ok_or_else(|| anyhow!("no output"))?;
        let mut dec = DecodeStage::new(g.clone(), Codec::H264, w, h, 60, true)?;
        let (mut shown, mut out, mut spent) = (0usize, 0u32, 0u64);
        let t0 = crate::clock::now_us();
        for i in 0..40u64 {
            stage.submit(&src.tex, t0 + i * 16_667, i == 0)?;
            // the frame of this picture (the encoder may hold one back: whatever is out by now)
            let sent = crate::clock::now_us();
            if let Ok(f) = rx.recv_timeout(std::time::Duration::from_millis(500)) {
                // the first frame also waits for the encoder to start
                if i > 0 {
                    spent += crate::clock::now_us() - sent;
                }
                out += 1;
                shown += dec.decode(&f.data, f.sample_time, |_| SlotMeta::default())?;
            }
            while let Ok(f) = rx.try_recv() {
                out += 1;
                shown += dec.decode(&f.data, f.sample_time, |_| SlotMeta::default())?;
            }
        }
        anyhow::ensure!(out >= 30 && shown >= 20, "{out} frames out, {shown} pictures decoded");
        let slot = dec.slots.latest_slot().ok_or_else(|| anyhow!("nothing decoded"))?;
        let (_, _, a) = g.read_bgra(&src.tex)?;
        let (_, _, b) = g.read_bgra(&dec.slots.tex[slot])?;
        let diff: u64 = a.chunks(4).zip(b.chunks(4)).map(|(p, q)| (0..3).map(|c| (p[c] as i32 - q[c] as i32).unsigned_abs() as u64).sum::<u64>()).sum();
        let mean = diff as f64 / (w as f64 * h as f64 * 3.0);
        Ok((stage.enc.name.clone(), mean, spent as f64 / out.saturating_sub(1).max(1) as f64 / 1000.0))
    }

    #[test]
    fn the_software_encoder_makes_a_picture_any_decoder_shows() {
        crate::init().unwrap();
        let Ok(g) = Gfx::best() else { return };
        if g.warp {
            return;
        }
        let (name, diff, ms) = roundtrip(Arc::new(g), true).unwrap();
        eprintln!("software: {name}: mean difference {diff:.2}, {ms:.1} ms per frame (1280x720)");
        assert!(name.contains("Microsoft"), "{name}");
        // ~8 with every encoder (4:2:0 chroma on coloured text); a wrong plane or a garbled picture is far above 20
        assert!(diff < 14.0, "the decoded picture differs too much: {diff:.2}");
    }

    /// Every graphics card of this PC with a hardware H.264 encoder encodes on its own card (NVIDIA, AMD and Intel
    /// alike; on this PC an NVIDIA card and an AMD iGPU without a monitor): the encoder that opens is the card's own
    /// and its picture decodes.
    #[test]
    fn each_graphics_card_encodes_with_its_own_encoder() {
        crate::init().unwrap();
        let adapters = crate::gfx::list_adapters().unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        for a in adapters.iter().filter(|a| !a.software) {
            // the same card can be listed twice (one per output group): once is enough
            if !seen.insert(a.luid) {
                continue;
            }
            let Ok(g) = Gfx::new(a.index) else { continue };
            let names = crate::encode::hw_encoder_names_on(&g, Codec::H264);
            if names.is_empty() {
                eprintln!("{}: no hardware H.264 encoder of its own", a.name);
                continue;
            }
            let (name, diff, ms) = roundtrip(Arc::new(g), false).unwrap_or_else(|e| panic!("{}: {e:#}", a.name));
            eprintln!("{} ({}): {name}: mean difference {diff:.2}, {ms:.1} ms per frame", a.name, crate::gfx::vendor_name(a.vendor));
            assert!(names.contains(&name), "{}: opened {name}, its own are {names:?}", a.name);
            assert!(diff < 14.0, "{}: the decoded picture differs too much: {diff:.2}", a.name);
        }
    }
}
