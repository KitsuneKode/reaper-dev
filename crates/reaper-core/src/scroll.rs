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
    /// Columns at each edge that hold still on every content row of every moving frame: a
    /// fixed sidebar or rail, laid down once instead of being copied with every slice.
    rail_left: usize,
    rail_right: usize,
}

impl ChromeMask {
    fn full(w: usize, h: usize) -> Self {
        Self {
            top: 0,
            bottom: 0,
            left: 0,
            right: w,
            rail_left: 0,
            rail_right: 0,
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
        let rail_left = self.rail_left.min(max_side);
        let rail_right = self
            .rail_right
            .min(max_side)
            .min(w.saturating_sub(rail_left + (w / 4).max(1)));
        Self {
            top,
            bottom,
            left,
            right,
            rail_left,
            rail_right,
        }
    }
}

/// Mean absolute RGB difference between pixel `i` of `a` and pixel `j` of `b`, summed over
/// the three channels.
fn px_diff(a: &[u8], i: usize, b: &[u8], j: usize) -> u64 {
    u64::from(a[i].abs_diff(b[j]))
        + u64::from(a[i + 1].abs_diff(b[j + 1]))
        + u64::from(a[i + 2].abs_diff(b[j + 2]))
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
            sum += px_diff(a, i, b, i);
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
            sum += px_diff(a, i, b, i);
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

/// Whether column `x` stays put on every row `y0..y1` of every frame pair: at most one
/// pixel in 200 may move, so a blinking caret can't break a sidebar but scrolled text does.
fn column_static(
    pairs: &[(&RgbaImage, &RgbaImage)],
    w: usize,
    x: usize,
    y0: usize,
    y1: usize,
) -> bool {
    let mut moved = 0usize;
    let mut total = 0usize;
    for (a, b) in pairs {
        for y in y0..y1 {
            let i = (y * w + x) * 4;
            if i + 2 >= a.pixels.len() || i + 2 >= b.pixels.len() {
                continue;
            }
            let d = a.pixels[i]
                .abs_diff(b.pixels[i])
                .max(a.pixels[i + 1].abs_diff(b.pixels[i + 1]))
                .max(a.pixels[i + 2].abs_diff(b.pixels[i + 2]));
            if d > 6 {
                moved += 1;
            }
            total += 1;
        }
    }
    total > 0 && moved * 200 <= total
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
            rail_left: 0,
            rail_right: 0,
        };
    };
    let w = first.width as usize;
    let h = first.height as usize;
    if frames.len() < 2 || w < 32 || h < 32 {
        return ChromeMask::full(w, h);
    }
    let moving: Vec<(&RgbaImage, &RgbaImage)> = frames
        .windows(2)
        .filter(|pair| {
            pair[0].width == first.width
                && pair[0].height == first.height
                && pair[1].width == first.width
                && pair[1].height == first.height
                && !frames_stagnant(&pair[0].pixels, &pair[1].pixels, w, h)
        })
        .take(8)
        .map(|pair| (&pair[0], &pair[1]))
        .collect();
    if moving.is_empty() {
        return ChromeMask::full(w, h);
    }
    let pairs = &moving[..moving.len().min(4)];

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
    let mut rail_left = 0usize;
    while rail_left < left && column_static(&moving, w, rail_left, y0, y1) {
        rail_left += 1;
    }
    let mut rail_right = 0usize;
    while rail_right < right_margin && column_static(&moving, w, w - 1 - rail_right, y0, y1) {
        rail_right += 1;
    }
    let mut mask = ChromeMask {
        top,
        bottom,
        left: left.max(w / 20),
        right: (w - right_margin).min(w.saturating_sub(w / 20)),
        rail_left: if rail_left >= MIN_RAIL { rail_left } else { 0 },
        rail_right: if rail_right >= MIN_RAIL {
            rail_right
        } else {
            0
        },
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

/// A fixed rail narrower than this is a border or a scrollbar track, not a sidebar.
const MIN_RAIL: usize = 4;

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

/// A row agrees when its mean channel difference stays under this.
const ROW_AGREE: f64 = 10.0;
/// A row carries texture (text, edges, a gradient) when its mean RGB gradient reaches this.
const ROW_TEXTURE: f64 = 6.0;
/// The worst fifth of rows (a hovered row, a caret, a toast) never counts toward the score.
const TRIM_WORST: usize = 5;
/// Verified overlaps scoring within this of the best are equally good; the largest wins,
/// so a single repeated table row can't stand in for the real scroll distance.
const PREFER_LARGER_MARGIN: f64 = 0.35;

/// How well `rows` rows of `a` from `a_y0` line up with `b` from `b_y0` inside `x0..x1`.
#[derive(Debug, Clone, Copy)]
struct BandFit {
    score: f64,
    verified: bool,
}

/// Row-by-row agreement of two bands, robust to localized change: each sampled row gets a
/// plain and a gradient-weighted error, the worst fifth of rows is dropped, and the fit is
/// verified only when most rows, and most textured rows, agree on their own. A flat band
/// (nothing to match on) never verifies.
#[allow(clippy::too_many_arguments)]
fn band_fit(
    a: &[u8],
    a_y0: usize,
    b: &[u8],
    b_y0: usize,
    rows: usize,
    w: usize,
    (x0, x1): (usize, usize),
    (row_samples, x_samples): (usize, usize),
) -> Option<BandFit> {
    if rows == 0 || w == 0 || x1 <= x0 + 1 {
        return None;
    }
    let row_step = (rows / row_samples.max(1)).max(1);
    let x_step = ((x1 - x0) / x_samples.max(1)).max(1);
    let stride = w * 4;
    // (plain error, gradient-weighted error, texture) per sampled row.
    let mut per_row: Vec<(f64, f64, f64)> = Vec::with_capacity(rows / row_step + 1);
    let mut r = 0usize;
    while r < rows {
        let ar = (a_y0 + r) * stride;
        let br = (b_y0 + r) * stride;
        let (mut d_sum, mut n, mut wd, mut ws, mut tex) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut x = x0;
        while x + 1 < x1 {
            let ai = ar + x * 4;
            let bi = br + x * 4;
            if ai + 6 >= a.len() || bi + 6 >= b.len() {
                break;
            }
            let d = px_diff(a, ai, b, bi);
            let g = px_diff(a, ai, a, ai + 4).max(px_diff(b, bi, b, bi + 4));
            let v = if r + 1 < rows && ai + stride + 2 < a.len() && bi + stride + 2 < b.len() {
                px_diff(a, ai, a, ai + stride).max(px_diff(b, bi, b, bi + stride))
            } else {
                0
            };
            let weight = 1 + (g / 24).min(6);
            d_sum += d;
            n += 3;
            wd += d * weight;
            ws += 3 * weight;
            tex += g + v;
            x += x_step;
        }
        if n > 0 {
            per_row.push((
                d_sum as f64 / n as f64,
                wd as f64 / ws as f64,
                tex as f64 / (n / 3) as f64,
            ));
        }
        r += row_step;
    }
    let n = per_row.len();
    if n < 3 {
        return None;
    }
    let agree = per_row.iter().filter(|p| p.0 < ROW_AGREE).count();
    let textured = per_row.iter().filter(|p| p.2 >= ROW_TEXTURE).count();
    let textured_agree = per_row
        .iter()
        .filter(|p| p.2 >= ROW_TEXTURE && p.0 < ROW_AGREE)
        .count();
    per_row.sort_by(|p, q| p.0.total_cmp(&q.0));
    let kept = &per_row[..n - n / TRIM_WORST];
    let mad = kept.iter().map(|p| p.0).sum::<f64>() / kept.len() as f64;
    let (wsum, wtot) = kept.iter().fold((0.0, 0.0), |(s, t), p| {
        let weight = 1.0 + (p.2 / 8.0).min(6.0);
        (s + p.1 * weight, t + weight)
    });
    let wmad = wsum / wtot;
    let disagree = (n - agree) as f64 / n as f64;
    let verified = textured >= (n / 16).max(2)
        && textured_agree * 4 >= textured * 3
        && agree * 4 >= n * 3
        && mad < 8.0
        && wmad < 10.0;
    Some(BandFit {
        score: mad * 0.45 + wmad * 0.55 + disagree * 6.0,
        verified,
    })
}

/// Two frames show the same thing (nothing scrolled), allowing for a hover, caret or toast.
fn frames_stagnant(a: &[u8], b: &[u8], w: usize, h: usize) -> bool {
    if a.len() != b.len() || w == 0 || h == 0 {
        return false;
    }
    let x0 = (w / 10).min(w.saturating_sub(1));
    let x1 = (w - x0).max(x0 + 1);
    band_fit(a, 0, b, 0, h, w, (x0, x1), (240, 96)).is_some_and(|f| f.verified)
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

/// Candidates kept from the coarse pass for a dense, verified look.
const REFINE_TOP: usize = 8;
const COARSE: (usize, usize) = (24, 48);
const DENSE: (usize, usize) = (240, 160);

/// Coarse-to-fine search: every overlap is scored on a few rows, the best few are rescored
/// on dense rows and must verify. Overlaps up to the full band are allowed, so a frame that
/// did not move comes back as a full overlap.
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
    let top_y1 = top_y0 + th;
    let min_overlap = 20usize.min(th / 2).min(bh / 2);
    let max_overlap = th.min(bh);
    if min_overlap == 0 || max_overlap < min_overlap {
        return None;
    }
    let fit =
        |ov: usize, samples| band_fit(top, top_y1 - ov, bottom, bot_y0, ov, w, (x0, x1), samples);
    let mut coarse: Vec<(usize, f64)> = (min_overlap..=max_overlap)
        .filter_map(|ov| fit(ov, COARSE).map(|f| (ov, f.score)))
        .collect();
    coarse.sort_by(|p, q| p.1.total_cmp(&q.1));
    coarse.truncate(REFINE_TOP);
    let refined: Vec<(usize, f64)> = coarse
        .iter()
        .filter_map(|&(ov, _)| fit(ov, DENSE).filter(|f| f.verified).map(|f| (ov, f.score)))
        .collect();
    let best = refined.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    refined
        .iter()
        .filter(|p| p.1 <= best + PREFER_LARGER_MARGIN)
        .map(|p| p.0)
        .max()
        .map(|ov| ov as u32)
}

/// Whether `next` (`rows` rows) already sits inside the last rows of `stitched` (`h` rows),
/// a little above its end: the page bounced back up at the bottom of the scroll.
fn bounced_back(
    stitched: &[u8],
    h: usize,
    next: &[u8],
    rows: usize,
    w: usize,
    roi: (usize, usize),
) -> bool {
    if rows < 16 || h <= rows {
        return false;
    }
    let max_shift = (rows / 2).min(h - rows);
    let mut coarse: Vec<(usize, f64)> = (1..=max_shift)
        .filter_map(|s| {
            band_fit(stitched, h - rows - s, next, 0, rows, w, roi, COARSE).map(|f| (s, f.score))
        })
        .collect();
    coarse.sort_by(|p, q| p.1.total_cmp(&q.1));
    coarse.iter().take(4).any(|&(s, _)| {
        band_fit(stitched, h - rows - s, next, 0, rows, w, roi, DENSE).is_some_and(|f| f.verified)
    })
}

/// The cleanest row to switch from `tail` (the last `ov` rows of the stitch, from `tail_y0`)
/// to `next` inside their verified overlap: where both agree and the row is flattest, the
/// gap between two lines of text rather than through them. Ties go to the middle of the band.
fn quiet_seam(
    tail: &[u8],
    tail_y0: usize,
    next: &[u8],
    ov: usize,
    w: usize,
    (x0, x1): (usize, usize),
) -> usize {
    if ov < 3 || x1 <= x0 + 1 {
        return ov;
    }
    let stride = w * 4;
    let x_step = ((x1 - x0) / 256).max(1);
    let mut best = (u64::MAX, usize::MAX, ov);
    for c in 1..ov {
        let t_prev = (tail_y0 + c - 1) * stride;
        let t_row = (tail_y0 + c) * stride;
        let n_prev = (c - 1) * stride;
        let n_row = c * stride;
        let mut energy = 0u64;
        let mut x = x0;
        while x + 1 < x1 {
            let o = x * 4;
            if t_row + o + 6 >= tail.len() || n_row + o + 6 >= next.len() {
                break;
            }
            let mismatch = px_diff(tail, t_prev + o, next, n_prev + o)
                + px_diff(tail, t_row + o, next, n_row + o);
            let flat = px_diff(next, n_row + o, next, n_row + o + 4)
                + px_diff(tail, t_prev + o, tail, t_prev + o + 4)
                + px_diff(next, n_row + o, next, n_prev + o);
            energy += mismatch * 4 + flat;
            x += x_step;
        }
        let off_centre = c.abs_diff(ov / 2);
        if (energy, off_centre) < (best.0, best.1) {
            best = (energy, off_centre, c);
        }
    }
    best.2
}

/// A fixed sidebar's columns, kept from the first and from the latest accepted frame.
struct Rail {
    x0: usize,
    x1: usize,
    first: Vec<u8>,
    first_rows: usize,
    last: Vec<u8>,
    last_rows: usize,
}

fn columns(pixels: &[u8], w: usize, (y0, y1): (usize, usize), (x0, x1): (usize, usize)) -> Vec<u8> {
    let mut out = Vec::with_capacity((y1 - y0) * (x1 - x0) * 4);
    for y in y0..y1 {
        out.extend_from_slice(&pixels[(y * w + x0) * 4..(y * w + x1) * 4]);
    }
    out
}

/// Where a rail splits into the part pinned to the top and the part pinned to the bottom:
/// the middle of its longest empty stretch (rows that repeat the row above), which is what
/// grows when the stitch is taller than one frame. Without one, the stillest middle row.
fn rail_split(rail: &[u8], rw: usize, rows: usize) -> usize {
    if rows < 4 || rw == 0 {
        return rows / 2;
    }
    let row_bytes = rw * 4;
    let step = |r: usize| -> u64 {
        let a = &rail[(r - 1) * row_bytes..r * row_bytes];
        let b = &rail[r * row_bytes..(r + 1) * row_bytes];
        a.as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0)
            .map(|(p, q)| px_diff(p, 0, q, 0))
            .sum()
    };
    let still = |r: usize| step(r) <= (rw as u64) * 2;
    let (mut best_start, mut best_len) = (0usize, 0usize);
    let mut r = 1usize;
    while r < rows {
        if still(r) {
            let start = r;
            while r < rows && still(r) {
                r += 1;
            }
            if r - start > best_len {
                best_start = start;
                best_len = r - start;
            }
        } else {
            r += 1;
        }
    }
    if best_len >= 3 {
        return best_start + best_len / 2;
    }
    (rows / 4..(rows * 3 / 4).max(rows / 4 + 1))
        .filter(|&r| r >= 1)
        .min_by_key(|&r| step(r))
        .unwrap_or(rows / 2)
}

/// What one pushed frame did to the stitch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pushed {
    /// `rows` new rows went onto the bottom.
    Appended(usize),
    /// Nothing new: the frame didn't move, or bounced back over rows already stitched.
    Stagnant,
    /// No overlap and no later frame continuing from it: left out rather than duplicated.
    Skipped,
}

struct Stitcher {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    max_pixels: u64,
    chrome: ChromeMask,
    footer: Option<Vec<u8>>,
    rails: Vec<Rail>,
    /// Output rows where a slice switched to the next frame.
    #[cfg(test)]
    seams: Vec<usize>,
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
        let w = first.width as usize;
        let h = first.height as usize;
        let chrome = chrome.clamped(w, h);
        let row_bytes = w * 4;
        let content = (
            chrome.top.min(h),
            h.saturating_sub(chrome.bottom).max(chrome.top.min(h)),
        );
        let rails = [(0, chrome.rail_left), (w - chrome.rail_right, w)]
            .into_iter()
            .filter(|(x0, x1)| x1 > x0)
            .map(|(x0, x1)| {
                let cols = columns(&first.pixels, w, content, (x0, x1));
                Rail {
                    x0,
                    x1,
                    last: cols.clone(),
                    first: cols,
                    first_rows: content.1 - content.0,
                    last_rows: content.1 - content.0,
                }
            })
            .collect();
        let footer = if chrome.bottom > 0 && h > chrome.bottom {
            let keep_h = h - chrome.bottom;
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
            rails,
            #[cfg(test)]
            seams: Vec::new(),
        })
    }

    /// Adds `next` below what is stitched so far. A frame that overlaps nothing is appended
    /// whole only when `continues` says a later frame carries on from it; otherwise it is a
    /// stray (an overscroll, a toast, the page snapping) and is left out.
    fn push(
        &mut self,
        next: &RgbaImage,
        continues: impl FnOnce() -> bool,
    ) -> Result<Pushed, String> {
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
            return Ok(Pushed::Stagnant);
        }
        let roi = (self.chrome.left, self.chrome.right);
        let height = self.height as usize;
        let tail_rows = height.min(content_h);
        let tail_start = (height - tail_rows) * row_bytes;
        let next_slice = &next.pixels[top_cut * row_bytes..content_end * row_bytes];
        let overlap = overlap_rows_roi(
            &self.pixels[tail_start..],
            tail_rows,
            next_slice,
            content_h,
            w,
            roi.0,
            roi.1,
            0,
            tail_rows,
            0,
            content_h,
        )
        .map(|ov| ov as usize);
        let overlap = match overlap {
            Some(ov) if ov >= content_h => None,
            Some(ov) => Some(ov),
            None if bounced_back(&self.pixels, height, next_slice, content_h, w, roi) => None,
            None if continues() => Some(0),
            None => return Ok(Pushed::Skipped),
        };
        if bot_cut > 0 {
            self.footer = Some(next.pixels[content_end * row_bytes..].to_vec());
        }
        for rail in &mut self.rails {
            rail.last = columns(&next.pixels, w, (top_cut, content_end), (rail.x0, rail.x1));
            rail.last_rows = content_h;
        }
        let Some(overlap) = overlap else {
            return Ok(Pushed::Stagnant);
        };
        let append_rows = content_h - overlap;
        let footer_rows = self.footer.as_ref().map_or(0, |f| f.len() / row_bytes) as u32;
        let new_height = self.height.saturating_add(append_rows as u32);
        if u64::from(new_height.saturating_add(footer_rows)) * u64::from(self.width)
            > self.max_pixels
        {
            return Err("stitched screenshot is too large".into());
        }
        let tail_y0 = height - overlap;
        let cut = quiet_seam(&self.pixels, tail_y0, next_slice, overlap, w, roi);
        self.pixels.truncate((tail_y0 + cut) * row_bytes);
        let feather = (self.chrome.rail_left, w - self.chrome.rail_right);
        for k in 1..=2usize.min(cut) {
            let out = (tail_y0 + cut - k) * row_bytes;
            let src = (cut - k) * row_bytes;
            let mix = 3 - k as u16;
            for x in feather.0..feather.1 {
                for c in 0..3 {
                    let i = x * 4 + c;
                    let old = u16::from(self.pixels[out + i]);
                    let new = u16::from(next_slice[src + i]);
                    self.pixels[out + i] = ((old * (3 - mix) + new * mix + 1) / 3) as u8;
                }
            }
        }
        self.pixels
            .extend_from_slice(&next_slice[cut * row_bytes..content_h * row_bytes]);
        self.height = new_height;
        #[cfg(test)]
        self.seams.push(tail_y0 + cut);
        Ok(Pushed::Appended(append_rows))
    }

    /// Lays each fixed rail down once: its top from the first frame, its bottom (an avatar,
    /// a settings cog) from the last frame at the very bottom, and its empty middle stretched
    /// between them, so nothing pinned to the rail repeats at every seam.
    fn composite_rails(&mut self) {
        let w = self.width as usize;
        let top = self.chrome.top.min(self.height as usize);
        let body = self.height as usize - top;
        for rail in &self.rails {
            let rw = rail.x1 - rail.x0;
            let rail_bytes = rw * 4;
            if body <= rail.first_rows.max(rail.last_rows) || rw == 0 {
                continue;
            }
            let split = rail_split(&rail.first, rw, rail.first_rows);
            let tail_from = split.min(rail.last_rows);
            let bottom_at = body - (rail.last_rows - tail_from);
            let fill = split.min(rail.first_rows.saturating_sub(1));
            for y in split..body {
                let src = if y >= bottom_at {
                    &rail.last[(tail_from + y - bottom_at) * rail_bytes..][..rail_bytes]
                } else {
                    &rail.first[fill * rail_bytes..][..rail_bytes]
                };
                let at = ((top + y) * w + rail.x0) * 4;
                self.pixels[at..at + rail_bytes].copy_from_slice(src);
            }
        }
    }

    fn finish(mut self) -> RgbaImage {
        self.composite_rails();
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

fn check_frame_buffer(img: &RgbaImage) -> Result<(), String> {
    let expected = img.width as usize * img.height as usize * 4;
    if img.pixels.len() != expected {
        return Err("scroll frame buffer does not match its dimensions".into());
    }
    Ok(())
}

/// Whether frame `b` carries on from frame `a` (they overlap inside the scroll viewport).
fn frames_continue(a: &RgbaImage, b: &RgbaImage, chrome: ChromeMask) -> bool {
    if a.width != b.width || a.height != b.height {
        return false;
    }
    let w = a.width as usize;
    let h = a.height as usize;
    let y0 = chrome.top.min(h);
    let y1 = h.saturating_sub(chrome.bottom).max(y0);
    overlap_rows_roi(
        &a.pixels,
        h,
        &b.pixels,
        h,
        w,
        chrome.left,
        chrome.right,
        y0,
        y1,
        y0,
        y1,
    )
    .is_some_and(|ov| (ov as usize) < y1 - y0)
}

/// Stitches an ordered sequence of vertically scrolled RGBA screenshots into one seamless image.
pub fn stitch_vertical_frames(frames: &[RgbaImage]) -> Result<RgbaImage, String> {
    let Some(first) = frames.first() else {
        return Err("at least one frame is required to stitch".into());
    };
    let chrome = detect_static_chrome(frames);
    let mut stitcher = Stitcher::with_limit_and_chrome(first.clone(), MAX_STITCHED_PIXELS, chrome)?;
    let chrome = stitcher.chrome;
    for (i, next) in frames.iter().enumerate().skip(1) {
        stitcher.push(next, || {
            frames
                .get(i + 1)
                .is_some_and(|after| frames_continue(next, after, chrome))
        })?;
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
            capped.push(&unrelated, || true).err().as_deref(),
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
    const BG: [u8; 3] = [11, 11, 14];
    const HOVER: [u8; 3] = [28, 28, 34];
    const INK: [u8; 3] = [220, 222, 228];
    const ROW: u32 = 24;

    fn in_text(y: u32) -> bool {
        (5..19).contains(&(y % ROW))
    }

    /// A dark log table: one line of unique "text" per 24 px row, flat gaps between lines.
    fn table_page(width: u32, height: u32, x_text0: u32) -> Vec<u8> {
        let mut px = vec![0u8; width as usize * height as usize * 4];
        for y in 0..height {
            let k = y / ROW;
            for x in 0..width {
                let i = (y as usize * width as usize + x as usize) * 4;
                let glyph = in_text(y)
                    && x >= x_text0
                    && x + 8 < width
                    && (k.wrapping_mul(2_654_435_761)
                        ^ (x / 3).wrapping_mul(40_503)
                        ^ ((y % ROW) / 2).wrapping_mul(9_176))
                    .wrapping_mul(2_246_822_519)
                        >> 29
                        < 2;
                px[i..i + 3].copy_from_slice(if glyph { &INK } else { &BG });
                px[i + 3] = 255;
            }
        }
        px
    }

    /// The page scrolled to `scroll` in a `h`-tall viewport, the pointer resting on screen
    /// row `cursor_y` so the table row under it is highlighted.
    fn hovered_frame(
        page: &[u8],
        width: u32,
        scroll: u32,
        h: u32,
        cursor_y: u32,
        x_text0: u32,
    ) -> RgbaImage {
        let mut img = slice_page(page, width, scroll, h);
        let hovered = (scroll + cursor_y) / ROW;
        for y in 0..h {
            if (scroll + y) / ROW != hovered {
                continue;
            }
            for x in x_text0..width {
                let i = (y as usize * width as usize + x as usize) * 4;
                if img.pixels[i..i + 3] == BG {
                    img.pixels[i..i + 3].copy_from_slice(&HOVER);
                }
            }
        }
        img
    }

    /// Stitches like `stitch_vertical_frames`, also returning what each push did and where
    /// every seam was cut.
    fn stitch_logged(frames: &[RgbaImage]) -> (RgbaImage, Vec<Pushed>, Vec<usize>) {
        let chrome = detect_static_chrome(frames);
        let mut s = Stitcher::with_limit_and_chrome(frames[0].clone(), MAX_STITCHED_PIXELS, chrome)
            .unwrap();
        let chrome = s.chrome;
        let mut log = Vec::new();
        for i in 1..frames.len() {
            let pushed = s
                .push(&frames[i], || {
                    frames
                        .get(i + 1)
                        .is_some_and(|after| frames_continue(&frames[i], after, chrome))
                })
                .unwrap();
            log.push(pushed);
        }
        let seams = s.seams.clone();
        (s.finish(), log, seams)
    }

    /// Every pixel is the page's, except page background that may carry the hover tint.
    fn assert_matches_page_modulo_hover(out: &RgbaImage, page: &[u8]) {
        assert_eq!(
            out.pixels.len(),
            page.len(),
            "stitched height differs from the page"
        );
        for (i, (o, p)) in out
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(page.as_chunks::<4>().0)
            .enumerate()
        {
            let ok = o == p || (p[..3] == BG && o[..3] == HOVER);
            assert!(
                ok,
                "pixel {i} (row {}) is {o:?}, page has {p:?}",
                i / out.width as usize
            );
        }
    }

    #[test]
    fn hovered_table_rows_align_exactly_and_seams_cut_between_lines() {
        let (width, fh, x_text0) = (200u32, 300u32, 24u32);
        let page = table_page(width, 730, x_text0);
        let frames: Vec<RgbaImage> = [0, 170, 340, 430]
            .into_iter()
            .map(|scroll| hovered_frame(&page, width, scroll, fh, 140, x_text0))
            .collect();
        let (out, log, seams) = stitch_logged(&frames);
        assert_eq!(
            log,
            vec![
                Pushed::Appended(170),
                Pushed::Appended(170),
                Pushed::Appended(90)
            ]
        );
        assert_eq!(out.height, 730);
        assert_matches_page_modulo_hover(&out, &page);
        assert_eq!(seams.len(), 3);
        for seam in seams {
            let seam = seam as u32;
            assert!(
                !in_text(seam) && !in_text(seam - 1),
                "seam at row {seam} slices a line of text"
            );
        }
        assert_eq!(stitch_vertical_frames(&frames).unwrap(), out);
    }

    #[test]
    fn fixed_sidebar_keeps_its_logo_on_top_and_avatar_once_at_the_bottom() {
        let (width, fh, rail) = (200u32, 120u32, 40u32);
        let page = table_page(width, 300, 48);
        let side = |x: u32, y: u32| -> [u8; 3] {
            if x == rail - 1 {
                [60, 60, 70]
            } else if (6..18).contains(&y) && (8..32).contains(&x) {
                if (x / 3 + y / 3).is_multiple_of(2) {
                    [240, 240, 240]
                } else {
                    [90, 90, 120]
                }
            } else if (fh - 24..fh - 8).contains(&y) && (12..28).contains(&x) {
                [200, 80 + ((x + y) % 7) as u8 * 10, 60]
            } else {
                [20, 22, 26]
            }
        };
        let frame = |scroll: u32| {
            let mut img = slice_page(&page, width, scroll, fh);
            for y in 0..fh {
                for x in 0..rail {
                    let i = (y as usize * width as usize + x as usize) * 4;
                    img.pixels[i..i + 3].copy_from_slice(&side(x, y));
                }
            }
            img
        };
        let frames: Vec<RgbaImage> = [0, 60, 120, 180].into_iter().map(frame).collect();
        let out = stitch_vertical_frames(&frames).unwrap();
        assert_eq!(out.height, 300);
        let at = |x: u32, y: u32| {
            let i = (y as usize * width as usize + x as usize) * 4;
            [out.pixels[i], out.pixels[i + 1], out.pixels[i + 2]]
        };
        let avatar_rows: Vec<u32> = (0..out.height).filter(|&y| at(20, y)[0] == 200).collect();
        assert_eq!(
            avatar_rows,
            (300 - 24..300 - 8).collect::<Vec<_>>(),
            "avatar must appear once, at the bottom"
        );
        let logo_rows: Vec<u32> = (0..out.height)
            .filter(|&y| at(9, y) == [240, 240, 240] || at(9, y) == [90, 90, 120])
            .collect();
        assert_eq!(
            logo_rows,
            (6..18).collect::<Vec<_>>(),
            "logo must stay once, at the top"
        );
        for y in 0..out.height {
            assert_eq!(
                at(rail - 1, y),
                [60, 60, 70],
                "the rail border runs unbroken at row {y}"
            );
            for x in rail..width {
                let i = (y as usize * width as usize + x as usize) * 4;
                assert_eq!(
                    &out.pixels[i..i + 4],
                    &page[i..i + 4],
                    "content pixel ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn bottom_of_scroll_stagnant_bounce_and_stray_frames_are_never_duplicated() {
        let (width, fh, x_text0) = (200u32, 300u32, 24u32);
        let page = table_page(width, 600, x_text0);
        let mut junk = hovered_frame(&page, width, 300, fh, 140, x_text0);
        for y in 30..120usize {
            for x in 60..160usize {
                let i = (y * width as usize + x) * 4;
                junk.pixels[i..i + 3].copy_from_slice(&[250, 250, 250]);
            }
        }
        let frames = vec![
            hovered_frame(&page, width, 0, fh, 140, x_text0),
            hovered_frame(&page, width, 150, fh, 140, x_text0),
            hovered_frame(&page, width, 300, fh, 140, x_text0),
            // The end of the page: the same view, the pointer drifted onto another row.
            hovered_frame(&page, width, 300, fh, 200, x_text0),
            // Overscroll bounce: the page settles back 8 px.
            hovered_frame(&page, width, 292, fh, 140, x_text0),
            // A toast over the last view, overlapping nothing.
            junk,
        ];
        let (out, log, _) = stitch_logged(&frames);
        assert_eq!(
            log,
            vec![
                Pushed::Appended(150),
                Pushed::Appended(150),
                Pushed::Stagnant,
                Pushed::Stagnant,
                Pushed::Skipped,
            ]
        );
        assert_eq!(out.height, 600);
        assert_matches_page_modulo_hover(&out, &page);
    }
}
