//! Procedural album covers ported from `tools/preview/render_previews.py`
//! with `reborn_ui::art::round_corners` and `reborn_ui::art::accent_from_rgba`.

use crate::png;
use reborn_ui::art;
use std::{collections::HashMap, path::PathBuf, sync::Arc};

const PALETTE: [([u8; 3], [u8; 3], [u8; 3]); 8] = [
    ([20, 24, 60], [214, 96, 58], [255, 196, 96]),
    ([10, 50, 60], [30, 120, 130], [160, 230, 220]),
    ([60, 20, 50], [160, 60, 110], [255, 150, 170]),
    ([30, 30, 34], [90, 100, 110], [230, 235, 240]),
    ([14, 52, 30], [88, 160, 70], [230, 250, 150]),
    ([70, 40, 14], [210, 150, 60], [255, 230, 150]),
    ([30, 16, 70], [110, 80, 200], [200, 190, 255]),
    ([10, 30, 70], [40, 100, 190], [150, 210, 255]),
];

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        let span = (hi - lo + 1).max(1) as u64;
        lo + (self.next_u64() % span) as i32
    }
}

#[derive(Default)]
pub struct CoverCache {
    images: HashMap<(u64, usize, bool), Arc<Vec<u8>>>,
    accents: HashMap<u64, u32>,
    real_paths: HashMap<u64, PathBuf>,
}

impl CoverCache {
    pub fn register_real(&mut self, key: u64, path: PathBuf) {
        if path.is_file() {
            self.real_paths.insert(key, path);
        }
    }

    pub fn get(&mut self, key: u64, size: usize, rounded: bool) -> Arc<Vec<u8>> {
        let size = size.clamp(16, 256);
        let entry_key = (key, size, rounded);
        if let Some(cached) = self.images.get(&entry_key) {
            return cached.clone();
        }
        if self.images.len() > 512 {
            self.images.clear();
        }
        let rgba = if let Some(path) = self.real_paths.get(&key).cloned() {
            match png::decode_image(&path, 256, 256) {
                Ok((src_w, src_h, src_rgba)) => {
                    let mut out = resize_rgba(&src_rgba, src_w, src_h, size, size);
                    if rounded {
                        art::round_corners(&mut out, size);
                    }
                    Arc::new(out)
                }
                Err(_) => Arc::new(generate_cover(key >> 8, size, rounded)),
            }
        } else {
            Arc::new(generate_cover(key >> 8, size, rounded))
        };
        self.images.insert(entry_key, rgba.clone());
        rgba
    }

    pub fn accent(&mut self, key: u64) -> u32 {
        if let Some(&accent) = self.accents.get(&key) {
            return accent;
        }
        let rgba = self.get(key, reborn_graphics::ART_SIZE, false);
        let accent = art::accent_from_rgba(&rgba);
        self.accents.insert(key, accent);
        accent
    }
}

fn resize_rgba(src: &[u8], src_w: u32, src_h: u32, dst_w: usize, dst_h: usize) -> Vec<u8> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return vec![0u8; dst_w * dst_h * 4];
    }
    if src_w as usize == dst_w && src_h as usize == dst_h && src.len() >= dst_w * dst_h * 4 {
        return src[..dst_w * dst_h * 4].to_vec();
    }
    let mut out = vec![0u8; dst_w * dst_h * 4];
    let sw = src_w as usize;
    let sh = src_h as usize;
    for dy in 0..dst_h {
        let sy = (dy * sh / dst_h).min(sh - 1);
        for dx in 0..dst_w {
            let sx = (dx * sw / dst_w).min(sw - 1);
            let si = (sy * sw + sx) * 4;
            let di = (dy * dst_w + dx) * 4;
            if si + 4 <= src.len() {
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
    }
    out
}

fn generate_cover(seed: u64, size: usize, rounded: bool) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let (a, b, c) = PALETTE[(seed as usize) % PALETTE.len()];
    let mut rgba = vec![0u8; size * size * 4];

    // Base vertical linear gradient.
    let denom = (size.saturating_sub(1)).max(1) as f32;
    for y in 0..size {
        let t = y as f32 / denom;
        let r = (f32::from(a[0]) * (1. - t) + f32::from(b[0]) * t).round() as u8;
        let g = (f32::from(a[1]) * (1. - t) + f32::from(b[1]) * t).round() as u8;
        let bl = (f32::from(a[2]) * (1. - t) + f32::from(b[2]) * t).round() as u8;
        for x in 0..size {
            let idx = (y * size + x) * 4;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = bl;
            rgba[idx + 3] = 255;
        }
    }

    // Five soft translucent circles layered over the gradient.
    for _ in 0..5 {
        let cx = rng.range(0, size as i32) as f32;
        let cy = rng.range(0, size as i32) as f32;
        let rad = rng.range((size / 6) as i32, (size / 2) as i32).max(4) as f32;
        let alpha = rng.range(50, 100) as f32 / 255.0;
        let edge = (rad * 0.12).max(1.5);

        let x0 = (cx - rad - edge).floor().max(0.0) as usize;
        let x1 = (cx + rad + edge).ceil().min((size - 1) as f32) as usize;
        let y0 = (cy - rad - edge).floor().max(0.0) as usize;
        let y1 = (cy + rad + edge).ceil().min((size - 1) as f32) as usize;

        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                let cov = ((rad + edge - d) / edge).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let a_eff = alpha * cov;
                let idx = (y * size + x) * 4;
                for ch in 0..3 {
                    let dst = f32::from(rgba[idx + ch]);
                    let src = f32::from(c[ch]);
                    rgba[idx + ch] = (dst * (1.0 - a_eff) + src * a_eff).round() as u8;
                }
            }
        }
    }

    // Subtle 3x3 box smooth to match GaussianBlur(size / 80).
    let src = rgba.clone();
    for y in 1..size.saturating_sub(1) {
        for x in 1..size.saturating_sub(1) {
            let idx = (y * size + x) * 4;
            for ch in 0..3 {
                let mut sum = 0u32;
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        let ny = (y as isize + dy) as usize;
                        let nx = (x as isize + dx) as usize;
                        sum += u32::from(src[(ny * size + nx) * 4 + ch]);
                    }
                }
                rgba[idx + ch] = ((sum + 4) / 9) as u8;
            }
        }
    }

    if rounded {
        art::round_corners(&mut rgba, size);
    }
    rgba
}
