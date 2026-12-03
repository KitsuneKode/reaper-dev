use std::path::Path;
use std::process::Stdio;

/// An RGBA8 image buffer used for vertical scrolling-screenshot stitching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub const MAX_SCROLL_FRAMES: usize = 32;
pub const MAX_FRAME_EDGE: u32 = 8192;
pub const MAX_STITCHED_PIXELS: u64 = 128 * 1024 * 1024;

/// Finds the vertical overlap (in pixels) between the bottom of `top` and the top of `bottom`
/// using center-band mean absolute pixel difference (ignoring 10% left/right scrollbar margins).
pub fn find_vertical_overlap(top: &RgbaImage, bottom: &RgbaImage) -> Option<u32> {
    if top.width != bottom.width {
        return None;
    }
    overlap_rows(
        &top.pixels,
        top.height,
        &bottom.pixels,
        bottom.height,
        top.width,
    )
}

fn overlap_rows(top: &[u8], top_h: u32, bottom: &[u8], bottom_h: u32, width: u32) -> Option<u32> {
    if width == 0 || top_h < 16 || bottom_h < 16 {
        return None;
    }
    let w = width as usize;
    let th = top_h as usize;
    let bh = bottom_h as usize;
    let min_overlap = 24usize.min(th / 2).min(bh / 2);
    let max_overlap = (th.min(bh) * 9 / 10).max(min_overlap);
    if min_overlap == 0 || max_overlap < min_overlap {
        return None;
    }
    // Skip outer 10% margins so moving scrollbars don't confuse overlap matching.
    let x0 = (w / 10).min(w.saturating_sub(1));
    let x1 = (w - x0).max(x0 + 1);
    let x_step = ((x1 - x0) / 64).max(1);

    let mut best_overlap: Option<(usize, f64)> = None;
    for overlap in min_overlap..=max_overlap {
        let band_rows = overlap.min(48);
        let row_step = (overlap / band_rows).max(1);
        let mut diff_sum: u64 = 0;
        let mut samples: u64 = 0;
        let top_start = th - overlap;
        let mut r = 0usize;
        while r < overlap {
            let tr = (top_start + r) * w * 4;
            let br = r * w * 4;
            let mut x = x0;
            while x < x1 {
                let ti = tr + x * 4;
                let bi = br + x * 4;
                if ti + 2 < top.len() && bi + 2 < bottom.len() {
                    diff_sum += u64::from(top[ti].abs_diff(bottom[bi]))
                        + u64::from(top[ti + 1].abs_diff(bottom[bi + 1]))
                        + u64::from(top[ti + 2].abs_diff(bottom[bi + 2]));
                    samples += 3;
                }
                x += x_step;
            }
            r += row_step;
        }
        if samples == 0 {
            continue;
        }
        let mad = diff_sum as f64 / samples as f64;
        if mad < 8.5 {
            match best_overlap {
                None => best_overlap = Some((overlap, mad)),
                Some((_, best_mad)) if mad <= best_mad => best_overlap = Some((overlap, mad)),
                _ => {}
            }
        }
    }
    best_overlap.map(|(ov, _)| ov as u32)
}

struct Stitcher {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    max_pixels: u64,
}

impl Stitcher {
    fn new(first: RgbaImage) -> Result<Self, String> {
        Self::with_limit(first, MAX_STITCHED_PIXELS)
    }

    fn with_limit(first: RgbaImage, max_pixels: u64) -> Result<Self, String> {
        if first.width == 0 || first.height == 0 {
            return Err("empty frame dimensions".into());
        }
        check_frame_buffer(&first)?;
        Ok(Self {
            width: first.width,
            height: first.height,
            pixels: first.pixels,
            max_pixels,
        })
    }

    fn push(&mut self, next: &RgbaImage) -> Result<(), String> {
        if next.width != self.width {
            return Err(format!(
                "scroll frame width mismatch: expected {}, got {}",
                self.width, next.width
            ));
        }
        check_frame_buffer(next)?;
        let row_bytes = self.width as usize * 4;
        let tail_rows = self.height.min(next.height);
        let tail_start = (self.height - tail_rows) as usize * row_bytes;
        if tail_rows == next.height
            && frames_nearly_identical(
                &self.pixels[tail_start..],
                &next.pixels,
                self.width,
                next.height,
            )
        {
            return Ok(());
        }
        let overlap = overlap_rows(
            &self.pixels[tail_start..],
            tail_rows,
            &next.pixels,
            next.height,
            self.width,
        )
        .unwrap_or(0);
        if overlap >= next.height {
            return Ok(());
        }
        let append_rows = next.height - overlap;
        let new_height = self.height.saturating_add(append_rows);
        if u64::from(new_height) * u64::from(self.width) > self.max_pixels {
            return Err("stitched screenshot is too large".into());
        }
        let start_byte = overlap as usize * row_bytes;
        let end_byte = start_byte + append_rows as usize * row_bytes;
        self.pixels
            .extend_from_slice(&next.pixels[start_byte..end_byte]);
        self.height = new_height;
        Ok(())
    }

    fn finish(self) -> RgbaImage {
        RgbaImage {
            width: self.width,
            height: self.height,
            pixels: self.pixels,
        }
    }
}

fn frames_nearly_identical(a: &[u8], b: &[u8], width: u32, height: u32) -> bool {
    if a.len() != b.len() || width == 0 || height == 0 {
        return false;
    }
    let w = width as usize;
    let h = height as usize;
    let x0 = (w / 10).min(w.saturating_sub(1));
    let x1 = (w - x0).max(x0 + 1);
    let x_step = ((x1 - x0) / 48).max(1);
    let y_step = (h / 48).max(1);
    let mut diff_sum: u64 = 0;
    let mut samples: u64 = 0;
    let mut y = 0usize;
    while y < h {
        let row = y * w * 4;
        let mut x = x0;
        while x < x1 {
            let i = row + x * 4;
            if i + 2 < a.len() {
                diff_sum += u64::from(a[i].abs_diff(b[i]))
                    + u64::from(a[i + 1].abs_diff(b[i + 1]))
                    + u64::from(a[i + 2].abs_diff(b[i + 2]));
                samples += 3;
            }
            x += x_step;
        }
        y += y_step;
    }
    samples > 0 && (diff_sum as f64 / samples as f64) < 3.0
}

fn check_frame_buffer(img: &RgbaImage) -> Result<(), String> {
    let expected = img.width as usize * img.height as usize * 4;
    if img.pixels.len() != expected {
        return Err("scroll frame buffer does not match its dimensions".into());
    }
    Ok(())
}

/// Stitches an ordered sequence of vertically scrolled RGBA screenshots into one seamless image.
pub fn stitch_vertical_frames(frames: &[RgbaImage]) -> Result<RgbaImage, String> {
    let Some(first) = frames.first() else {
        return Err("at least one frame is required to stitch".into());
    };
    let mut stitcher = Stitcher::new(first.clone())?;
    for next in &frames[1..] {
        stitcher.push(next)?;
    }
    Ok(stitcher.finish())
}

fn decode_png_rgba(path: &Path) -> Result<RgbaImage, String> {
    let probe = crate::capture::pdeathsig_command("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0:s=x",
            "-f",
            "image2",
            "-pattern_type",
            "none",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffprobe failed: {e}"))?;
    if !probe.status.success() {
        return Err(format!("could not inspect {}", path.display()));
    }
    let dims = String::from_utf8_lossy(&probe.stdout);
    let Some((ws, hs)) = dims.trim().split_once('x') else {
        return Err(format!("invalid image dimensions for {}", path.display()));
    };
    let width: u32 = ws.parse().map_err(|_| "invalid image width".to_string())?;
    let height: u32 = hs.parse().map_err(|_| "invalid image height".to_string())?;
    if width == 0 || height == 0 || width > MAX_FRAME_EDGE || height > MAX_FRAME_EDGE {
        return Err(format!(
            "scroll frames must be between 1 and {MAX_FRAME_EDGE} pixels on each side"
        ));
    }
    let raw = crate::capture::pdeathsig_command("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-f",
            "image2",
            "-pattern_type",
            "none",
            "-i",
        ])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffmpeg decode failed: {e}"))?;
    if !raw.status.success() {
        return Err(format!("failed to decode {}", path.display()));
    }
    let expected = width as usize * height as usize * 4;
    if raw.stdout.len() < expected {
        return Err("decoded image buffer truncated".into());
    }
    Ok(RgbaImage {
        width,
        height,
        pixels: raw.stdout[..expected].to_vec(),
    })
}

fn encode_png_rgba(img: &RgbaImage, out_path: &Path) -> Result<(), String> {
    use std::io::Write;
    let mut child = crate::capture::pdeathsig_command("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-video_size",
            &format!("{}x{}", img.width, img.height),
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
        ])
        .arg(out_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg PNG encode failed: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&img.pixels)
            .map_err(|e| format!("writing stitched PNG pixels failed: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting on PNG encoder failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "PNG encoder failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Decodes an ordered list of screenshot files, stitches vertical overlaps, and writes a PNG.
pub fn stitch_png_files(
    inputs: &[impl AsRef<Path>],
    out_path: &Path,
) -> Result<(u32, u32), String> {
    if inputs.is_empty() {
        return Err("no screenshot frames provided".into());
    }
    if inputs.len() > MAX_SCROLL_FRAMES {
        return Err(format!(
            "at most {MAX_SCROLL_FRAMES} scroll frames can be stitched"
        ));
    }
    let mut stitcher: Option<Stitcher> = None;
    for path in inputs {
        let frame = decode_png_rgba(path.as_ref())?;
        match stitcher.as_mut() {
            Some(s) => s.push(&frame)?,
            None => stitcher = Some(Stitcher::new(frame)?),
        }
    }
    let stitched = stitcher
        .ok_or_else(|| "no screenshot frames provided".to_string())?
        .finish();
    encode_png_rgba(&stitched, out_path)?;
    Ok((stitched.width, stitched.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_stripe_page(width: u32, total_height: u32) -> Vec<u8> {
        let mut pixels = vec![0u8; width as usize * total_height as usize * 4];
        for y in 0..total_height {
            let r = ((y * 7) % 251) as u8;
            let g = ((y * 13 + 37) % 241) as u8;
            let b = ((y * 29 + 91) % 239) as u8;
            for x in 0..width {
                let i = (y as usize * width as usize + x as usize) * 4;
                pixels[i] = r.wrapping_add((x % 17) as u8);
                pixels[i + 1] = g;
                pixels[i + 2] = b;
                pixels[i + 3] = 255;
            }
        }
        pixels
    }

    fn slice_page(page: &[u8], width: u32, y0: u32, h: u32) -> RgbaImage {
        let row = width as usize * 4;
        let start = y0 as usize * row;
        let end = (y0 + h) as usize * row;
        RgbaImage {
            width,
            height: h,
            pixels: page[start..end].to_vec(),
        }
    }

    #[test]
    fn vertical_scroll_stitcher_reconstructs_exact_page_with_overlap() {
        let width = 80;
        let page = synthetic_stripe_page(width, 200);
        let f1 = slice_page(&page, width, 0, 100);
        let f2 = slice_page(&page, width, 60, 100);
        let f3 = slice_page(&page, width, 100, 100);

        assert_eq!(find_vertical_overlap(&f1, &f2), Some(40));
        let stitched = stitch_vertical_frames(&[f1, f2, f3]).unwrap();
        assert_eq!(stitched.width, width);
        assert_eq!(stitched.height, 200);
        assert_eq!(stitched.pixels, page);
    }

    #[test]
    fn stitcher_rejects_mismatched_frames_and_oversized_results() {
        let width = 80;
        let page = synthetic_stripe_page(width, 120);
        let first = slice_page(&page, width, 0, 100);
        let narrow = RgbaImage {
            width: 40,
            height: 10,
            pixels: vec![0; 40 * 10 * 4],
        };
        assert!(stitch_vertical_frames(&[first.clone(), narrow]).is_err());
        let truncated = RgbaImage {
            width,
            height: 100,
            pixels: vec![0; 10],
        };
        assert!(stitch_vertical_frames(&[first.clone(), truncated]).is_err());
        assert!(stitch_vertical_frames(&[]).is_err());

        let mut capped = Stitcher::with_limit(first.clone(), u64::from(width) * 150).unwrap();
        let unrelated = RgbaImage {
            width,
            height: 100,
            pixels: vec![200; width as usize * 100 * 4],
        };
        assert_eq!(
            capped.push(&unrelated).err().as_deref(),
            Some("stitched screenshot is too large")
        );
        let none: [&str; 0] = [];
        assert!(stitch_png_files(&none, Path::new("/nonexistent/out.png")).is_err());
        let many = vec!["/nonexistent.png"; MAX_SCROLL_FRAMES + 1];
        assert!(stitch_png_files(&many, Path::new("/nonexistent/out.png"))
            .is_err_and(|e| e.contains("at most")));
    }
}
