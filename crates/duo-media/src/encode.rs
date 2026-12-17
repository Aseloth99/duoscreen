//! Hardware video encoder through Media Foundation (asynchronous hardware MFTs: NVIDIA, AMD and Intel all register
//! one for H.264 and HEVC). Input: a GPU texture (NV12, or AYUV/ARGB32 for 4:4:4), output: Annex-B access units.
//!
//! Low-latency settings: low-latency mode, CBR with a VBV of a few frames (bounded frame sizes, so a frame never
//! floods the link), no B frames, a keyframe only on request (plus a safety one every two minutes).
//! The bitrate can change while running. A lower frame rate than the configured one is compensated by raising the
//! encoder's nominal bitrate (it assumes the configured rate when spending bits).
use duo_core::lang::t;
use duo_core::tf;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use duo_core::proto::Codec;
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

use crate::clock::now_us;
use crate::gfx::Gfx;
use crate::{com_init, AssertSend};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub key: bool,
    /// The sample time given at input (100 ns units): the capture time.
    pub sample_time: i64,
    /// When the encoder handed it out (µs).
    pub t_out: u64,
}

pub fn pack(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

unsafe fn friendly_name(a: &IMFActivate) -> String {
    let mut p = PWSTR::null();
    let mut n = 0u32;
    if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n).is_ok() && !p.is_null() {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    } else {
        "?".into()
    }
}

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc | Codec::Hevc444 => MFVideoFormat_HEVC,
    }
}

unsafe fn enum_hw(codec: Codec) -> Result<Vec<IMFActivate>> {
    let out = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let mut arr: *mut Option<IMFActivate> = null_mut();
    let mut n = 0u32;
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        None,
        Some(&out),
        &mut arr,
        &mut n,
    )?;
    let mut v = vec![];
    for i in 0..n as usize {
        if let Some(a) = std::ptr::read(arr.add(i)) {
            v.push(a);
        }
    }
    if !arr.is_null() {
        CoTaskMemFree(Some(arr as *const _));
    }
    Ok(v)
}

/// Names of the hardware encoders for `codec` on this PC.
pub fn hw_encoder_names(codec: Codec) -> Vec<String> {
    unsafe { enum_hw(codec).map(|v| v.iter().map(|a| friendly_name(a)).collect()).unwrap_or_default() }
}

/// Input formats to try for a codec: (MF subtype, texture format).
fn input_formats(codec: Codec) -> Vec<(GUID, DXGI_FORMAT)> {
    match codec {
        Codec::Hevc444 => vec![(MFVideoFormat_AYUV, DXGI_FORMAT_AYUV), (MFVideoFormat_ARGB32, DXGI_FORMAT_B8G8R8A8_UNORM)],
        _ => vec![(MFVideoFormat_NV12, DXGI_FORMAT_NV12)],
    }
}

fn profile(codec: Codec) -> u32 {
    match codec {
        Codec::H264 => eAVEncH264VProfile_High.0 as u32,
        Codec::Hevc => eAVEncH265VProfile_Main_420_8.0 as u32,
        Codec::Hevc444 => eAVEncH265VProfile_Main_444_8.0 as u32,
    }
}

struct Created {
    mft: IMFTransform,
    codec_api: Option<ICodecAPI>,
    in_id: u32,
    out_id: u32,
    input: DXGI_FORMAT,
    notes: Vec<String>,
}

unsafe fn set_u32(c: &ICodecAPI, k: &GUID, v: u32, what: &str, notes: &mut Vec<String>) {
    if let Err(e) = c.SetValue(k, &VARIANT::from(v)) {
        notes.push(tf!("{what} ayarlanamadı: {}", "{what} could not be set: {}", e.message()));
    }
}

/// Shuts the activated encoder down unless it was handed out: every early `?` below (a refused 4:4:4 profile in
/// the capability probe, a size the encoder does not take) would otherwise leak a hardware encoder session.
struct ShutdownUnlessKept<'a> {
    act: &'a IMFActivate,
    kept: bool,
}

impl Drop for ShutdownUnlessKept<'_> {
    fn drop(&mut self) {
        if !self.kept {
            unsafe {
                let _ = self.act.ShutdownObject();
            }
        }
    }
}

unsafe fn try_create(act: &IMFActivate, cfg: &EncoderConfig, mgr: &IMFDXGIDeviceManager) -> Result<Created> {
    let mut guard = ShutdownUnlessKept { act, kept: false };
    let mft: IMFTransform = act.ActivateObject()?;
    let attrs = mft.GetAttributes()?;
    attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
    mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;
    let (mut i, mut o) = ([0u32; 1], [0u32; 1]);
    let (in_id, out_id) = match mft.GetStreamIDs(&mut i, &mut o) {
        Ok(()) => (i[0], o[0]),
        Err(_) => (0, 0),
    };
    let mut notes = vec![];
    let codec_api = mft.cast::<ICodecAPI>().ok();
    if let Some(c) = &codec_api {
        set_u32(c, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR.0 as u32, t("hız denetimi (CBR)", "rate control (CBR)"), &mut notes);
        set_u32(c, &CODECAPI_AVEncCommonMeanBitRate, cfg.bitrate, t("bit hızı", "bitrate"), &mut notes);
        // VBV of ~8 frames: a keyframe cannot be dozens of frames big (it would flood a Wi-Fi link)
        let vbv = (cfg.bitrate as u64 * 8 / cfg.fps.max(1) as u64).min(u32::MAX as u64) as u32;
        set_u32(c, &CODECAPI_AVEncCommonBufferSize, vbv, "VBV", &mut notes);
        if let Err(e) = c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true)) {
            notes.push(tf!("düşük gecikme kipi ayarlanamadı: {}", "the low-latency mode could not be set: {}", e.message()));
        }
        let _ = c.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
        set_u32(c, &CODECAPI_AVEncMPVGOPSize, cfg.fps.max(1) * 120, "GOP", &mut notes);
    } else {
        notes.push(t("ICodecAPI yok", "no ICodecAPI").into());
    }
    let ot = MFCreateMediaType()?;
    ot.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    ot.SetGUID(&MF_MT_SUBTYPE, &subtype(cfg.codec))?;
    ot.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate)?;
    ot.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height))?;
    ot.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1))?;
    ot.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    ot.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    ot.SetUINT32(&MF_MT_MPEG2_PROFILE, profile(cfg.codec))?;
    mft.SetOutputType(out_id, &ot, 0)?;
    let mut last_err = None;
    for (sub, fmt) in input_formats(cfg.codec) {
        let it = MFCreateMediaType()?;
        it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        it.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        it.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height))?;
        it.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1))?;
        it.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        match mft.SetInputType(in_id, &it, 0) {
            Ok(()) => {
                guard.kept = true;
                return Ok(Created { mft, codec_api, in_id, out_id, input: fmt, notes });
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.map(|e| anyhow!(crate::win_err(&e))).unwrap_or_else(|| anyhow!(t("girdi biçimi kabul edilmedi", "the input format was not accepted"))))
}

unsafe fn sample_bytes(s: &IMFSample) -> Result<Vec<u8>> {
    let b = s.ConvertToContiguousBuffer()?;
    let mut p: *mut u8 = null_mut();
    let mut len = 0u32;
    b.Lock(&mut p, None, Some(&mut len))?;
    let v = std::slice::from_raw_parts(p, len as usize).to_vec();
    b.Unlock()?;
    Ok(v)
}

unsafe fn pull_output(mft: &IMFTransform, out_id: u32) -> Result<Option<EncodedFrame>> {
    let info = mft.GetOutputStreamInfo(out_id)?;
    let provides =
        info.dwFlags & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32) != 0;
    let own = if provides {
        None
    } else {
        let s = MFCreateSample()?;
        s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 20))?)?;
        Some(s)
    };
    let mut ob = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: out_id, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
    let mut status = 0u32;
    let r = mft.ProcessOutput(0, &mut ob, &mut status);
    let t_out = now_us();
    let sample = ManuallyDrop::take(&mut ob[0].pSample);
    ManuallyDrop::drop(&mut ob[0].pEvents);
    match r {
        Ok(()) => {
            let Some(s) = sample else { return Ok(None) };
            let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let sample_time = s.GetSampleTime().unwrap_or(0);
            Ok(Some(EncodedFrame { data: sample_bytes(&s)?, key, sample_time, t_out }))
        }
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
            let t = mft.GetOutputAvailableType(out_id, 0)?;
            mft.SetOutputType(out_id, &t, 0)?;
            Ok(None)
        }
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
        Err(e) => Err(anyhow!(crate::win_err(&e))),
    }
}

pub struct Encoder {
    mft: IMFTransform,
    codec_api: Option<ICodecAPI>,
    in_id: u32,
    need: Arc<(Mutex<u32>, Condvar)>,
    rx: Option<Receiver<EncodedFrame>>,
    pub name: String,
    pub notes: Vec<String>,
    pub cfg: EncoderConfig,
    /// Texture format the encoder wants (NV12, AYUV or BGRA).
    pub input_format: DXGI_FORMAT,
    failed: Arc<Mutex<Option<String>>>,
    overflow: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    frame_dur: i64,
    pub waits: u64,
    _mgr: IMFDXGIDeviceManager,
}

unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(g: &Gfx, cfg: &EncoderConfig) -> Result<Encoder> {
        if cfg.width < 64 || cfg.height < 64 || !cfg.width.is_multiple_of(2) || !cfg.height.is_multiple_of(2) {
            bail!(tf!("geçersiz kodlama boyutu {}x{}", "invalid encoding size {}x{}", cfg.width, cfg.height));
        }
        unsafe {
            let mut token = 0u32;
            let mut mgr = None;
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.ok_or_else(|| anyhow!(t("aygıt yöneticisi yok", "no device manager")))?;
            mgr.ResetDevice(&g.device, token)?;

            let mut errors = vec![];
            let mut chosen = None;
            for act in enum_hw(cfg.codec)? {
                let name = friendly_name(&act);
                match try_create(&act, cfg, &mgr) {
                    Ok(c) => {
                        chosen = Some((name, c));
                        break;
                    }
                    Err(e) => errors.push(format!("{name}: {e}")),
                }
            }
            let Some((name, c)) = chosen else {
                if errors.is_empty() {
                    bail!(tf!("bu bilgisayarda {} için donanım kodlayıcı yok", "this computer has no hardware encoder for {}", cfg.codec.label()));
                }
                bail!(tf!("{} donanım kodlayıcısı açılamadı: {}", "the {} hardware encoder could not be opened: {}", cfg.codec.label(), errors.join("; ")));
            };
            let mut notes = c.notes;
            for e in errors {
                notes.push(tf!("denenip geçilen kodlayıcı: {e}", "encoder tried and skipped: {e}"));
            }
            c.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            c.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let need = Arc::new((Mutex::new(0u32), Condvar::new()));
            let failed = Arc::new(Mutex::new(None::<String>));
            let overflow = Arc::new(AtomicBool::new(false));
            let (tx, rx): (SyncSender<EncodedFrame>, Receiver<EncodedFrame>) = mpsc::sync_channel(8);
            let events: IMFMediaEventGenerator = c.mft.cast()?;
            let moved = AssertSend((c.mft.clone(), events));
            let (need2, failed2, overflow2, out_id) = (need.clone(), failed.clone(), overflow.clone(), c.out_id);
            let thread = std::thread::Builder::new().name("duo-encoder-events".into()).spawn(move || {
                let moved = moved;
                let (mft, events) = moved.0;
                com_init();
                let _mm = crate::sched::MmcssGuard::join("Capture");
                loop {
                    let ev = match events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) {
                        Ok(ev) => ev,
                        Err(_) => break, // shut down
                    };
                    let ty = ev.GetType().unwrap_or(0);
                    if ty == METransformNeedInput.0 as u32 {
                        let (m, cv) = &*need2;
                        if let Ok(mut n) = m.lock() {
                            *n += 1;
                        }
                        cv.notify_one();
                    } else if ty == METransformHaveOutput.0 as u32 {
                        match pull_output(&mft, out_id) {
                            Ok(Some(f)) => match tx.try_send(f) {
                                Ok(()) => {}
                                Err(TrySendError::Full(_)) => overflow2.store(true, Ordering::Relaxed),
                                Err(TrySendError::Disconnected(_)) => break,
                            },
                            Ok(None) => {}
                            Err(e) => {
                                if let Ok(mut f) = failed2.lock() {
                                    *f = Some(tf!("kodlayıcı çıktı hatası: {e}", "encoder output error: {e}"));
                                }
                                // wake a waiting encode() so it sees the error
                                need2.1.notify_all();
                                break;
                            }
                        }
                    } else if ty == METransformDrainComplete.0 as u32 || ty == MEError.0 as u32 {
                        if ty == MEError.0 as u32 {
                            if let Ok(mut f) = failed2.lock() {
                                *f = Some(t("kodlayıcı hata bildirdi", "the encoder reported an error").into());
                            }
                            need2.1.notify_all();
                        }
                        break;
                    }
                }
            })?;
            Ok(Encoder {
                mft: c.mft,
                codec_api: c.codec_api,
                in_id: c.in_id,
                need,
                rx: Some(rx),
                name,
                notes,
                cfg: *cfg,
                input_format: c.input,
                failed,
                overflow,
                thread: Some(thread),
                frame_dur: 10_000_000 / cfg.fps.max(1) as i64,
                waits: 0,
                _mgr: mgr,
            })
        }
    }

    /// Feeds one texture (in [`Encoder::input_format`]). Waits up to 2 s for the encoder to want input; longer is
    /// an error (the watchdog restarts the pipeline).
    pub fn encode(&mut self, tex: &ID3D11Texture2D, sample_time: i64, force_key: bool) -> Result<()> {
        if let Some(e) = self.error() {
            bail!(e);
        }
        {
            let (m, cv) = &*self.need;
            let mut g = m.lock().map_err(|_| anyhow!(t("kodlayıcı kilidi bozuk", "encoder lock poisoned")))?;
            if *g == 0 {
                self.waits += 1;
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while *g == 0 {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    bail!(t("kodlayıcı 2 saniyedir yeni kare istemiyor", "the encoder has not asked for a frame for 2 seconds"));
                }
                g = cv.wait_timeout(g, left).map_err(|_| anyhow!(t("kodlayıcı kilidi bozuk", "encoder lock poisoned")))?.0;
                if let Some(e) = self.failed.lock().ok().and_then(|f| f.clone()) {
                    bail!(e);
                }
            }
            *g -= 1;
        }
        unsafe {
            if force_key {
                if let Some(c) = &self.codec_api {
                    let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(sample_time)?;
            s.SetSampleDuration(self.frame_dur)?;
            self.mft.ProcessInput(self.in_id, &s, 0)?;
        }
        Ok(())
    }

    /// The next encoded frame, if any (non-blocking).
    pub fn try_recv(&self) -> Option<EncodedFrame> {
        self.rx.as_ref()?.try_recv().ok()
    }

    /// Waits up to `timeout` for an encoded frame.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<EncodedFrame> {
        self.rx.as_ref()?.recv_timeout(timeout).ok()
    }

    /// Hands the output queue to another thread (the network sender). After this, `try_recv` / `recv_timeout`
    /// return nothing here.
    pub fn take_output(&mut self) -> Option<Receiver<EncodedFrame>> {
        self.rx.take()
    }

    /// New target bitrate and the frame rate frames are actually fed at.
    pub fn set_rate(&self, bitrate: u32, fps: u32) {
        let nominal = (bitrate as u64 * self.cfg.fps.max(1) as u64 / fps.clamp(1, self.cfg.fps.max(1)) as u64)
            .min(u32::MAX as u64) as u32;
        if let Some(c) = &self.codec_api {
            unsafe {
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(nominal));
            }
        }
    }

    /// True once after output frames were dropped because nobody took them (then the next frame must be a key).
    pub fn take_overflow(&self) -> bool {
        self.overflow.swap(false, Ordering::Relaxed)
    }

    pub fn error(&self) -> Option<String> {
        self.failed.lock().ok().and_then(|f| f.clone())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            // drop what is queued inside, end the stream, then shut down (the order async MFTs expect)
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
        crate::release_later((self.mft.clone(), self.codec_api.clone(), self._mgr.clone()));
        // the event thread ends once the MFT is shut down; a driver that never answers must not hang us
        if let Some(t) = self.thread.take() {
            let t0 = std::time::Instant::now();
            while !t.is_finished() && t0.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}
