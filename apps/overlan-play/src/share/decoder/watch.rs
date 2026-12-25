//! Whether OpenGL sees the pictures Direct3D made (see `interop`). Drivers
//! have been found that go on showing old ones, so now and then a strip of a
//! picture is read on both sides. Direct3D's is read before the picture is in
//! the texture both share, which it had better not touch: NVIDIA's driver
//! crashes at that when it is one of those.

#![allow(unsafe_code)]

use anyhow::{Context as _, Result, bail};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

/// Pixels of a picture's middle row that are compared.
pub(super) const STRIP: u32 = 64;
/// The strips may differ this much, summed over their colours: they are the
/// same pixels, and should not differ at all.
const SAME: u32 = STRIP * 3 * 4;
/// Old pictures seen before a driver is not trusted any more.
pub(super) const ENOUGH: u32 = 2;

/// Which pictures are looked at: often in the first seconds, then now and
/// then, because a look makes the card finish its work.
#[derive(Debug, Default)]
pub(super) struct Watch(u32);

impl Watch {
    const OFTEN: u32 = 600;

    /// Whether to look at the next picture.
    pub(super) fn due(&mut self) -> bool {
        self.0 = self.0.wrapping_add(1);
        // Not a multiple of the few textures that take turns.
        self.0.is_multiple_of(if self.0 < Self::OFTEN { 13 } else { 307 })
    }
}

/// Whether two strips show the same.
pub(super) fn same(direct: &[u8], gl: &[u8]) -> bool {
    let apart: u32 = (direct.as_chunks::<4>().0.iter().zip(gl.as_chunks::<4>().0))
        .flat_map(|(a, b)| (0..3).map(|i| u32::from(a[i].abs_diff(b[i]))))
        .sum();
    apart <= SAME
}

/// The strip of `picture` (BGRA, of `size`) that is compared.
pub(super) fn strip(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    picture: &ID3D11Texture2D,
    size: (u32, u32),
) -> Result<Vec<u8>> {
    let (width, height) = size;
    if width < STRIP {
        bail!("a picture too small to compare");
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: STRIP,
        Height: 1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
        MiscFlags: 0,
    };
    let left = (width - STRIP) / 2;
    let area = D3D11_BOX {
        left,
        top: height / 2,
        front: 0,
        right: left + STRIP,
        bottom: height / 2 + 1,
        back: 1,
    };
    // SAFETY: plain COM calls; the mapped memory holds one row of the strip
    // while it is mapped.
    unsafe {
        let mut staging = None;
        device.CreateTexture2D(&raw const desc, None, Some(&raw mut staging))?;
        let staging = staging.context("no staging texture")?;
        context.CopySubresourceRegion(&staging, 0, 0, 0, 0, picture, 0, Some(&raw const area));
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))?;
        let bytes = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), STRIP as usize * 4).to_vec();
        context.Unmap(&staging, 0);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_picture_is_told_from_a_rounding() {
        let grey = |luma: u8| vec![luma; STRIP as usize * 4];
        assert!(same(&grey(90), &grey(90)));
        assert!(same(&grey(90), &grey(92)));
        assert!(!same(&grey(90), &grey(140)));
    }

    #[test]
    fn it_looks_often_first_and_seldom_later() {
        let mut watch = Watch::default();
        let mut looks = |pictures: u32| (0..pictures).filter(|_| watch.due()).count();
        assert_eq!(looks(600), 46);
        assert_eq!(looks(6000), 20);
    }
}
