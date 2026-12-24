//! Draws the Windows mouse pointer onto frames from Desktop Duplication.
//!
//! Desktop Duplication delivers the desktop image without the pointer; position and shape
//! arrive as separate metadata. Window capture (WGC) has a switch for this, monitor capture
//! does not, so "Capture Mouse Cursor" needs the pointer drawn here.
//!
//! The pointer is drawn onto a *copy* of the desktop frame: the capturer keeps reusing its
//! desktop frame while nothing but the mouse moves, and drawing into it would leave a trail.

use crate::gpu_pipeline::compile_hlsl;
use anyhow::{anyhow, Context, Result};
use bytemuck::{Pod, Zeroable};
use std::sync::OnceLock;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilState, ID3D11DepthStencilView, ID3D11Device,
    ID3D11DeviceContext, ID3D11InputLayout, ID3D11Multithread, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_RASTERIZER_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_IMMUTABLE, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};

const SHADER_SOURCE: &str = include_str!("shaders/cursor_overlay.hlsl");

/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE` values.
const SHAPE_MONOCHROME: u32 = 1;
const SHAPE_COLOR: u32 = 2;
const SHAPE_MASKED_COLOR: u32 = 4;

/// Larger than any pointer Windows hands out (accessibility sizes included); a guard
/// against nonsense metadata, not a design limit.
const MAX_POINTER_SIDE: u32 = 1024;

/// The most bytes a pointer shape of that size can take; the capturer refuses to allocate
/// more than this for a shape buffer whose size the system reports.
pub const MAX_POINTER_SHAPE_BYTES: u32 = MAX_POINTER_SIDE * MAX_POINTER_SIDE * 4;

/// The two compiled shaders. Compiled once per process: a capturer is created for every
/// game start and every capture setting change.
fn shader_bytecode() -> Result<&'static (Vec<u8>, Vec<u8>)> {
    static CODE: OnceLock<std::result::Result<(Vec<u8>, Vec<u8>), String>> = OnceLock::new();
    CODE.get_or_init(|| {
        let compile = |entry: &str, target: &str| -> Result<Vec<u8>> {
            let blob = compile_hlsl(SHADER_SOURCE, entry, target)?;
            Ok(unsafe {
                std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
            }
            .to_vec())
        };
        compile("VS_Cursor", "vs_5_0")
            .and_then(|vs| Ok((vs, compile("PS_Cursor", "ps_5_0")?)))
            .map_err(|e| format!("{e:#}"))
    })
    .as_ref()
    .map_err(|e| anyhow!("{e}"))
}

/// A pointer shape in the form the shader takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerImage {
    pub width: u32,
    pub height: u32,
    /// BGRA, straight alpha: the pointer's own colour.
    pub color: Vec<u8>,
    /// BGRA (alpha unused): per channel, how much of the desktop underneath is inverted.
    /// This is how the text I-beam stays visible on any background.
    pub invert: Vec<u8>,
}

/// Converts the three pointer shape kinds of Desktop Duplication into a [`PointerImage`].
/// Returns `None` for a kind or size that makes no sense.
pub fn decode_pointer_shape(
    kind: u32,
    width: u32,
    height: u32,
    pitch: u32,
    data: &[u8],
) -> Option<PointerImage> {
    // A monochrome shape is two masks stacked on top of each other.
    let rows = if kind == SHAPE_MONOCHROME {
        height / 2
    } else {
        height
    };
    if width == 0 || rows == 0 || width > MAX_POINTER_SIDE || rows > MAX_POINTER_SIDE {
        return None;
    }
    let (w, h, pitch) = (width as usize, rows as usize, pitch as usize);
    let mut color = vec![0u8; w * h * 4];
    let mut invert = vec![0u8; w * h * 4];

    match kind {
        SHAPE_MONOCHROME => {
            if pitch < w.div_ceil(8) || data.len() < pitch * h * 2 {
                return None;
            }
            for y in 0..h {
                for x in 0..w {
                    let bit = 0x80u8 >> (x % 8);
                    let and = data[y * pitch + x / 8] & bit != 0;
                    let xor = data[(y + h) * pitch + x / 8] & bit != 0;
                    let o = (y * w + x) * 4;
                    match (and, xor) {
                        (false, false) => color[o..o + 4].copy_from_slice(&[0, 0, 0, 255]),
                        (false, true) => color[o..o + 4].copy_from_slice(&[255, 255, 255, 255]),
                        (true, false) => {} // the desktop shows through
                        (true, true) => invert[o..o + 4].copy_from_slice(&[255, 255, 255, 255]),
                    }
                }
            }
        }
        SHAPE_COLOR | SHAPE_MASKED_COLOR => {
            if pitch < w * 4 || data.len() < pitch * (h - 1) + w * 4 {
                return None;
            }
            for y in 0..h {
                for x in 0..w {
                    let s = y * pitch + x * 4;
                    let (b, g, r, a) = (data[s], data[s + 1], data[s + 2], data[s + 3]);
                    let o = (y * w + x) * 4;
                    if kind == SHAPE_COLOR {
                        color[o..o + 4].copy_from_slice(&[b, g, r, a]);
                    } else if a == 0 {
                        // Mask 0: the colour replaces the desktop pixel.
                        color[o..o + 4].copy_from_slice(&[b, g, r, 255]);
                    } else {
                        // Mask set: the colour is XORed with the desktop pixel.
                        invert[o..o + 4].copy_from_slice(&[b, g, r, 255]);
                    }
                }
            }
        }
        _ => return None,
    }

    Some(PointerImage {
        width,
        height: rows,
        color,
        invert,
    })
}

/// How a desktop frame of this format stores colour, as the shader's `mode`.
fn frame_mode(format: DXGI_FORMAT) -> Option<u32> {
    match format {
        f if f == DXGI_FORMAT_B8G8R8A8_UNORM => Some(0),
        f if f == DXGI_FORMAT_R16G16B16A16_FLOAT => Some(1),
        f if f == DXGI_FORMAT_R10G10B10A2_UNORM => Some(2),
        _ => None,
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CursorParams {
    origin: [i32; 2],
    size: [i32; 2],
    mode: u32,
    sdr_white_nits: f32,
    _pad: [f32; 2],
}

struct PointerTextures {
    width: i32,
    height: i32,
    color: ID3D11ShaderResourceView,
    invert: ID3D11ShaderResourceView,
}

struct Composited {
    texture: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

/// Holds the pointer's last known position and shape and draws it onto desktop frames.
pub struct CursorOverlay {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    raster: ID3D11RasterizerState,
    params: ID3D11Buffer,
    pointer: Option<PointerTextures>,
    position: (i32, i32),
    visible: bool,
    composited: Option<Composited>,
    /// The desktop frame the last composition was made from (kept alive by its view, so
    /// the address cannot be reused for another texture meanwhile).
    desktop: Option<(usize, ID3D11ShaderResourceView)>,
    /// The composited frame no longer holds the current desktop image: copy all of it.
    desktop_stale: bool,
    /// The pointer moved, changed or reappeared since it was drawn: redraw it.
    pointer_stale: bool,
    /// Where the pointer is drawn in the composited frame (`x, y, width, height`). Moving
    /// it only needs that rectangle put back from the desktop frame, not a whole-frame copy.
    drawn: Option<(i32, i32, i32, i32)>,
    last_white_nits: f32,
    warned_format: bool,
    /// See [`Self::draws`].
    draws: u64,
}

impl CursorOverlay {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let (vs_code, ps_code) = shader_bytecode()?;
        unsafe {
            let mut vs = None;
            device.CreateVertexShader(vs_code, None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(ps_code, None, Some(&mut ps))?;

            let raster_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut raster = None;
            device.CreateRasterizerState(&raster_desc, Some(&mut raster))?;

            let params_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<CursorParams>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut params = None;
            device.CreateBuffer(&params_desc, None, Some(&mut params))?;

            Ok(Self {
                vs: vs.context("CreateVertexShader returned null")?,
                ps: ps.context("CreatePixelShader returned null")?,
                raster: raster.context("CreateRasterizerState returned null")?,
                params: params.context("CreateBuffer returned null")?,
                pointer: None,
                position: (0, 0),
                visible: false,
                composited: None,
                desktop: None,
                desktop_stale: true,
                pointer_stale: true,
                drawn: None,
                last_white_nits: 0.0,
                warned_format: false,
                draws: 0,
            })
        }
    }

    /// Latest pointer state from the duplication. `x`/`y` are the top-left corner of the
    /// pointer image on this output and only mean something while `visible`.
    pub fn set_position(&mut self, x: i32, y: i32, visible: bool) {
        let position = if visible { (x, y) } else { self.position };
        if position != self.position || visible != self.visible {
            self.position = position;
            self.visible = visible;
            self.pointer_stale = true;
        }
    }

    /// The duplication was rebuilt (mode change, HDR toggle, lock screen): where the
    /// pointer was is no longer known, and it may have been hidden meanwhile. Nothing is
    /// drawn until the new duplication reports it; the shape is kept.
    pub fn forget_position(&mut self) {
        if self.visible {
            self.visible = false;
            self.pointer_stale = true;
        }
    }

    pub fn set_shape(&mut self, device: &ID3D11Device, image: &PointerImage) -> Result<()> {
        let color = pointer_texture(device, image.width, image.height, &image.color)?;
        let invert = pointer_texture(device, image.width, image.height, &image.invert)?;
        self.pointer = Some(PointerTextures {
            width: image.width as i32,
            height: image.height as i32,
            color,
            invert,
        });
        self.pointer_stale = true;
        Ok(())
    }

    /// Where the pointer image is on this output (`x, y, width, height`), while a shape is
    /// known and the pointer is reported visible.
    pub fn visible_pointer_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let pointer = self.pointer.as_ref().filter(|_| self.visible)?;
        Some((self.position.0, self.position.1, pointer.width, pointer.height))
    }

    /// The capturer copied a new desktop image into the frame it hands to [`Self::compose`].
    pub fn mark_desktop_changed(&mut self) {
        self.desktop_stale = true;
    }

    /// How many times [`Self::compose`] has redrawn the frame it hands out. A caller that
    /// sees the same number before and after a call, and gets the same texture, was given
    /// the same picture as last time.
    pub fn draws(&self) -> u64 {
        self.draws
    }

    /// The frame to record: `desktop` itself while there is no pointer to draw on it,
    /// otherwise a copy of it with the pointer drawn in. `sdr_white_nits` is the brightness
    /// of SDR white on an HDR desktop (ignored for 8-bit frames).
    pub fn compose(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        desktop: &ID3D11Texture2D,
        sdr_white_nits: f32,
    ) -> Result<ID3D11Texture2D> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { desktop.GetDesc(&mut desc) };
        // Let go of frames from before a resolution or HDR change right away, also while
        // there is no pointer to draw: at 4K they are tens of megabytes of video memory each.
        let desktop_key = desktop.as_raw() as usize;
        if self.desktop.as_ref().is_some_and(|(key, _)| *key != desktop_key) {
            self.desktop = None;
        }
        if self.composited.as_ref().is_some_and(|c| {
            c.width != desc.Width || c.height != desc.Height || c.format != desc.Format
        }) {
            self.composited = None;
        }

        let Some(pointer) = self.pointer.as_ref().filter(|_| self.visible) else {
            return Ok(desktop.clone());
        };
        let (x, y) = self.position;
        let on_frame = x < desc.Width as i32
            && y < desc.Height as i32
            && x + pointer.width > 0
            && y + pointer.height > 0;
        if !on_frame {
            return Ok(desktop.clone());
        }
        let Some(mode) = frame_mode(desc.Format) else {
            if !self.warned_format {
                self.warned_format = true;
                tracing::warn!(
                    "The mouse pointer cannot be drawn on frames of format {:?}; recording continues without it",
                    desc.Format
                );
            }
            return Ok(desktop.clone());
        };
        let sdr_white_nits = if sdr_white_nits.is_finite() && sdr_white_nits >= 1.0 {
            sdr_white_nits
        } else {
            80.0
        };
        if sdr_white_nits != self.last_white_nits {
            self.last_white_nits = sdr_white_nits;
            self.pointer_stale = true;
        }

        if self.composited.is_none() {
            self.composited = Some(create_composited(device, &desc)?);
            self.desktop_stale = true;
        }
        if self.desktop.is_none() {
            let mut srv = None;
            unsafe { device.CreateShaderResourceView(desktop, None, Some(&mut srv))? };
            self.desktop = Some((
                desktop_key,
                srv.context("CreateShaderResourceView returned null")?,
            ));
            self.desktop_stale = true;
        }
        let composited = self.composited.as_ref().expect("created above");
        if !self.desktop_stale && !self.pointer_stale {
            return Ok(composited.texture.clone());
        }
        let desktop_srv = &self.desktop.as_ref().expect("created above").1;
        // Only the pointer changed: put back what was under it instead of copying the frame.
        let restore = (!self.desktop_stale)
            .then_some(self.drawn)
            .flatten()
            .and_then(|(ox, oy, ow, oh)| {
                let left = ox.max(0);
                let top = oy.max(0);
                let right = (ox + ow).min(desc.Width as i32);
                let bottom = (oy + oh).min(desc.Height as i32);
                (left < right && top < bottom).then_some(D3D11_BOX {
                    left: left as u32,
                    top: top as u32,
                    front: 0,
                    right: right as u32,
                    bottom: bottom as u32,
                    back: 1,
                })
            });

        let params = CursorParams {
            origin: [x, y],
            size: [pointer.width, pointer.height],
            mode,
            sdr_white_nits,
            _pad: [0.0; 2],
        };
        let viewport = D3D11_VIEWPORT {
            TopLeftX: x as f32,
            TopLeftY: y as f32,
            Width: pointer.width as f32,
            Height: pointer.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        unsafe {
            // The context is shared with the colour conversion and the encoder: keep the
            // state changes and the draw together.
            let lock = context.cast::<ID3D11Multithread>().ok();
            if let Some(lock) = lock.as_ref() {
                lock.Enter();
            }
            if self.desktop_stale {
                context.CopyResource(&composited.texture, desktop);
            } else if let Some(area) = restore.as_ref() {
                context.CopySubresourceRegion(
                    &composited.texture,
                    0,
                    area.left,
                    area.top,
                    0,
                    desktop,
                    0,
                    Some(area),
                );
            }
            context.UpdateSubresource(
                &self.params,
                0,
                None,
                &params as *const CursorParams as *const _,
                0,
                0,
            );
            context.OMSetRenderTargets(
                Some(&[Some(composited.rtv.clone())]),
                None::<&ID3D11DepthStencilView>,
            );
            context.OMSetBlendState(None::<&ID3D11BlendState>, None, 0xffff_ffff);
            context.OMSetDepthStencilState(None::<&ID3D11DepthStencilState>, 0);
            context.RSSetState(&self.raster);
            context.RSSetViewports(Some(&[viewport]));
            context.IASetInputLayout(None::<&ID3D11InputLayout>);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vs, None);
            context.PSSetShader(&self.ps, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            context.PSSetShaderResources(
                0,
                Some(&[
                    Some(desktop_srv.clone()),
                    Some(pointer.color.clone()),
                    Some(pointer.invert.clone()),
                ]),
            );
            context.Draw(3, 0);
            // Unbind: the composited frame is read as a shader input next, which Direct3D
            // refuses while it is still bound as the render target.
            context.PSSetShaderResources(0, Some(&[None, None, None]));
            context.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
            if let Some(lock) = lock.as_ref() {
                lock.Leave();
            }
        }
        self.desktop_stale = false;
        self.pointer_stale = false;
        self.drawn = Some((x, y, pointer.width, pointer.height));
        self.draws += 1;
        Ok(composited.texture.clone())
    }
}

fn pointer_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    bgra: &[u8],
) -> Result<ID3D11ShaderResourceView> {
    anyhow::ensure!(
        width > 0 && height > 0 && bgra.len() == (width * height * 4) as usize,
        "pointer image of {width}x{height} with {} bytes",
        bgra.len()
    );
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let initial = D3D11_SUBRESOURCE_DATA {
        pSysMem: bgra.as_ptr() as *const _,
        SysMemPitch: width * 4,
        SysMemSlicePitch: 0,
    };
    unsafe {
        let mut texture = None;
        device.CreateTexture2D(&desc, Some(&initial), Some(&mut texture))?;
        let texture = texture.context("CreateTexture2D returned null")?;
        let mut srv = None;
        device.CreateShaderResourceView(&texture, None, Some(&mut srv))?;
        srv.context("CreateShaderResourceView returned null")
    }
}

fn create_composited(device: &ID3D11Device, desktop: &D3D11_TEXTURE2D_DESC) -> Result<Composited> {
    // Same layout as the desktop frame, so the whole frame can be copied in one call.
    let mut desc = *desktop;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
    desc.CPUAccessFlags = 0;
    desc.MiscFlags = 0;
    unsafe {
        let mut texture = None;
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.context("CreateTexture2D returned null")?;
        let mut rtv = None;
        device.CreateRenderTargetView(&texture, None, Some(&mut rtv))?;
        Ok(Composited {
            texture,
            rtv: rtv.context("CreateRenderTargetView returned null")?,
            width: desc.Width,
            height: desc.Height,
            format: desc.Format,
        })
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };

    /// Reads a texture back as tightly packed rows.
    pub(crate) fn read_back(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        bytes_per_pixel: usize,
    ) -> Vec<u8> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let (w, h) = (desc.Width as usize, desc.Height as usize);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .unwrap();
            let staging = staging.unwrap();
            context.CopyResource(&staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let mut out = Vec::with_capacity(w * h * bytes_per_pixel);
            for y in 0..h {
                let row = std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                    w * bytes_per_pixel,
                );
                out.extend_from_slice(row);
            }
            context.Unmap(&staging, 0);
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::read_back;
    use super::*;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIAdapter;

    #[test]
    fn a_monochrome_shape_becomes_black_white_clear_and_inverting_pixels() {
        // 8 pixels wide, one row: AND mask row, then XOR mask row.
        //   and: 0 0 1 1 ....   xor: 0 1 0 1 ....
        let data = [0b0011_0000u8, 0b0101_0000u8];
        let img = decode_pointer_shape(SHAPE_MONOCHROME, 8, 2, 1, &data).unwrap();
        assert_eq!((img.width, img.height), (8, 1));
        assert_eq!(&img.color[0..4], &[0, 0, 0, 255], "black");
        assert_eq!(&img.color[4..8], &[255, 255, 255, 255], "white");
        assert_eq!(&img.color[8..12], &[0, 0, 0, 0], "clear");
        assert_eq!(&img.invert[8..12], &[0, 0, 0, 0], "clear does not invert");
        assert_eq!(
            &img.color[12..16],
            &[0, 0, 0, 0],
            "inverting pixel has no colour"
        );
        assert_eq!(&img.invert[12..16], &[255, 255, 255, 255], "inverting");
    }

    #[test]
    fn colour_shapes_keep_alpha_and_masked_ones_split_into_replace_and_xor() {
        // Two pixels, with a pitch wider than the row.
        let data = [10, 20, 30, 128, 1, 2, 3, 0, 9, 9, 9, 9];
        let img = decode_pointer_shape(SHAPE_COLOR, 2, 1, 12, &data).unwrap();
        assert_eq!(img.color, vec![10, 20, 30, 128, 1, 2, 3, 0]);
        assert!(img.invert.iter().all(|b| *b == 0));

        let data = [10, 20, 30, 0, 255, 255, 255, 255];
        let img = decode_pointer_shape(SHAPE_MASKED_COLOR, 2, 1, 8, &data).unwrap();
        assert_eq!(&img.color[..], &[10, 20, 30, 255, 0, 0, 0, 0]);
        assert_eq!(&img.invert[..], &[0, 0, 0, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn nonsense_shape_metadata_is_refused_instead_of_read_out_of_bounds() {
        assert!(decode_pointer_shape(SHAPE_COLOR, 0, 4, 16, &[0; 64]).is_none());
        assert!(decode_pointer_shape(SHAPE_COLOR, 4, 4, 16, &[0; 63]).is_none());
        assert!(
            decode_pointer_shape(SHAPE_COLOR, 4, 4, 8, &[0; 64]).is_none(),
            "pitch too small"
        );
        assert!(decode_pointer_shape(SHAPE_MONOCHROME, 8, 2, 1, &[0; 1]).is_none());
        assert!(
            decode_pointer_shape(SHAPE_MONOCHROME, 8, 1, 1, &[0; 8]).is_none(),
            "no rows"
        );
        assert!(
            decode_pointer_shape(9, 4, 4, 16, &[0; 64]).is_none(),
            "unknown kind"
        );
        assert!(decode_pointer_shape(SHAPE_COLOR, 5000, 1, 20000, &[0; 20000]).is_none());
        // The last row may be shorter than the pitch.
        assert!(decode_pointer_shape(SHAPE_COLOR, 1, 2, 8, &[0; 12]).is_some());
    }

    #[test]
    fn both_cursor_shaders_compile() {
        let (vs, ps) = shader_bytecode().unwrap_or_else(|e| panic!("{e:#}"));
        assert!(!vs.is_empty() && !ps.is_empty());
    }

    /// The software rasteriser that ships with Windows: no graphics card needed.
    fn software_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .ok()?;
            Some((device?, context?))
        }
    }

    fn texture_with(
        device: &ID3D11Device,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            // What the capturer's own desktop frame has.
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr() as *const _,
            SysMemPitch: bytes.len() as u32 / height,
            SysMemSlicePitch: 0,
        };
        unsafe {
            let mut texture = None;
            device
                .CreateTexture2D(&desc, Some(&initial), Some(&mut texture))
                .unwrap();
            texture.unwrap()
        }
    }

    /// 4x2 test pointer. Row 0: opaque red, half-transparent green, clear, inverting.
    /// Row 1: clear, clear, opaque blue, clear.
    fn test_pointer() -> PointerImage {
        let mut color = vec![0u8; 4 * 2 * 4];
        let mut invert = vec![0u8; 4 * 2 * 4];
        color[0..4].copy_from_slice(&[0, 0, 255, 255]);
        color[4..8].copy_from_slice(&[0, 255, 0, 128]);
        invert[12..16].copy_from_slice(&[255, 255, 255, 255]);
        color[(4 + 2) * 4..(4 + 3) * 4].copy_from_slice(&[255, 0, 0, 255]);
        PointerImage {
            width: 4,
            height: 2,
            color,
            invert,
        }
    }

    fn close(actual: &[u8], expected: [u8; 4], what: &str) {
        for (a, e) in actual.iter().zip(expected) {
            assert!(
                a.abs_diff(e) <= 1,
                "{what}: got {actual:?}, expected {expected:?}"
            );
        }
    }

    #[test]
    fn the_pointer_is_drawn_on_a_copy_of_an_8_bit_frame() {
        let Some((device, context)) = software_device() else {
            eprintln!("skipped: no software Direct3D device on this machine");
            return;
        };
        const W: usize = 16;
        const H: usize = 12;
        let background = [10u8, 128, 200, 255]; // B G R A
        let bytes: Vec<u8> = background.iter().copied().cycle().take(W * H * 4).collect();
        let desktop = texture_with(
            &device,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            W as u32,
            H as u32,
            &bytes,
        );
        let px = |frame: &[u8], x: usize, y: usize| frame[(y * W + x) * 4..][..4].to_vec();

        let mut overlay = CursorOverlay::new(&device).unwrap();
        // No shape yet, then a shape but hidden: the desktop frame itself comes back.
        overlay.set_position(5, 6, true);
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        assert_eq!(out.as_raw(), desktop.as_raw());
        overlay.set_shape(&device, &test_pointer()).unwrap();
        overlay.set_position(5, 6, false);
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        assert_eq!(out.as_raw(), desktop.as_raw());

        overlay.set_position(5, 6, true);
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        assert_ne!(out.as_raw(), desktop.as_raw(), "drawn on a copy");
        let frame = read_back(&device, &context, &out, 4);
        close(&px(&frame, 5, 6), [0, 0, 255, 255], "opaque red");
        // 128/255 green over the background, blended on the encoded values as Windows does.
        close(&px(&frame, 6, 6), [5, 192, 100, 255], "half green");
        close(&px(&frame, 7, 6), background, "clear pixel");
        close(
            &px(&frame, 8, 6),
            [245, 127, 55, 255],
            "inverted background",
        );
        close(
            &px(&frame, 7, 7),
            [255, 0, 0, 255],
            "opaque blue, second row",
        );
        let touched = [(5, 6), (6, 6), (8, 6), (7, 7)];
        for y in 0..H {
            for x in 0..W {
                if !touched.contains(&(x, y)) {
                    assert_eq!(px(&frame, x, y), background, "({x},{y}) must be untouched");
                }
            }
        }
        // The desktop frame itself was not drawn on.
        assert_eq!(read_back(&device, &context, &desktop, 4), bytes);

        // Nothing changed: the same composited frame, without another copy and draw.
        let again = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        assert_eq!(again.as_raw(), out.as_raw());

        // Moved: no trail at the old place. Partly off the top-left corner: clipped.
        overlay.set_position(-2, -1, true);
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        let frame = read_back(&device, &context, &out, 4);
        close(
            &px(&frame, 0, 0),
            [255, 0, 0, 255],
            "blue texel (2,1) lands on (0,0)",
        );
        for (x, y) in touched {
            assert_eq!(px(&frame, x, y), background, "trail at ({x},{y})");
        }

        // Moved again without a new desktop image, several times: each move puts back what
        // was under the pointer before (no whole-frame copy), and nothing is left behind.
        for (x, y) in [(3, 3), (9, 2), (14, 10), (5, 6)] {
            overlay.set_position(x, y, true);
            let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
            let frame = read_back(&device, &context, &out, 4);
            close(&px(&frame, x as usize, y as usize), [0, 0, 255, 255], "red at the new place");
            let mut changed = 0;
            for fy in 0..H {
                for fx in 0..W {
                    if px(&frame, fx, fy) != background {
                        changed += 1;
                        let inside = (fx as i32 - x) >= 0 && (fx as i32 - x) < 4 && (fy as i32 - y) >= 0 && (fy as i32 - y) < 2;
                        assert!(inside, "trail at ({fx},{fy}) with the pointer at ({x},{y})");
                    }
                }
            }
            assert!(changed >= 1 && changed <= 4, "{changed} pixels changed");
        }

        // The duplication was rebuilt: nothing is drawn until the pointer is reported again.
        overlay.forget_position();
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        assert_eq!(out.as_raw(), desktop.as_raw());
        overlay.set_position(5, 6, true);
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        close(&px(&read_back(&device, &context, &out, 4), 5, 6), [0, 0, 255, 255], "back");

        // Completely off the frame (the pointer is on another monitor's side).
        overlay.set_position(W as i32, 3, true);
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        assert_eq!(out.as_raw(), desktop.as_raw());

        // A new desktop image under an unmoved pointer is picked up.
        overlay.set_position(5, 6, true);
        let _ = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        let other = [1u8, 2, 3, 255];
        let bytes2: Vec<u8> = other.iter().copied().cycle().take(W * H * 4).collect();
        let fresh = texture_with(
            &device,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            W as u32,
            H as u32,
            &bytes2,
        );
        unsafe { context.CopyResource(&desktop, &fresh) };
        overlay.mark_desktop_changed();
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        let frame = read_back(&device, &context, &out, 4);
        close(&px(&frame, 0, 0), other, "new desktop image");
        close(&px(&frame, 5, 6), [0, 0, 255, 255], "pointer still drawn");
    }

    fn f32_to_f16(v: f32) -> u16 {
        // Enough for the plain positive values used here.
        if v == 0.0 {
            return 0;
        }
        let bits = v.to_bits();
        let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        ((exp as u16) << 10) | ((bits >> 13) & 0x3ff) as u16
    }

    fn f16_to_f32(h: u16) -> f32 {
        let exp = ((h >> 10) & 0x1f) as i32;
        let frac = (h & 0x3ff) as f32 / 1024.0;
        let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
        if exp == 0 {
            sign * frac * 2f32.powi(-14)
        } else {
            sign * (1.0 + frac) * 2f32.powi(exp - 15)
        }
    }

    #[test]
    fn on_an_hdr_frame_the_pointer_is_as_bright_as_sdr_white() {
        let Some((device, context)) = software_device() else {
            eprintln!("skipped: no software Direct3D device on this machine");
            return;
        };
        const W: usize = 8;
        const H: usize = 4;
        // scRGB: 1.0 is 80 nits. SDR white at 240 nits is 3.0; the background is that white.
        let texel: Vec<u8> = [3.0f32, 3.0, 3.0, 1.0]
            .iter()
            .flat_map(|v| f32_to_f16(*v).to_le_bytes())
            .collect();
        let bytes: Vec<u8> = texel.iter().copied().cycle().take(W * H * 8).collect();
        let desktop = texture_with(
            &device,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            W as u32,
            H as u32,
            &bytes,
        );

        // Opaque white, opaque black, inverting, 50% grey (sRGB 128, opaque).
        let mut color = vec![0u8; 4 * 4];
        let mut invert = vec![0u8; 4 * 4];
        color[0..4].copy_from_slice(&[255, 255, 255, 255]);
        color[4..8].copy_from_slice(&[0, 0, 0, 255]);
        invert[8..12].copy_from_slice(&[255, 255, 255, 255]);
        color[12..16].copy_from_slice(&[128, 128, 128, 255]);
        let pointer = PointerImage {
            width: 4,
            height: 1,
            color,
            invert,
        };
        let mut overlay = CursorOverlay::new(&device).unwrap();
        overlay.set_shape(&device, &pointer).unwrap();
        overlay.set_position(1, 1, true);
        let out = overlay.compose(&device, &context, &desktop, 240.0).unwrap();
        let frame = read_back(&device, &context, &out, 8);
        let red = |x: usize, y: usize| {
            let o = (y * W + x) * 8;
            f16_to_f32(u16::from_le_bytes([frame[o], frame[o + 1]]))
        };
        assert!((red(0, 0) - 3.0).abs() < 0.01, "background {}", red(0, 0));
        assert!(
            (red(1, 1) - 3.0).abs() < 0.02,
            "white is SDR white: {}",
            red(1, 1)
        );
        assert!(red(2, 1).abs() < 0.01, "black: {}", red(2, 1));
        assert!(
            red(3, 1).abs() < 0.02,
            "white background inverted to black: {}",
            red(3, 1)
        );
        // sRGB 128 is 21.6% linear, times 3.
        assert!((red(4, 1) - 0.6475).abs() < 0.02, "mid grey: {}", red(4, 1));

        // A different SDR brightness setting redraws the pointer at the new level.
        let out = overlay.compose(&device, &context, &desktop, 80.0).unwrap();
        let frame = read_back(&device, &context, &out, 8);
        let o = (W + 1) * 8;
        let white = f16_to_f32(u16::from_le_bytes([frame[o], frame[o + 1]]));
        assert!((white - 1.0).abs() < 0.01, "white at 80 nits: {white}");
    }

    #[test]
    fn on_an_hdr10_frame_the_pointer_is_pq_encoded() {
        let Some((device, context)) = software_device() else {
            eprintln!("skipped: no software Direct3D device on this machine");
            return;
        };
        fn pq(nits: f32) -> f32 {
            let (m1, m2) = (0.159_301_76_f32, 78.84375_f32);
            let (c1, c2, c3) = (0.8359375_f32, 18.851_563_f32, 18.6875_f32);
            let y = (nits / 10000.0).powf(m1);
            ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2)
        }
        const W: usize = 4;
        const H: usize = 2;
        // Black 10-bit frame, alpha bits set.
        let texel = (0b11u32 << 30).to_le_bytes();
        let bytes: Vec<u8> = texel.iter().copied().cycle().take(W * H * 4).collect();
        let desktop = texture_with(
            &device,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            W as u32,
            H as u32,
            &bytes,
        );
        let pointer = PointerImage {
            width: 1,
            height: 1,
            color: vec![255, 255, 255, 255],
            invert: vec![0; 4],
        };
        let mut overlay = CursorOverlay::new(&device).unwrap();
        overlay.set_shape(&device, &pointer).unwrap();
        overlay.set_position(2, 1, true);
        let out = overlay.compose(&device, &context, &desktop, 200.0).unwrap();
        let frame = read_back(&device, &context, &out, 4);
        let texel = |x: usize, y: usize| {
            let o = (y * W + x) * 4;
            u32::from_le_bytes([frame[o], frame[o + 1], frame[o + 2], frame[o + 3]])
        };
        assert_eq!(texel(0, 0), 0b11 << 30, "background untouched");
        let got = texel(2, 1);
        let expected = (pq(200.0) * 1023.0).round() as i64;
        for shift in [0, 10, 20] {
            let channel = ((got >> shift) & 0x3ff) as i64;
            assert!(
                (channel - expected).abs() <= 2,
                "channel {channel}, expected {expected}"
            );
        }
        assert_eq!(got >> 30, 0b11, "alpha bits kept");
    }
}
