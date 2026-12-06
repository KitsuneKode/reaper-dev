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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChromeMask {
    top: usize,
    bottom: usize,
    left: usize,
    right: usize,
}

impl ChromeMask {
    fn full(w: usize, h: usize) -> Self {
        Self {
            top: 0,
            bottom: 0,
            left: 0,
            right: w,
        }
        .clamped(w, h)
    }

    fn clamped(self, w: usize, h: usize) -> Self {
        let max_side = (w * 3) / 8;
        let left = self.left.min(max_side);
        let right = self.right.clamp(left + (w / 4).max(1), w);
        let max_top = (h * 3) / 8;
        let top = self.top.min(max_top);
        let max_bot = h.saturating_sub(top).saturating_sub((h / 4).max(16));
        let bottom = self.bottom.min(max_bot);
        Self {
            top,
            bottom,
            left,
            right,
        }
    }
}

fn row_mad(a: &[u8], b: &[u8], w: usize, y: usize, x0: usize, x1: usize) -> f64 {
    let step = ((x1.saturating_sub(x0)) / 64).max(1);
    let row = y * w * 4;
    let mut sum = 0u64;
    let mut n = 0u64;
    let mut x = x0;
    while x < x1 {
        let i = row + x * 4;
        if i + 2 < a.len() && i + 2 < b.len() {
            sum += u64::from(a[i].abs_diff(b[i]))
                + u64::from(a[i + 1].abs_diff(b[i + 1]))
                + u64::from(a[i + 2].abs_diff(b[i + 2]));
            n += 3;
        }
        x += step;
    }
    if n == 0 {
        255.0
    } else {
        sum as f64 / n as f64
    }
}

fn col_mad(a: &[u8], b: &[u8], w: usize, h: usize, x: usize, y0: usize, y1: usize) -> f64 {
    let step = ((y1.saturating_sub(y0)) / 64).max(1);
    let mut sum = 0u64;
    let mut n = 0u64;
    let mut y = y0;
    while y < y1 && y < h {
        let i = (y * w + x) * 4;
        if i + 2 < a.len() && i + 2 < b.len() {
            sum += u64::from(a[i].abs_diff(b[i]))
                + u64::from(a[i + 1].abs_diff(b[i + 1]))
                + u64::from(a[i + 2].abs_diff(b[i + 2]));
            n += 3;
        }
        y += step;
    }
    if n == 0 {
        255.0
    } else {
        sum as f64 / n as f64
    }
}

/// Detects static sticky headers, bottom composers/footers, and fixed sidebars
/// across a sequence of equal-sized frames so overlap matching runs strictly on
/// the moving scroll viewport (crucial for T3 Code, Electron apps, and modern web pages).
fn detect_static_chrome(frames: &[RgbaImage]) -> ChromeMask {
    let Some(first) = frames.first() else {
        return ChromeMask {
            top: 0,
            bottom: 0,
            left: 0,
            right: 0,
        };
    };
    let w = first.width as usize;
    let h = first.height as usize;
    if frames.len() < 2 || w < 32 || h < 32 {
        return ChromeMask::full(w, h);
    }
    let pairs: Vec<(&RgbaImage, &RgbaImage)> = frames
        .windows(2)
        .filter(|pair| {
            pair[0].width == first.width
                && pair[0].height == first.height
                && pair[1].width == first.width
                && pair[1].height == first.height
                && !frames_nearly_identical(
                    &pair[0].pixels,
                    &pair[1].pixels,
                    first.width,
                    first.height,
                )
        })
        .take(4)
        .map(|pair| (&pair[0], &pair[1]))
        .collect();
    if pairs.is_empty() {
        return ChromeMask::full(w, h);
    }

    let x_mid0 = w / 6;
    let x_mid1 = (w - x_mid0).max(x_mid0 + 1);
    let static_thresh = 1.6;
    let max_top = (h * 3) / 8;
    let mut top = 0usize;
    while top < max_top
        && pairs
            .iter()
            .all(|(a, b)| row_mad(&a.pixels, &b.pixels, w, top, x_mid0, x_mid1) < static_thresh)
    {
        top += 1;
    }

    let mut bottom = 0usize;
    let max_bot = (h * 3) / 8;
    while bottom < max_bot
        && top + bottom + 32 < h
        && pairs.iter().all(|(a, b)| {
            row_mad(&a.pixels, &b.pixels, w, h - 1 - bottom, x_mid0, x_mid1) < static_thresh
        })
    {
        bottom += 1;
    }

    let y0 = top;
    let y1 = h.saturating_sub(bottom);
    let max_side = (w * 3) / 8;
    let mut left = 0usize;
    while left < max_side
        && pairs
            .iter()
            .all(|(a, b)| col_mad(&a.pixels, &b.pixels, w, h, left, y0, y1) < static_thresh)
    {
        left += 1;
    }
    let mut right_margin = 0usize;
    while right_margin < max_side
        && left + right_margin + (w / 4).max(16) < w
        && pairs.iter().all(|(a, b)| {
            col_mad(&a.pixels, &b.pixels, w, h, w - 1 - right_margin, y0, y1) < static_thresh
        })
    {
        right_margin += 1;
    }
    let mut mask = ChromeMask {
        top,
        bottom,
        left: left.max(w / 20),
        right: (w - right_margin).min(w.saturating_sub(w / 20)),
    }
    .clamped(w, h);
    // Avoid mistaking blank top/bottom padding on a pure scrolling canvas for sticky chrome
    // unless there is actual horizontal variation inside the band.
    if mask.top > 0 && !band_has_structure(&first.pixels, w, 0, mask.top, mask.left, mask.right) {
        mask.top = 0;
    }
    if mask.bottom > 0
        && !band_has_structure(&first.pixels, w, h - mask.bottom, h, mask.left, mask.right)
    {
        mask.bottom = 0;
    }
    mask
}

fn band_has_structure(pixels: &[u8], w: usize, y0: usize, y1: usize, x0: usize, x1: usize) -> bool {
    if y1 <= y0 + 2 || x1 <= x0 + 2 {
        return false;
    }
    let x_step = ((x1 - x0) / 48).max(1);
    let y_step = ((y1 - y0) / 16).max(1);
    let mut edge_sum = 0u64;
    let mut count = 0u64;
    let mut y = y0;
    while y + 1 < y1 {
        let mut x = x0;
        while x + 1 < x1 {
            let i = (y * w + x) * 4;
            let right = i + 4;
            let down = ((y + 1) * w + x) * 4;
            if down + 2 < pixels.len() && right + 2 < pixels.len() {
                edge_sum += u64::from(pixels[i].abs_diff(pixels[right]))
                    + u64::from(pixels[i + 1].abs_diff(pixels[right + 1]))
                    + u64::from(pixels[i].abs_diff(pixels[down]));
                count += 3;
            }
            x += x_step;
        }
        y += y_step;
    }
    count > 0 && (edge_sum as f64 / count as f64) >= 1.5
}

/// Finds the vertical overlap (in pixels) between the bottom of `top` and the top of `bottom`
/// using gradient-weighted matching inside the scrollable content ROI.
pub fn find_vertical_overlap(top: &RgbaImage, bottom: &RgbaImage) -> Option<u32> {
    if top.width != bottom.width {
        return None;
    }
    let w = top.width as usize;
    let x0 = (w / 10).min(w.saturating_sub(1));
    let x1 = (w - x0).max(x0 + 1);
    overlap_rows_roi(
        &top.pixels,
        top.height as usize,
        &bottom.pixels,
        bottom.height as usize,
        w,
        x0,
        x1,
        0,
        top.height as usize,
        0,
        bottom.height as usize,
    )
}

#[allow(clippy::too_many_arguments)]
fn overlap_rows_roi(
    top: &[u8],
    top_h: usize,
    bottom: &[u8],
    bottom_h: usize,
    w: usize,
    x0: usize,
    x1: usize,
    top_y0: usize,
    top_y1: usize,
    bot_y0: usize,
    bot_y1: usize,
) -> Option<u32> {
    let th = top_y1
        .saturating_sub(top_y0)
        .min(top_h.saturating_sub(top_y0));
    let bh = bot_y1
        .saturating_sub(bot_y0)
        .min(bottom_h.saturating_sub(bot_y0));
    if w == 0 || th < 16 || bh < 16 || x1 <= x0 {
        return None;
    }
    let min_overlap = 20usize.min(th / 2).min(bh / 2);
    let max_overlap = th.min(bh).saturating_sub(4).max(min_overlap);
    if min_overlap == 0 || max_overlap < min_overlap {
        return None;
    }
    let x_step = ((x1 - x0) / 72).max(1);

    // Prefer high-texture matches; score blends raw MAD with gradient-weighted MAD so
    // flat dark/white margins cannot steal the match from real text lines.
    let mut best_overlap: Option<(usize, f64)> = None;
    for overlap in min_overlap..=max_overlap {
        let band_rows = overlap.min(56);
        let row_step = (overlap / band_rows).max(1);
        let mut diff_sum: u64 = 0;
        let mut samples: u64 = 0;
        let mut w_diff_sum: u64 = 0;
        let mut w_sum: u64 = 0;
        let top_start = top_y1 - overlap;
        let mut r = 0usize;
        while r < overlap {
            let tr = (top_start + r) * w * 4;
            let br = (bot_y0 + r) * w * 4;
            let mut x = x0;
            while x + 1 < x1 {
                let ti = tr + x * 4;
                let bi = br + x * 4;
                if ti + 6 < top.len() && bi + 6 < bottom.len() {
                    let d = u64::from(top[ti].abs_diff(bottom[bi]))
                        + u64::from(top[ti + 1].abs_diff(bottom[bi + 1]))
                        + u64::from(top[ti + 2].abs_diff(bottom[bi + 2]));
                    let g_top = u64::from(top[ti].abs_diff(top[ti + 4]))
                        + u64::from(top[ti + 1].abs_diff(top[ti + 5]))
                        + u64::from(top[ti + 2].abs_diff(top[ti + 6]));
                    let g_bot = u64::from(bottom[bi].abs_diff(bottom[bi + 4]))
                        + u64::from(bottom[bi + 1].abs_diff(bottom[bi + 5]))
                        + u64::from(bottom[bi + 2].abs_diff(bottom[bi + 6]));
                    let weight = 1 + (g_top.max(g_bot) / 24).min(6);
                    diff_sum += d;
                    samples += 3;
                    w_diff_sum += d * weight;
                    w_sum += 3 * weight;
                }
                x += x_step;
            }
            r += row_step;
        }
        if samples == 0 || w_sum == 0 {
            continue;
        }
        let mad = diff_sum as f64 / samples as f64;
        let wmad = w_diff_sum as f64 / w_sum as f64;
        if mad < 9.0 && wmad < 12.0 {
            let score = mad * 0.45 + wmad * 0.55;
            match best_overlap {
                None => best_overlap = Some((overlap, score)),
                Some((_, best_score)) if score < best_score - 0.05 => {
                    best_overlap = Some((overlap, score));
                }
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
    chrome: ChromeMask,
    footer: Option<Vec<u8>>,
}

impl Stitcher {
    #[cfg(test)]
    fn with_limit(first: RgbaImage, max_pixels: u64) -> Result<Self, String> {
        let chrome = ChromeMask::full(first.width as usize, first.height as usize);
        Self::with_limit_and_chrome(first, max_pixels, chrome)
    }

    fn with_limit_and_chrome(
        mut first: RgbaImage,
        max_pixels: u64,
        chrome: ChromeMask,
    ) -> Result<Self, String> {
        if first.width == 0 || first.height == 0 {
            return Err("empty frame dimensions".into());
        }
        check_frame_buffer(&first)?;
        let chrome = chrome.clamped(first.width as usize, first.height as usize);
        let row_bytes = first.width as usize * 4;
        let footer = if chrome.bottom > 0 && (first.height as usize) > chrome.bottom {
            let keep_h = first.height as usize - chrome.bottom;
            let tail = first.pixels.split_off(keep_h * row_bytes);
            first.height = keep_h as u32;
            Some(tail)
        } else {
            None
        };
        Ok(Self {
            width: first.width,
            height: first.height,
            pixels: first.pixels,
            max_pixels,
            chrome,
            footer,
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
        let w = self.width as usize;
        let row_bytes = w * 4;
        let nh = next.height as usize;
        let top_cut = self.chrome.top.min(nh.saturating_sub(1));
        let bot_cut = self.chrome.bottom.min(nh.saturating_sub(top_cut + 1));
        let content_end = nh - bot_cut;
        let content_h = content_end.saturating_sub(top_cut);
        if content_h == 0 {
            return Ok(());
        }
        if bot_cut > 0 {
            self.footer = Some(next.pixels[content_end * row_bytes..].to_vec());
        }
        let tail_rows = (self.height as usize).min(content_h);
        let tail_start = (self.height as usize - tail_rows) * row_bytes;
        let next_slice = &next.pixels[top_cut * row_bytes..content_end * row_bytes];
        if tail_rows == content_h
            && frames_nearly_identical_roi(
                &self.pixels[tail_start..],
                next_slice,
                w,
                content_h,
                self.chrome.left,
                self.chrome.right,
            )
        {
            return Ok(());
        }
        let overlap = overlap_rows_roi(
            &self.pixels[tail_start..],
            tail_rows,
            next_slice,
            content_h,
            w,
            self.chrome.left,
            self.chrome.right,
            0,
            tail_rows,
            0,
            content_h,
        )
        .unwrap_or(0) as usize;
        if overlap >= content_h {
            return Ok(());
        }
        let append_rows = content_h - overlap;
        let footer_rows = self.footer.as_ref().map_or(0, |f| f.len() / row_bytes) as u32;
        let new_height = self.height.saturating_add(append_rows as u32);
        if u64::from(new_height.saturating_add(footer_rows)) * u64::from(self.width)
            > self.max_pixels
        {
            return Err("stitched screenshot is too large".into());
        }
        let start_byte = overlap * row_bytes;
        let end_byte = start_byte + append_rows * row_bytes;
        self.pixels
            .extend_from_slice(&next_slice[start_byte..end_byte]);
        self.height = new_height;
        Ok(())
    }

    fn finish(mut self) -> RgbaImage {
        if let Some(footer) = self.footer.take() {
            let row_bytes = self.width as usize * 4;
            if let Some(rows) = footer.len().checked_div(row_bytes) {
                self.height = self.height.saturating_add(rows as u32);
                self.pixels.extend_from_slice(&footer);
            }
        }
        RgbaImage {
            width: self.width,
            height: self.height,
            pixels: self.pixels,
        }
    }
}

fn frames_nearly_identical(a: &[u8], b: &[u8], width: u32, height: u32) -> bool {
    let w = width as usize;
    let x0 = (w / 10).min(w.saturating_sub(1));
    let x1 = (w - x0).max(x0 + 1);
    frames_nearly_identical_roi(a, b, w, height as usize, x0, x1)
}

fn frames_nearly_identical_roi(
    a: &[u8],
    b: &[u8],
    w: usize,
    h: usize,
    x0: usize,
    x1: usize,
) -> bool {
    if a.len() != b.len() || w == 0 || h == 0 || x1 <= x0 {
        return false;
    }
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
    samples > 0 && (diff_sum as f64 / samples as f64) < 2.2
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
    let chrome = detect_static_chrome(frames);
    let mut stitcher = Stitcher::with_limit_and_chrome(first.clone(), MAX_STITCHED_PIXELS, chrome)?;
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

/// Decodes an ordered list of screenshot files in parallel, stitches vertical overlaps
/// (masking sticky headers, footers, and fixed sidebars), and writes a PNG.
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
    let paths: Vec<&Path> = inputs.iter().map(AsRef::as_ref).collect();
    let mut frames: Vec<RgbaImage> = Vec::with_capacity(paths.len());
    for chunk in paths.chunks(8) {
        let decoded: Vec<Result<RgbaImage, String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|path| scope.spawn(move || decode_png_rgba(path)))
                .collect();
            handles
                .into_iter()
                .map(|h| match h.join() {
                    Ok(res) => res,
                    Err(_) => Err("scroll frame decoder thread panicked".into()),
                })
                .collect()
        });
        for res in decoded {
            frames.push(res?);
        }
    }
    let stitched = stitch_vertical_frames(&frames)?;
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

    #[test]
    fn stitcher_masks_sticky_header_composer_footer_and_wide_sidebar() {
        let width = 120u32;
        let frame_h = 120u32;
        let header_h = 18u32;
        let footer_h = 20u32;
        let sidebar_w = 30u32; // 25% wide, like T3 Code's left thread list
        let content_h = frame_h - header_h - footer_h; // 82
        let page = synthetic_stripe_page(width, 260);

        let build_frame = |scroll_y: u32| -> RgbaImage {
            let mut px = vec![0u8; width as usize * frame_h as usize * 4];
            for y in 0..frame_h {
                for x in 0..width {
                    let dst = (y as usize * width as usize + x as usize) * 4;
                    if y < header_h {
                        px[dst] = ((x * 5 + 30) % 250) as u8;
                        px[dst + 1] = 40;
                        px[dst + 2] = 60;
                        px[dst + 3] = 255;
                    } else if y >= frame_h - footer_h {
                        px[dst] = 28;
                        px[dst + 1] = ((x * 3 + 50) % 240) as u8;
                        px[dst + 2] = 45;
                        px[dst + 3] = 255;
                    } else if x < sidebar_w {
                        px[dst] = 20;
                        px[dst + 1] = 24;
                        px[dst + 2] = ((y * 3) % 200) as u8;
                        px[dst + 3] = 255;
                    } else {
                        let py = scroll_y + (y - header_h);
                        let src = (py as usize * width as usize + x as usize) * 4;
                        px[dst..dst + 4].copy_from_slice(&page[src..src + 4]);
                    }
                }
            }
            RgbaImage {
                width,
                height: frame_h,
                pixels: px,
            }
        };

        // Small scroll (6 px, <10% of frame) and normal scroll (40 px)
        let f1 = build_frame(0);
        let f2 = build_frame(6);
        let f3 = build_frame(46);
        let stitched = stitch_vertical_frames(&[f1, f2, f3]).unwrap();
        // Expected height = header (18) + content (82 + 6 + 40 = 128) + footer (20) = 166
        assert_eq!(stitched.height, header_h + content_h + 46 + footer_h);
    }
}
