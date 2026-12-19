//! Blends a backdrop's fades into the picture once, when it is downloaded.
//!
//! Drawn live, the fades were two translucent gradients over the whole
//! backdrop, which cost the Raspberry Pi's GPU most of each frame while
//! scrolling the home page. Baked in, the GPU draws one opaque picture.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{Context as _, Result};
use image::codecs::jpeg::JpegEncoder;
use image::{ImageReader, RgbImage};

use crate::theme::BG;

/// Width over height of the box the backdrop is shown in.
pub const ASPECT: f32 = 1.8;

/// Writes `source`, cropped to [`ASPECT`] like `object-fit: cover`, with the
/// fades blended in, to `dest` as a JPEG.
pub fn bake(source: &Path, dest: &Path) -> Result<()> {
    let picture = ImageReader::open(source)?
        .with_guessed_format()?
        .decode()
        .with_context(|| format!("decoding {}", source.display()))?
        .to_rgb8();
    let (w, h) = picture.dimensions();
    let (cw, ch) = if w as f32 / h as f32 > ASPECT {
        ((h as f32 * ASPECT).round() as u32, h)
    } else {
        (w, (w as f32 / ASPECT).round() as u32)
    };
    let (x0, y0) = ((w - cw) / 2, (h - ch) / 2);
    let bg = [(BG >> 16) as u8, (BG >> 8) as u8, BG as u8].map(f32::from);

    let mut out = RgbImage::new(cw, ch);
    for y in 0..ch {
        let bottom = fade(y, ch, 0.4, 0.97);
        for x in 0..cw {
            let pixel = picture.get_pixel(x0 + x, y0 + y).0;
            let left = 1. - fade(x, cw, 0., 0.55);
            let blended: [u8; 3] = std::array::from_fn(|i| {
                let p = f32::from(pixel[i]);
                // The left edge is the background, going to a quarter black over
                // the rest, which dims the picture for the text on top.
                let alpha = 0.25 + 0.75 * left;
                let v = bg[i] * left * alpha + p * (1. - alpha);
                // The bottom edge fades into the background too.
                (bg[i] * bottom + v * (1. - bottom)).round() as u8
            });
            out.put_pixel(x, y, image::Rgb(blended));
        }
    }

    // Written aside and renamed, so a half-written file is never shown.
    let partial = dest.with_extension("partial");
    let file = BufWriter::new(File::create(&partial)?);
    JpegEncoder::new_with_quality(file, 90).encode_image(&out)?;
    std::fs::rename(&partial, dest)?;
    Ok(())
}

/// 0 before `from`, 1 after `to` (fractions of `len`), linear in between.
fn fade(at: u32, len: u32, from: f32, to: f32) -> f32 {
    let t = (at as f32 + 0.5) / len as f32;
    ((t - from) / (to - from)).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bakes_a_cropped_faded_jpeg() {
        let dir = std::env::temp_dir().join(format!("jellyview-backdrop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (source, dest) = (dir.join("in.jpg"), dir.join("out.jpg"));
        RgbImage::from_pixel(320, 160, image::Rgb([255, 255, 255]))
            .save(&source)
            .unwrap();

        bake(&source, &dest).unwrap();
        let out = image::open(&dest).unwrap().to_rgb8();
        assert_eq!(out.dimensions(), (288, 160)); // 320x160 cropped to 1.8:1
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 6);
        let bg = [(BG >> 16) as u8, (BG >> 8) as u8, BG as u8];
        assert!(
            near(out.get_pixel(0, 0).0, bg),
            "left edge is the background"
        );
        assert!(
            near(out.get_pixel(280, 159).0, bg),
            "bottom edge is the background"
        );
        // Top right: the picture, a quarter darker.
        assert!(near(out.get_pixel(280, 0).0, [191, 191, 191]));
        std::fs::remove_dir_all(&dir).ok();
    }
}
