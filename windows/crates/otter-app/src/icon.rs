//! The tray icon.
//!
//! The icon is drawn here rather than shipped as a file so that the applet
//! stays two self contained executables with nothing to install. A small
//! power symbol is rendered into an `.ico` file in the user's own folder and
//! loaded from there.

use std::fs;
use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::UI::WindowsAndMessaging::{
    LoadImageW, HICON, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE,
};

/// The accent colour: a mid blue that reads on both light and dark taskbars.
const RED: u8 = 0x2E;
const GREEN: u8 = 0x9B;
const BLUE: u8 = 0xE8;

/// Where the generated icon lives.
fn icon_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(otter_core::APP_DIR).join("otter.ico")
}

/// Draw the icon and load it.
///
/// Returns `None` when the icon could not be produced, in which case the
/// caller should fall back to the default application icon.
pub fn load() -> Option<HICON> {
    let path = icon_path();
    if !path.is_file() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::write(&path, build_ico(32)).is_err() {
            return None;
        }
    }

    let name = super::client::wide(&path.to_string_lossy());
    let handle = unsafe {
        LoadImageW(
            None,
            PCWSTR::from_raw(name.as_ptr()),
            IMAGE_ICON,
            0,
            0,
            LR_LOADFROMFILE | LR_DEFAULTSIZE,
        )
    };
    let handle = match handle {
        Ok(handle) => handle,
        Err(_) => return None,
    };
    if handle.is_invalid() {
        return None;
    }
    Some(HICON(handle.0))
}

/// The icon as raw file bytes: an `.ico` holding one 32 bit image.
fn build_ico(size: u32) -> Vec<u8> {
    let pixels = draw(size);

    // The image data in an `.ico` is a DIB: the colour bitmap followed by the
    // transparency mask. Both are stored bottom up.
    let colour = colour_bytes(&pixels, size);
    let mask = mask_bytes(&pixels, size);
    let image_len = 40 + colour.len() + mask.len();

    let mut out = Vec::with_capacity(22 + image_len);
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // an icon, not a cursor
    out.extend_from_slice(&1u16.to_le_bytes()); // one image
    out.push(size as u8);
    out.push(size as u8);
    out.push(0); // colours in the palette
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&(image_len as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes()); // where the image starts

    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // colour plus mask
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(colour.len() as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    out.extend_from_slice(&colour);
    out.extend_from_slice(&mask);
    out
}

/// The colour bitmap, bottom up.
fn colour_bytes(pixels: &[u8], size: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in (0..size).rev() {
        for x in 0..size {
            let index = ((y * size + x) * 4) as usize;
            // Windows wants BGRA.
            out.push(pixels[index + 2]);
            out.push(pixels[index + 1]);
            out.push(pixels[index]);
            out.push(pixels[index + 3]);
        }
    }
    out
}

/// The transparency mask, bottom up, one bit per pixel.
fn mask_bytes(pixels: &[u8], size: u32) -> Vec<u8> {
    let row_bytes = ((size + 31) / 32) * 4;
    let mut out = vec![0u8; (row_bytes * size) as usize];
    for y in (0..size).rev() {
        for x in 0..size {
            let index = ((y * size + x) * 4) as usize;
            if pixels[index + 3] < 128 {
                let row = (size - 1 - y) as usize;
                let byte = row * row_bytes as usize + (x / 8) as usize;
                out[byte] |= 0x80 >> (x % 8);
            }
        }
    }
    out
}

/// Draw the power symbol into an RGBA buffer.
fn draw(size: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];

    let centre = size as f32 / 2.0;
    let outer = size as f32 * 0.38;
    let inner = outer - size as f32 * 0.11;
    let bar_half = size as f32 * 0.055;
    // The gap in the ring sits at the top.
    let gap_half = 0.42f32; // radians either side of straight up
    let feather = 0.14f32;

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = px - centre;
            let dy = py - centre;
            let distance = (dx * dx + dy * dy).sqrt();

            // The ring.
            let mut coverage = clamp(outer - distance) * clamp(distance - inner);

            // The gap at the top of the ring.
            let angle = dy.atan2(dx);
            let from_top = (angle + std::f32::consts::FRAC_PI_2).abs();
            if from_top < gap_half + feather {
                coverage *= clamp((from_top - gap_half) / feather);
            }

            // The vertical stroke, from above the ring down to the centre.
            let bar = clamp(bar_half - dx.abs())
                * clamp(centre - dy)
                * clamp(py - (centre - outer * 1.12));
            coverage = coverage.max(bar);

            if coverage <= 0.0 {
                continue;
            }
            let alpha = (coverage * 255.0).round().clamp(0.0, 255.0) as u8;
            let index = ((y * size + x) * 4) as usize;
            pixels[index] = RED;
            pixels[index + 1] = GREEN;
            pixels[index + 2] = BLUE;
            pixels[index + 3] = alpha;
        }
    }

    pixels
}

/// Clamp a value to the range zero to one.
fn clamp(value: f32) -> f32 {
    value.clamp(0.0, 1.0)
}

