//! Screen capture with Desktop Duplication. The new image is copied into our own texture and the duplication frame
//! is released at once (holding it stalls the desktop). The mouse pointer comes separately (position + shape), so it
//! is sent on its own and drawn by the receiver: it moves at once even when the video frame is still in flight.
use duo_core::lang::t;
use duo_core::tf;
use anyhow::{anyhow, Result};
use windows::core::Interface;
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

use crate::gfx::{Gfx, BIND_RT_SR};

/// A pointer image ready to draw: premultiplied BGRA plus a mask of pixels that invert the screen below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub bgra: Vec<u8>,
    /// width*height bytes, 255 = invert the screen (classic I-beam), 0 = normal. Empty if none.
    pub invert: Vec<u8>,
}

/// Pointer position: top-left of the shape, relative to the captured monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerPos {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Default)]
pub struct Captured {
    /// The desktop image changed (our texture holds the new one).
    pub new_image: bool,
    pub pointer: Option<PointerPos>,
    pub shape: Option<PointerShape>,
}

#[derive(Debug)]
pub enum CaptureError {
    /// Mode change, desktop switch, full-screen app: open the duplication again.
    AccessLost,
    /// The secure desktop (UAC prompt, lock screen) cannot be captured; try again later.
    Unavailable,
    Failed(anyhow::Error),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::AccessLost => f.write_str(t(
                "ekran yakalama kesildi (ekran kipi ya da masaüstü değişti)",
                "screen capture was interrupted (the display mode or the desktop changed)",
            )),
            CaptureError::Unavailable => f.write_str(t(
                "güvenli masaüstü (UAC / kilit ekranı) yakalanamaz",
                "the secure desktop (UAC / lock screen) cannot be captured",
            )),
            CaptureError::Failed(e) => f.write_str(&tf!("ekran yakalanamadı: {e}", "the screen could not be captured: {e}")),
        }
    }
}

impl std::error::Error for CaptureError {}

pub struct DupCapture {
    dup: IDXGIOutputDuplication,
    ctx: ID3D11DeviceContext,
    pub tex: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub format: DXGI_FORMAT,
    shape_buf: Vec<u8>,
    pub images: u64,
}

unsafe impl Send for DupCapture {}

const SHAPE_MONOCHROME: u32 = 1;
const SHAPE_COLOR: u32 = 2;
const SHAPE_MASKED_COLOR: u32 = 4;

impl DupCapture {
    /// Duplicates output `output_index` of the device's adapter.
    pub fn open(g: &Gfx, output_index: u32) -> Result<DupCapture> {
        unsafe {
            let o = g.adapter.EnumOutputs(output_index).map_err(|e| anyhow!(tf!("çıkış {output_index} yok: {}", "output {output_index} is missing: {}", crate::win_err(&e))))?;
            // BGRA even when the desktop is in an HDR / 10-bit mode (needs Windows 10 1703+ and DPI awareness);
            // the older call is the fallback.
            let dup = match o.cast::<IDXGIOutput5>() {
                Ok(o5) => match o5.DuplicateOutput1(&g.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                    Ok(d) => d,
                    Err(_) => o.cast::<IDXGIOutput1>()?.DuplicateOutput(&g.device)?,
                },
                Err(_) => o.cast::<IDXGIOutput1>()?.DuplicateOutput(&g.device)?,
            };
            let d = dup.GetDesc();
            let (width, height, format) = (d.ModeDesc.Width, d.ModeDesc.Height, d.ModeDesc.Format);
            let tex = g.tex(width, height, format, BIND_RT_SR)?;
            Ok(DupCapture { dup, ctx: g.ctx.clone(), tex, width, height, format, shape_buf: vec![], images: 0 })
        }
    }

    /// Waits up to `timeout_ms` for a new image or a pointer change.
    pub fn acquire(&mut self, timeout_ms: u32) -> std::result::Result<Captured, CaptureError> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Captured::default()),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Err(CaptureError::AccessLost),
                Err(e) if e.code() == E_ACCESSDENIED => return Err(CaptureError::Unavailable),
                Err(e) => return Err(CaptureError::Failed(anyhow!(crate::win_err(&e)))),
            }
            let mut out = Captured::default();
            if info.LastPresentTime != 0 {
                if let Some(r) = &res {
                    if let Ok(t) = r.cast::<ID3D11Texture2D>() {
                        self.ctx.CopyResource(&self.tex, &t);
                        out.new_image = true;
                        self.images += 1;
                    }
                }
            }
            if info.LastMouseUpdateTime != 0 {
                let p = info.PointerPosition;
                out.pointer = Some(PointerPos { visible: p.Visible.as_bool(), x: p.Position.x, y: p.Position.y });
            }
            if info.PointerShapeBufferSize > 0 {
                let need = info.PointerShapeBufferSize as usize;
                if self.shape_buf.len() < need {
                    self.shape_buf.resize(need, 0);
                }
                let mut req = 0u32;
                let mut si = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                if self
                    .dup
                    .GetFramePointerShape(need as u32, self.shape_buf.as_mut_ptr() as *mut _, &mut req, &mut si)
                    .is_ok()
                {
                    out.shape = convert_shape(si.Type, si.Width, si.Height, si.Pitch, si.HotSpot.x, si.HotSpot.y, &self.shape_buf[..need]);
                }
            }
            let _ = self.dup.ReleaseFrame();
            Ok(out)
        }
    }
}

/// Converts the three DXGI pointer formats into premultiplied BGRA + invert mask. `h_raw` is the DXGI height
/// (twice the real height for monochrome pointers: AND mask then XOR mask).
pub fn convert_shape(ty: u32, w: u32, h_raw: u32, pitch: u32, hot_x: i32, hot_y: i32, buf: &[u8]) -> Option<PointerShape> {
    let (w, pitch) = (w as usize, pitch as usize);
    if w == 0 || w > 512 || h_raw == 0 {
        return None;
    }
    let h = if ty == SHAPE_MONOCHROME { h_raw as usize / 2 } else { h_raw as usize };
    if h == 0 || h > 512 {
        return None;
    }
    let mut bgra = vec![0u8; w * h * 4];
    let mut invert = vec![0u8; w * h];
    let mut any_invert = false;
    match ty {
        SHAPE_MONOCHROME => {
            if buf.len() < pitch * h * 2 {
                return None;
            }
            for y in 0..h {
                for x in 0..w {
                    let bit = 0x80u8 >> (x % 8);
                    let and = buf[y * pitch + x / 8] & bit != 0;
                    let xor = buf[(y + h) * pitch + x / 8] & bit != 0;
                    let o = (y * w + x) * 4;
                    match (and, xor) {
                        (false, false) => bgra[o..o + 4].copy_from_slice(&[0, 0, 0, 255]),
                        (false, true) => bgra[o..o + 4].copy_from_slice(&[255, 255, 255, 255]),
                        (true, true) => {
                            invert[y * w + x] = 255;
                            any_invert = true;
                        }
                        (true, false) => {}
                    }
                }
            }
        }
        SHAPE_COLOR | SHAPE_MASKED_COLOR => {
            if buf.len() < pitch * (h - 1) + w * 4 {
                return None;
            }
            for y in 0..h {
                for x in 0..w {
                    let i = y * pitch + x * 4;
                    let (b, g, r, a) = (buf[i], buf[i + 1], buf[i + 2], buf[i + 3]);
                    let o = (y * w + x) * 4;
                    if ty == SHAPE_COLOR {
                        let pm = |c: u8| ((c as u32 * a as u32 + 127) / 255) as u8;
                        bgra[o..o + 4].copy_from_slice(&[pm(b), pm(g), pm(r), a]);
                    } else if a == 0 {
                        bgra[o..o + 4].copy_from_slice(&[b, g, r, 255]);
                    } else if (b, g, r) != (0, 0, 0) {
                        // XOR with a colour: shown as inverting (the usual case is white = invert)
                        invert[y * w + x] = 255;
                        any_invert = true;
                    }
                }
            }
        }
        _ => return None,
    }
    Some(PointerShape {
        width: w as u32,
        height: h as u32,
        hot_x: hot_x.max(0) as u32,
        hot_y: hot_y.max(0) as u32,
        bgra,
        invert: if any_invert { invert } else { vec![] },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monochrome_masks() {
        // 8x1 pointer: AND row then XOR row; pixels: transparent, black, white, invert, ...
        let and = 0b1001_0000u8;
        let xor = 0b0011_0000u8;
        let s = convert_shape(SHAPE_MONOCHROME, 8, 2, 1, 0, 0, &[and, xor]).unwrap();
        assert_eq!((s.width, s.height), (8, 1));
        assert_eq!(&s.bgra[0..4], &[0, 0, 0, 0], "and=1 xor=0: transparent");
        assert_eq!(&s.bgra[4..8], &[0, 0, 0, 255], "and=0 xor=0: black");
        assert_eq!(&s.bgra[8..12], &[255, 255, 255, 255], "and=0 xor=1: white");
        assert_eq!(s.invert[3], 255, "and=1 xor=1: invert");
        assert_eq!(&s.bgra[12..16], &[0, 0, 0, 0]);
    }

    #[test]
    fn colour_is_premultiplied() {
        let px = [200u8, 100, 50, 128, 10, 20, 30, 0];
        let s = convert_shape(SHAPE_COLOR, 2, 1, 8, 1, 1, &px).unwrap();
        assert_eq!(&s.bgra[0..4], &[100, 50, 25, 128]);
        assert_eq!(&s.bgra[4..8], &[0, 0, 0, 0]);
        assert!(s.invert.is_empty());
        assert_eq!((s.hot_x, s.hot_y), (1, 1));
    }

    #[test]
    fn masked_colour() {
        let px = [1u8, 2, 3, 0, 0, 0, 0, 255, 255, 255, 255, 255];
        let s = convert_shape(SHAPE_MASKED_COLOR, 3, 1, 12, 0, 0, &px).unwrap();
        assert_eq!(&s.bgra[0..4], &[1, 2, 3, 255], "mask 0: opaque colour");
        assert_eq!(&s.bgra[4..8], &[0, 0, 0, 0], "XOR with black: no change");
        assert_eq!(s.invert, vec![0, 0, 255], "XOR with white: invert");
    }

    #[test]
    fn bad_input_is_refused() {
        assert!(convert_shape(SHAPE_COLOR, 0, 1, 4, 0, 0, &[0; 4]).is_none());
        assert!(convert_shape(SHAPE_COLOR, 4, 4, 16, 0, 0, &[0; 8]).is_none(), "buffer too short");
        assert!(convert_shape(99, 1, 1, 4, 0, 0, &[0; 4]).is_none());
        assert!(convert_shape(SHAPE_MONOCHROME, 8, 1, 1, 0, 0, &[0; 2]).is_none(), "odd height");
    }
}
