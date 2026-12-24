//! candycane: GPU timestamps round each frame GPUI draws, averaged and printed every 120
//! frames (`GPUI_FRAME_TIMING=1`). Read a few frames late, so nothing waits on them.

use std::collections::VecDeque;
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::Interface as _;

pub(crate) struct FrameTiming {
    ring: Vec<(ID3D11Query, ID3D11Query, ID3D11Query)>,
    next: usize,
    pending: VecDeque<usize>,
    total_ms: f64,
    count: usize,
}

impl FrameTiming {
    pub(crate) fn new(device: &ID3D11Device) -> Option<Self> {
        let query = |kind| {
            let mut q = None;
            unsafe { device.CreateQuery(&D3D11_QUERY_DESC { Query: kind, MiscFlags: 0 }, Some(&mut q)).ok()? };
            q
        };
        let ring = (0..8)
            .map(|_| Some((query(D3D11_QUERY_TIMESTAMP_DISJOINT)?, query(D3D11_QUERY_TIMESTAMP)?, query(D3D11_QUERY_TIMESTAMP)?)))
            .collect::<Option<Vec<_>>>()?;
        Some(Self { ring, next: 0, pending: VecDeque::new(), total_ms: 0., count: 0 })
    }

    pub(crate) fn begin(&mut self, c: &ID3D11DeviceContext) -> usize {
        let i = self.next;
        self.next = (self.next + 1) % self.ring.len();
        let (d, start, _) = &self.ring[i];
        unsafe {
            c.Begin(d);
            c.End(start);
        }
        i
    }

    pub(crate) fn end(&mut self, c: &ID3D11DeviceContext, i: usize) {
        let (d, _, stop) = &self.ring[i];
        unsafe {
            c.End(stop);
            c.End(d);
        }
        self.pending.push_back(i);
        while self.pending.len() > 2 {
            let i = *self.pending.front().unwrap();
            let (d, start, stop) = &self.ring[i];
            let mut disjoint = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
            let (mut t0, mut t1) = (0u64, 0u64);
            // The raw call: windows-rs folds S_FALSE (not ready yet) into Ok.
            let get = |q: &ID3D11Query, out: *mut std::ffi::c_void, size: usize| unsafe {
                (c.vtable().GetData)(c.as_raw(), q.as_raw(), out, size as u32, D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)
                    == windows::Win32::Foundation::S_OK
            };
            if !get(d, &mut disjoint as *mut _ as *mut _, size_of_val(&disjoint))
                || !get(start, &mut t0 as *mut _ as *mut _, 8)
                || !get(stop, &mut t1 as *mut _ as *mut _, 8)
            {
                break;
            }
            self.pending.pop_front();
            if !disjoint.Disjoint.as_bool() && disjoint.Frequency > 0 {
                self.total_ms += t1.saturating_sub(t0) as f64 * 1000. / disjoint.Frequency as f64;
                self.count += 1;
            }
            if self.count == 120 {
                eprintln!("gpui frame GPU: {:.3} ms", self.total_ms / 120.);
                (self.total_ms, self.count) = (0., 0);
            }
        }
    }
}
