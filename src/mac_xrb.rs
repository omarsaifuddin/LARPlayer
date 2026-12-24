//! The XRB wave on macOS, drawn by Metal on a layer of its own between the XRB backdrop
//! and GPUI's view.
//!
//! Each frame the CPU advances the wave's 256×64 height field (the spline pipeline is a
//! direct port of the WebGL original) and hands it to a vertex shader that builds the
//! 100×100 mesh and shades its patches on the GPU. The Metal layer draws the undithered
//! XRB backdrop first, dithering after texture filtering, then draws the wave and sparkles
//! over it. GPUI draws only its translucent UI above, so the wave's cadence no longer
//! depends on the UI redrawing or the window being focused.

use anyhow::{Context as _, anyhow};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSView, NSWindowOrderingMode};
use objc2_core_foundation::CGSize;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLIndexType, MTLLibrary, MTLLoadAction, MTLPixelFormat, MTLPrimitiveType,
    MTLRegion, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLResourceOptions, MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureType,
    MTLTextureUsage,
};
use objc2_quartz_core::{CAAutoresizingMask, CAMetalDrawable, CAMetalLayer};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ptr;

/// The wave's vertex and fragment shaders: the same spline vertex formula, patch normal
/// and fresnel shading, and per-point shade averaging as `xrb::Wave::vertex` and
/// `xrb::shade`, run over the grid on the GPU. The sparkle quads are premultiplied white
/// with a round falloff.
const MSL: &str = r#"
#include <metal_stdlib>
using namespace metal;

#define FLOW_SPEED 1.2
#define TENSION 0.5
#define LENGTH 0.381
#define SPACING 55.0
#define TIME_STEP 1.05
#define PERTURBATION 0.083
#define PERTURBATION_SCALE 0.002
#define WAVE_COS_AMP 0.058
#define WAVE_BIAS -0.148
#define WAVE_HEIGHT_SCALE 0.6
#define WAVE_SOFT_CLIP 0.075
#define Z_DETAIL_SCALE 0.08
#define FFD_SCALE1_X 5.67726
#define FFD_SCALE2_Z 2.88782
#define FFD_Y_AMP 0.05
#define FFD_Z_AMP 0.06
#define FRESNEL_SCALE 0.5
#define OPACITY 0.79
#define BRIGHTNESS 0.98
#define GRID 100
#define TEX_W 256
#define TEX_H 64

struct WaveParams {
    float t;
    float ripple;
    float lift;
    float strength;
    float power;
};

struct WaveOut {
    float4 position [[position]];
    float opacity;
};

inline float wave_tanh(float x) {
    float e = exp(2.0 * clamp(x, -12.0, 12.0));
    return (e - 1.0) / (e + 1.0);
}

inline float wave_sample(const device float* tex, float u, float v) {
    float x = clamp(u * float(TEX_W) - 0.5, 0.0, float(TEX_W - 1));
    float y = clamp(v * float(TEX_H) - 0.5, 0.0, float(TEX_H - 1));
    int x0 = int(x);
    int y0 = int(y);
    int x1 = min(x0 + 1, TEX_W - 1);
    int y1 = min(y0 + 1, TEX_H - 1);
    float fx = x - float(x0);
    float fy = y - float(y0);
    float a = tex[y0 * TEX_W + x0] + (tex[y0 * TEX_W + x1] - tex[y0 * TEX_W + x0]) * fx;
    float b = tex[y1 * TEX_W + x0] + (tex[y1 * TEX_W + x1] - tex[y1 * TEX_W + x0]) * fx;
    return a + (b - a) * fy;
}

inline float3 wave_position(const device float* tex, float ax, float ay, const device WaveParams& params) {
    float u = (ax + 1.0) * 0.5;
    float v = (ay + 1.0) * 0.5;
    float x = ax;
    float y = wave_sample(tex, u, v);
    float z = ay;
    float t = params.t;
    float flow = t * FLOW_SPEED;
    y += sin(x * FFD_SCALE1_X + flow) * FFD_Y_AMP * params.ripple + params.lift;
    z += cos(z * FFD_SCALE2_Z + flow) * FFD_Z_AMP;
    float base = cos(x * 2.0 - t * 0.5 * TIME_STEP) * WAVE_COS_AMP + WAVE_BIAS;
    base += TENSION * sin(x * LENGTH + flow * TIME_STEP * 0.25);
    float structured = PERTURBATION * params.ripple * PERTURBATION_SCALE
        * (sin((x * LENGTH * 6.0 + z * 0.5) * SPACING * 0.01 + flow * TIME_STEP * 0.7) * 0.5
           + sin((x * LENGTH * 10.0 - z * 0.8) * SPACING * 0.005 - flow * TIME_STEP * 0.35) * 0.25);
    float total = (base + structured) * WAVE_HEIGHT_SCALE;
    y -= WAVE_SOFT_CLIP * wave_tanh(total / WAVE_SOFT_CLIP);
    z -= wave_sample(tex, fract(u - flow * 0.04 * TIME_STEP), v) * Z_DETAIL_SCALE;
    return float3(x, y, z);
}

inline float patch_shade(float3 p00, float3 p10, float3 p01, float3 p11, float strength, float power) {
    float3 d1 = p11 - p00;
    float3 d2 = p01 - p10;
    float3 n = cross(d1, d2);
    float len = length(n);
    float nz = len > 1e-12 ? abs(n.z) / len : 0.0;
    return FRESNEL_SCALE * pow(max(1.0 - nz, 0.0), power) * OPACITY * strength * BRIGHTNESS;
}

vertex WaveOut wave_vertex(uint vid [[vertex_id]],
                           const device float* heights [[buffer(0)]],
                           const device WaveParams& params [[buffer(1)]]) {
    int gx = int(vid % uint(GRID));
    int gy = int(vid / uint(GRID));
    float step = 2.0 / float(GRID - 1);
    int xmin = max(gx - 1, 0);
    int xmax = min(gx, GRID - 2);
    int ymin = max(gy - 1, 0);
    int ymax = min(gy, GRID - 2);
    float3 p[3][3];
    for (int ix = 0; ix < 3; ix++) {
        int cx = clamp(gx - 1 + ix, 0, GRID - 1);
        float ax = float(cx) * step - 1.0;
        for (int iy = 0; iy < 3; iy++) {
            int cy = clamp(gy - 1 + iy, 0, GRID - 1);
            float ay = float(cy) * step - 1.0;
            p[ix][iy] = wave_position(heights, ax, ay, params);
        }
    }
    float sum = 0.0;
    for (int qy = ymin; qy <= ymax; qy++) {
        for (int qx = xmin; qx <= xmax; qx++) {
            int lx = qx - (gx - 1);
            int ly = qy - (gy - 1);
            sum += patch_shade(p[lx][ly], p[lx + 1][ly], p[lx][ly + 1], p[lx + 1][ly + 1], params.strength, params.power);
        }
    }
    int count = (xmax - xmin + 1) * (ymax - ymin + 1);
    float3 own = p[1][1];
    WaveOut out;
    out.position = float4(own.x, own.y, 0.0, 1.0);
    out.opacity = clamp(sum / float(count), 0.0, 1.0);
    return out;
}

fragment float4 wave_fragment(WaveOut in [[stage_in]]) {
    float a = in.opacity;
    return float4(a, a, a, a);
}

struct SparkleOut {
    float4 position [[position]];
    float alpha;
    float2 uv;
};

vertex SparkleOut sparkle_vertex(uint vid [[vertex_id]], const device float* v [[buffer(0)]]) {
    uint base = vid * 5;
    SparkleOut out;
    out.position = float4(v[base], v[base + 1], 0.0, 1.0);
    out.alpha = clamp(v[base + 2], 0.0, 1.0);
    out.uv = float2(v[base + 3], v[base + 4]);
    return out;
}

fragment float4 sparkle_fragment(SparkleOut in [[stage_in]]) {
    float r = length(in.uv);
    float w = max(fwidth(r), 1e-4);
    float cover = 1.0 - smoothstep(0.5 - w, 0.5, r);
    float a = clamp(in.alpha * cover, 0.0, 1.0);
    return float4(a, a, a, a);
}

struct BackdropOut {
    float4 position [[position]];
    float2 uv;
};

vertex BackdropOut backdrop_vertex(uint vid [[vertex_id]]) {
    const float2 positions[3] = { float2(-1.0, 1.0), float2(3.0, 1.0), float2(-1.0, -3.0) };
    const float2 coords[3] = { float2(0.0, 0.0), float2(2.0, 0.0), float2(0.0, 2.0) };
    BackdropOut out;
    out.position = float4(positions[vid], 0.0, 1.0);
    out.uv = coords[vid];
    return out;
}

constexpr sampler backdrop_sampler(coord::normalized, address::clamp_to_edge, filter::linear);

float bayer(uint2 p) {
    uint x = p.x & 3, y = p.y & 3, z = x ^ y;
    return float(((z & 1) << 3) | ((y & 1) << 2) | (z & 2) | ((y & 2) >> 1));
}

fragment float4 backdrop_fragment(BackdropOut in [[stage_in]], texture2d<float> image [[texture(0)]]) {
    float4 color = image.sample(backdrop_sampler, in.uv);
    color.rgb += (bayer(uint2(in.position.xy)) - 7.5) / 255.0 / 8.0;
    color.a = 1.0;
    return color;
}
"#;

/// Frames the CPU may be filling while the GPU still presents earlier ones. Four is more
/// than the three drawables the layer may have in flight.
const SLOTS: usize = 4;
/// Most floats the sparkles can take: at most twice the particle count, six vertices and
/// five floats each.
const SPARKLE_FLOATS: usize = 130 * 2 * 6 * 5;
/// The GPU mesh is drawn as indexed triangles over `xrb::GRID_SIDE` squared points.
const INDEX_COUNT: usize = (crate::xrb::GRID_SIDE - 1) * (crate::xrb::GRID_SIDE - 1) * 6;

/// The wave and backdrop's Metal layer under GPUI's view.
pub struct XrbWave {
    view: Retained<NSView>,
    layer: Retained<CAMetalLayer>,
    _device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    backdrop_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    wave_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    sparkle_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    height_buffers: Vec<Retained<ProtocolObject<dyn MTLBuffer>>>,
    param_buffers: Vec<Retained<ProtocolObject<dyn MTLBuffer>>>,
    sparkle_buffers: Vec<Retained<ProtocolObject<dyn MTLBuffer>>>,
    index_buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    backdrop_textures: Vec<Option<Retained<ProtocolObject<dyn MTLTexture>>>>,
    backdrop_slot: Option<usize>,
    slot: usize,
    drawable: (f64, f64),
    scale: f32,
    shown: bool,
}

impl XrbWave {
    /// Adds the Metal layer beneath GPUI's view in `window`, above the optional Album
    /// backdrop view, hidden until [`Self::set_shown`]. `None` if Metal couldn't be set up,
    /// in which case the theme falls back to GPUI's own drawing.
    pub fn new(window: &gpui::Window, underlay: Option<&NSView>) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let handle = <gpui::Window as HasWindowHandle>::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: GPUI's macOS window handle is its live content view, and this runs on
        // the main thread from the UI (a window-level callback).
        let gpui_view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        // SAFETY: The superview is alive while the window is; also main-thread only.
        let content = unsafe { gpui_view.superview() }?;

        let device = MTLCreateSystemDefaultDevice()?;
        let queue = device.newCommandQueue()?;
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(MSL), None)
            .map_err(|e| anyhow!("compiling XRB wave shaders: {}", e.localizedDescription()))
            .ok()?;
        let wave_pipeline = pipeline(&device, &library, "wave_vertex", "wave_fragment").ok()?;
        let sparkle_pipeline = pipeline(&device, &library, "sparkle_vertex", "sparkle_fragment").ok()?;
        let backdrop_pipeline = pipeline(&device, &library, "backdrop_vertex", "backdrop_fragment").ok()?;

        let buffers = |floats: usize| -> Option<Vec<_>> {
            (0..SLOTS)
                .map(|_| device.newBufferWithLength_options(floats * std::mem::size_of::<f32>(), MTLResourceOptions::StorageModeShared))
                .collect()
        };
        let height_buffers = buffers(crate::xrb::HEIGHT_TEXELS)?;
        let param_buffers = buffers(8)?;
        let sparkle_buffers = buffers(SPARKLE_FLOATS)?;

        let indices = grid_indices();
        let index_bytes = indices.len() * std::mem::size_of::<u16>();
        let index_buffer = device.newBufferWithLength_options(index_bytes, MTLResourceOptions::StorageModeShared)?;
        // SAFETY: the buffer holds `index_bytes` bytes and the indices are live for the copy.
        unsafe {
            ptr::copy_nonoverlapping(indices.as_ptr().cast::<u8>(), index_buffer.contents().as_ptr().cast::<u8>(), index_bytes);
        }

        let view = NSView::initWithFrame(NSView::alloc(mtm), gpui_view.frame());
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        view.setHidden(true);
        match underlay {
            Some(underlay) => content.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Above, Some(underlay)),
            None => content.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, Some(gpui_view)),
        }
        view.setWantsLayer(true);
        let host = view.layer();
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setOpaque(true);
        layer.setFramebufferOnly(true);
        layer.setPresentsWithTransaction(false);
        layer.setMaximumDrawableCount(3);
        layer.setFrame(view.bounds());
        layer.setAutoresizingMask(CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable);
        layer.setContentsScale(window.scale_factor() as f64);
        let Some(host) = host else {
            view.removeFromSuperview();
            return None;
        };
        host.setOpaque(false);
        host.setBackgroundColor(None);
        host.setMasksToBounds(true);
        host.addSublayer(&layer);
        Some(Self {
            view,
            layer,
            _device: device,
            queue,
            backdrop_pipeline,
            wave_pipeline,
            sparkle_pipeline,
            height_buffers,
            param_buffers,
            sparkle_buffers,
            index_buffer,
            backdrop_textures: (0..SLOTS).map(|_| None).collect(),
            backdrop_slot: None,
            slot: 0,
            drawable: (0., 0.),
            scale: 0.,
            shown: false,
        })
    }

    /// Shows or hides the layer (the XRB theme uses it; the other themes draw their own
    /// backdrop).
    pub fn set_shown(&mut self, shown: bool) {
        if self.shown != shown {
            self.shown = shown;
            self.view.setHidden(!shown);
        }
    }

    /// The Metal view's logical dimensions, used to bake its low-resolution backdrop.
    pub fn size(&self) -> (f32, f32) {
        let bounds = self.view.bounds();
        (bounds.size.width as f32, bounds.size.height as f32)
    }

    /// Uploads a low-resolution BGRA backdrop into the next frame slot. The shader
    /// linearly filters it and applies dither at drawable resolution during rendering.
    pub fn set_backdrop(&mut self, image: &image::RgbaImage) -> anyhow::Result<()> {
        use std::ffi::c_void;
        use std::ptr::NonNull;

        anyhow::ensure!(image.width() > 0 && image.height() > 0, "empty XRB backdrop");
        let width = image.width() as usize;
        let height = image.height() as usize;
        let descriptor = MTLTextureDescriptor::new();
        descriptor.setTextureType(MTLTextureType::Type2D);
        descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        // SAFETY: dimensions are nonzero and come from the bounded backdrop image.
        unsafe {
            descriptor.setWidth(width);
            descriptor.setHeight(height);
        }
        descriptor.setStorageMode(MTLStorageMode::Shared);
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        let texture = self._device.newTextureWithDescriptor(&descriptor).context("creating XRB backdrop texture")?;
        let region = MTLRegion {
            origin: objc2_metal::MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize { width, height, depth: 1 },
        };
        let bytes = image.as_raw();
        let source = NonNull::from(bytes.first().context("empty XRB backdrop pixels")?).cast::<c_void>();
        // SAFETY: `bytes` contains width * height * 4 BGRA bytes and remains alive while
        // Metal copies this shared-storage texture update.
        unsafe {
            texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, source, width * 4);
        }
        let slot = self.slot;
        self.backdrop_textures[slot] = Some(texture);
        self.backdrop_slot = Some(slot);
        Ok(())
    }

    /// Draws the backdrop, wave and sparkle quads. `size` is the view's logical size and
    /// `scale` its pixel scale.
    pub fn render(&mut self, params: &[f32; 5], heights: &[f32], sparkles: &[f32], size: (f32, f32), scale: f32) {
        if !self.shown || size.0 < 1. || size.1 < 1. {
            return;
        }
        let scale = scale.max(0.1);
        let physical = ((size.0 as f64 * scale as f64).round().max(1.), (size.1 as f64 * scale as f64).round().max(1.));
        if (physical.0 - self.drawable.0).abs() > 0.5 || (physical.1 - self.drawable.1).abs() > 0.5 {
            self.layer.setDrawableSize(CGSize::new(physical.0, physical.1));
            self.drawable = physical;
        }
        if (scale - self.scale).abs() > 0.01 {
            self.layer.setContentsScale(scale as f64);
            self.scale = scale;
        }
        let draw_wave = heights.len() >= crate::xrb::HEIGHT_TEXELS;
        let sparkle_vertices = (sparkles.len() / 5).min(SPARKLE_FLOATS / 5);
        if !draw_wave && sparkle_vertices == 0 && self.backdrop_slot.is_none() {
            return;
        }
        let Some(drawable) = self.layer.nextDrawable() else { return };
        let Some(command) = self.queue.commandBuffer() else { return };
        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        let texture = drawable.texture();
        attachment.setTexture(Some(&texture));
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        attachment.setClearColor(MTLClearColor { red: 0., green: 0., blue: 0., alpha: 0. });
        let Some(encoder) = command.renderCommandEncoderWithDescriptor(&pass) else { return };
        let slot = self.slot;
        self.slot = (slot + 1) % SLOTS;
        if let Some(backdrop_slot) = self.backdrop_slot {
            if let Some(backdrop) = self.backdrop_textures[backdrop_slot].as_ref() {
                encoder.setRenderPipelineState(&self.backdrop_pipeline);
                // SAFETY: the texture remains retained in the frame-slot ring while this
                // command buffer uses it; the fullscreen triangle has three vertices.
                unsafe {
                    encoder.setFragmentTexture_atIndex(Some(backdrop), 0);
                    encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
                }
            }
        }
        let heights = &heights[..crate::xrb::HEIGHT_TEXELS.min(heights.len())];
        if draw_wave {
            if !write(&self.height_buffers[slot], heights) || !write(&self.param_buffers[slot], params) {
                encoder.endEncoding();
                return;
            }
            encoder.setRenderPipelineState(&self.wave_pipeline);
            // SAFETY: the buffers hold the field and parameters the shader reads; the
            // index buffer holds `INDEX_COUNT` u16 indices into the 100x100 grid.
            unsafe {
                encoder.setVertexBuffer_offset_atIndex(Some(&self.height_buffers[slot]), 0, 0);
                encoder.setVertexBuffer_offset_atIndex(Some(&self.param_buffers[slot]), 0, 1);
                encoder.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset(
                    MTLPrimitiveType::Triangle,
                    INDEX_COUNT,
                    MTLIndexType::UInt16,
                    &self.index_buffer,
                    0,
                );
            }
        }
        if sparkle_vertices > 0 {
            let data = &sparkles[..sparkle_vertices * 5];
            if !write(&self.sparkle_buffers[slot], data) {
                encoder.endEncoding();
                return;
            }
            encoder.setRenderPipelineState(&self.sparkle_pipeline);
            // SAFETY: as above; each sparkle is six vertices.
            unsafe {
                encoder.setVertexBuffer_offset_atIndex(Some(&self.sparkle_buffers[slot]), 0, 0);
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, sparkle_vertices);
            }
        }
        encoder.endEncoding();
        command.presentDrawable(ProtocolObject::from_ref(&*drawable));
        command.commit();
    }
}

impl Drop for XrbWave {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
    }
}

/// The mesh's triangles as indices into its row-major grid: two triangles a patch, split
/// on the diagonal the CPU triangle strip takes between rows.
fn grid_indices() -> Vec<u16> {
    let grid = crate::xrb::GRID_SIDE;
    let mut indices: Vec<u16> = Vec::with_capacity(INDEX_COUNT);
    for gy in 0..grid - 1 {
        for gx in 0..grid - 1 {
            let i = (gy * grid + gx) as u16;
            let right = i + 1;
            let down = i + grid as u16;
            indices.extend_from_slice(&[i, down, right, right, down, down + 1]);
        }
    }
    indices
}

/// A render pipeline for premultiplied white over transparent, with blending.
fn pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    vertex: &str,
    fragment: &str,
) -> anyhow::Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vf = library.newFunctionWithName(&NSString::from_str(vertex)).with_context(|| format!("no shader {vertex}"))?;
    let ff = library.newFunctionWithName(&NSString::from_str(fragment)).with_context(|| format!("no shader {fragment}"))?;
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setVertexFunction(Some(&vf));
    descriptor.setFragmentFunction(Some(&ff));
    let attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    attachment.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    attachment.setBlendingEnabled(true);
    attachment.setSourceRGBBlendFactor(MTLBlendFactor::One);
    attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    attachment.setRgbBlendOperation(MTLBlendOperation::Add);
    attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
    attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .map_err(|e| anyhow!("building XRB wave pipeline: {}", e.localizedDescription()))
}

/// Copies `data` into a shared Metal buffer, if it fits.
fn write(buffer: &ProtocolObject<dyn MTLBuffer>, data: &[f32]) -> bool {
    let bytes = data.len() * std::mem::size_of::<f32>();
    if buffer.length() < bytes {
        return false;
    }
    let contents = buffer.contents();
    // SAFETY: the buffer is at least `bytes` long, shared and CPU-writable, and `data` is
    // a valid slice of that many floats.
    unsafe {
        ptr::copy_nonoverlapping(data.as_ptr(), contents.as_ptr().cast::<f32>(), data.len());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_shaders_compile() {
        let Some(device) = MTLCreateSystemDefaultDevice() else { return };
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(MSL), None)
            .unwrap_or_else(|e| panic!("XRB wave shader: {}", e.localizedDescription()));
        pipeline(&device, &library, "wave_vertex", "wave_fragment").unwrap();
        pipeline(&device, &library, "sparkle_vertex", "sparkle_fragment").unwrap();
    }

    #[test]
    fn gpu_wave_matches_the_cpu_sheet() {
        use objc2_metal::{
            MTLOrigin, MTLRegion, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
        };
        use std::ffi::c_void;
        let Some(device) = MTLCreateSystemDefaultDevice() else { return };
        let Some(queue) = device.newCommandQueue() else { return };
        let library = device.newLibraryWithSource_options_error(&NSString::from_str(MSL), None).unwrap();
        let wave_pipeline = pipeline(&device, &library, "wave_vertex", "wave_fragment").unwrap();
        let (w, h) = (640usize, 360usize);
        let descriptor = MTLTextureDescriptor::new();
        descriptor.setTextureType(MTLTextureType::Type2D);
        descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        // SAFETY: a positive width and height for a valid texture descriptor.
        unsafe {
            descriptor.setWidth(w);
            descriptor.setHeight(h);
        }
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        descriptor.setStorageMode(MTLStorageMode::Shared);
        let texture = device.newTextureWithDescriptor(&descriptor).unwrap();
        let look = crate::config::XrbLook::default();
        let t = 1.5;
        let mut gpu_wave = crate::xrb::Wave::default();
        let params = crate::xrb::prepare_frame(&mut gpu_wave, t, look);
        let heights = crate::xrb::heights(&gpu_wave);
        let height_buf = device
            .newBufferWithLength_options(heights.len() * 4, MTLResourceOptions::StorageModeShared)
            .unwrap();
        let param_buf = device.newBufferWithLength_options(32, MTLResourceOptions::StorageModeShared).unwrap();
        write(&height_buf, heights);
        write(&param_buf, &params);
        let indices = grid_indices();
        let index_bytes = indices.len() * 2;
        let index_buf = device.newBufferWithLength_options(index_bytes, MTLResourceOptions::StorageModeShared).unwrap();
        // SAFETY: the buffer is `index_bytes` long; `indices` is live for the copy.
        unsafe {
            ptr::copy_nonoverlapping(indices.as_ptr().cast::<u8>(), index_buf.contents().as_ptr().cast::<u8>(), index_bytes);
        }
        let command = queue.commandBuffer().unwrap();
        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(&texture));
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        attachment.setClearColor(MTLClearColor { red: 0., green: 0., blue: 0., alpha: 0. });
        let encoder = command.renderCommandEncoderWithDescriptor(&pass).unwrap();
        encoder.setRenderPipelineState(&wave_pipeline);
        // SAFETY: the buffers hold the field and parameters the shader reads; the index
        // buffer holds the grid triangles.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&height_buf), 0, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&param_buf), 0, 1);
            encoder.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset(
                MTLPrimitiveType::Triangle,
                indices.len(),
                MTLIndexType::UInt16,
                &index_buf,
                0,
            );
        }
        encoder.endEncoding();
        command.commit();
        command.waitUntilCompleted();
        let mut bytes = vec![0u8; w * h * 4];
        let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w, height: h, depth: 1 } };
        // SAFETY: `bytes` is w * h * 4 bytes, matching the region and row stride.
        unsafe {
            texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                std::ptr::NonNull::new(bytes.as_mut_ptr().cast::<c_void>()).unwrap(),
                w * 4,
                region,
                0,
            );
        }
        let mut cpu_wave = crate::xrb::Wave::default();
        let (first, cpu) = crate::xrb::cpu_sheet(&mut cpu_wave, t, look, w, h).unwrap();
        let mut error = 0u64;
        let mut total = 0u64;
        for y in 0..h {
            for x in 0..w {
                let gpu = bytes[(y * w + x) * 4 + 3] as u64;
                let expected = y
                    .checked_sub(first)
                    .and_then(|cy| cpu.get_pixel_checked(x as u32, cy as u32))
                    .map_or(0, |p| p[3] as u64);
                error += gpu.abs_diff(expected);
                total += expected;
            }
        }
        eprintln!("GPU wave relative error {}", error as f64 / total as f64);
        assert!(total > 0 && error * 5 < total, "GPU wave diverges from the CPU sheet: {error}/{total}");
    }
}
