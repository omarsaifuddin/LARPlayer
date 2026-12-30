//! Direct3D 11 + DirectComposition underlay for the 120k particle visualizer.
//!
//! Renders additive soft-glow particles into a half-resolution HDR (`R16G16B16A16_FLOAT`)
//! offscreen target, then composites and dithers over the dark backdrop in a single
//! fullscreen pass onto a DirectComposition swap chain beneath GPUI's UI.

use super::{FrameUniforms, MAX_BURSTS, MAX_PARTICLES};
use crate::liquid_glass::d3d11 as d3d;
use anyhow::{Context, Result};
use gpui_renderer_d3d11::external;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D::{
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            D3D11_SRV_DIMENSION_BUFFER,
        },
        Direct3D11::*,
        DirectComposition::{IDCompositionDevice, IDCompositionVisual},
        Dxgi::{Common::*, *},
    },
};
use windows::core::Interface;

const SHADER: &str = r#"
struct Seed {
    float4 s;
    float4 s2;
};
StructuredBuffer<Seed> seeds : register(t0);
Texture2D<float4> accumTex : register(t1);
SamplerState linearSampler : register(s0);

cbuffer Params : register(b0) {
    float4 p0;       // time, real, shape, shape_prev
    float4 p1;       // shape_from2, from_mix, morph, hue
    float4 p2;       // flow, size, aspect, scale
    float4 p3;       // pixel_ratio, center.x, center.y, mouse_on
    float4 p4;       // mouse.x, mouse.y, mouse_vel.x, mouse_vel.y
    float4 p5;       // bass, mid, treble, sway_sin
    float4 p6;       // sway_cos, inv_w, inv_h, sat
    float4 p7;       // light_mode, unused, unused, unused
    float4 bursts[8];
};

float3 hsl2rgb(float h, float s, float l) {
    float3 rgb = saturate(abs(fmod(h * 6.0 + float3(0.0, 4.0, 2.0), 6.0) - 3.0) - 1.0);
    return l + s * (rgb - 0.5) * (1.0 - abs(2.0 * l - 1.0));
}

float3 rotX(float3 v, float a) {
    float s, c;
    sincos(a, s, c);
    return float3(v.x, v.y * c - v.z * s, v.y * s + v.z * c);
}

float3 rotY(float3 v, float a) {
    float s, c;
    sincos(a, s, c);
    return float3(v.x * c + v.z * s, v.y, -v.x * s + v.z * c);
}

float3 shapePos(float shape, float4 s, float4 s2, float t, float bass) {
    float3 p;
    if (shape < 0.5) {
        float r = pow(max(s.x, 1e-5), 0.62) * 1.38;
        float arm = floor(s.y * 3.0) * 2.0944;
        float ang = arm + r * 2.35 + (s.z - 0.5) * (0.85 - r * 0.42)
                  + t * 0.16 * (1.25 - r * 0.55);
        float thick = (s.w - 0.5) * 0.30 * (1.0 - r / 1.55) + (s2.x - 0.5) * 0.035;
        float sa, ca;
        sincos(ang, sa, ca);
        p = float3(ca * r, thick, sa * r);
        p = rotX(p, 1.02);
        p = rotY(p, sin(t * 0.05) * 0.18);
    } else if (shape < 1.5) {
        float pick = s2.w;
        float3 c = pick < 0.42 ? float3(-0.55, 0.16, 0.0)
                 : pick < 0.78 ? float3(0.48, -0.10, 0.15)
                               : float3(0.05, 0.42, -0.20);
        c += 0.14 * float3(sin(t * 0.21 + pick * 17.0), cos(t * 0.17 + pick * 11.0), sin(t * 0.13 + pick * 7.0));
        float3 g = float3(s.x + s.y - 1.0, s.z + s.w - 1.0, s2.x + s2.y - 1.0);
        float spread = pick < 0.78 ? 0.62 : 0.42;
        p = c + g * spread;
        float sw = t * 0.07;
        float ss, cs;
        sincos(sw, ss, cs);
        p.xy = float2(p.x * cs - p.y * ss, p.x * ss + p.y * cs);
    } else if (shape < 2.5) {
        float x = (s.x - 0.5) * 3.5;
        float z = (s.y - 0.5) * 2.1;
        float amp = 0.14 + bass * 0.48;
        float y = sin(x * 2.6 + t * 2.1) * amp
                + cos(z * 3.6 - t * 1.7) * amp * 0.75
                + sin((x + z) * 1.4 - t * 1.1) * amp * 0.5
                + (s.z - 0.5) * 0.07;
        p = rotX(float3(x, y, z), 0.72);
        p.y -= 0.08;
    } else {
        float theta = s.x * 6.2831853;
        float phi = acos(clamp(2.0 * s.y - 1.0, -1.0, 1.0));
        float rad = s2.w < 0.18 ? 0.92 * pow(max(s.z, 1e-5), 0.5) : 0.92 + (s.z - 0.5) * 0.07;
        rad *= 1.0 + bass * 0.22;
        float st, ct, sp, cp;
        sincos(theta, st, ct);
        sincos(phi, sp, cp);
        p = rad * float3(sp * ct, cp, sp * st);
        p = rotY(rotX(p, 0.35), t * 0.22);
    }
    return p;
}

struct ParticleOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
    float3 col : TEXCOORD1;
    float  glow : TEXCOORD2;
};

ParticleOut particle_vs(uint vid : SV_VertexID, uint iid : SV_InstanceID) {
    Seed seed = seeds[iid];
    float4 s = seed.s;
    float4 s2 = seed.s2;

    float t = p0.x;
    float real = p0.y;
    float morph = smoothstep(0.0, 1.0, p1.z);
    float bass = p5.x;
    float mid = p5.y;
    float treble = p5.z;

    float3 p;
    if (morph >= 1.0) {
        p = shapePos(p0.z, s, s2, t, bass);
    } else {
        float3 from = shapePos(p0.w, s, s2, t, bass);
        if (p1.y < 1.0) {
            from = lerp(shapePos(p1.x, s, s2, t, bass), from, p1.y);
        }
        p = lerp(from, shapePos(p0.z, s, s2, t, bass), morph);
    }

    float wob = 0.012 + p2.x * 0.055;
    p += wob * float3(
        sin(t * 1.7 + s.x * 40.0 + p.y * 3.0),
        cos(t * 1.4 + s.y * 40.0 + p.z * 3.0),
        sin(t * 1.9 + s.z * 40.0 + p.x * 3.0));
    p *= 1.0 + bass * 0.22;

    float2 toP = p.xy - p4.xy;
    float md = length(toP);
    float push = p3.w * exp(-md * md * 5.5);
    float2 dir = md > 0.001 ? toP / md : float2(0.0, 1.0);
    p.xy += dir * push * 0.34;
    p.xy += float2(-dir.y, dir.x) * push * 0.16;
    p.xy += p4.zw * push * 0.10;
    p.z  += push * 0.22;

    float ring = 0.0;
    float2 shove = float2(0.0, 0.0);
    [unroll]
    for (int i = 0; i < 8; i++) {
        float3 b = bursts[i].xyz;
        if (b.z < 4.0) {
            float2 bTo = p.xy - b.xy;
            float bd = length(bTo);
            float dr = bd - b.z * 2.6;
            float r = exp(-dr * dr * 26.0) * exp(-b.z * 1.7);
            shove += (bd > 0.001 ? bTo / bd : float2(0.0, 1.0)) * r;
            ring += r;
        }
    }
    ring = min(ring, 1.5);
    p.xy += shove * 0.55;
    p.z  += ring * 0.35;

    // Gentle camera sway (precomputed sin/cos on CPU).
    p = float3(p.x * p6.x + p.z * p5.w, p.y, -p.x * p5.w + p.z * p6.x);

    float persp = 1.0 / max(0.2, 1.0 - p.z * 0.20);
    float2 ndc = float2(p.x * p2.w * persp / p2.z + p3.y, p.y * p2.w * persp + p3.z);

    float hue = frac(p1.w + (s2.z - 0.5) * 0.16 + p.z * 0.03);
    float sparkle = step(0.965, s2.y);
    float twinkle = 0.75 + 0.25 * sin(real * (2.0 + s.x * 5.0) + s.y * 80.0);
    twinkle = lerp(twinkle, 0.45 + 1.3 * abs(sin(real * 7.0 + s.z * 90.0)), treble * 0.85);
    float3 col = hsl2rgb(hue, 0.92 * p6.w, 0.60);
    col = lerp(col, float3(1.0, 1.0, 1.0), sparkle * 0.75);
    float glow = (0.42 + 0.58 * twinkle) * (1.0 + ring * 2.2 + push * 0.9) * (0.78 + mid * 0.85);

    float sizeBoost = 1.0 + mid * 1.25 + ring * 1.6;
    float pxSize = clamp(p2.y * p3.x * persp * sizeBoost * (0.55 + s.w * 0.9), 1.5, 24.0);
    // Half-res target: pixel radius maps to NDC offset via inv_w / inv_h of the full window.
    float2 corner = float2((vid & 1) ? 1.0 : -1.0, (vid & 2) ? 1.0 : -1.0);
    float2 halfNdc = corner * (pxSize * p6.yz);

    ParticleOut o;
    o.pos = float4(ndc + halfNdc, 0.0, 1.0);
    o.uv = corner * 0.5 + 0.5;
    o.col = col;
    o.glow = glow;
    return o;
}

float4 particle_ps(ParticleOut v) : SV_Target {
    float2 dv = v.uv - float2(0.5, 0.5);
    float d2 = dot(dv, dv);
    if (d2 >= 0.25) discard;
    float d = sqrt(d2);
    float a = smoothstep(0.5, 0.0, d);
    a *= a;
    return float4(v.col * a * v.glow * 0.55, a);
}

struct QuadOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

QuadOut composite_vs(uint vid : SV_VertexID) {
    QuadOut o;
    o.uv = float2((vid << 1) & 2, vid & 2);
    o.pos = float4(o.uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}

float4 composite_ps(QuadOut v) : SV_Target {
    float4 c = saturate(accumTex.Sample(linearSampler, v.uv));
    float2 e = min(v.uv, 1.0 - v.uv);
    float edge = smoothstep(0.0, 0.14, e.x) * smoothstep(0.0, 0.14, e.y);
    if (p7.x > 0.5) {
        // Light mode: render crisp dark ink particles directly on the light grey backdrop
        // with no muddy grey smoke oval behind them.
        float energy = max(c.r, max(c.g, c.b));
        float alpha = (energy > 1e-4) ? saturate(pow(energy, 0.72) * 1.15) : 0.0;
        float3 hueCol = (energy > 1e-4) ? saturate(c.rgb / energy) : float3(0.08, 0.08, 0.10);
        float3 ink = lerp(float3(0.08, 0.08, 0.10), hueCol * 0.42, saturate(p6.w));
        return float4(ink * alpha, alpha) * edge;
    }
    // Gentle midtone lift so quiet/low-reactivity passages stay crisp against the backdrop.
    c.rgb = (max(c.r, max(c.g, c.b)) > 1e-4) ? saturate(pow(max(c.rgb, 1e-5), 0.85) * 1.12) : float3(0.0, 0.0, 0.0);
    c.a = (c.a > 1e-4) ? saturate(pow(c.a, 0.88)) : 0.0;
    // Soft center smoke so bright themes/backdrops stay readable, fading out at all four edges.
    float back = 0.34 * smoothstep(1.15, 0.2, length((v.uv - 0.5) * 2.0));
    float4 o = c + float4(0.0, 0.0, 0.0, back) * (1.0 - c.a);
    return o * edge;
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct SeedVertex {
    s: [f32; 4],
    s2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ParamsCBuffer {
    p0: [f32; 4],
    p1: [f32; 4],
    p2: [f32; 4],
    p3: [f32; 4],
    p4: [f32; 4],
    p5: [f32; 4],
    p6: [f32; 4],
    p7: [f32; 4],
    bursts: [[f32; 4]; MAX_BURSTS],
}

pub struct Layer {
    hwnd: HWND,
    generation: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext1,
    state: ID3DDeviceContextState,
    chain: IDXGISwapChain1,
    output: Option<ID3D11RenderTargetView>,
    accum_rtv: ID3D11RenderTargetView,
    accum_srv: ID3D11ShaderResourceView,
    particle_vs: ID3D11VertexShader,
    particle_ps: ID3D11PixelShader,
    composite_vs: ID3D11VertexShader,
    composite_ps: ID3D11PixelShader,
    seed_srv: ID3D11ShaderResourceView,
    cbuf: ID3D11Buffer,
    additive_blend: ID3D11BlendState,
    rasterizer: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    size: (u32, u32),
    buffer_size: (u32, u32),
    origin: (i32, i32),
    comp: Option<(IDCompositionDevice, IDCompositionVisual, IDCompositionVisual)>,
    timing: Option<d3d::Timing>,
}

fn half_extent(size: (u32, u32)) -> (u32, u32) {
    ((size.0 / 2).max(1), (size.1 / 2).max(1))
}

fn scale_chain(chain: &IDXGISwapChain1, buffer: (u32, u32), size: (u32, u32)) -> Result<()> {
    let transform = DXGI_MATRIX_3X2_F {
        _11: size.0 as f32 / buffer.0 as f32,
        _22: size.1 as f32 / buffer.1 as f32,
        ..Default::default()
    };
    // SAFETY: this is a composition chain and both dimensions are positive.
    unsafe {
        chain
            .cast::<IDXGISwapChain2>()?
            .SetMatrixTransform(&transform)?;
    }
    Ok(())
}

fn create_half_accum(
    device: &ID3D11Device,
    buffer: (u32, u32),
) -> Result<(ID3D11RenderTargetView, ID3D11ShaderResourceView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: buffer.0,
        Height: buffer.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        ..Default::default()
    };
    unsafe {
        let mut tex = None;
        device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.context("missing particle accum texture")?;
        let mut rtv = None;
        device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
        let mut srv = None;
        device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        Ok((
            rtv.context("missing particle accum RTV")?,
            srv.context("missing particle accum SRV")?,
        ))
    }
}

impl Layer {
    pub fn new(window: &gpui::Window, size: (u32, u32)) -> Result<Self> {
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)?.as_raw()
        else {
            anyhow::bail!("missing HWND")
        };
        let hwnd = HWND(handle.hwnd.get() as _);
        let (device, c, generation) = external::device().context("no D3D11 renderer")?;
        let context: ID3D11DeviceContext1 = c.cast()?;
        let size = (size.0.max(1), size.1.max(1));
        let buffer_size = half_extent(size);

        unsafe {
            let (chain, output) = d3d::make_output(&device, buffer_size)?;
            scale_chain(&chain, buffer_size, size)?;
            let (accum_rtv, accum_srv) = create_half_accum(&device, buffer_size)?;

            let mut state = None;
            device.cast::<ID3D11Device1>()?.CreateDeviceContextState(
                0,
                &[device.GetFeatureLevel()],
                D3D11_SDK_VERSION,
                &ID3D11Device1::IID,
                None,
                Some(&mut state),
            )?;

            let p_vs_code = d3d::compile(SHADER, "particle_vs", "vs_5_0")?;
            let mut particle_vs = None;
            device.CreateVertexShader(&p_vs_code, None, Some(&mut particle_vs))?;

            let p_ps_code = d3d::compile(SHADER, "particle_ps", "ps_5_0")?;
            let mut particle_ps = None;
            device.CreatePixelShader(&p_ps_code, None, Some(&mut particle_ps))?;

            let c_vs_code = d3d::compile(SHADER, "composite_vs", "vs_5_0")?;
            let mut composite_vs = None;
            device.CreateVertexShader(&c_vs_code, None, Some(&mut composite_vs))?;

            let c_ps_code = d3d::compile(SHADER, "composite_ps", "ps_5_0")?;
            let mut composite_ps = None;
            device.CreatePixelShader(&c_ps_code, None, Some(&mut composite_ps))?;

            let mut seeds = Vec::with_capacity(MAX_PARTICLES as usize);
            for _ in 0..MAX_PARTICLES {
                seeds.push(SeedVertex {
                    s: [fastrand::f32(), fastrand::f32(), fastrand::f32(), fastrand::f32()],
                    s2: [fastrand::f32(), fastrand::f32(), fastrand::f32(), fastrand::f32()],
                });
            }
            let buf_desc = D3D11_BUFFER_DESC {
                ByteWidth: (seeds.len() * std::mem::size_of::<SeedVertex>()) as u32,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: std::mem::size_of::<SeedVertex>() as u32,
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: seeds.as_ptr().cast(),
                ..Default::default()
            };
            let mut seed_buf = None;
            device.CreateBuffer(&buf_desc, Some(&init), Some(&mut seed_buf))?;
            let seed_buf = seed_buf.context("missing seed buffer")?;
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D11_SRV_DIMENSION_BUFFER,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_SRV {
                        Anonymous1: D3D11_BUFFER_SRV_0 { FirstElement: 0 },
                        Anonymous2: D3D11_BUFFER_SRV_1 { NumElements: MAX_PARTICLES },
                    },
                },
            };
            let mut seed_srv = None;
            device.CreateShaderResourceView(&seed_buf, Some(&srv_desc), Some(&mut seed_srv))?;

            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<ParamsCBuffer>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cbuf = None;
            device.CreateBuffer(&cb_desc, None, Some(&mut cbuf))?;

            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_ONE,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_ONE,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut additive_blend = None;
            device.CreateBlendState(&blend_desc, Some(&mut additive_blend))?;

            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: false.into(),
                ..Default::default()
            };
            let mut rasterizer = None;
            device.CreateRasterizerState(&rast_desc, Some(&mut rasterizer))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;

            Ok(Self {
                hwnd,
                generation,
                timing: d3d::Timing::enabled(&device, "particles"),
                device,
                context,
                state: state.context("missing context state")?,
                chain,
                output: Some(output),
                accum_rtv,
                accum_srv,
                particle_vs: particle_vs.context("missing particle_vs")?,
                particle_ps: particle_ps.context("missing particle_ps")?,
                composite_vs: composite_vs.context("missing composite_vs")?,
                composite_ps: composite_ps.context("missing composite_ps")?,
                seed_srv: seed_srv.context("missing seed_srv")?,
                cbuf: cbuf.context("missing cbuf")?,
                additive_blend: additive_blend.context("missing additive_blend")?,
                rasterizer: rasterizer.context("missing rasterizer")?,
                sampler: sampler.context("missing sampler")?,
                size,
                buffer_size,
                origin: (0, 0),
                comp: None,
            })
        }
    }

    pub fn current(&self) -> bool {
        external::device().is_some_and(|(_, _, g)| g == self.generation)
    }

    pub fn resize(&mut self, size: (u32, u32), origin: (i32, i32)) -> Result<()> {
        let size = (size.0.max(1), size.1.max(1));
        if self.origin != origin {
            self.origin = origin;
            if let Some((comp_device, _, visual)) = &self.comp {
                unsafe {
                    visual.SetOffsetX2(origin.0 as f32)?;
                    visual.SetOffsetY2(origin.1 as f32)?;
                    comp_device.Commit()?;
                }
            }
        }
        if self.size != size {
            let buffer = half_extent(size);
            if self.buffer_size != buffer {
                d3d::resize_output(&self.device, &self.chain, &mut self.output, buffer)?;
                (self.accum_rtv, self.accum_srv) = create_half_accum(&self.device, buffer)?;
                self.buffer_size = buffer;
            }
            scale_chain(&self.chain, self.buffer_size, size)?;
            self.size = size;
        }
        Ok(())
    }

    pub fn render(&mut self, u: &FrameUniforms) -> Result<()> {
        let sway = u.real * 0.07;
        let (sway_sin, sway_cos) = (sway.sin() * 0.07).sin_cos();
        let params = ParamsCBuffer {
            p0: [u.time, u.real, u.shape, u.shape_prev],
            p1: [u.shape_from2, u.from_mix, u.morph, u.hue],
            p2: [u.flow, u.size, u.aspect, u.scale],
            p3: [u.pixel_ratio, u.center[0], u.center[1], u.mouse_on],
            p4: [u.mouse[0], u.mouse[1], u.mouse_vel[0], u.mouse_vel[1]],
            p5: [u.bass, u.mid, u.treble, sway_sin],
            p6: [
                sway_cos,
                1.0 / self.size.0 as f32,
                1.0 / self.size.1 as f32,
                u.sat,
            ],
            p7: [if u.light_mode { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
            bursts: u.bursts,
        };

        unsafe {
            let mut prev = None;
            self.context.SwapDeviceContextState(&self.state, Some(&mut prev));
            let _restore = RestoreState {
                context: &self.context,
                prev,
            };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(&params, mapped.pData.cast::<ParamsCBuffer>(), 1);
            self.context.Unmap(&self.cbuf, 0);

            let c: &ID3D11DeviceContext = &self.context;
            let sample = self.timing.as_mut().map(|t| t.begin(c));

            let half_vp = D3D11_VIEWPORT {
                Width: self.buffer_size.0 as f32,
                Height: self.buffer_size.1 as f32,
                MaxDepth: 1.0,
                ..Default::default()
            };

            c.RSSetState(&self.rasterizer);
            c.IASetInputLayout(None);

            // Pass 1: half-res HDR additive particles.
            c.ClearRenderTargetView(&self.accum_rtv, &[0.0, 0.0, 0.0, 0.0]);
            c.OMSetRenderTargets(Some(&[Some(self.accum_rtv.clone())]), None);
            c.OMSetBlendState(&self.additive_blend, None, 0xFFFF_FFFF);
            c.RSSetViewports(Some(&[half_vp]));
            c.VSSetShader(&self.particle_vs, None);
            c.PSSetShader(&self.particle_ps, None);
            c.VSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            c.VSSetShaderResources(0, Some(&[Some(self.seed_srv.clone())]));
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            c.DrawInstanced(4, u.count.min(MAX_PARTICLES), 0, 0);

            // Pass 2: composite into the half-res composition swap chain; DWM stretches it cleanly.
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(Some(&[self.output.clone()]), None);
            c.OMSetBlendState(None, None, 0xFFFF_FFFF);
            c.RSSetViewports(Some(&[half_vp]));
            c.VSSetShader(&self.composite_vs, None);
            c.PSSetShader(&self.composite_ps, None);
            c.PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            c.PSSetShaderResources(1, Some(&[Some(self.accum_srv.clone())]));
            c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.Draw(3, 0);
            c.PSSetShaderResources(1, Some(&[None]));
            // Nothing may hold the buffer when it's resized.
            c.OMSetRenderTargets(None, None);

            if let (Some(t), Some(i)) = (self.timing.as_mut(), sample) {
                t.end(c, i, u.count as usize);
            }
            self.chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }

        if self.comp.is_none() {
            let (comp_device, root) = external::composition_tree(self.hwnd)?;
            unsafe {
                let visual = comp_device.CreateVisual()?;
                visual.SetContent(&self.chain)?;
                visual.SetOffsetX2(self.origin.0 as f32)?;
                visual.SetOffsetY2(self.origin.1 as f32)?;
                root.AddVisual(&visual, false, None)?;
                comp_device.Commit()?;
                self.comp = Some((comp_device, root, visual));
            }
        }
        Ok(())
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        if let Some((comp_device, root, visual)) = self.comp.take()
            && self.current()
        {
            unsafe {
                let _ = root.RemoveVisual(&visual);
                let _ = comp_device.Commit();
            }
        }
    }
}

struct RestoreState<'a> {
    context: &'a ID3D11DeviceContext1,
    prev: Option<ID3DDeviceContextState>,
}

impl Drop for RestoreState<'_> {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            unsafe {
                self.context.SwapDeviceContextState(&prev, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn particle_and_composite_shaders_compile() {
        for (entry, target) in [
            ("particle_vs", "vs_5_0"),
            ("particle_ps", "ps_5_0"),
            ("composite_vs", "vs_5_0"),
            ("composite_ps", "ps_5_0"),
        ] {
            let code = d3d::compile(SHADER, entry, target)
                .unwrap_or_else(|e| panic!("{entry} ({target}) failed: {e:#}"));
            assert!(!code.is_empty());
        }
    }
}
