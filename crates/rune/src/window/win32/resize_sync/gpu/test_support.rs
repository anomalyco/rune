//! Test-only D3D11 readback and GPU-copy helpers on [`DragDevice`] for off-screen drag resize tests.

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use super::{DragDevice, SharedDragTarget, d3d_err};

impl DragDevice {
    /// Waits for `ready_value` on D3D11, copies the top-left `copy_size` sub-rectangle of `target`
    /// into a CPU-readable D3D11 staging texture, signals `release`, and returns `(pixels,
    /// release_value)` with tightly-packed 4-byte-per-pixel rows.
    /// Used by off-screen tests to prove bit-exact sub-rect D3D12 -> D3D11 transfer without an HWND.
    pub(in crate::window::win32::resize_sync) fn readback_via_d3d11(
        &mut self,
        target: &SharedDragTarget,
        copy_size: (u32, u32),
        ready_value: u64,
    ) -> Result<(Vec<u8>, u64), String> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        let (width, height) = copy_size;
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: target.dxgi_format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let src_box = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
        let release_value = self.next_release_value();
        // SAFETY: COM calls on our live D3D11 device and immediate context; `src_box` lies inside
        // `target.d3d11_texture` (`target.size >= copy_size`).
        unsafe {
            let mut staging = None;
            self.d3d11
                .device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(|e| d3d_err("staging texture", &e))?;
            let staging = staging.ok_or("staging texture")?;
            self.d3d11
                .context
                .Wait(&self.ready.d3d11, ready_value)
                .map_err(|e| d3d_err("D3D11 wait", &e))?;
            self.d3d11.context.CopySubresourceRegion(
                &staging,
                0,
                0,
                0,
                0,
                &target.d3d11_texture,
                0,
                Some(&src_box),
            );
            self.d3d11
                .context
                .Signal(&self.release.d3d11, release_value)
                .map_err(|e| d3d_err("D3D11 signal", &e))?;
            self.d3d11.context.Flush();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d11
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| d3d_err("D3D11 map", &e))?;
            let row_bytes = (width as usize) * 4;
            let pitch = mapped.RowPitch as usize;
            let mut out = vec![0u8; row_bytes * (height as usize)];
            for y in 0..height as usize {
                let src = std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * pitch),
                    row_bytes,
                );
                out[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
            }
            self.d3d11.context.Unmap(&staging, 0);
            Ok((out, release_value))
        }
    }

    /// Creates a plain default-usage BGRA8 D3D11 texture for off-screen GPU-copy tests.
    pub(in crate::window::win32::resize_sync) fn create_test_dst_texture(&self, size: (u32, u32)) -> Result<ID3D11Texture2D, String> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        // SAFETY: plain default-usage D3D11 texture on our live test D3D11 device.
        unsafe {
            let mut raw = None;
            self.d3d11
                .device
                .CreateTexture2D(&desc, None, Some(&mut raw))
                .map_err(|e| d3d_err("test dst texture", &e))?;
            raw.ok_or_else(|| "test dst texture".to_owned())
        }
    }

    /// GPU-only D3D11 copy without CPU map/readback, for measuring steady-state off-screen
    /// D3D12 -> D3D11 shared-texture transfer latency.
    pub(in crate::window::win32::resize_sync) fn gpu_copy_only_via_d3d11(
        &mut self,
        target: &SharedDragTarget,
        dst: &ID3D11Texture2D,
        copy_size: (u32, u32),
        ready_value: u64,
    ) -> Result<u64, String> {
        use windows::Win32::Graphics::Direct3D11::D3D11_BOX;
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: copy_size.0,
            bottom: copy_size.1,
            back: 1,
        };
        let release_value = self.next_release_value();
        // SAFETY: live D3D11 context and textures; `src_box` lies within both.
        unsafe {
            self.d3d11
                .context
                .Wait(&self.ready.d3d11, ready_value)
                .map_err(|e| d3d_err("D3D11 wait", &e))?;
            self.d3d11.context.CopySubresourceRegion(
                dst,
                0,
                0,
                0,
                0,
                &target.d3d11_texture,
                0,
                Some(&src_box),
            );
            self.d3d11
                .context
                .Signal(&self.release.d3d11, release_value)
                .map_err(|e| d3d_err("D3D11 signal", &e))?;
            self.d3d11.context.Flush();
        }
        Ok(release_value)
    }
}
