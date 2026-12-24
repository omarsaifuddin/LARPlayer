//! The wave drawn on the GPU through gpui-webgl: the CPU makes only the 256x64 heightfield
//! (`Wave::update_texture`); the vertex shader evaluates each mesh point (`Wave::vertex`)
//! and its shading (`shade`, the mean over the patches around it) from it. The mesh is a
//! fixed strip of grid coordinates, so nothing but the heights is uploaded a frame.

use std::sync::Arc;

use anyhow::Result;
use gpui_webgl::{Blend, Effect, Image, Input, Pass, Program, Snapshot, Stream, Surface};

use super::*;

const FRAG: &str = "precision mediump float;
varying float opacity;
void main() {
    gl_FragColor = vec4(1.0, 1.0, 1.0, opacity);
}";

/// `Wave::vertex` and `shade`, with the constants written in.
fn vertex_shader() -> String {
    let consts = [
        ("GRID1", (GRID - 1) as f32),
        ("GRID2", (GRID - 2) as f32),
        ("FFD1", FFD_SCALE1_X),
        ("FFD2", FFD_SCALE2_Z),
        ("FFDY", FFD_Y_AMP),
        ("FFDZ", FFD_Z_AMP),
        ("FLOW", FLOW_SPEED),
        ("STEP", TIME_STEP),
        ("COSAMP", WAVE_COS_AMP),
        ("BIAS", WAVE_BIAS),
        ("DAMPING", DAMPING),
        ("TENSION", TENSION),
        ("LENGTH", LENGTH),
        ("PERT", PERTURBATION),
        ("PSCALE", PERTURBATION_SCALE),
        ("SPACING", SPACING),
        ("HSCALE", WAVE_HEIGHT_SCALE),
        ("CLIP", WAVE_SOFT_CLIP),
        ("ZDETAIL", Z_DETAIL_SCALE),
        ("FSCALE", FRESNEL_SCALE),
        ("OPACITY", OPACITY),
        ("BRIGHT", BRIGHTNESS),
    ];
    let mut src = String::from(
        "attribute vec2 grid;
uniform sampler2D u_height;
uniform float u_t;
uniform float u_ripple;
uniform float u_lift;
uniform float u_strength;
uniform float u_power;
varying float opacity;

float height(float u, float v) {
    return texture2D(u_height, vec2(u, v)).r;
}

vec3 point(vec2 g) {
    float ax = g.x / GRID1 * 2.0 - 1.0;
    float ay = g.y / GRID1 * 2.0 - 1.0;
    float u = (ax + 1.0) * 0.5;
    float v = (ay + 1.0) * 0.5;
    float x = ax;
    float y = height(u, v);
    float z = ay;
    y += sin(x * FFD1 + u_t * FLOW) * FFDY * u_ripple + u_lift;
    z += cos(z * FFD2 + u_t * FLOW) * FFDZ;
    float base = cos(x * 2.0 - u_t * 0.5 * STEP) * COSAMP + BIAS;
    base *= 1.0 - DAMPING;
    base += TENSION * sin(x * LENGTH + u_t * FLOW * STEP * 0.25);
    float structured = PERT * u_ripple * PSCALE
        * (sin((x * LENGTH * 6.0 + z * 0.5) * SPACING * 0.01 + u_t * FLOW * STEP * 0.7) * 0.5
        + sin((x * LENGTH * 10.0 - z * 0.8) * SPACING * 0.005 - u_t * FLOW * STEP * 0.35) * 0.25);
    float total = (base + structured) * HSCALE;
    y -= CLIP * tanh(total / CLIP);
    z -= height(fract(u - u_t * FLOW * 0.04 * STEP), v) * ZDETAIL;
    return vec3(x, y, z);
}

float shade(vec3 p00, vec3 p10, vec3 p01, vec3 p11) {
    vec3 n = cross(p11 - p00, p01 - p10);
    float len = length(n);
    float nz = len > 1e-12 ? abs(n.z) / len : 0.0;
    return FSCALE * pow(1.0 - nz, u_power) * OPACITY * u_strength * BRIGHT;
}

void main() {
    vec3 p = point(grid);
    // The mean shade of the patches around this point, as the CPU sheet takes it.
    float sum = 0.0;
    float count = 0.0;
    for (int dy = -1; dy <= 0; dy++) {
        for (int dx = -1; dx <= 0; dx++) {
            vec2 q = grid + vec2(float(dx), float(dy));
            if (q.x < 0.0 || q.y < 0.0 || q.x > GRID2 || q.y > GRID2) {
                continue;
            }
            sum += shade(point(q), point(q + vec2(1.0, 0.0)), point(q + vec2(0.0, 1.0)), point(q + vec2(1.0, 1.0)));
            count += 1.0;
        }
    }
    opacity = sum / count;
    gl_Position = vec4(p.x, p.y, 0.0, 1.0);
}",
    );
    for (name, value) in consts {
        src = src.replace(name, &format!("{value:?}"));
    }
    src
}

/// The grid coordinates in the CPU path's strip order: two points a column, and a
/// degenerate pair between rows.
fn strip() -> Vec<f32> {
    let mut grid = Vec::new();
    let mut emit = |i: usize| grid.extend_from_slice(&[(i % GRID) as f32, (i / GRID) as f32]);
    for row in 0..GRID - 1 {
        let start = row * GRID;
        if row != 0 {
            emit(start + GRID - 1);
            emit(start);
        }
        for i in start..start + GRID {
            emit(i);
            emit(i + GRID);
        }
    }
    grid
}

/// The wave's effect and canvas.
pub struct GpuWave {
    effect: Arc<Effect>,
    surface: Surface,
    stamp: u64,
}

impl GpuWave {
    pub fn new() -> Result<Self> {
        let program = Program::glsl(&vertex_shader(), FRAG)?;
        let pass = Pass::new(program)
            .geometry(vec![Stream { widths: vec![2], data: strip(), per_instance: false }])
            .input("u_height", Input::image("height"))
            .blend(Blend::Coverage);
        let effect = Effect::new().pass("wave", pass).build()?;
        effect.prewarm();
        let surface = effect.surface();
        Ok(Self { effect, surface, stamp: 0 })
    }

    /// The wave at `t` as a frame `size` pixels across: its heights made and packed.
    pub fn frame(&mut self, wave: &mut Wave, t: f32, look: XrbLook, size: [u32; 2]) -> Result<Arc<Snapshot>> {
        let h = heights(wave, t, look);
        self.frame_from(h, t, look, size)
    }

    /// A frame from heights made with `heights` (on any thread).
    pub fn frame_from(&mut self, heights: Arc<Vec<f32>>, t: f32, look: XrbLook, size: [u32; 2]) -> Result<Arc<Snapshot>> {
        let (ripple, lift, _, strength, power) = sheet_settings(look);
        self.stamp += 1;
        let image = Image::float(TEX_W as u32, TEX_H as u32, 1, heights, self.stamp)?;
        let frame = self
            .effect
            .frame()
            .image("height", image)
            .values(&[("u_t", &[t]), ("u_ripple", &[ripple]), ("u_lift", &[lift]), ("u_strength", &[strength]), ("u_power", &[power])]);
        self.surface.snapshot(size, frame)
    }
}

/// The wave's heights at `t`: the CPU's whole share of a frame.
pub fn heights(wave: &mut Wave, t: f32, look: XrbLook) -> Arc<Vec<f32>> {
    let (ripple, _, band, _, _) = sheet_settings(look);
    wave.update_texture(t, band, ripple);
    Arc::new(wave.tex.clone())
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use gpui::D3D11Surface as _;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::core::Interface as _;

    fn device() -> (ID3D11Device, ID3D11DeviceContext) {
        let (mut device, mut context) = (None, None);
        // SAFETY: a plain device of the test's own; WARP where there's no hardware one.
        unsafe {
            if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).is_err() {
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).unwrap();
            }
        }
        (device.unwrap(), context.unwrap())
    }

    /// The alpha of each texel of the output, row by row.
    fn coverage(device: &ID3D11Device, context: &ID3D11DeviceContext, view: &ID3D11ShaderResourceView) -> (usize, Vec<u8>) {
        // SAFETY: reads back through a staging copy on the same device.
        unsafe {
            let texture: ID3D11Texture2D = view.GetResource().unwrap().cast().unwrap();
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let staging_desc = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..desc };
            let mut staging = None;
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();
            context.CopyResource(&staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let mut alpha = Vec::new();
            for y in 0..desc.Height as usize {
                let row = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize);
                for x in 0..desc.Width as usize {
                    alpha.push(*row.add(x * 4 + 3));
                }
            }
            context.Unmap(&staging, 0);
            (desc.Width as usize, alpha)
        }
    }

    /// The GPU wave matches the CPU reference as closely as the Metal mesh path did (its
    /// `wave_pixels` test allows a quarter), and costs the CPU only the heights.
    #[test]
    fn the_gpu_wave_matches_the_cpu_sheet() {
        let (device, context) = device();
        let mut gpu = GpuWave::new().unwrap();
        let (mut wave, mut reference) = (Wave::default(), Wave::default());
        let look = XrbLook::default();
        for t in [1., 2., 4.] {
            let snapshot = gpu.frame(&mut wave, t, look, [640, 360]).unwrap();
            let out = gpui_webgl::backend::d3d11::Frame(snapshot).encode(&device, &context).unwrap();
            let (w, alpha) = coverage(&device, &context, out.view());
            let (first, cpu) = draw(&mut reference, t, look, 640, 360).unwrap();
            let (mut error, mut total) = (0u64, 0u64);
            for (i, &a) in alpha.iter().enumerate() {
                let (x, y) = ((i % w) as u32, (i / w) as u32);
                let v = cpu.get_pixel_checked(x, y.wrapping_sub(first as u32)).map_or(0, |v| v[3]);
                error += a.abs_diff(v) as u64;
                total += v as u64;
            }
            let relative = error as f64 / total as f64;
            eprintln!("t = {t}: relative wave error {relative:.3}");
            assert!(total > 0 && error * 4 < total, "relative error {relative}");
        }
        // The CPU's share a frame: the heights, against the whole mesh before.
        let start = std::time::Instant::now();
        for i in 0..20 {
            std::hint::black_box(gpu.frame(&mut wave, 5. + i as f32 / 60., look, [2880, 1800]).unwrap());
        }
        let gpu_cpu = start.elapsed() / 20;
        let start = std::time::Instant::now();
        for i in 0..20 {
            std::hint::black_box(sheet(&mut reference, 5. + i as f32 / 60., look));
        }
        eprintln!("CPU a frame: heights only {gpu_cpu:?}, the mesh and its shading {:?}", start.elapsed() / 20);
    }
}
