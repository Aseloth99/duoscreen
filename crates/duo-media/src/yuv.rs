//! BGRA -> AYUV (4:4:4) with a pixel shader, for "Keskin Yazı" on GPUs whose video processor can read AYUV but
//! not write it (seen on this RTX 4070: the processor takes AYUV as input only). Same colour rules as the video
//! processor path: BT.709 matrix, limited range (Y 16-235, Cb/Cr 16-240), so the receiver converts it back the
//! same way.
//!
//! An AYUV texture is drawn into through a render-target view of format R8G8B8A8_UNORM, whose channels map to
//! V, U, Y, A. Uses the immediate context: only the sender's capture thread draws on the sender's device.
use duo_core::lang::t;
use anyhow::{anyhow, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::gfx::Gfx;
use crate::present::{compile_src, sampler};

const SHADER: &str = r#"
cbuffer C : register(b0) { float4 src; };
struct VO { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VO vs(uint id : SV_VertexID) {
    float2 t = float2((id & 1) ? 1.0 : 0.0, (id & 2) ? 1.0 : 0.0);
    VO o;
    o.pos = float4(t.x * 2.0 - 1.0, 1.0 - t.y * 2.0, 0.0, 1.0);
    o.uv = lerp(src.xy, src.zw, t);
    return o;
}
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float4 ps(VO i) : SV_Target {
    float3 c = saturate(tex.Sample(smp, i.uv).rgb);
    float y = dot(c, float3(0.2126, 0.7152, 0.0722));
    float u = (c.b - y) / 1.8556;
    float v = (c.r - y) / 1.5748;
    // the view's R, G, B, A are the texture's V, U, Y, A
    return float4(v * (224.0 / 255.0) + (128.0 / 255.0), u * (224.0 / 255.0) + (128.0 / 255.0), y * (219.0 / 255.0) + (16.0 / 255.0), 1.0);
}
"#;

/// Whether this device can draw into AYUV textures (needed by [`AyuvWriter`]).
pub fn can_write_ayuv(g: &Gfx) -> bool {
    unsafe {
        g.device
            .CheckFormatSupport(DXGI_FORMAT_AYUV)
            .map(|s| s & D3D11_FORMAT_SUPPORT_RENDER_TARGET.0 as u32 != 0 && s & D3D11_FORMAT_SUPPORT_TEXTURE2D.0 as u32 != 0)
            .unwrap_or(false)
    }
}

pub struct AyuvWriter {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    linear: ID3D11SamplerState,
    srvs: Vec<(usize, ID3D11ShaderResourceView)>,
    rtvs: Vec<(usize, ID3D11RenderTargetView)>,
    out_w: u32,
    out_h: u32,
}

unsafe impl Send for AyuvWriter {}

impl AyuvWriter {
    /// Writes `out_w` x `out_h` AYUV pictures (scaling the source with linear filtering if sizes differ).
    pub fn new(g: &Gfx, out_w: u32, out_h: u32) -> Result<AyuvWriter> {
        if !can_write_ayuv(g) {
            return Err(anyhow!(t("bu ekran kartı AYUV (4:4:4) dokusuna çizemiyor", "this graphics card cannot draw to an AYUV (4:4:4) texture")));
        }
        let vsb = compile_src(SHADER, "vs", "vs_4_0")?;
        let psb = compile_src(SHADER, "ps", "ps_4_0")?;
        unsafe {
            let mut vs = None;
            g.device.CreateVertexShader(&vsb, None, Some(&mut vs))?;
            let mut ps = None;
            g.device.CreatePixelShader(&psb, None, Some(&mut ps))?;
            let src: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
            let bd = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: src.as_ptr() as *const _, SysMemPitch: 0, SysMemSlicePitch: 0 };
            let mut cb = None;
            g.device.CreateBuffer(&bd, Some(&init), Some(&mut cb))?;
            Ok(AyuvWriter {
                vs: vs.ok_or_else(|| anyhow!(t("VS yok", "no VS")))?,
                ps: ps.ok_or_else(|| anyhow!(t("PS yok", "no PS")))?,
                cb: cb.ok_or_else(|| anyhow!(t("sabit arabellek yok", "no constant buffer")))?,
                linear: sampler(g, D3D11_FILTER_MIN_MAG_MIP_LINEAR)?,
                srvs: vec![],
                rtvs: vec![],
                out_w,
                out_h,
            })
        }
    }

    fn srv(&mut self, g: &Gfx, src: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
        let key = src.as_raw() as usize;
        if let Some((_, v)) = self.srvs.iter().find(|(k, _)| *k == key) {
            return Ok(v.clone());
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut desc) };
        if desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 == 0 {
            return Err(anyhow!(t("kaynak doku gölgelendiriciyle okunamıyor", "the source texture cannot be read by a shader")));
        }
        let d = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: desc.Format,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
        };
        let mut v = None;
        unsafe { g.device.CreateShaderResourceView(src, Some(&d), Some(&mut v))? };
        let v = v.ok_or_else(|| anyhow!(t("kaynak görünümü yok", "no source view")))?;
        if self.srvs.len() >= 16 {
            self.srvs.clear();
        }
        self.srvs.push((key, v.clone()));
        Ok(v)
    }

    fn rtv(&mut self, g: &Gfx, dst: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView> {
        let key = dst.as_raw() as usize;
        if let Some((_, v)) = self.rtvs.iter().find(|(k, _)| *k == key) {
            return Ok(v.clone());
        }
        let d = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
        };
        let mut v = None;
        unsafe { g.device.CreateRenderTargetView(dst, Some(&d), Some(&mut v))? };
        let v = v.ok_or_else(|| anyhow!(t("AYUV çizim görünümü yok", "no AYUV render view")))?;
        if self.rtvs.len() >= 32 {
            self.rtvs.clear();
        }
        self.rtvs.push((key, v.clone()));
        Ok(v)
    }

    /// Converts (and scales) BGRA `src` into the AYUV texture `dst` (a long-lived pool texture with
    /// D3D11_BIND_RENDER_TARGET; views are cached per texture).
    pub fn blt(&mut self, g: &Gfx, src: &ID3D11Texture2D, dst: &ID3D11Texture2D) -> Result<()> {
        let srv = self.srv(g, src)?;
        let rtv = self.rtv(g, dst)?;
        unsafe {
            let ctx = &g.ctx;
            ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: self.out_w as f32, Height: self.out_h as f32, MinDepth: 0.0, MaxDepth: 1.0 };
            ctx.RSSetViewports(Some(&[vp]));
            ctx.RSSetState(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetShaderResources(0, Some(&[Some(srv)]));
            ctx.PSSetSamplers(0, Some(&[Some(self.linear.clone())]));
            ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            ctx.Draw(4, 0);
            // let go of the views so the encoder and the next capture can use the textures
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.OMSetRenderTargets(None, None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{Converter, AYUV, BGRA, BIND_RT, BIND_RT_SR};

    /// BGRA -> AYUV (shader) -> BGRA (video processor) keeps colours.
    #[test]
    fn colours_survive_the_shader_and_the_way_back() {
        let Ok(g) = Gfx::best() else { return };
        if g.warp || !can_write_ayuv(&g) {
            return;
        }
        let (w, h) = (64u32, 32u32);
        let colours: [[u8; 4]; 4] = [[128, 128, 128, 255], [0, 0, 255, 255], [40, 200, 30, 255], [250, 250, 250, 255]];
        // four vertical bands (BGRA bytes)
        let px: Vec<u8> = (0..h).flat_map(|_| (0..w).flat_map(|x| colours[(x / 16) as usize])).collect();
        let src = g.tex(w, h, BGRA, BIND_RT_SR).unwrap();
        unsafe { g.ctx.UpdateSubresource(&src, 0, None, px.as_ptr() as *const _, w * 4, 0) };
        let ayuv = g.tex(w, h, AYUV, BIND_RT).unwrap();
        let mut wr = AyuvWriter::new(&g, w, h).unwrap();
        wr.blt(&g, &src, &ayuv).unwrap();
        let Ok(mut back) = Converter::new(&g, w, h, w, h, false) else { return };
        let out = g.tex(w, h, BGRA, BIND_RT_SR).unwrap();
        if back.blt(&ayuv, 0, &out).is_err() {
            eprintln!("atlandı: video işlemcisi AYUV okuyamıyor");
            return;
        }
        let (_, _, data) = g.read_bgra(&out).unwrap();
        eprintln!("karşılaştırıldı: {:?}", &data[(16 * w as usize + 8) * 4..][..4]);
        for (i, want) in colours.iter().enumerate() {
            let x = i * 16 + 8;
            let got = &data[(16 * w as usize + x) * 4..][..3];
            for c in 0..3 {
                assert!((got[c] as i32 - want[c] as i32).abs() <= 4, "band {i}: {got:?} vs {want:?}");
            }
        }
    }
}
