//! The receiver's statistics overlay (F2 in the full-screen window): a few lines of text drawn with GDI into a
//! premultiplied BGRA bitmap (white text on a dark, mostly opaque box), uploaded as a texture and drawn over the
//! picture like the pointer. Twice a second at most, so GDI's speed does not matter; no Direct2D needed.
use std::ffi::c_void;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::*;

/// Opacity of the box behind the text (premultiplied: black at this alpha).
const BOX_ALPHA: u8 = 0xC8;

/// The lines as an image: (width, height, premultiplied BGRA). `scale` = the monitor's DPI scale (1.0 = 96 DPI).
pub fn text_bitmap(lines: &[String], scale: f32) -> Option<(u32, u32, Vec<u8>)> {
    if lines.is_empty() {
        return None;
    }
    let scale = scale.clamp(0.5, 4.0);
    let font_px = (15.0 * scale).round() as i32;
    let line_h = font_px + (5.0 * scale).round() as i32;
    let pad = (11.0 * scale).round() as i32;
    let wide: Vec<Vec<u16>> = lines.iter().map(|l| l.encode_utf16().collect()).collect();
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        // grayscale antialiasing (not ClearType): the coverage becomes the alpha below
        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(hdc, font.into());
        let mut width = 0;
        for l in &wide {
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(hdc, l, &mut sz);
            width = width.max(sz.cx);
        }
        let (bw, bh) = ((width + 2 * pad).max(1) as u32, (wide.len() as i32 * line_h - (line_h - font_px) + 2 * pad).max(1) as u32);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bw as i32,
                biHeight: -(bh as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let out = match CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(dib) if !bits.is_null() => {
                let old_bmp = SelectObject(hdc, dib.into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                for (i, l) in wide.iter().enumerate() {
                    let _ = TextOutW(hdc, pad, pad + i as i32 * line_h, l);
                }
                let _ = GdiFlush();
                let px = std::slice::from_raw_parts(bits as *const u8, (bw * bh * 4) as usize).to_vec();
                SelectObject(hdc, old_bmp);
                let _ = DeleteObject(dib.into());
                Some((bw, bh, premultiply(px)))
            }
            _ => None,
        };
        SelectObject(hdc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(hdc);
        out
    }
}

/// GDI leaves alpha at 0 and draws white text on black: the box gets `BOX_ALPHA`, text pixels their coverage
/// (never below the box). Colour <= alpha everywhere, so it is valid premultiplied BGRA.
pub fn premultiply(mut px: Vec<u8>) -> Vec<u8> {
    for p in px.as_chunks_mut::<4>().0 {
        let m = p[0].max(p[1]).max(p[2]);
        p[3] = m.max(BOX_ALPHA);
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_box_and_text() {
        let px = premultiply(vec![0, 0, 0, 0, 255, 255, 255, 0, 90, 90, 90, 0]);
        assert_eq!(px, [0, 0, 0, BOX_ALPHA, 255, 255, 255, 255, 90, 90, 90, BOX_ALPHA]);
    }

    #[test]
    fn text_is_drawn_into_the_box() {
        let lines = vec!["HEVC 4:4:4 · 1920×1080".to_string(), "60 fps · 14 ms".to_string()];
        let (w, h, px) = text_bitmap(&lines, 1.0).expect("GDI draws");
        assert!(w > 100 && h > 30 && px.len() == (w * h * 4) as usize, "{w}x{h}");
        // the corner is the box, somewhere inside is white text
        assert_eq!(&px[..4], &[0, 0, 0, BOX_ALPHA]);
        assert!(px.as_chunks::<4>().0.iter().any(|p| p[0] > 200 && p[3] > 200), "text pixels");
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]), "premultiplied");
        // larger on a 150 % screen
        let (w2, h2, _) = text_bitmap(&lines, 1.5).unwrap();
        assert!(w2 > w && h2 > h);
        assert!(text_bitmap(&[], 1.0).is_none());
    }
}
