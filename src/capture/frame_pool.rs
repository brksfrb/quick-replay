//! Textures for pictures on their way to the encoder, reused once nothing else holds them.
//!
//! The encoder reads its input asynchronously, and a stalled session is re-encoded from the
//! pictures it never acknowledged, so every submitted picture must stay unchanged for as long as
//! anything refers to it. The converter draws straight into a texture from here and the encoder
//! takes that same texture: no copy in between. A texture is free again when the pool's own
//! reference is the only one left.

use super::gpu::Gpu;
use std::sync::{Mutex, MutexGuard};
use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

/// Normally 2-4 pictures are out at once. More than this (an encoder that stopped acknowledging)
/// are created and freed individually.
const POOL_LIMIT: usize = 16;

/// The windows crate does not mark COM pointers `Send`. D3D11 textures are free-threaded.
struct Pooled(ID3D11Texture2D);
unsafe impl Send for Pooled {}

struct Pool {
    device: usize,
    width: u32,
    height: u32,
    format: i32,
    textures: Vec<Pooled>,
}

static POOL: Mutex<Pool> = Mutex::new(Pool { device: 0, width: 0, height: 0, format: 0, textures: Vec::new() });

fn pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// How many COM references exist to `texture`. The encoder's sample, a held input, the capture
/// loop and the pool each own one, so 1 means only the pool is left and the pixels may be
/// overwritten. (Views keep their texture alive without counting here.)
fn com_references(texture: &ID3D11Texture2D) -> u32 {
    let raw = texture.as_raw();
    unsafe {
        let vtable = *(raw as *const *const windows_core::IUnknown_Vtbl);
        ((*vtable).AddRef)(raw);
        ((*vtable).Release)(raw)
    }
}

fn create(gpu: &Gpu, width: u32, height: u32, format: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        // The converter draws into it.
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    texture.ok_or_else(windows::core::Error::empty)
}

pub(crate) struct Target {
    pub texture: ID3D11Texture2D,
    /// False when the pool was full: the texture is the caller's alone and is freed with it.
    pub pooled: bool,
}

/// A texture nobody is reading. It stays the caller's until every reference to it is dropped.
pub(crate) fn acquire(gpu: &Gpu, width: u32, height: u32, format: DXGI_FORMAT) -> Result<Target> {
    let mut pool = pool();
    let device = gpu.device.as_raw() as usize;
    if (pool.device, pool.width, pool.height, pool.format) != (device, width, height, format.0) {
        pool.textures.clear();
        (pool.device, pool.width, pool.height, pool.format) = (device, width, height, format.0);
    }
    if let Some(free) = pool.textures.iter().find(|held| com_references(&held.0) == 1) {
        return Ok(Target { texture: free.0.clone(), pooled: true });
    }
    let texture = create(gpu, width, height, format)?;
    let pooled = pool.textures.len() < POOL_LIMIT;
    if pooled {
        pool.textures.push(Pooled(texture.clone()));
    }
    Ok(Target { texture, pooled })
}

fn owns(texture: &ID3D11Texture2D) -> bool {
    pool().textures.iter().any(|held| held.0.as_raw() == texture.as_raw())
}

/// `source` in a form that stays unchanged for as long as the caller (or anyone the caller hands
/// it to) holds a reference: `source` itself when it came from [`acquire`], otherwise a copy.
pub(crate) fn stable(gpu: &Gpu, source: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
    if owns(source) {
        return Ok(source.clone());
    }
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { source.GetDesc(&mut desc) };
    let target = acquire(gpu, desc.Width, desc.Height, desc.Format)?.texture;
    unsafe { gpu.context.CopyResource(&target, source) };
    Ok(target)
}

/// Lets go of the pooled textures. Call before the D3D device they belong to is released.
pub(crate) fn clear() {
    pool().textures.clear();
}

#[cfg(test)]
pub(crate) fn pooled_count() -> usize {
    pool().textures.len()
}
