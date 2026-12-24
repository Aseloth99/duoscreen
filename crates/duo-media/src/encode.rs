//! Video encoder through Media Foundation. Input: a GPU texture (NV12, or AYUV/ARGB32 for 4:4:4), output: Annex-B
//! access units.
//!
//! - **Hardware** (asynchronous MFTs: NVIDIA NVENC, AMD AMF/VCN and Intel Quick Sync all register one for H.264 and
//!   HEVC). The ones of the graphics card that holds the captured picture are tried first (`MFT_ENUM_ADAPTER_LUID`):
//!   on a laptop with two GPUs the other card's encoder could only work through a copy across the cards.
//! - **Software** ("Yazılımla Kodla", or when no hardware encoder opens): Microsoft's H.264 encoder that comes with
//!   Windows, on the CPU. The NV12 picture is read back from the GPU and encoded on a thread of its own, so the
//!   capture loop never waits for the CPU work longer than one frame (it then goes at the encoder's pace).
//!
//! Low-latency settings: low-latency mode, CBR with a VBV of a few frames (bounded frame sizes, so a frame never
//! floods the link), no B frames, a keyframe only on request (plus a safety one every two minutes).
//! The bitrate can change while running. A lower frame rate than the configured one is compensated by raising the
//! encoder's nominal bitrate (it assumes the configured rate when spending bits).
use duo_core::lang::t;
use duo_core::tf;
use std::mem::ManuallyDrop;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use duo_core::proto::Codec;
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::{ID3D11DeviceContext, ID3D11Texture2D, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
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
    /// Microsoft's software H.264 encoder on the CPU instead of the graphics card's (H.264 only).
    pub software: bool,
}

/// The software encoder's largest picture: at 1080p a current 6-core CPU keeps 60 fps with room to spare; larger
/// pictures are scaled down to it by the GPU before the read-back.
pub const SOFTWARE_MAX: (u32, u32) = (1920, 1080);
/// The software encoder's highest frame rate (120 fps would only burn the CPU for a desktop picture).
pub const SOFTWARE_MAX_FPS: u32 = 60;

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

type MftEnum2Fn = unsafe extern "system" fn(
    GUID,
    u32,
    *const MFT_REGISTER_TYPE_INFO,
    *const MFT_REGISTER_TYPE_INFO,
    *mut std::ffi::c_void,
    *mut *mut Option<IMFActivate>,
    *mut u32,
) -> windows::core::HRESULT;

/// `MFTEnum2` looked up at run time: Windows 10 before 1703 lacks it, and a static import would keep the whole program
/// from starting there (it then lists every encoder with `MFTEnumEx`). The program's own floor is 1607 (its DPI calls).
fn mft_enum2() -> Option<MftEnum2Fn> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    unsafe {
        let m = GetModuleHandleW(windows::core::w!("mfplat.dll")).ok()?;
        let f = GetProcAddress(m, windows::core::s!("MFTEnum2"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, MftEnum2Fn>(f))
    }
}

/// Whether `MFTEnum2` was found (Windows 10 1703 or newer).
pub fn mft_enum2_present() -> bool {
    mft_enum2().is_some()
}

/// The hardware encoders for `codec`: those of the adapter with `luid` (DXGI's LUID of the graphics card that holds the
/// picture) when given and Windows can tell (`MFTEnum2`, Windows 10 1703+), else every one Windows lists.
unsafe fn enum_hw(codec: Codec, luid: Option<(u32, i32)>, strict: bool) -> Result<Vec<IMFActivate>> {
    let out = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let mut arr: *mut Option<IMFActivate> = null_mut();
    let mut n = 0u32;
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut on_adapter = false;
    if let Some((low, high)) = luid {
        let mut attrs = None;
        if MFCreateAttributes(&mut attrs, 1).is_ok() {
            if let Some(a) = attrs {
                let mut blob = [0u8; 8];
                blob[..4].copy_from_slice(&low.to_le_bytes());
                blob[4..].copy_from_slice(&high.to_le_bytes());
                on_adapter = a.SetBlob(&MFT_ENUM_ADAPTER_LUID, &blob).is_ok()
                    && mft_enum2().is_some_and(|f| f(MFT_CATEGORY_VIDEO_ENCODER, flags.0 as u32, null(), &out, a.as_raw(), &mut arr, &mut n).is_ok())
                    && n > 0;
            }
        }
    }
    if !on_adapter {
        if !arr.is_null() {
            CoTaskMemFree(Some(arr as *const _));
            arr = null_mut();
        }
        n = 0;
        // `strict`: only what Windows says is this card's own (none when it cannot tell)
        if strict {
            return Ok(vec![]);
        }
        MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&out), &mut arr, &mut n)?;
    }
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

/// Names of the hardware encoders for `codec` on this PC (every graphics card's).
pub fn hw_encoder_names(codec: Codec) -> Vec<String> {
    unsafe { enum_hw(codec, None, false).map(|v| v.iter().map(|a| friendly_name(a)).collect()).unwrap_or_default() }
}

/// Names of the hardware encoders for `codec` of the graphics card `g` (what [`Encoder::new`] tries first).
pub fn hw_encoder_names_on(g: &Gfx, codec: Codec) -> Vec<String> {
    unsafe { enum_hw(codec, adapter_luid(g), false).map(|v| v.iter().map(|a| friendly_name(a)).collect()).unwrap_or_default() }
}

/// Names of the hardware encoders Windows lists as the graphics card `g`'s own (`MFTEnum2` by its LUID); empty when it
/// cannot tell (WARP, Windows 10 before 1703) or the card has none (no fallback to every card's, unlike
/// [`hw_encoder_names_on`]).
pub fn hw_encoder_names_only_on(g: &Gfx, codec: Codec) -> Vec<String> {
    let Some(luid) = adapter_luid(g) else { return vec![] };
    unsafe { enum_hw(codec, Some(luid), true).map(|v| v.iter().map(|a| friendly_name(a)).collect()).unwrap_or_default() }
}

fn adapter_luid(g: &Gfx) -> Option<(u32, i32)> {
    if g.warp {
        return None;
    }
    unsafe { g.adapter.GetDesc1().ok().map(|d| (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart)) }
}

/// The name the UI shows for the software encoder.
pub fn software_name() -> String {
    t("Microsoft H.264 (yazılım, işlemcide)", "Microsoft H.264 (software, on the CPU)").into()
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
    let c = configure(mft, cfg)?;
    guard.kept = true;
    Ok(c)
}

/// Microsoft's H.264 encoder (a synchronous software MFT that comes with Windows; missing from the "N" editions
/// without the Media Feature Pack), set up like the hardware ones plus "speed over quality".
unsafe fn create_software(cfg: &EncoderConfig) -> Result<Created> {
    if cfg.codec != Codec::H264 {
        bail!(tf!("{} için yazılım kodlayıcı yok", "there is no software encoder for {}", cfg.codec.label()));
    }
    if cfg.width > 4096 || cfg.height > 2304 {
        bail!(tf!("yazılım kodlayıcı için çok büyük: {}x{}", "too large for the software encoder: {}x{}", cfg.width, cfg.height));
    }
    let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)
        .map_err(|e| anyhow!(tf!("Microsoft H.264 kodlayıcısı yok: {}", "Microsoft's H.264 encoder is missing: {}", crate::win_err(&e))))?;
    if let Ok(c) = mft.cast::<ICodecAPI>() {
        // 0 = fastest: a desktop picture at 1080p60 must not take a whole CPU
        let _ = c.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &VARIANT::from(SOFTWARE_SPEED));
    }
    configure(mft, cfg)
}

/// The software encoder's quality/speed balance (0..=100, lower = faster; measured in `tests::software_*`).
const SOFTWARE_SPEED: u32 = 0;

/// Low-latency CBR settings, then the output and input types (in that order: an encoder takes the input type only
/// once it knows the output).
unsafe fn configure(mft: IMFTransform, cfg: &EncoderConfig) -> Result<Created> {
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

/// One `ProcessOutput` of a synchronous encoder.
enum Pull {
    Frame(EncodedFrame),
    /// Everything that was fed is out.
    NeedInput,
    /// The output type changed (set again): ask once more.
    Again,
}

unsafe fn pull(mft: &IMFTransform, out_id: u32, min_buf: u32) -> Result<Pull> {
    let info = mft.GetOutputStreamInfo(out_id)?;
    let provides =
        info.dwFlags & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32) != 0;
    let own = if provides {
        None
    } else {
        let s = MFCreateSample()?;
        s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(min_buf))?)?;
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
            let Some(s) = sample else { return Ok(Pull::Again) };
            let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let sample_time = s.GetSampleTime().unwrap_or(0);
            Ok(Pull::Frame(EncodedFrame { data: sample_bytes(&s)?, key, sample_time, t_out }))
        }
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
            let t = mft.GetOutputAvailableType(out_id, 0)?;
            mft.SetOutputType(out_id, &t, 0)?;
            Ok(Pull::Again)
        }
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Pull::NeedInput),
        Err(e) => Err(anyhow!(crate::win_err(&e))),
    }
}

/// An asynchronous (hardware) encoder said it has output: one frame or nothing.
unsafe fn pull_output(mft: &IMFTransform, out_id: u32) -> Result<Option<EncodedFrame>> {
    Ok(match pull(mft, out_id, 1 << 20)? {
        Pull::Frame(f) => Some(f),
        Pull::NeedInput | Pull::Again => None,
    })
}

pub struct Encoder {
    backend: Backend,
    rx: Option<Receiver<EncodedFrame>>,
    pub name: String,
    pub notes: Vec<String>,
    pub cfg: EncoderConfig,
    /// Texture format the encoder wants (NV12, AYUV or BGRA).
    pub input_format: DXGI_FORMAT,
    /// Runs on the CPU (Microsoft's software H.264 encoder).
    pub software: bool,
    failed: Arc<Mutex<Option<String>>>,
    overflow: Arc<AtomicBool>,
    frame_dur: i64,
    pub waits: u64,
}

enum Backend {
    Hw(HwParts),
    Sw(SwParts),
}

/// An asynchronous hardware MFT: it asks for input (`need`) and hands out frames from its event thread.
struct HwParts {
    mft: IMFTransform,
    codec_api: Option<ICodecAPI>,
    in_id: u32,
    need: Arc<(Mutex<u32>, Condvar)>,
    thread: Option<JoinHandle<()>>,
    mgr: IMFDXGIDeviceManager,
}

/// The software encoder: the capture thread reads the NV12 picture back from the GPU and leaves it in `queue`; the
/// encoder thread takes it, encodes it and hands the frame out like the hardware event thread does.
struct SwParts {
    queue: Arc<SwQueue>,
    thread: Option<JoinHandle<()>>,
    ctx: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    /// The nominal bitrate the encoder thread sets before its next frame (the MFT is only touched on its thread).
    bitrate: Arc<AtomicU32>,
}

#[derive(Default)]
struct SwState {
    job: Option<SwJob>,
    /// A picture buffer the encoder thread is done with (no new allocation per frame).
    spare: Option<Vec<u8>>,
    stop: bool,
}

struct SwJob {
    nv12: Vec<u8>,
    time: i64,
    key: bool,
}

#[derive(Default)]
struct SwQueue {
    st: Mutex<SwState>,
    cv: Condvar,
}

unsafe impl Send for Encoder {}

impl Encoder {
    /// Opens an encoder for `cfg`: Microsoft's software H.264 encoder with `cfg.software`, otherwise a hardware one
    /// (those of `g`'s graphics card first).
    pub fn new(g: &Gfx, cfg: &EncoderConfig) -> Result<Encoder> {
        if cfg.width < 64 || cfg.height < 64 || !cfg.width.is_multiple_of(2) || !cfg.height.is_multiple_of(2) {
            bail!(tf!("geçersiz kodlama boyutu {}x{}", "invalid encoding size {}x{}", cfg.width, cfg.height));
        }
        if cfg.software {
            return Self::new_software(g, cfg);
        }
        unsafe {
            let mut token = 0u32;
            let mut mgr = None;
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.ok_or_else(|| anyhow!(t("aygıt yöneticisi yok", "no device manager")))?;
            mgr.ResetDevice(&g.device, token)?;

            let mut errors = vec![];
            let mut chosen = None;
            for act in enum_hw(cfg.codec, adapter_luid(g), false)? {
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
                backend: Backend::Hw(HwParts { mft: c.mft, codec_api: c.codec_api, in_id: c.in_id, need, thread: Some(thread), mgr }),
                rx: Some(rx),
                name,
                notes,
                cfg: *cfg,
                input_format: c.input,
                software: false,
                failed,
                overflow,
                frame_dur: 10_000_000 / cfg.fps.max(1) as i64,
                waits: 0,
            })
        }
    }

    fn new_software(g: &Gfx, cfg: &EncoderConfig) -> Result<Encoder> {
        unsafe {
            let c = create_software(cfg)?;
            // the picture comes back from the GPU through this (NV12, the encoder's own format)
            let staging = g.staging(cfg.width, cfg.height, DXGI_FORMAT_NV12, false)?;
            let _ = c.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = c.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            let failed = Arc::new(Mutex::new(None::<String>));
            let overflow = Arc::new(AtomicBool::new(false));
            let queue = Arc::new(SwQueue::default());
            let bitrate = Arc::new(AtomicU32::new(cfg.bitrate));
            let (tx, rx): (SyncSender<EncodedFrame>, Receiver<EncodedFrame>) = mpsc::sync_channel(8);
            let moved = AssertSend((c.mft, c.codec_api));
            let (q2, failed2, overflow2, rate2, cfg2) = (queue.clone(), failed.clone(), overflow.clone(), bitrate.clone(), *cfg);
            let (in_id, out_id) = (c.in_id, c.out_id);
            let thread = std::thread::Builder::new().name("duo-encoder-cpu".into()).spawn(move || {
                let moved = moved;
                let (mft, api) = moved.0;
                com_init();
                let _mm = crate::sched::MmcssGuard::join("Capture");
                if let Err(e) = software_loop(&mft, api.as_ref(), in_id, out_id, &cfg2, &q2, &tx, &overflow2, &rate2) {
                    if let Ok(mut f) = failed2.lock() {
                        *f = Some(tf!("yazılım kodlayıcı hatası: {e}", "software encoder error: {e}"));
                    }
                }
                // wake a waiting encode() so it sees the error (or the end)
                if let Ok(mut st) = q2.st.lock() {
                    st.stop = true;
                }
                q2.cv.notify_all();
                let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                crate::release_later(AssertSend((mft, api)));
            })?;
            Ok(Encoder {
                backend: Backend::Sw(SwParts { queue, thread: Some(thread), ctx: g.ctx.clone(), staging, bitrate }),
                rx: Some(rx),
                name: software_name(),
                notes: c.notes,
                cfg: *cfg,
                input_format: DXGI_FORMAT_NV12,
                software: true,
                failed,
                overflow,
                frame_dur: 10_000_000 / cfg.fps.max(1) as i64,
                waits: 0,
            })
        }
    }

    /// Feeds one texture (in [`Encoder::input_format`]). Waits up to 2 s for the encoder to want input; longer is
    /// an error (the watchdog restarts the pipeline).
    pub fn encode(&mut self, tex: &ID3D11Texture2D, sample_time: i64, force_key: bool) -> Result<()> {
        if let Some(e) = self.error() {
            bail!(e);
        }
        match &self.backend {
            Backend::Hw(hw) => {
                {
                    let (m, cv) = &*hw.need;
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
                        if let Some(c) = &hw.codec_api {
                            let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                        }
                    }
                    let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false)?;
                    let s = MFCreateSample()?;
                    s.AddBuffer(&buf)?;
                    s.SetSampleTime(sample_time)?;
                    s.SetSampleDuration(self.frame_dur)?;
                    hw.mft.ProcessInput(hw.in_id, &s, 0)?;
                }
                Ok(())
            }
            Backend::Sw(sw) => {
                let spare = sw.queue.st.lock().ok().and_then(|mut s| s.spare.take());
                let nv12 = unsafe { read_nv12(&sw.ctx, &sw.staging, tex, self.cfg.width as usize, self.cfg.height as usize, spare)? };
                let poisoned = || anyhow!(t("kodlayıcı kilidi bozuk", "encoder lock poisoned"));
                let mut st = sw.queue.st.lock().map_err(|_| poisoned())?;
                if st.job.is_some() {
                    self.waits += 1;
                }
                // the CPU is still on the frame before: wait for it (the capture then goes at the encoder's pace)
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while st.job.is_some() && !st.stop {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    if left.is_zero() {
                        bail!(t("kodlayıcı 2 saniyedir yeni kare istemiyor", "the encoder has not asked for a frame for 2 seconds"));
                    }
                    st = sw.queue.cv.wait_timeout(st, left).map_err(|_| poisoned())?.0;
                }
                if st.stop {
                    drop(st);
                    bail!(self.error().unwrap_or_else(|| t("yazılım kodlayıcı durdu", "the software encoder stopped").into()));
                }
                st.job = Some(SwJob { nv12, time: sample_time, key: force_key });
                drop(st);
                sw.queue.cv.notify_all();
                Ok(())
            }
        }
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
        match &self.backend {
            Backend::Hw(hw) => {
                if let Some(c) = &hw.codec_api {
                    unsafe {
                        let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(nominal));
                    }
                }
            }
            Backend::Sw(sw) => sw.bitrate.store(nominal, Ordering::Relaxed),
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

/// Copies the NV12 texture `tex` into `staging` and reads it out, tightly packed (Y rows, then the interleaved UV
/// rows), into `spare` (or a new buffer).
unsafe fn read_nv12(ctx: &ID3D11DeviceContext, staging: &ID3D11Texture2D, tex: &ID3D11Texture2D, w: usize, h: usize, spare: Option<Vec<u8>>) -> Result<Vec<u8>> {
    ctx.CopyResource(staging, tex);
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
    let pitch = m.RowPitch as usize;
    let base = m.pData as *const u8;
    let mut out = spare.unwrap_or_default();
    out.clear();
    out.reserve(w * h * 3 / 2);
    if base.is_null() || pitch < w {
        ctx.Unmap(staging, 0);
        bail!(t("kodlanacak resim okunamadı", "the picture to encode could not be read"));
    }
    for y in 0..h {
        out.extend_from_slice(std::slice::from_raw_parts(base.add(y * pitch), w));
    }
    // D3D11 maps NV12 as one block: the UV plane follows the Y plane at RowPitch * Height
    let uv = base.add(pitch * h);
    for y in 0..h / 2 {
        out.extend_from_slice(std::slice::from_raw_parts(uv.add(y * pitch), w));
    }
    ctx.Unmap(staging, 0);
    Ok(out)
}

/// The software encoder's thread: takes each picture from `q`, encodes it and sends what comes out. Returns at the
/// end (`stop`) or on the first error.
#[allow(clippy::too_many_arguments)]
unsafe fn software_loop(
    mft: &IMFTransform,
    api: Option<&ICodecAPI>,
    in_id: u32,
    out_id: u32,
    cfg: &EncoderConfig,
    q: &SwQueue,
    tx: &SyncSender<EncodedFrame>,
    overflow: &AtomicBool,
    rate: &AtomicU32,
) -> Result<()> {
    let frame_dur = 10_000_000 / cfg.fps.max(1) as i64;
    let min_buf = (cfg.width * cfg.height * 3 / 2).max(1 << 20);
    let mut cur_rate = cfg.bitrate;
    loop {
        let job = {
            let mut st = q.st.lock().map_err(|_| anyhow!("lock"))?;
            loop {
                if st.stop {
                    return Ok(());
                }
                if let Some(j) = st.job.take() {
                    break j;
                }
                st = q.cv.wait(st).map_err(|_| anyhow!("lock"))?;
            }
        };
        // the capture thread may hand over the next picture while this one is encoded
        q.cv.notify_all();
        if let Some(c) = api {
            let r = rate.load(Ordering::Relaxed);
            if r != cur_rate {
                cur_rate = r;
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(r));
            }
            if job.key {
                let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
        }
        let buf = MFCreateMemoryBuffer(job.nv12.len() as u32)?;
        {
            let mut p: *mut u8 = null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(job.nv12.as_ptr(), p, job.nv12.len());
            buf.Unlock()?;
        }
        buf.SetCurrentLength(job.nv12.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        s.SetSampleTime(job.time)?;
        s.SetSampleDuration(frame_dur)?;
        let mut fed = false;
        for _ in 0..2 {
            match mft.ProcessInput(in_id, &s, 0) {
                Ok(()) => {
                    fed = true;
                    break;
                }
                // output still waiting: take it, then the input goes in
                Err(e) if e.code() == MF_E_NOTACCEPTING => drain(mft, out_id, min_buf, tx, overflow)?,
                Err(e) => bail!(crate::win_err(&e)),
            }
        }
        if !fed {
            bail!(t("kodlayıcı resmi almadı", "the encoder did not take the picture"));
        }
        drain(mft, out_id, min_buf, tx, overflow)?;
        if let Ok(mut st) = q.st.lock() {
            st.spare = Some(job.nv12);
        }
    }
}

/// Everything a synchronous encoder has ready goes out.
unsafe fn drain(mft: &IMFTransform, out_id: u32, min_buf: u32, tx: &SyncSender<EncodedFrame>, overflow: &AtomicBool) -> Result<()> {
    for _ in 0..16 {
        match pull(mft, out_id, min_buf)? {
            Pull::Frame(f) => match tx.try_send(f) {
                Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                Err(TrySendError::Full(_)) => overflow.store(true, Ordering::Relaxed),
            },
            Pull::Again => {}
            Pull::NeedInput => return Ok(()),
        }
    }
    Ok(())
}

impl Drop for Encoder {
    fn drop(&mut self) {
        match &mut self.backend {
            Backend::Hw(hw) => {
                unsafe {
                    // drop what is queued inside, end the stream, then shut down (the order async MFTs expect)
                    let _ = hw.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                    let _ = hw.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                    let _ = hw.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                    if let Ok(s) = hw.mft.cast::<IMFShutdown>() {
                        let _ = s.Shutdown();
                    }
                }
                crate::release_later((hw.mft.clone(), hw.codec_api.clone(), hw.mgr.clone()));
                // the event thread ends once the MFT is shut down; a driver that never answers must not hang us
                wait_thread(hw.thread.take());
            }
            Backend::Sw(sw) => {
                if let Ok(mut st) = sw.queue.st.lock() {
                    st.stop = true;
                    st.job = None;
                }
                sw.queue.cv.notify_all();
                // the thread finishes the frame it is on (a few ms), then lets the MFT go
                wait_thread(sw.thread.take());
            }
        }
    }
}

/// Joins `t` if it ends within a second (a stuck driver must not hang the caller; the thread is left behind then).
fn wait_thread(t: Option<JoinHandle<()>>) {
    if let Some(t) = t {
        let t0 = std::time::Instant::now();
        while !t.is_finished() && t0.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
}
