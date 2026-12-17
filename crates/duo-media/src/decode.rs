//! Video decoder through Media Foundation: Microsoft's H.264 / HEVC decoder MFTs. With a D3D11 device whose GPU
//! supports the codec profile they decode on the GPU (DXVA: Intel, AMD and NVIDIA alike); otherwise, or when the
//! user forces it, they decode in software (the fallback that always works; ~5 ms per 1080p frame in the spike).
use duo_core::lang::t;
use duo_core::tf;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;

use anyhow::{anyhow, bail, Result};
use duo_core::proto::Codec;
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_NV12};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;

use crate::encode::pack;
use crate::gfx::Gfx;

/// DXVA profile GUID of HEVC Main 4:4:4 8-bit (DXVA_ModeHEVC_VLD_Main444; not in the D3D11 headers).
pub const DXVA_HEVC_MAIN444: GUID = GUID::from_u128(0x4008018f_f537_4b36_98cf_61af8a2c1a33);

pub enum Surface {
    /// Decoded on the GPU: the decoder's texture and array slice (valid while `sample` lives).
    Gpu(ID3D11Texture2D, u32),
    /// Decoded in software: planes in system memory.
    Cpu { data: Vec<u8>, pitch: usize },
}

pub struct Decoded {
    pub surface: Surface,
    pub sample_time: i64,
    _sample: IMFSample,
}

/// The D3D11 decoder profiles this GPU supports.
pub fn gpu_profiles(g: &Gfx) -> Vec<GUID> {
    unsafe {
        let Ok(vd) = g.device.cast::<ID3D11VideoDevice>() else { return vec![] };
        let n = vd.GetVideoDecoderProfileCount();
        (0..n).filter_map(|i| vd.GetVideoDecoderProfile(i).ok()).collect()
    }
}

pub fn gpu_can_decode(g: &Gfx, codec: Codec) -> bool {
    let p = gpu_profiles(g);
    match codec {
        Codec::H264 => p.contains(&D3D11_DECODER_PROFILE_H264_VLD_NOFGT),
        Codec::Hevc => p.contains(&D3D11_DECODER_PROFILE_HEVC_VLD_MAIN),
        Codec::Hevc444 => p.contains(&DXVA_HEVC_MAIN444),
    }
}

fn input_subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc | Codec::Hevc444 => MFVideoFormat_HEVC,
    }
}

/// Output formats in order of preference: 4:4:4 wants AYUV (full chroma); NV12 is what every decoder offers
/// before it has seen the stream, and for 4:2:0.
fn output_prefs(codec: Codec) -> &'static [GUID] {
    match codec {
        Codec::Hevc444 => &[MFVideoFormat_AYUV, MFVideoFormat_NV12],
        _ => &[MFVideoFormat_NV12],
    }
}

/// Texture format for an MF output subtype.
pub fn texture_format(subtype: GUID) -> DXGI_FORMAT {
    if subtype == MFVideoFormat_AYUV {
        DXGI_FORMAT_AYUV
    } else {
        DXGI_FORMAT_NV12
    }
}

unsafe fn create_mft(codec: Codec) -> Result<IMFTransform> {
    let clsid = match codec {
        Codec::H264 => CLSID_MSH264DecoderMFT,
        _ => CLSID_MSH265DecoderMFT,
    };
    if let Ok(m) = CoCreateInstance::<_, IMFTransform>(&clsid, None, CLSCTX_INPROC_SERVER) {
        return Ok(m);
    }
    // the HEVC decoder comes with the "HEVC Video Extensions" package; any registered decoder will do
    let inp = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: input_subtype(codec) };
    let mut arr: *mut Option<IMFActivate> = null_mut();
    let mut n = 0u32;
    MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&inp), None, &mut arr, &mut n)?;
    let mut found = None;
    for i in 0..n as usize {
        if let Some(a) = std::ptr::read(arr.add(i)) {
            if found.is_none() {
                found = a.ActivateObject::<IMFTransform>().ok();
            }
        }
    }
    if !arr.is_null() {
        CoTaskMemFree(Some(arr as *const _));
    }
    found.ok_or_else(|| anyhow!(tf!(
        "{} çözücüsü yok (HEVC için Windows'un \"HEVC Video Uzantıları\" gerekir)",
        "no {} decoder (HEVC needs the Windows \"HEVC Video Extensions\")",
        codec.label()
    )))
}

/// Picks the first output type in `prefs` that the decoder offers. Returns (width, height, subtype).
unsafe fn set_output(mft: &IMFTransform, prefs: &[GUID]) -> Result<(u32, u32, GUID)> {
    let mut offered = vec![];
    for i in 0..64u32 {
        match mft.GetOutputAvailableType(0, i) {
            Ok(t) => offered.push(t),
            Err(_) => break,
        }
    }
    for want in prefs {
        for t in &offered {
            if t.GetGUID(&MF_MT_SUBTYPE).ok().as_ref() == Some(want) {
                mft.SetOutputType(0, t, 0)?;
                let fs = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                return Ok(((fs >> 32) as u32, fs as u32, *want));
            }
        }
    }
    bail!(tf!("çözücü istenen çıkış biçimini vermiyor ({} biçim sunuldu)", "the decoder does not offer the wanted output format ({} offered)", offered.len()))
}

pub struct Decoder {
    mft: IMFTransform,
    pub codec: Codec,
    /// Decoding on the GPU.
    pub hardware: bool,
    /// Size of the decoder's output surfaces (may be padded, e.g. 1088 for 1080).
    pub out_w: u32,
    pub out_h: u32,
    /// MF subtype of the output (NV12 or AYUV); see [`texture_format`].
    pub out_subtype: GUID,
    pub name: String,
    _mgr: Option<IMFDXGIDeviceManager>,
}

unsafe impl Send for Decoder {}

impl Decoder {
    /// `g = None` or `force_software` decodes in software.
    pub fn new(g: Option<&Gfx>, codec: Codec, w: u32, h: u32, fps: u32, force_software: bool) -> Result<Decoder> {
        unsafe {
            let mft = create_mft(codec)?;
            let attrs = mft.GetAttributes()?;
            let _ = attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            if let Ok(c) = mft.cast::<ICodecAPI>() {
                let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            }
            let mut hardware = false;
            let mut keep = None;
            if let (Some(g), false) = (g, force_software) {
                if !g.warp && gpu_can_decode(g, codec) && attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0 {
                    let mut token = 0u32;
                    let mut mgr = None;
                    MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
                    let mgr = mgr.ok_or_else(|| anyhow!(t("aygıt yöneticisi yok", "no device manager")))?;
                    mgr.ResetDevice(&g.device, token)?;
                    if mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize).is_ok() {
                        hardware = true;
                        keep = Some(mgr);
                    }
                }
            }
            let it = MFCreateMediaType()?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            it.SetGUID(&MF_MT_SUBTYPE, &input_subtype(codec))?;
            it.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
            it.SetUINT64(&MF_MT_FRAME_RATE, pack(fps.max(1), 1))?;
            it.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &it, 0).map_err(|e| anyhow!(tf!("çözücü {} kabul etmedi: {}", "the decoder did not accept {}: {}", codec.label(), crate::win_err(&e))))?;
            let (out_w, out_h, out_subtype) = set_output(&mft, output_prefs(codec))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let kind = if codec == Codec::H264 { "H.264" } else { "HEVC" };
            let gpu = g.map(|g| g.name.as_str()).unwrap_or("");
            let name = if hardware {
                tf!("Microsoft {kind} çözücü, ekran kartında ({gpu})", "Microsoft {kind} decoder, on the graphics card ({gpu})")
            } else {
                tf!("Microsoft {kind} çözücü, yazılımla", "Microsoft {kind} decoder, in software")
            };
            Ok(Decoder { mft, codec, hardware, out_w, out_h, out_subtype, name, _mgr: keep })
        }
    }

    unsafe fn drain(&mut self, out: &mut Vec<Decoded>) -> Result<()> {
        loop {
            let info = self.mft.GetOutputStreamInfo(0)?;
            let provides = info.dwFlags
                & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)
                != 0;
            let own = if provides {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1))?)?;
                Some(s)
            };
            let mut ob = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut ob, &mut status);
            let sample = ManuallyDrop::take(&mut ob[0].pSample);
            ManuallyDrop::drop(&mut ob[0].pEvents);
            match r {
                Ok(()) => {
                    let Some(s) = sample else { continue };
                    let sample_time = s.GetSampleTime().unwrap_or(0);
                    let buf = s.GetBufferByIndex(0)?;
                    let mut surface = None;
                    if let Ok(d) = buf.cast::<IMFDXGIBuffer>() {
                        let mut p = null_mut();
                        if d.GetResource(&ID3D11Texture2D::IID, &mut p).is_ok() && !p.is_null() {
                            surface = Some(Surface::Gpu(ID3D11Texture2D::from_raw(p), d.GetSubresourceIndex().unwrap_or(0)));
                        }
                    }
                    if surface.is_none() {
                        surface = Some(self.cpu_copy(&buf)?);
                    }
                    if let Some(surface) = surface {
                        out.push(Decoded { surface, sample_time, _sample: s });
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (w, h, st) = set_output(&self.mft, output_prefs(self.codec))?;
                    self.out_w = w;
                    self.out_h = h;
                    self.out_subtype = st;
                }
                Err(e) => return Err(anyhow!(tf!("çözme hatası: {}", "decoding error: {}", crate::win_err(&e)))),
            }
        }
    }

    unsafe fn cpu_copy(&self, buf: &IMFMediaBuffer) -> Result<Surface> {
        // 2D buffers know their pitch; a plain buffer is tightly packed
        if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
            let mut p: *mut u8 = null_mut();
            let mut pitch = 0i32;
            b2.Lock2D(&mut p, &mut pitch)?;
            let pitch_u = pitch.unsigned_abs() as usize;
            let rows = self.plane_rows();
            let data = std::slice::from_raw_parts(p, pitch_u * rows).to_vec();
            b2.Unlock2D()?;
            return Ok(Surface::Cpu { data, pitch: pitch_u });
        }
        let mut p: *mut u8 = null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len))?;
        let data = std::slice::from_raw_parts(p, len as usize).to_vec();
        buf.Unlock()?;
        let pitch = if self.out_subtype == MFVideoFormat_AYUV { self.out_w as usize * 4 } else { self.out_w as usize };
        Ok(Surface::Cpu { data, pitch })
    }

    /// Rows of all planes together (NV12: luma + half-height chroma; AYUV: one plane).
    fn plane_rows(&self) -> usize {
        if self.out_subtype == MFVideoFormat_AYUV {
            self.out_h as usize
        } else {
            self.out_h as usize * 3 / 2
        }
    }

    /// Decodes one access unit (a whole frame); returns the decoded pictures (one per input in low-latency mode).
    pub fn decode(&mut self, data: &[u8], sample_time: i64) -> Result<Vec<Decoded>> {
        unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut p: *mut u8 = null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(sample_time)?;
            let mut out = vec![];
            match self.mft.ProcessInput(0, &s, 0) {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    self.drain(&mut out)?;
                    self.mft.ProcessInput(0, &s, 0)?;
                }
                Err(e) => return Err(anyhow!(tf!("çözücü veriyi almadı: {}", "the decoder did not take the data: {}", crate::win_err(&e)))),
            }
            self.drain(&mut out)?;
            Ok(out)
        }
    }

    /// The decoded pictures keep full chroma (AYUV output): a 4:4:4 stream really stays 4:4:4.
    pub fn full_chroma(&self) -> bool {
        self.out_subtype == MFVideoFormat_AYUV
    }

    /// Throws away everything queued inside (after a loss, before the next keyframe).
    pub fn flush(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if self._mgr.is_some() {
                // the decoder lets go of its GPU sample pool now, not in its destructor
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            }
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
        crate::release_later((self.mft.clone(), self._mgr.clone()));
    }
}

/// Uploads a software-decoded picture into a GPU texture of the decoder's output format, via a CPU-writable
/// staging texture (both kept by the caller and reused).
pub struct Uploader {
    staging: ID3D11Texture2D,
    pub target: ID3D11Texture2D,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
}

unsafe impl Send for Uploader {}

impl Uploader {
    pub fn new(g: &Gfx, w: u32, h: u32, format: DXGI_FORMAT) -> Result<Uploader> {
        Ok(Uploader { staging: g.staging(w, h, format, true)?, target: g.tex(w, h, format, crate::gfx::BIND_RT)?, w, h, format })
    }

    pub fn matches(&self, w: u32, h: u32, format: DXGI_FORMAT) -> bool {
        (self.w, self.h, self.format) == (w, h, format)
    }

    pub fn upload(&self, g: &Gfx, data: &[u8], pitch: usize) -> Result<()> {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            g.ctx.Map(&self.staging, 0, D3D11_MAP_WRITE, 0, Some(&mut m))?;
            let dst = m.pData as *mut u8;
            let dp = m.RowPitch as usize;
            let (w, h) = (self.w as usize, self.h as usize);
            let copy_rows = |src_off: usize, dst_off: usize, rows: usize, row_bytes: usize| {
                for y in 0..rows {
                    let s = src_off + y * pitch;
                    if s + row_bytes > data.len() {
                        break;
                    }
                    std::ptr::copy_nonoverlapping(data.as_ptr().add(s), dst.add(dst_off + y * dp), row_bytes);
                }
            };
            if self.format == DXGI_FORMAT_NV12 {
                copy_rows(0, 0, h, w);
                copy_rows(pitch * h, dp * h, h / 2, w);
            } else {
                copy_rows(0, 0, h, w * 4);
            }
            g.ctx.Unmap(&self.staging, 0);
            g.ctx.CopyResource(&self.target, &self.staging);
        }
        Ok(())
    }
}
