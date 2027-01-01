//! Direct3D 11 device, adapter list, textures, and the GPU video processor that converts colour formats and scales
//! (BGRA -> NV12 on the sender, NV12 -> BGRA on the receiver). Based on the phase 0 spike.
use duo_core::lang;
use duo_core::tf;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;

use anyhow::{anyhow, Context, Result};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

pub const BIND_RT_SR: u32 = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
pub const BIND_RT: u32 = D3D11_BIND_RENDER_TARGET.0 as u32;
pub const NV12: DXGI_FORMAT = DXGI_FORMAT_NV12;
pub const BGRA: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
pub const AYUV: DXGI_FORMAT = DXGI_FORMAT_AYUV;

pub const VENDOR_NVIDIA: u32 = 0x10DE;
pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_INTEL: u32 = 0x8086;

pub fn vendor_name(id: u32) -> &'static str {
    match id {
        VENDOR_NVIDIA => "NVIDIA",
        VENDOR_AMD => "AMD",
        VENDOR_INTEL => "Intel",
        0x1414 => "Microsoft",
        _ => "?",
    }
}

#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub index: usize,
    pub device_name: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub attached: bool,
}

#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub index: usize,
    pub name: String,
    pub vendor: u32,
    pub vram_mb: u64,
    pub software: bool,
    pub luid: (u32, i32),
    pub outputs: Vec<OutputInfo>,
}

pub(crate) fn utf16(s: &[u16]) -> String {
    let n = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

pub fn list_adapters() -> Result<Vec<AdapterInfo>> {
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut v = vec![];
        let mut i = 0u32;
        while let Ok(a) = f.EnumAdapters1(i) {
            let d = a.GetDesc1()?;
            let mut outs = vec![];
            let mut j = 0u32;
            while let Ok(o) = a.EnumOutputs(j) {
                let od = o.GetDesc()?;
                let r = od.DesktopCoordinates;
                outs.push(OutputInfo {
                    index: j as usize,
                    device_name: utf16(&od.DeviceName),
                    x: r.left,
                    y: r.top,
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                    attached: od.AttachedToDesktop.as_bool(),
                });
                j += 1;
            }
            v.push(AdapterInfo {
                index: i as usize,
                name: utf16(&d.Description),
                vendor: d.VendorId,
                vram_mb: (d.DedicatedVideoMemory as u64) >> 20,
                software: d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0,
                luid: (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart),
                outputs: outs,
            });
            i += 1;
        }
        Ok(v)
    }
}

/// The hardware adapter with the most video memory (the discrete GPU on a PC with two).
pub fn best_adapter() -> Option<usize> {
    list_adapters().ok()?.into_iter().filter(|a| !a.software).max_by_key(|a| a.vram_mb).map(|a| a.index)
}

/// [`best_adapter`]'s card (the one [`Gfx::best`] opens).
pub fn best_adapter_info() -> Option<AdapterInfo> {
    list_adapters().ok()?.into_iter().filter(|a| !a.software).max_by_key(|a| a.vram_mb)
}

fn output_named(a: &IDXGIAdapter1, gdi: &str) -> Result<IDXGIOutput> {
    unsafe {
        let mut j = 0u32;
        while let Ok(o) = a.EnumOutputs(j) {
            j += 1;
            if utf16(&o.GetDesc()?.DeviceName).eq_ignore_ascii_case(gdi) {
                return Ok(o);
            }
        }
        Err(anyhow!(tf!("{gdi} ekranı yok", "the monitor {gdi} is missing")))
    }
}

pub struct Gfx {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter1,
    pub name: String,
    pub vendor: u32,
    pub warp: bool,
}

unsafe impl Send for Gfx {}
unsafe impl Sync for Gfx {}

impl Gfx {
    /// Device on adapter `index` (DXGI enumeration order).
    pub fn new(index: usize) -> Result<Gfx> {
        unsafe {
            let f: IDXGIFactory1 = CreateDXGIFactory1()?;
            let adapter = f.EnumAdapters1(index as u32).with_context(|| tf!("ekran kartı {index} yok", "no graphics card {index}"))?;
            Self::on_adapter(adapter, false)
        }
    }

    /// The best hardware adapter, or WARP (software rasteriser) when there is none, so the receiver can still
    /// show a picture on a PC without a usable GPU driver.
    pub fn best() -> Result<Gfx> {
        if let Some(i) = best_adapter() {
            if let Ok(g) = Gfx::new(i) {
                return Ok(g);
            }
        }
        Gfx::warp()
    }

    /// DXGI's LUID of this device's graphics card (None on WARP).
    pub fn luid(&self) -> Option<(u32, i32)> {
        if self.warp {
            return None;
        }
        unsafe { self.adapter.GetDesc1().ok().map(|d| (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart)) }
    }

    pub fn warp() -> Result<Gfx> {
        unsafe {
            let f: IDXGIFactory4 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter1 = f.EnumWarpAdapter()?;
            Self::on_adapter(adapter, true)
        }
    }

    unsafe fn on_adapter(adapter: IDXGIAdapter1, warp: bool) -> Result<Gfx> {
        let d = adapter.GetDesc1()?;
        let mut device = None;
        let mut ctx = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .or_else(|_| {
            // WARP has no video support: try without it
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
        })?;
        let device = device.ok_or_else(|| anyhow!(lang::t("D3D11 aygıtı oluşturulamadı", "the D3D11 device could not be created")))?;
        let ctx = ctx.ok_or_else(|| anyhow!(lang::t("D3D11 bağlamı yok", "no D3D11 context")))?;
        let mt: ID3D11Multithread = ctx.cast()?;
        let _ = mt.SetMultithreadProtected(true);
        Ok(Gfx { device, ctx, adapter, name: utf16(&d.Description), vendor: d.VendorId, warp })
    }

    /// The monitor "\\.\DISPLAY3" on this device's graphics card, asked from Windows now: `self.adapter` keeps the
    /// layout of the moment it was listed (a monitor that moved since is still at its old place there).
    pub fn output_now(&self, gdi: &str) -> Result<IDXGIOutput> {
        unsafe {
            let mine = self.adapter.GetDesc1()?.AdapterLuid;
            let f: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut i = 0u32;
            while let Ok(a) = f.EnumAdapters1(i) {
                i += 1;
                let l = a.GetDesc1()?.AdapterLuid;
                if (l.LowPart, l.HighPart) == (mine.LowPart, mine.HighPart) {
                    return output_named(&a, gdi);
                }
            }
            Err(anyhow!(lang::t("ekran kartı artık yok", "the graphics card is gone")))
        }
    }

    /// The same monitor as [`Gfx::output_now`] in the list this device was made from.
    pub fn output_then(&self, gdi: &str) -> Result<IDXGIOutput> {
        output_named(&self.adapter, gdi)
    }

    /// The device's GPU work is scheduled ahead of normal applications (if the driver allows; harmless if not).
    pub fn raise_gpu_priority(&self) -> bool {
        unsafe { self.device.cast::<IDXGIDevice>().and_then(|d| d.SetGPUThreadPriority(7)).is_ok() }
    }

    pub fn tex(&self, w: u32, h: u32, fmt: DXGI_FORMAT, bind: u32) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t))? };
        t.ok_or_else(|| anyhow!(lang::t("doku oluşturulamadı", "the texture could not be created")))
    }

    pub fn staging(&self, w: u32, h: u32, fmt: DXGI_FORMAT, write: bool) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: if write { D3D11_CPU_ACCESS_WRITE.0 as u32 } else { D3D11_CPU_ACCESS_READ.0 as u32 },
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t))? };
        t.ok_or_else(|| anyhow!(lang::t("ara doku oluşturulamadı", "the staging texture could not be created")))
    }

    /// Reads a BGRA texture back (tests, PNG dumps).
    pub fn read_bgra(&self, tex: &ID3D11Texture2D) -> Result<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            let st = self.staging(d.Width, d.Height, d.Format, false)?;
            self.ctx.CopyResource(&st, tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let (w, h) = (d.Width as usize, d.Height as usize);
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                let row = std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w * 4);
                out[y * w * 4..(y + 1) * w * 4].copy_from_slice(row);
            }
            self.ctx.Unmap(&st, 0);
            Ok((d.Width, d.Height, out))
        }
    }

    pub fn save_png(&self, tex: &ID3D11Texture2D, path: &str) -> Result<()> {
        let (w, h, bgra) = self.read_bgra(tex)?;
        save_bgra_png(w, h, &bgra, path)
    }
}

pub fn save_bgra_png(w: u32, h: u32, bgra: &[u8], path: &str) -> Result<()> {
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for (i, px) in bgra.as_chunks::<4>().0.iter().enumerate() {
        rgb[i * 3] = px[2];
        rgb[i * 3 + 1] = px[1];
        rgb[i * 3 + 2] = px[0];
    }
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut e = png::Encoder::new(file, w, h);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(&rgb)?;
    Ok(())
}

/// GPU video processor: colour conversion and scaling. `to_yuv`: BGRA -> YUV (sender), else YUV -> BGRA.
pub struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    in_views: Vec<((usize, u32), ID3D11VideoProcessorInputView)>,
    out_views: Vec<(usize, ID3D11VideoProcessorOutputView)>,
}

unsafe impl Send for Converter {}

impl Converter {
    pub fn new(g: &Gfx, iw: u32, ih: u32, ow: u32, oh: u32, to_yuv: bool) -> Result<Converter> {
        unsafe {
            let vdev: ID3D11VideoDevice = g.device.cast().context(lang::t("bu ekran kartında video işlemcisi yok", "this graphics card has no video processor"))?;
            let vctx: ID3D11VideoContext = g.ctx.cast()?;
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: iw,
                InputHeight: ih,
                OutputFrameRate: rate,
                OutputWidth: ow,
                OutputHeight: oh,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let en = vdev.CreateVideoProcessorEnumerator(&cd)?;
            let vp = vdev.CreateVideoProcessor(&en, 0)?;
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            // bit 1 RGB range (0 = full), bit 2 YCbCr matrix (1 = BT.709), bits 4-5 nominal range (1 = 16-235)
            let rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let yuv = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            if to_yuv {
                vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &rgb);
                vctx.VideoProcessorSetOutputColorSpace(&vp, &yuv);
            } else {
                vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &yuv);
                vctx.VideoProcessorSetOutputColorSpace(&vp, &rgb);
            }
            Ok(Converter { vdev, vctx, en, vp, in_views: vec![], out_views: vec![] })
        }
    }

    /// Whether the processor can write `fmt` (e.g. AYUV for 4:4:4).
    pub fn supports_output(&self, fmt: DXGI_FORMAT) -> bool {
        unsafe {
            self.en
                .CheckVideoProcessorFormat(fmt)
                .map(|f| f & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 != 0)
                .unwrap_or(false)
        }
    }

    /// Whether the processor can read `fmt` (e.g. AYUV pictures from a 4:4:4 decoder).
    pub fn supports_input(&self, fmt: DXGI_FORMAT) -> bool {
        unsafe {
            self.en
                .CheckVideoProcessorFormat(fmt)
                .map(|f| f & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 != 0)
                .unwrap_or(false)
        }
    }

    fn in_view(&mut self, src: &ID3D11Texture2D, slice: u32) -> Result<ID3D11VideoProcessorInputView> {
        let key = (src.as_raw() as usize, slice);
        if let Some((_, v)) = self.in_views.iter().find(|(k, _)| *k == key) {
            return Ok(v.clone());
        }
        let d = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice } },
        };
        let mut v = None;
        unsafe { self.vdev.CreateVideoProcessorInputView(src, &self.en, &d, Some(&mut v))? };
        let v = v.ok_or_else(|| anyhow!(lang::t("giriş görünümü yok", "no input view")))?;
        if self.in_views.len() >= 64 {
            self.in_views.clear();
        }
        self.in_views.push((key, v.clone()));
        Ok(v)
    }

    fn out_view(&mut self, dst: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView> {
        let key = dst.as_raw() as usize;
        if let Some((_, v)) = self.out_views.iter().find(|(k, _)| *k == key) {
            return Ok(v.clone());
        }
        let d = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut v = None;
        unsafe { self.vdev.CreateVideoProcessorOutputView(dst, &self.en, &d, Some(&mut v))? };
        let v = v.ok_or_else(|| anyhow!(lang::t("çıkış görünümü yok", "no output view")))?;
        if self.out_views.len() >= 32 {
            self.out_views.clear();
        }
        self.out_views.push((key, v.clone()));
        Ok(v)
    }

    /// Converts (and scales) `src` (array slice `src_slice`) into `dst`. Views are cached per texture, so `dst`
    /// should be a long-lived texture (a pool), not a swap-chain buffer.
    pub fn blt(&mut self, src: &ID3D11Texture2D, src_slice: u32, dst: &ID3D11Texture2D) -> Result<()> {
        let iv = self.in_view(src, src_slice)?;
        let ov = self.out_view(dst)?;
        unsafe {
            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: null_mut(),
                pInputSurface: ManuallyDrop::new(Some(iv)),
                ppFutureSurfaces: null_mut(),
                ppPastSurfacesRight: null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: null_mut(),
            }];
            let r = self.vctx.VideoProcessorBlt(&self.vp, &ov, 0, &streams);
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            r?;
        }
        Ok(())
    }

    /// Only the top-left `w` x `h` of the input is used (decoders pad 1080 to 1088).
    pub fn set_source_rect(&self, w: u32, h: u32) {
        let r = windows::Win32::Foundation::RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        unsafe { self.vctx.VideoProcessorSetStreamSourceRect(&self.vp, 0, true, Some(&r)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_and_a_conversion_roundtrip() {
        let Ok(g) = Gfx::best() else { return };
        let (w, h) = (64u32, 32u32);
        let src = g.tex(w, h, BGRA, BIND_RT_SR).unwrap();
        // fill with a flat grey through an upload
        let px: Vec<u8> = (0..w * h).flat_map(|_| [128u8, 128, 128, 255]).collect();
        unsafe { g.ctx.UpdateSubresource(&src, 0, None, px.as_ptr() as *const _, w * 4, 0) };
        let Ok(mut to) = Converter::new(&g, w, h, w, h, true) else { return };
        let mut back = Converter::new(&g, w, h, w, h, false).unwrap();
        let nv = g.tex(w, h, NV12, BIND_RT).unwrap();
        let out = g.tex(w, h, BGRA, BIND_RT_SR).unwrap();
        to.blt(&src, 0, &nv).unwrap();
        back.blt(&nv, 0, &out).unwrap();
        let (_, _, data) = g.read_bgra(&out).unwrap();
        let c = &data[(16 * w as usize + 32) * 4..][..3];
        for v in c {
            assert!((*v as i32 - 128).abs() <= 3, "grey survives BGRA->NV12->BGRA: {c:?}");
        }
    }
}
