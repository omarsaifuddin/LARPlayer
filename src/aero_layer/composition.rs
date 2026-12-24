//! Packed, premultiplied BGRA surfaces on the window's composition device.
use anyhow::{Result, ensure};
use windows::{
    Win32::{
        Foundation::POINT,
        Graphics::{
            Direct3D11::{D3D11_BOX, ID3D11DeviceContext1, ID3D11Texture2D},
            DirectComposition::{IDCompositionDevice, IDCompositionSurface},
            Dxgi::{
                Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM},
                IDXGISurface,
            },
        },
    },
    core::Interface,
};

pub fn surface(device: &IDCompositionDevice, w: u32, h: u32) -> Result<IDCompositionSurface> {
    // SAFETY: this creates an owned surface on the window's live device.
    Ok(unsafe {
        device.CreateSurface(
            w,
            h,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )?
    })
}

pub fn write(
    surface: &IDCompositionSurface,
    context: &ID3D11DeviceContext1,
    w: u32,
    h: u32,
    pixels: &[u8],
) -> Result<()> {
    let pitch = w
        .checked_mul(4)
        .filter(|&p| p > 0)
        .ok_or_else(|| anyhow::anyhow!("invalid width"))?;
    ensure!(
        h > 0 && (pitch as usize).checked_mul(h as usize) == Some(pixels.len()),
        "invalid pixel count"
    );
    // SAFETY: BeginDraw returns a writable region, potentially in an atlas.
    // UpdateSubresource copies the checked slice before returning.
    unsafe {
        let mut offset = POINT::default();
        let dxgi: IDXGISurface = surface.BeginDraw(None, &mut offset)?;
        let texture = dxgi.cast::<ID3D11Texture2D>();
        if let Ok(texture) = &texture {
            let (x, y) = (offset.x as u32, offset.y as u32);
            let region = D3D11_BOX {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
                front: 0,
                back: 1,
            };
            context.UpdateSubresource(texture, 0, Some(&region), pixels.as_ptr().cast(), pitch, 0);
        }
        surface.EndDraw()?;
        texture?;
    }
    Ok(())
}
