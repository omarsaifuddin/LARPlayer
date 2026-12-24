//! Soap films have fixed pixels. Upload each size once, then move and clip visuals
//! in one DirectComposition commit. No swap chain is presented for bubble motion.
use super::*;
use windows::Win32::Graphics::{
    Direct2D::Common::D2D_RECT_F,
    DirectComposition::{IDCompositionDevice, IDCompositionSurface, IDCompositionVisual},
};

pub(super) struct Films {
    device: IDCompositionDevice,
    root: IDCompositionVisual,
    behind: Vec<(IDCompositionVisual, u32)>,
    above: Vec<(IDCompositionVisual, u32)>,
    surfaces: HashMap<(u32, bool), IDCompositionSurface>,
}

impl Drop for Films {
    fn drop(&mut self) {
        // SAFETY: these are our own children of this window's root.
        unsafe {
            for (v, _) in self.behind.iter().chain(&self.above) {
                let _ = self.root.RemoveVisual(v);
            }
            let _ = self.device.Commit();
        }
    }
}

impl Films {
    pub(super) fn new(hwnd: HWND) -> Result<Self> {
        let (device, root) = external::composition_tree(hwnd)?;
        Ok(Self {
            device,
            root,
            behind: vec![],
            above: vec![],
            surfaces: HashMap::new(),
        })
    }

    fn upload(
        &self,
        context: &ID3D11DeviceContext1,
        side: u32,
        dim: f32,
    ) -> Result<IDCompositionSurface> {
        let image = crate::aero::sprite(side, dim);
        let mut pixels = image.as_bytes(0).context("missing film pixels")?.to_vec();
        let n = side + 2; // sprite includes one texel of padding on each edge
        anyhow::ensure!(pixels.len() == n as usize * n as usize * 4, "bad film size");
        for pixel in pixels.chunks_exact_mut(4) {
            let a = pixel[3] as u16;
            for channel in &mut pixel[..3] {
                *channel = ((*channel as u16 * a + 127) / 255) as u8;
            }
        }
        let surface = composition::surface(&self.device, n, n)?;
        composition::write(&surface, context, n, n, &pixels)?;
        Ok(surface)
    }

    pub(super) fn update(
        &mut self,
        context: &ID3D11DeviceContext1,
        bubbles: &[crate::aero::Bubble],
        clips: &[[f32; 4]],
        scale: f32,
        dim: f32,
    ) -> Result<()> {
        for above in [false, true] {
            let mut used = 0;
            for b in bubbles {
                let side = (2. * b.r * scale).round().max(2.) as u32;
                let x = b.x * scale - side as f32 * 0.5 - 1.;
                let y = b.y * scale - side as f32 * 0.5 - 1.;
                // Behind the window the only clip removes the repeated padding.
                // Above it, intersect with each visible cover or settings pane.
                let all = [[
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                    f32::INFINITY,
                    f32::INFINITY,
                ]];
                for &rect in if above { clips } else { &all } {
                    let Some(clip) = local_clip(rect, x, y, side, scale) else {
                        continue;
                    };
                    if !self.surfaces.contains_key(&(side, above)) {
                        let surface = self.upload(context, side, if above { dim } else { 1. })?;
                        self.surfaces.insert((side, above), surface);
                    }
                    let list = if above {
                        &mut self.above
                    } else {
                        &mut self.behind
                    };
                    // SAFETY: root, surfaces and visual all belong to this device.
                    // Without a reference visual, TRUE inserts behind GPUI.
                    unsafe {
                        if used == list.len() {
                            let v = self.device.CreateVisual()?;
                            self.root.AddVisual(&v, !above, None)?;
                            list.push((v, 0));
                        }
                        let (v, old) = &mut list[used];
                        if *old != side {
                            v.SetContent(&self.surfaces[&(side, above)])?;
                            *old = side;
                        }
                        v.SetOffsetX2(x)?;
                        v.SetOffsetY2(y)?;
                        v.SetClip2(&clip)?;
                    }
                    used += 1;
                }
            }
            let list = if above {
                &mut self.above
            } else {
                &mut self.behind
            };
            while list.len() > used {
                // SAFETY: these are our own children of this window's root.
                unsafe {
                    self.root.RemoveVisual(&list.last().unwrap().0)?;
                }
                list.pop();
            }
        }
        // SAFETY: commit both groups together on their owning window thread.
        unsafe {
            self.device.Commit()?;
        }
        Ok(())
    }
}

fn local_clip([l, t, r, b]: [f32; 4], x: f32, y: f32, side: u32, scale: f32) -> Option<D2D_RECT_F> {
    let edge = side as f32 + 1.;
    let clip = D2D_RECT_F {
        left: (l * scale - x).max(1.),
        top: (t * scale - y).max(1.),
        right: (r * scale - x).min(edge),
        bottom: (b * scale - y).min(edge),
    };
    (clip.left < clip.right && clip.top < clip.bottom).then_some(clip)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn films_clip_to_covers_in_device_pixels_and_exclude_padding() {
        let c = local_clip([10., 0., 40., 25.], 9., 9., 50, 2.).unwrap();
        assert_eq!([c.left, c.top, c.right, c.bottom], [11., 1., 51., 41.]);
        assert!(local_clip([30., 0., 40., 25.], 9., 9., 50, 2.).is_none());
    }
}
