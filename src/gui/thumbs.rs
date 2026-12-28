//! Thumbnails (from Windows' own thumbnail cache) and durations, loaded on a background thread.

use crate::win::{hstring, ComGuard};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY,
};

const THUMB_W: i32 = 384;
const THUMB_H: i32 = 216;
/// Thumbnails kept as GPU textures (about a third of a megabyte each). The ones on screen or
/// asked for ahead of the scroll always stay; beyond this, the ones not used for the longest
/// time are freed and loaded again (from Windows' cache) when the list gets near them.
const KEEP_TEXTURES: usize = 320;

struct Loaded {
    path: PathBuf,
    image: Option<ColorImage>,
    duration: Option<f64>,
}

struct Request {
    path: PathBuf,
    /// False when the duration is already known and only the picture was dropped.
    probe: bool,
}

struct Thumb {
    texture: Option<TextureHandle>,
    /// The frame it was last asked for.
    used: u64,
}

pub struct Thumbnails {
    requests: Sender<Request>,
    results: Receiver<Loaded>,
    textures: HashMap<PathBuf, Thumb>,
    frame: u64,
    durations: HashMap<PathBuf, f64>,
    pending: HashSet<PathBuf>,
}

fn bitmap_to_image(bitmap: HBITMAP) -> Option<ColorImage> {
    unsafe {
        let mut info = BITMAP::default();
        if GetObjectW(bitmap.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (info.bmWidth, info.bmHeight.abs());
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let rows = GetDIBits(dc, bitmap, 0, h as u32, Some(pixels.as_mut_ptr().cast()), &mut header, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        if rows == 0 {
            return None;
        }
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        // Windows may hand back a much bigger picture than asked for (up to the video's own
        // size). A card never shows more than this, so don't keep more in memory.
        let (w, h) = (w as usize, h as usize);
        let (tw, th) = fit_within(w, h, THUMB_W as usize, THUMB_H as usize);
        let pixels = if (tw, th) == (w, h) { pixels } else { shrink_rgba(&pixels, w, h, tw, th) };
        Some(ColorImage::from_rgba_unmultiplied([tw, th], &pixels))
    }
}

/// The size of a `w`x`h` picture scaled down (never up) to fit `max_w`x`max_h`, keeping its shape.
fn fit_within(w: usize, h: usize, max_w: usize, max_h: usize) -> (usize, usize) {
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    (((w as f64 * scale).round() as usize).max(1), ((h as f64 * scale).round() as usize).max(1))
}

/// Shrinks RGBA pixels by averaging the source pixels under each target pixel.
fn shrink_rgba(src: &[u8], w: usize, h: usize, tw: usize, th: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(tw * th * 4);
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1).min(h));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1).min(w));
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                let row = &src[(y * w + x0) * 4..(y * w + x1) * 4];
                for px in row.as_chunks::<4>().0 {
                    for (total, &value) in sum.iter_mut().zip(px) {
                        *total += u32::from(value);
                    }
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u32;
            out.extend(sum.map(|total| (total / count) as u8));
        }
    }
    out
}

fn shell_thumbnail(path: &Path) -> Option<ColorImage> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&hstring(path.as_os_str()), None).ok()?;
        let bitmap =
            factory.GetImage(SIZE { cx: THUMB_W, cy: THUMB_H }, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let image = bitmap_to_image(bitmap);
        let _ = DeleteObject(bitmap.into());
        image
    }
}

impl Thumbnails {
    pub fn new(ctx: egui::Context) -> Thumbnails {
        let (requests, jobs) = channel::<Request>();
        let (done, results) = channel();
        let spawned = std::thread::Builder::new().name("thumbnails".into()).spawn(move || {
            let _com = ComGuard::sta();
            for Request { path, probe } in jobs {
                let image = shell_thumbnail(&path);
                let duration = if probe { qr_mp4::probe(&path).ok().map(|f| f.duration_secs) } else { None };
                if done.send(Loaded { path, image, duration }).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        if let Err(err) = spawned {
            log::error!("thumbnail thread failed to start: {err}");
        }
        Thumbnails {
            requests,
            results,
            textures: HashMap::new(),
            frame: 0,
            durations: HashMap::new(),
            pending: HashSet::new(),
        }
    }

    /// Moves finished loads into textures and frees the ones long out of view. Call once per frame.
    pub fn update(&mut self, ctx: &egui::Context) {
        self.frame = ctx.cumulative_frame_nr();
        while let Ok(loaded) = self.results.try_recv() {
            self.pending.remove(&loaded.path);
            let name = loaded.path.to_string_lossy().to_string();
            let texture = loaded.image.map(|image| ctx.load_texture(name, image, TextureOptions::LINEAR));
            if let Some(duration) = loaded.duration {
                self.durations.insert(loaded.path.clone(), duration);
            }
            self.textures.insert(loaded.path, Thumb { texture, used: self.frame });
        }
        self.evict();
    }

    /// Frees the thumbnails that weren't used for the longest time, down to `KEEP_TEXTURES`.
    /// Anything drawn or prefetched in the last frame stays, however many that is.
    fn evict(&mut self) {
        if self.textures.len() <= KEEP_TEXTURES {
            return;
        }
        let mut idle: Vec<(u64, PathBuf)> = self
            .textures
            .iter()
            .filter(|(_, thumb)| thumb.used + 1 < self.frame)
            .map(|(path, thumb)| (thumb.used, path.clone()))
            .collect();
        idle.sort();
        let excess = self.textures.len() - KEEP_TEXTURES;
        for (_, path) in idle.into_iter().take(excess) {
            self.textures.remove(&path);
        }
    }

    pub fn get(&mut self, path: &Path) -> Option<&TextureHandle> {
        self.prefetch(path);
        self.textures.get(path).and_then(|thumb| thumb.texture.as_ref())
    }

    /// Loads the thumbnail if it isn't there and keeps it from being freed for now, without
    /// drawing it: for cards just outside the view, so they don't show up empty when scrolled to.
    pub fn prefetch(&mut self, path: &Path) {
        match self.textures.get_mut(path) {
            Some(thumb) => thumb.used = self.frame,
            None => {
                if self.pending.insert(path.to_path_buf()) {
                    let probe = !self.durations.contains_key(path);
                    let _ = self.requests.send(Request { path: path.to_path_buf(), probe });
                }
            }
        }
    }

    pub fn duration(&self, path: &Path) -> Option<f64> {
        self.durations.get(path).copied()
    }

    /// Forget a file (deleted, renamed or rewritten) so it's loaded fresh.
    pub fn forget(&mut self, path: &Path) {
        self.textures.remove(path);
        self.durations.remove(path);
    }

    /// Drop everything not in `keep` (frees GPU memory for removed files).
    pub fn retain(&mut self, keep: &HashSet<PathBuf>) {
        self.textures.retain(|p, _| keep.contains(p));
        self.durations.retain(|p, _| keep.contains(p));
    }
}

#[cfg(test)]
mod tests {
    use super::{fit_within, shrink_rgba};

    #[test]
    fn big_thumbnails_are_fitted_and_small_ones_left_alone() {
        assert_eq!(fit_within(1920, 1080, 384, 216), (384, 216));
        assert_eq!(fit_within(2560, 1080, 384, 216), (384, 162));
        assert_eq!(fit_within(1080, 1920, 384, 216), (122, 216));
        assert_eq!(fit_within(320, 180, 384, 216), (320, 180));
    }

    #[test]
    fn shrinking_averages_the_pixels_under_each_target_pixel() {
        // 4x2 picture: left half white, right half black, shrunk to 2x1.
        let mut src = Vec::new();
        for _ in 0..2 {
            src.extend([255u8, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
        }
        assert_eq!(shrink_rgba(&src, 4, 2, 2, 1), vec![255, 255, 255, 255, 0, 0, 0, 255]);
        // Down to a single pixel: the average of everything.
        assert_eq!(shrink_rgba(&src, 4, 2, 1, 1), vec![127, 127, 127, 255]);
    }
}
