#![allow(dead_code)]
use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowOptions, canvas, prelude::*, px, size,
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
mod config;
mod xrb;
include!("cpu.rs");

// GPUI can log and skip a failed pass. Require every submitted wave to encode.
#[cfg(feature = "surface")]
mod checked {
    use std::{cell::Cell, rc::Rc, sync::Arc};
    use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext};

    #[derive(Debug)]
    pub struct Pass(pub Arc<dyn gpui::D3D11Surface>, pub Rc<Cell<bool>>);

    impl gpui::D3D11Surface for Pass {
        fn encode(
            &self,
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
        ) -> anyhow::Result<gpui::SurfaceTexture> {
            let texture = self.0.encode(device, context).expect("D3D11 wave encode");
            self.1.set(true);
            Ok(texture)
        }
    }
}

#[derive(Default)]
struct State {
    wave: xrb::Wave,
    shown: xrb::Shown,
    #[cfg(feature = "surface")]
    gpu: Option<xrb::gpu::GpuWave>,
    #[cfg(feature = "surface")]
    encoded: Rc<std::cell::Cell<bool>>,
    n: usize,
    start: Option<(Instant, Duration)>,
    previous: Option<Instant>,
    intervals: Vec<f64>,
    dims: Option<[u32; 2]>,
}

struct View(Rc<RefCell<State>>);

impl Render for View {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let state = self.0.clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let s = &mut *state.borrow_mut();
                let scale = window.scale_factor();
                let dims = [bounds.size.width, bounds.size.height]
                    .map(|v| (f32::from(v) * scale).round() as u32);
                assert_eq!(*s.dims.get_or_insert(dims), dims, "window resized");
                #[cfg(feature = "surface")]
                if s.gpu.is_some() && s.n >= 60 {
                    assert!(
                        s.encoded.replace(false),
                        "wave pass skipped or failed at frame {}",
                        s.n
                    );
                }
                let now = Instant::now();
                if s.n == 60 {
                    s.start = Some((now, process_cpu().0));
                }
                if s.n > 60 {
                    s.intervals
                        .push((now - s.previous.unwrap()).as_secs_f64() * 1000.);
                    if s.intervals.len() == 240 {
                        let (start, cpu) = s.start.unwrap();
                        let ms = (process_cpu().0 - cpu).as_secs_f64() * 1000. / 240.;
                        let elapsed = (now - start).as_secs_f64();
                        s.intervals.sort_by(f64::total_cmp);
                        println!(
                            "RESULT {}x{} {:.2} {:.3} {:.3} {:.3}",
                            dims[0],
                            dims[1],
                            240. / elapsed,
                            s.intervals[119],
                            s.intervals[227],
                            ms
                        );
                        cx.quit();
                        return;
                    }
                }
                s.previous = Some(now);
                let t = s.n as f32 / 60.;
                s.n += 1;
                let look = config::XrbLook {
                    sparkles: 0.,
                    ..Default::default()
                };
                xrb::paint_gradient(gpui::rgb(0x335577), 1., bounds, window);
                #[cfg(feature = "surface")]
                if let Some(gpu) = &mut s.gpu {
                    let snapshot = gpu.frame(&mut s.wave, t, look, dims).unwrap();
                    let source = snapshot.source(&window.gpu_context().unwrap()).unwrap();
                    let gpui::SurfaceSource::D3D11(pass) = source else {
                        panic!("expected D3D11")
                    };
                    let checked = checked::Pass(pass, s.encoded.clone());
                    window.paint_gpu_surface(gpui::gpu_surface(
                        bounds,
                        gpui::SurfaceSource::D3D11(std::sync::Arc::new(checked)),
                    ));
                    return;
                }
                s.shown.put(
                    xrb::draw_frame(&mut s.wave, t, look, (dims[0] as usize, dims[1] as usize))
                        .unwrap(),
                );
                xrb::paint(&mut s.shown, bounds, window);
            },
        )
        .size_full()
    }
}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.), px(540.)), cx);
        let state = State::default();
        #[cfg(feature = "surface")]
        let state = State {
            gpu: (std::env::args().nth(1).as_deref() == Some("gpu"))
                .then(|| xrb::gpu::GpuWave::new().unwrap()),
            ..state
        };
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| cx.new(|_| View(Rc::new(RefCell::new(state)))),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
