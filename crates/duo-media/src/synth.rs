//! Synthetic picture source for tests and the headless loopback check: a white "document" with ClearType text,
//! 1-pixel coloured lines (hard for 4:2:0) and a moving window, drawn with GDI into a texture. Taken from the
//! phase 0 spike, plus a synthetic mouse pointer that moves on a circle.
use std::ffi::c_void;
use std::ptr::null_mut;

use anyhow::{anyhow, Result};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;

use crate::capture::{PointerPos, PointerShape};
use crate::gfx::{Gfx, BIND_RT_SR};

/// Yapay kaynak: beyaz zeminde ClearType yazılı "belge", ince çizgiler, renkli kutular;
/// her karede kayan bir pencere ve kare sayacı. `scroll` açıksa belge de dikey kayar (zor durum).
pub struct SynthSource {
    ctx: ID3D11DeviceContext,
    pub tex: ID3D11Texture2D,
    pub w: u32,
    pub h: u32,
    base_dc: HDC,
    work_dc: HDC,
    bits: *mut u8,
    font_big: HFONT,
    pub scroll: bool,
    n: u64,
}

unsafe fn make_dib(w: i32, h: i32) -> Result<(HDC, *mut u8)> {
    let dc = CreateCompatibleDC(None);
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = null_mut();
    let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
    SelectObject(dc, HGDIOBJ(bmp.0));
    Ok((dc, bits as *mut u8))
}

unsafe fn font(px: i32, bold: bool) -> HFONT {
    CreateFontW(
        -px,
        0,
        0,
        0,
        if bold { 700 } else { 400 },
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        w!("Segoe UI"),
    )
}

unsafe fn fill(dc: HDC, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
    let b = CreateSolidBrush(COLORREF(rgb));
    FillRect(
        dc,
        &RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        b,
    );
    let _ = DeleteObject(HGDIOBJ(b.0));
}

unsafe fn text(dc: HDC, x: i32, y: i32, w: i32, h: i32, s: &str, rgb: u32) {
    let mut u: Vec<u16> = s.encode_utf16().collect();
    let mut r = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    SetTextColor(dc, COLORREF(rgb));
    SetBkMode(dc, TRANSPARENT);
    DrawTextW(
        dc,
        &mut u,
        &mut r,
        DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
    );
}

const LINES: [&str; 6] = [
    "DuoScreen denemesi: bu satırlar, uzaktaki ekranda yazının ne kadar net kaldığını görmek için.",
    "The quick brown fox jumps over the lazy dog 0123456789 — fn main() { println!(\"merhaba\"); }",
    "Pijamalı hasta yağız şoföre çabucak güvendi. ĞÜŞİÖÇ ğüşıöç  → ← ↑ ↓  {}[]()<>|/\\ ;:.,'\"",
    "let toplam = satirlar.iter().map(|s| s.len()).sum::<usize>(); // küçük yazı, ince çizgiler",
    "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt.",
    "C:\\Program Files\\DuoScreen\\DuoScreen.exe --minimized  (yapay kaynak: 1 piksel çizgiler)",
];

impl SynthSource {
    pub fn new(g: &Gfx, w: u32, h: u32, scroll: bool) -> Result<SynthSource> {
        unsafe {
            let tex = g.tex(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, BIND_RT_SR)?;
            let (wi, hi) = (w as i32, h as i32);
            let (base_dc, _) = make_dib(wi, hi)?;
            let (work_dc, bits) = make_dib(wi, hi)?;
            if bits.is_null() {
                return Err(anyhow!("DIB yok"));
            }
            // zemin: beyaz "belge", solda koyu kenar çubuğu, üstte başlık şeridi
            fill(base_dc, 0, 0, wi, hi, 0x00FFFFFF);
            fill(base_dc, 0, 0, 220, hi, 0x00302820);
            fill(base_dc, 220, 0, wi - 220, 40, 0x00F0E8E0);
            let f13 = font(13, false);
            let f16 = font(16, false);
            let f11 = font(11, false);
            SelectObject(base_dc, HGDIOBJ(f16.0));
            text(
                base_dc,
                236,
                10,
                900,
                24,
                "belge.txt — DuoScreen yapay kaynak (1 piksel çizgiler ve ClearType yazı)",
                0x00202020,
            );
            for i in 0..40 {
                SelectObject(base_dc, HGDIOBJ(f13.0));
                text(
                    base_dc,
                    14,
                    50 + i * 24,
                    200,
                    20,
                    &format!("{:02}  dosya_{:03}.rs", i + 1, i * 7 % 100),
                    0x00D0D0D0,
                );
            }
            let mut y = 56;
            let mut i = 0usize;
            while y < hi - 20 {
                let f = match i % 3 {
                    0 => f16,
                    1 => f13,
                    _ => f11,
                };
                SelectObject(base_dc, HGDIOBJ(f.0));
                let col = [0x00101010u32, 0x00803000, 0x00006020, 0x002020A0][i % 4];
                text(
                    base_dc,
                    240,
                    y,
                    wi - 260,
                    22,
                    &format!("{:03}  {}", i + 1, LINES[i % LINES.len()]),
                    col,
                );
                y += match i % 3 {
                    0 => 24,
                    1 => 20,
                    _ => 17,
                };
                i += 1;
            }
            // sağda 1 piksellik ızgara ve renk kutuları (4:2:0 için zor içerik)
            let gx = wi - 420;
            for k in 0..100 {
                fill(base_dc, gx + k * 4, 60, 1, 200, 0x000000FF);
                fill(
                    base_dc,
                    gx,
                    60 + k * 2,
                    400,
                    1,
                    if k % 2 == 0 { 0x00FF0000 } else { 0x0000A000 },
                );
            }
            for (k, c) in [
                0x000000FFu32,
                0x0000FF00,
                0x00FF0000,
                0x0000FFFF,
                0x00FF00FF,
                0x00FFFF00,
            ]
            .iter()
            .enumerate()
            {
                fill(base_dc, gx + (k as i32) * 66, 280, 60, 60, *c);
            }
            let font_big = font(20, true);
            Ok(SynthSource {
                ctx: g.ctx.clone(),
                tex,
                w,
                h,
                base_dc,
                work_dc,
                bits,
                font_big,
                scroll,
                n: 0,
            })
        }
    }

    /// Sıradaki kareyi çizer ve dokuya yükler.
    pub fn produce(&mut self) -> Result<()> {
        unsafe {
            let (wi, hi) = (self.w as i32, self.h as i32);
            let n = self.n as i32;
            if self.scroll {
                // belge alanı dikey kayar (karede 3 piksel), kenar çubuğu ve başlık sabit
                let off = (n * 3) % (hi - 40);
                BitBlt(
                    self.work_dc,
                    0,
                    0,
                    wi,
                    hi,
                    Some(self.base_dc),
                    0,
                    0,
                    SRCCOPY,
                )?;
                BitBlt(
                    self.work_dc,
                    220,
                    40,
                    wi - 220,
                    hi - 40 - off,
                    Some(self.base_dc),
                    220,
                    40 + off,
                    SRCCOPY,
                )?;
                BitBlt(
                    self.work_dc,
                    220,
                    hi - off,
                    wi - 220,
                    off,
                    Some(self.base_dc),
                    220,
                    40,
                    SRCCOPY,
                )?;
            } else {
                BitBlt(
                    self.work_dc,
                    0,
                    0,
                    wi,
                    hi,
                    Some(self.base_dc),
                    0,
                    0,
                    SRCCOPY,
                )?;
            }
            // kayan "pencere": karede 4 piksel yatay
            let span = wi - 460 - 240;
            let p = (n * 4) % (2 * span);
            let x = 240 + if p < span { p } else { 2 * span - p };
            let y = hi / 2 - 40;
            fill(self.work_dc, x, y, 460, 240, 0x00503010);
            fill(self.work_dc, x + 2, y + 30, 456, 208, 0x00FAFAFA);
            SelectObject(self.work_dc, HGDIOBJ(self.font_big.0));
            text(
                self.work_dc,
                x + 10,
                y + 3,
                440,
                26,
                "Kayan pencere",
                0x00FFFFFF,
            );
            text(
                self.work_dc,
                x + 14,
                y + 44,
                440,
                26,
                &format!("kare {:06}", self.n),
                0x00101010,
            );
            text(
                self.work_dc,
                x + 14,
                y + 76,
                440,
                26,
                "Hareket ederken de okunabilmeli.",
                0x00303030,
            );
            let _ = GdiFlush();
            self.ctx.UpdateSubresource(
                &self.tex,
                0,
                None,
                self.bits as *const c_void,
                self.w * 4,
                0,
            );
            self.n += 1;
            Ok(())
        }
    }
}

unsafe impl Send for SynthSource {}

impl Drop for SynthSource {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.base_dc);
            let _ = DeleteDC(self.work_dc);
            let _ = DeleteObject(HGDIOBJ(self.font_big.0));
        }
    }
}

/// A 16x24 arrow pointer (white with a black outline), premultiplied BGRA.
pub fn arrow_pointer() -> PointerShape {
    const ROWS: [&str; 24] = [
        "X...............",
        "XX..............",
        "XWX.............",
        "XWWX............",
        "XWWWX...........",
        "XWWWWX..........",
        "XWWWWWX.........",
        "XWWWWWWX........",
        "XWWWWWWWX.......",
        "XWWWWWWWWX......",
        "XWWWWWWWWWX.....",
        "XWWWWWWWWWWX....",
        "XWWWWWWXXXXXX...",
        "XWWWXWWX........",
        "XWWXXWWX........",
        "XWX..XWWX.......",
        "XX...XWWX.......",
        "X.....XWWX......",
        "......XWWX......",
        ".......XWWX.....",
        ".......XWWX.....",
        "........XX......",
        "................",
        "................",
    ];
    let mut bgra = vec![0u8; 16 * 24 * 4];
    for (y, row) in ROWS.iter().enumerate() {
        for (x, c) in row.bytes().enumerate() {
            let o = (y * 16 + x) * 4;
            match c {
                b'X' => bgra[o..o + 4].copy_from_slice(&[0, 0, 0, 255]),
                b'W' => bgra[o..o + 4].copy_from_slice(&[255, 255, 255, 255]),
                _ => {}
            }
        }
    }
    PointerShape { width: 16, height: 24, hot_x: 0, hot_y: 0, bgra, invert: vec![] }
}

/// Where the synthetic pointer is at time `t_us`: a circle around the screen centre, one turn every 4 s.
pub fn pointer_at(t_us: u64, w: u32, h: u32) -> PointerPos {
    let a = (t_us % 4_000_000) as f64 / 4_000_000.0 * std::f64::consts::TAU;
    let r = (w.min(h) as f64) * 0.3;
    PointerPos { visible: true, x: (w as f64 / 2.0 + r * a.cos()) as i32, y: (h as f64 / 2.0 + r * a.sin()) as i32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_has_an_outline_and_a_body() {
        let p = arrow_pointer();
        assert_eq!(p.bgra.len(), 16 * 24 * 4);
        assert_eq!(&p.bgra[0..4], &[0, 0, 0, 255]);
        let white = p.bgra.chunks(4).filter(|c| c == &[255, 255, 255, 255]).count();
        assert!(white > 40);
    }

    #[test]
    fn pointer_path_stays_on_screen() {
        for t in (0..4_000_000u64).step_by(100_000) {
            let p = pointer_at(t, 1920, 1080);
            assert!(p.x >= 0 && p.x < 1920 && p.y >= 0 && p.y < 1080);
        }
    }

    #[test]
    fn synthetic_frames_render() {
        let Ok(g) = Gfx::best() else { return };
        let mut s = SynthSource::new(&g, 640, 360, true).unwrap();
        s.produce().unwrap();
        s.produce().unwrap();
        let (_, _, px) = g.read_bgra(&s.tex).unwrap();
        // the sidebar is dark, the document white
        assert!(px[(100 * 640 + 10) * 4] < 0x60);
        assert!(px.chunks(4).filter(|c| c[0] == 255 && c[1] == 255 && c[2] == 255).count() > 1000);
    }
}
