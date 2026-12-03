use serde::{Deserialize, Serialize};

fn default_follow_cursor() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneZoom {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub target_x: f64,
    pub target_y: f64,
    pub scale: f64,
    #[serde(default = "default_easing")]
    pub easing: String,
    #[serde(default = "default_follow_cursor")]
    pub follow_cursor: bool,
    #[serde(default)]
    pub instant: bool,
}

fn default_easing() -> String {
    "smooth".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpeedRamp {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub speed: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneCursorSample {
    pub t_ms: u64,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub clicked: bool,
    #[serde(default)]
    pub shape: Option<String>,
    #[serde(default)]
    pub monitor: Option<String>,
}

/// Maps a cursor shape name to its shader SDF ID (0=arrow, 1=pointer, 2=ibeam, 3=dot).
pub fn cursor_shape_id(name: &str) -> u8 {
    match name.trim().to_ascii_lowercase().as_str() {
        "pointer" | "hand" | "grab" => 1,
        "ibeam" | "text" => 2,
        "dot" | "ring" | "spotlight" => 3,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct EvaluatedFrame {
    pub source_t_ms: f64,
    pub scale: f64,
    pub center_x: f64,
    pub center_y: f64,
    pub vel_x: f64,
    pub vel_y: f64,
    pub vel_scale: f64,
    pub cursor_x: f64,
    pub cursor_y: f64,
    pub cursor_vel_x: f64,
    pub cursor_vel_y: f64,
    pub cursor_shape: u8,
    pub cursor_click_scale: f64,
    pub cursor_opacity: f64,
    pub ripple_progress: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct TransitionFx {
    pub scene_alpha: f64,
    pub zoom_boost: f64,
    pub dip_black: f64,
}

impl Default for TransitionFx {
    fn default() -> Self {
        Self {
            scene_alpha: 1.0,
            zoom_boost: 1.0,
            dip_black: 0.0,
        }
    }
}

fn smoothstep01(t: f64) -> f64 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

pub fn evaluate_transition(
    edl: &EditDecisionList,
    source_t_ms: f64,
    transition: &str,
) -> TransitionFx {
    let segs = &edl.segments_ms;
    if segs.is_empty() || transition == "cut" || transition.is_empty() {
        return TransitionFx::default();
    }
    let first_start = segs[0].0 as f64;
    let last_end = segs[segs.len() - 1].1 as f64;
    let total_span = (last_end - first_start).max(0.0);

    let outer_fade = match transition {
        "fade" | "dissolve" => (total_span * 0.18).min(360.0),
        "zoom-punch" => (total_span * 0.12).min(160.0),
        _ => 0.0,
    };
    let mut scene_alpha = if outer_fade > 10.0 {
        let edge = (source_t_ms - first_start).min(last_end - source_t_ms);
        (edge / outer_fade).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let mut zoom_boost = 1.0;
    let mut dip_black = 0.0;

    if segs.len() > 1 {
        let half_window: f64 = match transition {
            "fade" => 160.0,
            "dissolve" => 200.0,
            "zoom-punch" => 180.0,
            _ => 0.0,
        };
        if half_window > 0.0 {
            let mut best_strength = 0.0f64;
            for pair in segs.windows(2) {
                let left = pair[0];
                let right = pair[1];
                let left_len = left.1.saturating_sub(left.0) as f64;
                let right_len = right.1.saturating_sub(right.0) as f64;
                let w_left = half_window.min(left_len * 0.35);
                let w_right = half_window.min(right_len * 0.35);
                if source_t_ms >= left.0 as f64 && source_t_ms <= left.1 as f64 && w_left > 1.0 {
                    let dist = (left.1 as f64 - source_t_ms).max(0.0);
                    if dist < w_left {
                        best_strength = best_strength.max(smoothstep01(1.0 - dist / w_left));
                    }
                }
                if source_t_ms >= right.0 as f64 && source_t_ms <= right.1 as f64 && w_right > 1.0 {
                    let dist = (source_t_ms - right.0 as f64).max(0.0);
                    if dist < w_right {
                        best_strength = best_strength.max(smoothstep01(1.0 - dist / w_right));
                    }
                }
            }
            if best_strength > 0.0 {
                match transition {
                    "fade" => dip_black = best_strength * 0.96,
                    "dissolve" => scene_alpha *= 1.0 - best_strength * 0.78,
                    "zoom-punch" => zoom_boost = 1.0 + best_strength * 0.14,
                    _ => {}
                }
            }
        }
    }

    TransitionFx {
        scene_alpha,
        zoom_boost,
        dip_black,
    }
}

/// Authoritative Edit Decision List mapping output timeline <-> source media timeline.
/// Guarantees zero drift between video compositor, audio engine, and preview scrubber.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditDecisionList {
    pub segments_ms: Vec<(u64, u64)>,
    #[serde(default)]
    pub timed_segments: Vec<(u64, u64, f64)>,
    pub speed: f64,
    pub output_duration_ms: u64,
}

impl EditDecisionList {
    pub fn build(trim_start_ms: u64, trim_end_ms: u64, cuts: &[[u64; 2]], speed: f64) -> Self {
        Self::build_with_ramps(trim_start_ms, trim_end_ms, cuts, speed, &[])
    }

    pub fn build_with_ramps(
        trim_start_ms: u64,
        trim_end_ms: u64,
        cuts: &[[u64; 2]],
        speed: f64,
        ramps: &[SpeedRamp],
    ) -> Self {
        let speed = speed.clamp(0.25, 4.0);
        let mut sorted_cuts: Vec<(u64, u64)> = cuts
            .iter()
            .filter(|[a, b]| b > a)
            .map(|[a, b]| (*a, *b))
            .collect();
        sorted_cuts.sort_unstable();

        // Merge overlapping cuts
        let mut merged: Vec<(u64, u64)> = Vec::new();
        for (a, b) in sorted_cuts {
            if let Some(last) = merged.last_mut() {
                if a <= last.1 {
                    last.1 = last.1.max(b);
                    continue;
                }
            }
            merged.push((a, b));
        }

        let mut segments = Vec::new();
        let mut cursor = trim_start_ms;
        for (ca, cb) in merged {
            if cb <= trim_start_ms || ca >= trim_end_ms {
                continue;
            }
            let a = ca.max(trim_start_ms);
            let b = cb.min(trim_end_ms);
            if a > cursor {
                segments.push((cursor, a));
            }
            cursor = cursor.max(b);
        }
        if cursor < trim_end_ms {
            segments.push((cursor, trim_end_ms));
        }

        let valid_ramps: Vec<(u64, u64, f64)> = ramps
            .iter()
            .filter(|r| r.end_ms > r.start_ms && r.speed.is_finite())
            .map(|r| (r.start_ms, r.end_ms, r.speed.clamp(0.25, 8.0)))
            .collect();

        let mut timed_segments: Vec<(u64, u64, f64)> = Vec::new();
        for &(seg_a, seg_b) in &segments {
            if valid_ramps.is_empty() {
                timed_segments.push((seg_a, seg_b, speed));
                continue;
            }
            let mut bounds = vec![seg_a, seg_b];
            for &(ra, rb, _) in &valid_ramps {
                if ra > seg_a && ra < seg_b {
                    bounds.push(ra);
                }
                if rb > seg_a && rb < seg_b {
                    bounds.push(rb);
                }
            }
            bounds.sort_unstable();
            bounds.dedup();
            for win in bounds.windows(2) {
                let (a, b) = (win[0], win[1]);
                if b <= a {
                    continue;
                }
                let mid = a + (b - a) / 2;
                let seg_speed = valid_ramps
                    .iter()
                    .rev()
                    .find(|&&(ra, rb, _)| mid >= ra && mid < rb)
                    .map_or(speed, |&(_, _, rs)| rs);
                if let Some(last) = timed_segments.last_mut() {
                    if last.1 == a && (last.2 - seg_speed).abs() < 1e-6 {
                        last.1 = b;
                        continue;
                    }
                }
                timed_segments.push((a, b, seg_speed));
            }
        }

        let output_duration_ms = timed_segments
            .iter()
            .map(|&(a, b, seg_speed)| (b.saturating_sub(a) as f64) / seg_speed)
            .sum::<f64>()
            .round() as u64;
        Self {
            segments_ms: segments,
            timed_segments,
            speed,
            output_duration_ms,
        }
    }

    pub fn effective_timed_segments(&self) -> Vec<(u64, u64, f64)> {
        if !self.timed_segments.is_empty() {
            self.timed_segments.clone()
        } else {
            self.segments_ms
                .iter()
                .map(|&(a, b)| (a, b, self.speed))
                .collect()
        }
    }

    pub fn has_variable_speed(&self) -> bool {
        self.timed_segments
            .iter()
            .any(|&(_, _, s)| (s - self.speed).abs() > 1e-4)
    }

    pub fn speed_at_source_ms(&self, src_ms: f64) -> f64 {
        for &(a, b, s) in &self.timed_segments {
            if src_ms >= a as f64 && src_ms < b as f64 {
                return s;
            }
        }
        self.speed
    }

    pub fn source_to_output_ms(&self, src_ms: f64) -> f64 {
        let fallback: Vec<(u64, u64, f64)>;
        let timed = if self.timed_segments.is_empty() {
            fallback = self
                .segments_ms
                .iter()
                .map(|&(a, b)| (a, b, self.speed))
                .collect();
            &fallback
        } else {
            &self.timed_segments
        };
        let mut out = 0.0;
        for &(a, b, seg_speed) in timed {
            if src_ms < a as f64 {
                return out;
            }
            if src_ms < b as f64 {
                return out + (src_ms - a as f64) / seg_speed;
            }
            out += b.saturating_sub(a) as f64 / seg_speed;
        }
        out
    }

    pub fn output_to_source_ms(&self, out_ms: f64) -> Option<f64> {
        if !self.timed_segments.is_empty() {
            let mut rem_out = out_ms.max(0.0);
            for &(a, b, seg_speed) in &self.timed_segments {
                let src_len = b.saturating_sub(a) as f64;
                let out_len = src_len / seg_speed;
                if rem_out <= out_len {
                    return Some(a as f64 + rem_out * seg_speed);
                }
                rem_out -= out_len;
            }
            return self.timed_segments.last().map(|&(_, b, _)| b as f64);
        }
        if self.segments_ms.is_empty() {
            return None;
        }
        let mut rem_src = (out_ms.max(0.0)) * self.speed;
        for &(a, b) in &self.segments_ms {
            let len = b.saturating_sub(a) as f64;
            if rem_src <= len {
                return Some(a as f64 + rem_src);
            }
            rem_src -= len;
        }
        self.segments_ms.last().map(|&(_, b)| b as f64)
    }

    pub fn skip_cut_at(t_ms: u64, cuts: &[[u64; 2]]) -> u64 {
        for &[a, b] in cuts {
            if t_ms >= a && t_ms < b {
                return b;
            }
        }
        t_ms
    }
}

/// Verified Screen Studio 2nd-order damped spring constants: `a = (-k*(x - target) - c*v) / m`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    pub stiffness_k: f64,
    pub damping_c: f64,
    pub mass_m: f64,
}

pub const SCREEN_ZOOM_SPRING: SpringParams = SpringParams {
    stiffness_k: 200.0,
    damping_c: 40.0,
    mass_m: 2.25,
};

pub const CURSOR_POS_SPRING: SpringParams = SpringParams {
    stiffness_k: 470.0,
    damping_c: 70.0,
    mass_m: 3.0,
};

pub const CURSOR_CLICK_SPRING: SpringParams = SpringParams {
    stiffness_k: 300.0,
    damping_c: 30.0,
    mass_m: 0.3,
};

#[derive(Debug, Clone, Copy)]
pub struct SpringState {
    pub value: f64,
    pub velocity: f64,
}

impl SpringState {
    pub fn new(initial: f64) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
        }
    }

    pub fn step(&mut self, target: f64, params: SpringParams, dt: f64) -> f64 {
        let accel = (-params.stiffness_k * (self.value - target)
            - params.damping_c * self.velocity)
            / params.mass_m.max(1e-4);
        self.velocity += accel * dt;
        self.value += self.velocity * dt;
        self.value
    }
}

const CLICK_LEAD_MS: f64 = 130.0;
const CLICK_TAIL_MS: f64 = 260.0;
const CLICK_DIP: f64 = 0.2;
const IDLE_HOLD_MS: f64 = 2500.0;
const IDLE_FADE_MS: f64 = 450.0;
const IDLE_MOVE_EPS: f64 = 0.003;

fn click_dip(dt: f64) -> f64 {
    if dt < 0.0 {
        1.0 - (1.0 + dt / CLICK_LEAD_MS).clamp(0.0, 1.0) * CLICK_DIP
    } else {
        (1.0 - CLICK_DIP) + (dt / CLICK_TAIL_MS).clamp(0.0, 1.0) * CLICK_DIP
    }
}

fn idle_opacity(t_ms: f64, last_active_ms: f64) -> f64 {
    let idle_ms = (t_ms - last_active_ms).max(0.0);
    if idle_ms <= IDLE_HOLD_MS {
        1.0
    } else {
        (1.0 - (idle_ms - IDLE_HOLD_MS) / IDLE_FADE_MS).clamp(0.0, 1.0)
    }
}

/// Cursor click-scale anticipation (shrinks to 0.8x starting 130 ms before click, springs back)
/// and idle fade-out (fades smoothly after 2.5 s without movement or click).
/// Reference implementation, line for line with `cursorClickScaleAndOpacity` in `src/lib/spring.ts`.
pub fn cursor_click_scale_and_opacity(t_ms: f64, samples: &[SceneCursorSample]) -> (f64, f64) {
    if samples.is_empty() {
        return (1.0, 1.0);
    }
    let mut click_scale = 1.0f64;
    for s in samples {
        if !s.clicked {
            continue;
        }
        let dt = t_ms - s.t_ms as f64;
        if (-CLICK_LEAD_MS..=CLICK_TAIL_MS).contains(&dt) {
            click_scale = click_scale.min(click_dip(dt));
        }
    }
    let mut last_active_ms = 0.0f64;
    let mut prev_pos: Option<(f64, f64)> = None;
    for s in samples {
        if s.t_ms as f64 > t_ms {
            break;
        }
        let moved = prev_pos
            .map(|(px, py)| (s.x - px).hypot(s.y - py) > IDLE_MOVE_EPS)
            .unwrap_or(true);
        if moved || s.clicked {
            last_active_ms = s.t_ms as f64;
            prev_pos = Some((s.x, s.y));
        }
    }
    (click_scale, idle_opacity(t_ms, last_active_ms))
}

/// Time-sorted cursor samples with click and activity indexes, so a frame costs
/// O(log n) instead of a scan of the whole recording. Same results as
/// [`cursor_click_scale_and_opacity`] over the sorted samples.
#[derive(Debug, Clone, Default)]
pub struct CursorTrack {
    samples: Vec<SceneCursorSample>,
    clicks_ms: Vec<u64>,
    active_ms: Vec<u64>,
}

impl CursorTrack {
    pub fn new(mut samples: Vec<SceneCursorSample>) -> Self {
        samples.sort_by_key(|s| s.t_ms);
        let clicks_ms = samples
            .iter()
            .filter(|s| s.clicked)
            .map(|s| s.t_ms)
            .collect();
        let mut active_ms = Vec::new();
        let mut prev_pos: Option<(f64, f64)> = None;
        for s in &samples {
            let moved = prev_pos
                .map(|(px, py)| (s.x - px).hypot(s.y - py) > IDLE_MOVE_EPS)
                .unwrap_or(true);
            if moved || s.clicked {
                active_ms.push(s.t_ms);
                prev_pos = Some((s.x, s.y));
            }
        }
        Self {
            samples,
            clicks_ms,
            active_ms,
        }
    }

    pub fn samples(&self) -> &[SceneCursorSample] {
        &self.samples
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn click_scale_and_opacity(&self, t_ms: f64) -> (f64, f64) {
        if self.samples.is_empty() {
            return (1.0, 1.0);
        }
        let first = self
            .clicks_ms
            .partition_point(|&c| (c as f64) < t_ms - CLICK_TAIL_MS);
        let mut click_scale = 1.0f64;
        for &c in &self.clicks_ms[first..] {
            let dt = t_ms - c as f64;
            if dt < -CLICK_LEAD_MS {
                break;
            }
            if (-CLICK_LEAD_MS..=CLICK_TAIL_MS).contains(&dt) {
                click_scale = click_scale.min(click_dip(dt));
            }
        }
        let seen = self.active_ms.partition_point(|&a| (a as f64) <= t_ms);
        let last_active_ms = seen
            .checked_sub(1)
            .and_then(|i| self.active_ms.get(i))
            .map_or(0.0, |&a| a as f64);
        (click_scale, idle_opacity(t_ms, last_active_ms))
    }
}

/// Critically damped spring progress (0 -> 1, zero overshoot, identical to JS springProgress).
pub fn critically_damped_progress(u: f64, omega: f64) -> f64 {
    if u <= 0.0 {
        return 0.0;
    }
    if u >= 1.0 {
        return 1.0;
    }
    let raw = |t: f64| 1.0 - (1.0 + omega * t) * (-omega * t).exp();
    let end = raw(1.0);
    if end <= 0.0 {
        return u;
    }
    (raw(u) / end).min(1.0)
}

/// Spring stiffness per easing name, shared with `OMEGA` in `src/lib/spring.ts`.
/// Unknown names fall back to `smooth`.
pub fn easing_omega(easing: &str) -> f64 {
    match easing {
        "quick" => 11.0,
        "mellow" => 5.5,
        _ => 8.0,
    }
}

pub const ZOOM_MIN_SCALE: f64 = 1.0;
pub const ZOOM_MAX_SCALE: f64 = 4.0;
const ZOOM_RAMP_MAX_MS: f64 = 520.0;
const ZOOM_RAMP_FRACTION: f64 = 0.32;
const ZOOM_MIN_DURATION_MS: f64 = 200.0;

/// Interpolates between two scales in log space, as `logLerp` does.
pub fn log_lerp(a: f64, b: f64, t: f64) -> f64 {
    let sa = a.max(1e-6);
    let sb = b.max(1e-6);
    (sa.ln() + (sb.ln() - sa.ln()) * t).exp()
}

/// How far into a zoom the camera is at `t_ms`: 0 outside, a spring ramp of
/// `min(520, dur * 0.32)` ms at each end, 1 in the hold.
pub fn zoom_weight_at(t_ms: f64, z: &SceneZoom) -> f64 {
    let s = z.start_ms as f64;
    let e = z.end_ms as f64;
    if t_ms < s || t_ms > e {
        return 0.0;
    }
    if z.instant {
        return 1.0;
    }
    let dur = (e - s).max(ZOOM_MIN_DURATION_MS);
    let ramp = ZOOM_RAMP_MAX_MS.min(dur * ZOOM_RAMP_FRACTION);
    let omega = easing_omega(&z.easing);
    if t_ms < s + ramp {
        return critically_damped_progress((t_ms - s) / ramp, omega);
    }
    if t_ms > e - ramp {
        return critically_damped_progress((e - t_ms) / ramp, omega);
    }
    1.0
}

/// Camera target at `t_ms`. Where zooms overlap, the one showing the highest
/// scale at that instant wins, and its weight pulls the centre toward its target.
pub fn evaluate_zoom_target(t_ms: f64, zooms: &[SceneZoom]) -> (f64, f64, f64) {
    let mut best: Option<(&SceneZoom, f64)> = None;
    let mut best_scale = 1.0f64;
    for z in zooms {
        let w = zoom_weight_at(t_ms, z);
        if w <= 0.0 {
            continue;
        }
        let s = log_lerp(1.0, z.scale.clamp(ZOOM_MIN_SCALE, ZOOM_MAX_SCALE), w);
        if s > best_scale {
            best_scale = s;
            best = Some((z, w));
        }
    }
    match best {
        None => (1.0, 0.5, 0.5),
        Some((z, w)) => (
            best_scale,
            0.5 + (z.target_x.clamp(0.0, 1.0) - 0.5) * w,
            0.5 + (z.target_y.clamp(0.0, 1.0) - 0.5) * w,
        ),
    }
}

fn hermite(p: [f64; 4], t: [f64; 4], f: f64) -> f64 {
    let span = t[2] - t[1];
    let m1 = if t[2] > t[0] {
        ((p[2] - p[0]) / (t[2] - t[0])) * span
    } else {
        p[2] - p[1]
    };
    let m2 = if t[3] > t[1] {
        ((p[3] - p[1]) / (t[3] - t[1])) * span
    } else {
        p[2] - p[1]
    };
    let f2 = f * f;
    let f3 = f2 * f;
    (2.0 * f3 - 3.0 * f2 + 1.0) * p[1]
        + (f3 - 2.0 * f2 + f) * m1
        + (-2.0 * f3 + 3.0 * f2) * p[2]
        + (f3 - f2) * m2
}

pub fn sample_cursor(
    t_ms: f64,
    samples: &[SceneCursorSample],
    smooth: bool,
) -> (f64, f64, Option<f64>) {
    let n = samples.len();
    if n == 0 {
        return (0.5, 0.5, None);
    }
    let mut lo = 0usize;
    let mut hi = n - 1;
    while lo < hi {
        let mid = (lo + hi + 1) >> 1;
        if (samples[mid].t_ms as f64) <= t_ms {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let idx = lo;
    let cur = &samples[idx];
    let next = &samples[(idx + 1).min(n - 1)];
    let mut x = cur.x;
    let mut y = cur.y;
    let same_monitor = |a: &SceneCursorSample, b: &SceneCursorSample| match (&a.monitor, &b.monitor)
    {
        (Some(ma), Some(mb)) => ma == mb,
        _ => true,
    };
    if next.t_ms > cur.t_ms && t_ms > cur.t_ms as f64 && same_monitor(cur, next) {
        let f = ((t_ms - cur.t_ms as f64) / (next.t_ms - cur.t_ms) as f64).clamp(0.0, 1.0);
        if smooth {
            let prev = {
                let candidate = &samples[idx.saturating_sub(1)];
                if same_monitor(candidate, cur) {
                    candidate
                } else {
                    cur
                }
            };
            let after = {
                let candidate = &samples[(idx + 2).min(n - 1)];
                if same_monitor(candidate, next) {
                    candidate
                } else {
                    next
                }
            };
            let ts = [
                prev.t_ms as f64,
                cur.t_ms as f64,
                next.t_ms as f64,
                after.t_ms as f64,
            ];
            x = hermite([prev.x, cur.x, next.x, after.x], ts, f).clamp(0.0, 1.0);
            y = hermite([prev.y, cur.y, next.y, after.y], ts, f).clamp(0.0, 1.0);
        } else {
            x = cur.x + (next.x - cur.x) * f;
            y = cur.y + (next.y - cur.y) * f;
        }
    }

    let mut ripple = None;
    for i in (0..=idx).rev() {
        let dt = t_ms - samples[i].t_ms as f64;
        if dt > 550.0 {
            break;
        }
        if samples[i].clicked && dt >= 0.0 {
            ripple = Some(dt / 550.0);
            break;
        }
    }
    (x, y, ripple)
}

const ZOOM_PAN_GAP_MS: f64 = 600.0;

fn zoom_ramp_ms(z: &SceneZoom) -> f64 {
    let dur = (z.end_ms.saturating_sub(z.start_ms) as f64).max(ZOOM_MIN_DURATION_MS);
    ZOOM_RAMP_MAX_MS.min(dur * ZOOM_RAMP_FRACTION)
}

/// Evaluates camera scale, center, and whether the active zoom permits cursor-follow.
/// When two back-to-back zooms sit within 600 ms of each other, glides directly from
/// target A to target B without pumping back out to 1.0x.
pub fn evaluate_smooth_zoom_target(t_ms: f64, zooms: &[SceneZoom]) -> (f64, f64, f64, bool) {
    for pair in zooms.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if b.start_ms >= a.end_ms {
            let gap = (b.start_ms - a.end_ms) as f64;
            if gap <= ZOOM_PAN_GAP_MS {
                let ramp_a = zoom_ramp_ms(a);
                let ramp_b = zoom_ramp_ms(b);
                let bridge_start = (a.end_ms as f64 - ramp_a).max(a.start_ms as f64);
                let bridge_end = (b.start_ms as f64 + ramp_b).min(b.end_ms as f64);
                if bridge_end > bridge_start && t_ms >= bridge_start && t_ms <= bridge_end {
                    let u = ((t_ms - bridge_start) / (bridge_end - bridge_start)).clamp(0.0, 1.0);
                    let p = critically_damped_progress(u, easing_omega(&b.easing));
                    let sa = a.scale.clamp(ZOOM_MIN_SCALE, ZOOM_MAX_SCALE);
                    let sb = b.scale.clamp(ZOOM_MIN_SCALE, ZOOM_MAX_SCALE);
                    let scale = log_lerp(sa, sb, p);
                    let cx = a.target_x.clamp(0.0, 1.0)
                        + (b.target_x.clamp(0.0, 1.0) - a.target_x.clamp(0.0, 1.0)) * p;
                    let cy = a.target_y.clamp(0.0, 1.0)
                        + (b.target_y.clamp(0.0, 1.0) - a.target_y.clamp(0.0, 1.0)) * p;
                    let follow = if p < 0.5 {
                        a.follow_cursor
                    } else {
                        b.follow_cursor
                    };
                    return (scale, cx, cy, follow);
                }
            }
        }
    }
    let mut best: Option<(&SceneZoom, f64)> = None;
    let mut best_scale = 1.0f64;
    for z in zooms {
        let w = zoom_weight_at(t_ms, z);
        if w <= 0.0 {
            continue;
        }
        let s = log_lerp(1.0, z.scale.clamp(ZOOM_MIN_SCALE, ZOOM_MAX_SCALE), w);
        if s > best_scale {
            best_scale = s;
            best = Some((z, w));
        }
    }
    match best {
        None => (1.0, 0.5, 0.5, false),
        Some((z, w)) => (
            best_scale,
            0.5 + (z.target_x.clamp(0.0, 1.0) - 0.5) * w,
            0.5 + (z.target_y.clamp(0.0, 1.0) - 0.5) * w,
            z.follow_cursor,
        ),
    }
}

/// Camera path evaluated exactly at any source time (no baked table, so export
/// and preview agree to the last digit), with a 240 Hz central-difference velocity
/// for shutter-angle directional motion blur. Velocities are per source second.
#[derive(Debug, Clone)]
pub struct CameraPath {
    zooms: Vec<SceneZoom>,
}

const VELOCITY_STEP_MS: f64 = 1000.0 / 240.0;

impl CameraPath {
    pub fn new(zooms: &[SceneZoom]) -> Self {
        let mut sorted = zooms.to_vec();
        sorted.sort_by_key(|z| z.start_ms);
        Self { zooms: sorted }
    }

    /// `(scale, center_x, center_y, vel_x, vel_y, vel_scale)` at source time `t_ms`.
    pub fn eval_at(&self, t_ms: f64) -> (f64, f64, f64, f64, f64, f64) {
        let (s, cx, cy, _) = evaluate_smooth_zoom_target(t_ms, &self.zooms);
        let half = VELOCITY_STEP_MS * 0.5;
        let (s0, x0, y0, _) = evaluate_smooth_zoom_target(t_ms - half, &self.zooms);
        let (s1, x1, y1, _) = evaluate_smooth_zoom_target(t_ms + half, &self.zooms);
        let per_s = 1000.0 / VELOCITY_STEP_MS;
        (
            s,
            cx,
            cy,
            (x1 - x0) * per_s,
            (y1 - y0) * per_s,
            (s1 - s0) * per_s,
        )
    }

    pub fn follows_cursor_at(&self, t_ms: f64) -> bool {
        evaluate_smooth_zoom_target(t_ms, &self.zooms).3
    }
}

/// Gently pulls a zoomed camera center toward the cursor only when the cursor leaves
/// the inner 60% deadzone of the zoomed viewport. Shared verbatim with `followZoomCenter`
/// in `src/lib/spring.ts`.
pub fn follow_zoom_center(
    cx: f64,
    cy: f64,
    scale: f64,
    cursor_x: f64,
    cursor_y: f64,
    has_samples: bool,
) -> (f64, f64) {
    if !has_samples || scale <= 1.05 {
        return (cx, cy);
    }
    let blend = ((scale - 1.05) / 0.25).clamp(0.0, 1.0);
    let deadzone = (0.5 / scale) * 0.6;
    let pull = |center: f64, cur: f64| {
        let delta = cur - center;
        if delta.abs() <= deadzone {
            return center;
        }
        let excess = delta - delta.signum() * deadzone;
        (center + excess * 0.65 * blend).clamp(0.0, 1.0)
    };
    (pull(cx, cursor_x), pull(cy, cursor_y))
}

pub fn evaluate_frame(
    edl: &EditDecisionList,
    camera: &CameraPath,
    cursor: &CursorTrack,
    smooth_cursor: bool,
    output_t_ms: f64,
) -> EvaluatedFrame {
    let source_t_ms = edl.output_to_source_ms(output_t_ms).unwrap_or(0.0);
    let (scale, raw_center_x, raw_center_y, vel_x, vel_y, vel_scale) = camera.eval_at(source_t_ms);
    let samples = cursor.samples();
    let (cursor_x, cursor_y, ripple_progress) = sample_cursor(source_t_ms, samples, smooth_cursor);
    let (center_x, center_y) = if camera.follows_cursor_at(source_t_ms) {
        follow_zoom_center(
            raw_center_x,
            raw_center_y,
            scale,
            cursor_x,
            cursor_y,
            !samples.is_empty(),
        )
    } else {
        (raw_center_x, raw_center_y)
    };
    let half = VELOCITY_STEP_MS * 0.5;
    let (cx0, cy0, _) = sample_cursor(source_t_ms - half, samples, smooth_cursor);
    let (cx1, cy1, _) = sample_cursor(source_t_ms + half, samples, smooth_cursor);
    let per_s = 1000.0 / VELOCITY_STEP_MS;
    let cursor_vel_x = (cx1 - cx0) * per_s;
    let cursor_vel_y = (cy1 - cy0) * per_s;
    let cursor_shape = if samples.is_empty() {
        0
    } else {
        let pos = samples.partition_point(|s| (s.t_ms as f64) <= source_t_ms);
        samples
            .get(pos.saturating_sub(1))
            .and_then(|s| s.shape.as_deref())
            .map_or(0, cursor_shape_id)
    };
    let (cursor_click_scale, cursor_opacity) = cursor.click_scale_and_opacity(source_t_ms);
    EvaluatedFrame {
        source_t_ms,
        scale,
        center_x,
        center_y,
        vel_x,
        vel_y,
        vel_scale,
        cursor_x,
        cursor_y,
        cursor_vel_x,
        cursor_vel_y,
        cursor_shape,
        cursor_click_scale,
        cursor_opacity,
        ripple_progress,
    }
}

/// Deterministic, WASM-friendly single-frame evaluation payload shared between native
/// `reaper-render` and future Studio WASM preview builds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FramePlan {
    pub output_t_ms: f64,
    pub frame: EvaluatedFrame,
    pub transition: TransitionFx,
}

pub fn evaluate_frame_plan(
    edl: &EditDecisionList,
    camera: &CameraPath,
    cursor: &CursorTrack,
    transition_kind: &str,
    smooth_cursor: bool,
    output_t_ms: f64,
) -> FramePlan {
    let frame = evaluate_frame(edl, camera, cursor, smooth_cursor, output_t_ms);
    let transition = evaluate_transition(edl, output_t_ms, transition_kind);
    FramePlan {
        output_t_ms,
        frame,
        transition,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXACT: f64 = 1e-9;

    #[derive(Deserialize)]
    struct GoldenFixture {
        zooms: Vec<SceneZoom>,
        cuts: Vec<[u64; 2]>,
        probes: Vec<GoldenProbe>,
        easing_curves: Vec<EasingCurve>,
        overlap: OverlapCase,
        cursor: CursorCase,
        speed_ramps: RampCase,
        transitions: Vec<TransitionCase>,
    }

    #[derive(Deserialize)]
    struct TransitionProbe {
        transition: String,
        t_ms: f64,
        scene_alpha: f64,
        zoom_boost: f64,
        dip_black: f64,
    }

    #[derive(Deserialize)]
    struct TransitionCase {
        trim: RampTrim,
        probes: Vec<TransitionProbe>,
    }

    #[derive(Deserialize)]
    struct RampTrim {
        start_ms: u64,
        end_ms: u64,
        cuts: Vec<[u64; 2]>,
        speed: f64,
        speed_ramps: Vec<SpeedRamp>,
    }

    #[derive(Deserialize)]
    struct RampProbe {
        source_ms: f64,
        output_ms: f64,
        speed: f64,
    }

    #[derive(Deserialize)]
    struct RampCase {
        trim: RampTrim,
        timed_segments: Vec<(u64, u64, f64)>,
        output_duration_ms: u64,
        probes: Vec<RampProbe>,
    }

    #[derive(Deserialize)]
    struct GoldenProbe {
        t_ms: u64,
        expected_scale: f64,
        expected_cx: f64,
        expected_cy: f64,
        #[serde(default)]
        skip_ms: Option<u64>,
    }

    #[derive(Deserialize)]
    struct EasingCurve {
        easing: String,
        probes: Vec<GoldenProbe>,
    }

    #[derive(Deserialize)]
    struct OverlapCase {
        zooms: Vec<SceneZoom>,
        probes: Vec<GoldenProbe>,
    }

    #[derive(Deserialize)]
    struct CursorCase {
        samples: Vec<SceneCursorSample>,
        probes: Vec<CursorProbe>,
    }

    #[derive(Deserialize)]
    struct CursorProbe {
        t_ms: u64,
        expected_click_scale: f64,
        expected_opacity: f64,
    }

    fn fixture() -> GoldenFixture {
        let raw = include_str!("../../../tests/fixtures/scene-golden.json");
        serde_json::from_str(raw).unwrap()
    }

    fn assert_zoom(label: &str, zooms: &[SceneZoom], p: &GoldenProbe) {
        let t = p.t_ms as f64;
        let (s, cx, cy) = evaluate_zoom_target(t, zooms);
        assert!(
            (s - p.expected_scale).abs() < EXACT,
            "{label} scale at {t}: {s} vs {}",
            p.expected_scale
        );
        assert!((cx - p.expected_cx).abs() < EXACT, "{label} cx at {t}");
        assert!((cy - p.expected_cy).abs() < EXACT, "{label} cy at {t}");
        let (ls, lx, ly, _, _, _) = CameraPath::new(zooms).eval_at(t);
        assert_eq!((ls, lx, ly), (s, cx, cy), "{label} camera path at {t}");
    }

    #[test]
    fn matches_golden_fixture_with_typescript_parity() {
        let fixture = fixture();
        for p in &fixture.probes {
            assert_zoom("base", &fixture.zooms, p);
            if let Some(skip) = p.skip_ms {
                assert_eq!(EditDecisionList::skip_cut_at(p.t_ms, &fixture.cuts), skip);
            }
        }
    }

    #[test]
    fn every_easing_matches_mid_ramp_golden_probes() {
        let fixture = fixture();
        let names: Vec<&str> = fixture
            .easing_curves
            .iter()
            .map(|c| c.easing.as_str())
            .collect();
        assert_eq!(names, ["quick", "smooth", "mellow"]);
        for curve in &fixture.easing_curves {
            let mut zooms = fixture.zooms.clone();
            for z in &mut zooms {
                z.easing = curve.easing.clone();
            }
            for t in [1100, 1200, 1350, 2700, 2900] {
                assert!(curve.probes.iter().any(|p| p.t_ms == t));
            }
            for p in &curve.probes {
                assert_zoom(&curve.easing, &zooms, p);
            }
        }
    }

    #[test]
    fn transitions_match_golden_fixture_with_typescript_parity() {
        let cases = fixture().transitions;
        assert!(!cases.is_empty());
        for case in &cases {
            let t = &case.trim;
            let edl = EditDecisionList::build_with_ramps(
                t.start_ms,
                t.end_ms,
                &t.cuts,
                t.speed,
                &t.speed_ramps,
            );
            for p in &case.probes {
                let fx = evaluate_transition(&edl, p.t_ms, &p.transition);
                let label = format!("{} at {}", p.transition, p.t_ms);
                assert!(
                    (fx.scene_alpha - p.scene_alpha).abs() < EXACT,
                    "{label} alpha {fx:?}"
                );
                assert!(
                    (fx.zoom_boost - p.zoom_boost).abs() < EXACT,
                    "{label} zoom {fx:?}"
                );
                assert!(
                    (fx.dip_black - p.dip_black).abs() < EXACT,
                    "{label} dip {fx:?}"
                );
            }
        }
    }

    #[test]
    fn speed_ramp_timing_matches_golden_fixture() {
        let case = fixture().speed_ramps;
        let t = &case.trim;
        let edl = EditDecisionList::build_with_ramps(
            t.start_ms,
            t.end_ms,
            &t.cuts,
            t.speed,
            &t.speed_ramps,
        );
        assert_eq!(edl.timed_segments, case.timed_segments);
        assert_eq!(edl.output_duration_ms, case.output_duration_ms);
        for p in &case.probes {
            let out = edl.source_to_output_ms(p.source_ms);
            assert!(
                (out - p.output_ms).abs() < EXACT,
                "{} -> {out}",
                p.source_ms
            );
            assert_eq!(
                edl.speed_at_source_ms(p.source_ms),
                p.speed,
                "speed at {}",
                p.source_ms
            );
            let kept = edl
                .timed_segments
                .iter()
                .any(|&(a, b, _)| p.source_ms >= a as f64 && p.source_ms < b as f64);
            if kept {
                let back = edl.output_to_source_ms(p.output_ms).unwrap_or(-1.0);
                assert!(
                    (back - p.source_ms).abs() < 1e-6,
                    "{} round trip {back}",
                    p.output_ms
                );
            }
        }
    }

    #[test]
    fn highest_scale_wins_overlap_and_scale_is_clamped() {
        let fixture = fixture();
        for p in &fixture.overlap.probes {
            assert_zoom("overlap", &fixture.overlap.zooms, p);
        }
        let (s, cx, cy) = evaluate_zoom_target(5500.0, &fixture.overlap.zooms);
        assert_eq!((s, cx, cy), (ZOOM_MAX_SCALE, 1.0, 0.0));
    }

    #[test]
    fn cursor_click_scale_and_idle_fade_match_golden() {
        let fixture = fixture();
        let track = CursorTrack::new(fixture.cursor.samples.clone());
        for p in &fixture.cursor.probes {
            let t = p.t_ms as f64;
            let (cs, op) = cursor_click_scale_and_opacity(t, &fixture.cursor.samples);
            assert!((cs - p.expected_click_scale).abs() < EXACT, "click at {t}");
            assert!((op - p.expected_opacity).abs() < EXACT, "opacity at {t}");
            assert_eq!(track.click_scale_and_opacity(t), (cs, op), "track at {t}");
        }
        for t in (0..6000).step_by(7) {
            let t = t as f64;
            assert_eq!(
                track.click_scale_and_opacity(t),
                cursor_click_scale_and_opacity(t, &fixture.cursor.samples)
            );
        }
    }

    #[test]
    fn evaluated_frame_carries_cursor_click_scale_and_opacity() {
        let fixture = fixture();
        let edl = EditDecisionList::build(0, 6000, &[], 1.0);
        let camera = CameraPath::new(&fixture.zooms);
        let track = CursorTrack::new(fixture.cursor.samples.clone());
        let at = |t| evaluate_frame(&edl, &camera, &track, true, t);
        assert_eq!(at(500.0).cursor_click_scale, 0.8);
        assert_eq!(at(3425.0).cursor_opacity, 0.5);
        assert_eq!(at(3700.0).cursor_opacity, 0.0);
        let ramp = at(1200.0);
        assert!(ramp.vel_scale > 0.0 && ramp.vel_x > 0.0 && ramp.vel_y < 0.0);
        assert_eq!(at(2000.0).vel_scale, 0.0);
    }

    #[test]
    fn edl_maps_30_cuts_with_zero_drift() {
        let mut cuts = Vec::new();
        for i in 0..30u64 {
            let start = 1000 + i * 2000;
            cuts.push([start, start + 500]);
        }
        let edl = EditDecisionList::build(0, 65_000, &cuts, 1.0);
        // 65_000 - 30 * 500 = 50_000 ms exact!
        assert_eq!(edl.output_duration_ms, 50_000);
        assert_eq!(edl.segments_ms.len(), 31);
        assert_eq!(edl.output_to_source_ms(0.0), Some(0.0));
        assert_eq!(edl.output_to_source_ms(50_000.0), Some(65_000.0));
    }

    #[test]
    fn edl_speed_ramps_split_segments_and_preserve_zero_drift() {
        let ramps = vec![
            SpeedRamp {
                id: "r1".into(),
                start_ms: 2_000,
                end_ms: 6_000,
                speed: 4.0,
            },
            SpeedRamp {
                id: "r2".into(),
                start_ms: 8_000,
                end_ms: 10_000,
                speed: 2.0,
            },
        ];
        // [0..2000 @ 1x -> 2000ms], [2000..6000 @ 4x -> 1000ms], [6000..8000 @ 1x -> 2000ms], [8000..10000 @ 2x -> 1000ms]
        let edl = EditDecisionList::build_with_ramps(0, 10_000, &[], 1.0, &ramps);
        assert_eq!(edl.output_duration_ms, 6_000);
        assert!(edl.has_variable_speed());
        assert_eq!(edl.output_to_source_ms(0.0), Some(0.0));
        assert_eq!(edl.output_to_source_ms(2_000.0), Some(2_000.0));
        assert_eq!(edl.output_to_source_ms(2_500.0), Some(4_000.0));
        assert_eq!(edl.output_to_source_ms(3_000.0), Some(6_000.0));
        assert_eq!(edl.output_to_source_ms(5_000.0), Some(8_000.0));
        assert_eq!(edl.output_to_source_ms(6_000.0), Some(10_000.0));
        assert_eq!(edl.speed_at_source_ms(3_000.0), 4.0);
        assert_eq!(edl.speed_at_source_ms(9_000.0), 2.0);
        assert_eq!(edl.speed_at_source_ms(500.0), 1.0);
    }

    #[test]
    fn evaluate_transition_handles_cut_fade_dissolve_and_zoom_punch() {
        let edl = EditDecisionList::build(0, 10_000, &[[4_000, 5_000]], 1.0);
        assert_eq!(
            evaluate_transition(&edl, 4_000.0, "cut"),
            TransitionFx::default()
        );
        let fade_cut = evaluate_transition(&edl, 3_999.0, "fade");
        assert!(fade_cut.dip_black > 0.9);
        assert_eq!(fade_cut.zoom_boost, 1.0);
        let fade_mid = evaluate_transition(&edl, 2_000.0, "fade");
        assert_eq!(fade_mid.dip_black, 0.0);
        assert_eq!(fade_mid.scene_alpha, 1.0);
        let dissolve_cut = evaluate_transition(&edl, 5_001.0, "dissolve");
        assert!(dissolve_cut.scene_alpha < 0.3);
        let punch_cut = evaluate_transition(&edl, 4_000.0, "zoom-punch");
        assert!(punch_cut.zoom_boost > 1.13);
        let punch_start = evaluate_transition(&edl, 0.0, "zoom-punch");
        assert_eq!(punch_start.scene_alpha, 0.0);
    }
}
