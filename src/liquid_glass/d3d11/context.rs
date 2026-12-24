use windows::Win32::Graphics::Direct3D11::{ID3D11DeviceContext1, ID3DDeviceContextState};

/// Temporarily binds a renderer's D3D11 state and restores the caller's state on every exit.
pub(crate) struct ContextGuard<'a> {
    context: &'a ID3D11DeviceContext1,
    previous: Option<ID3DDeviceContextState>,
}

impl<'a> ContextGuard<'a> {
    pub(crate) fn enter(context: &'a ID3D11DeviceContext1, state: &ID3DDeviceContextState) -> Self {
        let mut previous = None;
        // SAFETY: the returned state is retained and restored when this guard is dropped.
        unsafe { context.SwapDeviceContextState(state, Some(&mut previous)) };
        Self { context, previous }
    }
}

impl Drop for ContextGuard<'_> {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            // SAFETY: `previous` is the state displaced by this guard's enter call.
            unsafe { self.context.SwapDeviceContextState(&previous, None) };
        }
    }
}
