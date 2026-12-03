struct Uniforms {
    out_size: vec2<f32>,
    frame_rect: vec4<f32>,      // x, y, w, h in output pixels
    cam_params: vec4<f32>,      // scale, center_x, center_y, radius_px
    vel_params: vec4<f32>,      // per output frame: center_x, center_y, scale; tilt_strength (0..1)
    cursor_params: vec4<f32>,   // cursor_x_uv, cursor_y_uv, cursor_scale, draw_cursor (0 or 1)
    cursor_fx: vec4<f32>,       // click_scale, opacity, ripple progress (-1 if none), cursor_shape (0..3)
    cursor_vel: vec4<f32>,      // cursor_vel_x_uv, cursor_vel_y_uv, high_bit_depth (0/1), backdrop_blur (0..1)
    backdrop_params: vec4<f32>, // kind (0 gradient, 1 solid, 2 transparent, 3 image), halftone, angle_rad, frame_index
    shadow_params: vec4<f32>,   // alpha, sigma_px, offset_y_px, cover_fill (0 or 1)
    color_a: vec4<f32>,
    color_b: vec4<f32>,
    color_c: vec4<f32>,
    webcam_rect: vec4<f32>,     // x, y, w, h in output pixels
    webcam_flags: vec4<f32>,    // enabled, mirror, border, crop_zoom
    webcam_crop: vec4<f32>,     // crop_x, crop_y, shadow_strength, corner_radius_px
    webcam_fx: vec4<f32>,       // opacity (0..1), bg_blur (0..1), dip_black (0..1), unused
    hud_rect: vec4<f32>,
    caption_rect: vec4<f32>,
    hud_alpha: f32,
    scene_alpha: f32,
    browser_bar_height: f32,
    caption_alpha: f32,
    mask_count: vec4<f32>,           // count, has_highlight (0/1), unused, unused
    mask_rects: array<vec4<f32>, 8>, // x, y, w, h in source screen UV (0..1)
    mask_styles: array<vec4<f32>, 8>, // kind (0=mask, 1=highlight), style (0=blur, 1=pixelate, 2=solid), opacity, unused
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var frame_tex: texture_2d<f32>;
@group(0) @binding(2) var frame_samp: sampler;
@group(0) @binding(3) var webcam_tex: texture_2d<f32>;
@group(0) @binding(4) var hud_tex: texture_2d<f32>;
@group(0) @binding(5) var backdrop_tex: texture_2d<f32>;
@group(0) @binding(6) var caption_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

const FULLSCREEN_TRIANGLE = array<vec2<f32>, 3>(
    vec2<f32>(-1.0, -3.0),
    vec2<f32>(-1.0,  1.0),
    vec2<f32>( 3.0,  1.0),
);

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var out: VsOut;
    let p = FULLSCREEN_TRIANGLE[vid];
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}

fn ign(pixel: vec2<f32>, frame_idx: f32) -> f32 {
    let p = pixel + vec2<f32>(frame_idx * 5.588238, frame_idx * 5.588238);
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(r, r);
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn sd_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    return length(pa - ba * h);
}

// Share of a Gaussian blur (sigma) of a hard edge that lands at signed distance d.
fn blurred_edge(d: f32, sigma: f32) -> f32 {
    return 1.0 / (1.0 + exp(1.702 * d / max(sigma, 1e-3)));
}

// Pixel coverage of a disc, as a 2D canvas antialiases arc fills.
fn disc(px: vec2<f32>, center: vec2<f32>, r: f32) -> f32 {
    return clamp(r - length(px - center) + 0.5, 0.0, 1.0);
}

// The preview's 16 px halftone tile: dark dots at (4,4) and (12,12), light at (12,4) and (4,12).
fn halftone(px: vec2<f32>, col: vec3<f32>) -> vec3<f32> {
    let cell = px - floor(px / 16.0) * 16.0;
    let dark = max(disc(cell, vec2<f32>(4.0, 4.0), 1.5), disc(cell, vec2<f32>(12.0, 12.0), 1.5));
    let light = max(disc(cell, vec2<f32>(12.0, 4.0), 1.0), disc(cell, vec2<f32>(4.0, 12.0), 1.0));
    var out = mix(col, vec3<f32>(10.0, 10.0, 14.0) / 255.0, dark * 0.14);
    out = mix(out, vec3<f32>(1.0), light * 0.09);
    return out;
}

fn sample_backdrop_image(px: vec2<f32>) -> vec3<f32> {
    let dims = max(vec2<f32>(textureDimensions(backdrop_tex)), vec2<f32>(1.0));
    let out_aspect = u.out_size.x / max(u.out_size.y, 1.0);
    let img_aspect = dims.x / max(dims.y, 1.0);
    var uv = px / max(u.out_size, vec2<f32>(1.0));
    if (img_aspect > out_aspect) {
        let scale = out_aspect / img_aspect;
        uv.x = (uv.x - 0.5) * scale + 0.5;
    } else {
        let scale = img_aspect / out_aspect;
        uv.y = (uv.y - 0.5) * scale + 0.5;
    }
    let blur = clamp(u.cursor_vel.w, 0.0, 1.0);
    if (blur <= 0.01) {
        return textureSampleLevel(backdrop_tex, frame_samp, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    }
    let radius_uv = vec2<f32>(blur * 28.0) / max(u.out_size, vec2<f32>(1.0));
    let base_angle = ign(px, u.backdrop_params.w) * 6.2831853;
    var acc = textureSampleLevel(backdrop_tex, frame_samp, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    let taps = 12;
    for (var i = 0; i < taps; i = i + 1) {
        let frac = (f32(i) + 0.5) / f32(taps);
        let r = sqrt(frac);
        let a = base_angle + f32(i) * 2.3999632;
        let off = vec2<f32>(cos(a), sin(a)) * radius_uv * r;
        acc = acc + textureSampleLevel(backdrop_tex, frame_samp, clamp(uv + off, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    }
    return acc / f32(taps + 1);
}

fn sample_backdrop(px: vec2<f32>) -> vec3<f32> {
    let kind = u.backdrop_params.x;
    var col: vec3<f32>;
    if (kind > 2.5) {
        col = sample_backdrop_image(px);
    } else if (kind > 1.5) {
        col = vec3<f32>(17.0, 17.0, 19.0) / 255.0;
    } else if (kind > 0.5) {
        col = u.color_a.rgb;
    } else {
        // Same line as gradientVector(): through the centre, long enough to touch both far corners.
        let dir = vec2<f32>(cos(u.backdrop_params.z), sin(u.backdrop_params.z));
        let half_len = 0.5 * (abs(dir.x) * u.out_size.x + abs(dir.y) * u.out_size.y);
        let t = clamp(dot(px - u.out_size * 0.5, dir) / max(2.0 * half_len, 1e-3) + 0.5, 0.0, 1.0);
        if (t < 0.52) {
            col = mix(u.color_a.rgb, u.color_b.rgb, t / 0.52);
        } else {
            col = mix(u.color_b.rgb, u.color_c.rgb, (t - 0.52) / 0.48);
        }
        // Triangular IGN dither on 8-bit outputs to eliminate banding; 16-bit targets stay noise-free.
        if (u.cursor_vel.z < 0.5) {
            let n1 = ign(px, u.backdrop_params.w);
            let n2 = ign(px + vec2<f32>(17.0, 31.0), u.backdrop_params.w);
            col = col + vec3<f32>((n1 + n2 - 1.0) / 255.0);
        }
    }
    if (u.backdrop_params.y > 0.5) {
        col = halftone(px, col);
    }
    return clamp(col, vec3<f32>(0.0), vec3<f32>(1.0));
}

struct Camera {
    scale: f32,
    focus: vec2<f32>,
};

fn screen_cover_factor() -> vec2<f32> {
    if (u.shadow_params.w < 0.5) {
        return vec2<f32>(1.0, 1.0);
    }
    let tex_dims = max(vec2<f32>(textureDimensions(frame_tex)), vec2<f32>(1.0));
    let tex_aspect = tex_dims.x / tex_dims.y;
    let box_aspect = u.frame_rect.z / max(u.frame_rect.w, 1.0);
    var cover = vec2<f32>(1.0, 1.0);
    if (tex_aspect > box_aspect) {
        cover.x = box_aspect / tex_aspect;
    } else {
        cover.y = tex_aspect / box_aspect;
    }
    return cover;
}

// Camera at shutter offset f (-0.5..0.5 of a frame), with the same focus clamp as the preview.
fn camera_at(f: f32) -> Camera {
    var cam: Camera;
    cam.scale = max(1.0, u.cam_params.x + u.vel_params.z * f);
    let cover = screen_cover_factor();
    let half_extent = (vec2<f32>(0.5) * cover) / cam.scale;
    let center = u.cam_params.yz + u.vel_params.xy * f;
    cam.focus = clamp(center, half_extent, vec2<f32>(1.0) - half_extent);
    return cam;
}

fn source_uv(local_uv: vec2<f32>, cam: Camera) -> vec2<f32> {
    let cover = screen_cover_factor();
    return clamp((local_uv - vec2<f32>(0.5)) * cover / cam.scale + cam.focus, vec2<f32>(0.0), vec2<f32>(1.0));
}

// 9-tap bilinear-optimized Catmull-Rom bicubic filter for razor-sharp zoomed/scaled UI & code text.
fn sample_screen_bicubic(uv: vec2<f32>) -> vec3<f32> {
    let tex_size = vec2<f32>(textureDimensions(frame_tex));
    let unscaled = u.cam_params.x <= 1.01
        && u.shadow_params.w < 0.5
        && abs(u.frame_rect.z - tex_size.x) < 1.0
        && abs(u.frame_rect.w - tex_size.y) < 1.0;
    if (tex_size.x <= 4.0 || tex_size.y <= 4.0 || unscaled) {
        return textureSampleLevel(frame_tex, frame_samp, uv, 0.0).rgb;
    }
    let inv_size = vec2<f32>(1.0) / tex_size;
    let sample_pos = uv * tex_size;
    let tex_pos1 = floor(sample_pos - vec2<f32>(0.5)) + vec2<f32>(0.5);
    let f = sample_pos - tex_pos1;

    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = vec2<f32>(1.0) + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);

    let w12 = w1 + w2;
    let offset12 = w2 / max(w12, vec2<f32>(1e-5));

    let p0 = clamp((tex_pos1 - vec2<f32>(1.0)) * inv_size, vec2<f32>(0.0), vec2<f32>(1.0));
    let p3 = clamp((tex_pos1 + vec2<f32>(2.0)) * inv_size, vec2<f32>(0.0), vec2<f32>(1.0));
    let p12 = clamp((tex_pos1 + offset12) * inv_size, vec2<f32>(0.0), vec2<f32>(1.0));

    var result = vec3<f32>(0.0);
    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p0.x, p0.y), 0.0).rgb * (w0.x * w0.y);
    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p12.x, p0.y), 0.0).rgb * (w12.x * w0.y);
    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p3.x, p0.y), 0.0).rgb * (w3.x * w0.y);

    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p0.x, p12.y), 0.0).rgb * (w0.x * w12.y);
    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p12.x, p12.y), 0.0).rgb * (w12.x * w12.y);
    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p3.x, p12.y), 0.0).rgb * (w3.x * w12.y);

    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p0.x, p3.y), 0.0).rgb * (w0.x * w3.y);
    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p12.x, p3.y), 0.0).rgb * (w12.x * w3.y);
    result = result + textureSampleLevel(frame_tex, frame_samp, vec2<f32>(p3.x, p3.y), 0.0).rgb * (w3.x * w3.y);

    return clamp(result, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_screen_zoomed(local_uv: vec2<f32>, px: vec2<f32>) -> vec3<f32> {
    // 180 degree shutter: the exposure spans half of the frame-to-frame camera motion.
    let shutter = 0.5;
    let base_uv = source_uv(local_uv, camera_at(0.0));
    let uv_open = source_uv(local_uv, camera_at(-0.5 * shutter));
    let uv_close = source_uv(local_uv, camera_at(0.5 * shutter));
    let streak_px = length((uv_close - uv_open) * max(1.0, u.cam_params.x) * u.frame_rect.zw);
    if (streak_px < 0.75) {
        return sample_screen_bicubic(base_uv);
    }
    var acc = vec3<f32>(0.0);
    let samples = 16;
    // Per-pixel IGN phase jitter eliminates discrete ghosting steps on fast zooms/pans.
    let jitter = ign(px, u.backdrop_params.w) - 0.5;
    for (var i = 0; i < samples; i = i + 1) {
        let f = (((f32(i) + 0.5 + jitter) / f32(samples)) - 0.5) * shutter;
        acc = acc + textureSampleLevel(frame_tex, frame_samp, source_uv(local_uv, camera_at(f)), 0.0).rgb;
    }
    return acc / f32(samples);
}

fn apply_video_masks(src_uv: vec2<f32>, base_col: vec3<f32>) -> vec3<f32> {
    let count = i32(u.mask_count.x + 0.5);
    if (count <= 0) {
        return base_col;
    }
    var col = base_col;
    let has_highlight = u.mask_count.y > 0.5;
    var inside_highlight = false;
    let dims = max(vec2<f32>(textureDimensions(frame_tex)), vec2<f32>(1.0));
    let inv_dims = vec2<f32>(1.0) / dims;
    let limit = min(count, 8);
    for (var i = 0; i < limit; i = i + 1) {
        let r = u.mask_rects[i];
        let st = u.mask_styles[i];
        let in_box = src_uv.x >= r.x && src_uv.x <= r.x + r.z && src_uv.y >= r.y && src_uv.y <= r.y + r.w;
        if (st.x > 0.5) {
            if (in_box) {
                inside_highlight = true;
            }
            continue;
        }
        if (!in_box) {
            continue;
        }
        let op = clamp(st.z, 0.0, 1.0);
        if (st.y > 1.5) {
            // Solid redaction fill
            col = mix(col, vec3<f32>(0.06, 0.06, 0.08), op);
        } else if (st.y > 0.5) {
            // Crisp mosaic pixelation (~20px blocks)
            let cell = max(dims / 20.0, vec2<f32>(4.0));
            let snapped = (floor(src_uv * cell) + vec2<f32>(0.5)) / cell;
            let pix = textureSampleLevel(frame_tex, frame_samp, clamp(snapped, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
            col = mix(col, pix, op);
        } else {
            // Multi-ring privacy blur
            var acc = vec3<f32>(0.0);
            let step_uv = inv_dims * 10.0;
            for (var oy = -1; oy <= 1; oy = oy + 1) {
                for (var ox = -1; ox <= 1; ox = ox + 1) {
                    let tap = clamp(src_uv + vec2<f32>(f32(ox), f32(oy)) * step_uv, vec2<f32>(0.0), vec2<f32>(1.0));
                    acc = acc + textureSampleLevel(frame_tex, frame_samp, tap, 0.0).rgb;
                }
            }
            col = mix(col, acc / 9.0, op);
        }
    }
    if (has_highlight && !inside_highlight) {
        col = col * 0.28;
    }
    return col;
}

const ARROW_POLY = array<vec2<f32>, 7>(
    vec2<f32>(0.0, 0.0),
    vec2<f32>(0.0, 20.0),
    vec2<f32>(5.2, 15.2),
    vec2<f32>(8.8, 23.0),
    vec2<f32>(12.2, 21.5),
    vec2<f32>(8.6, 13.8),
    vec2<f32>(15.2, 13.8),
);

// Signed distance to the preview's arrow cursor (drawCursor in composite.ts), tip at the origin.
fn sd_arrow(p: vec2<f32>) -> f32 {
    var d = dot(p - ARROW_POLY[0], p - ARROW_POLY[0]);
    var s = 1.0;
    var j = 6;
    for (var i = 0; i < 7; i = i + 1) {
        let vi = ARROW_POLY[i];
        let vj = ARROW_POLY[j];
        let e = vj - vi;
        let w = p - vi;
        let b = w - e * clamp(dot(w, e) / max(dot(e, e), 1e-6), 0.0, 1.0);
        d = min(d, dot(b, b));
        let c = vec3<bool>((p.y >= vi.y), (p.y < vj.y), (e.x * w.y > e.y * w.x));
        if (all(c) || all(!c)) {
            s = -s;
        }
        j = i;
    }
    return s * sqrt(d);
}

// Pointing-hand cursor SDF (hotspot near top of index finger).
fn sd_pointer(p: vec2<f32>) -> f32 {
    let index_finger = sd_segment(p, vec2<f32>(0.0, 2.2), vec2<f32>(0.0, 12.0)) - 2.1;
    let mid_finger = sd_segment(p, vec2<f32>(4.2, 8.2), vec2<f32>(4.2, 13.0)) - 1.9;
    let ring_finger = sd_segment(p, vec2<f32>(8.0, 9.2), vec2<f32>(8.0, 13.5)) - 1.8;
    let pinky = sd_segment(p, vec2<f32>(11.4, 10.6), vec2<f32>(11.4, 14.5)) - 1.6;
    let thumb = sd_segment(p, vec2<f32>(-4.5, 11.5), vec2<f32>(-1.0, 16.0)) - 2.0;
    let palm = sd_rounded_box(p - vec2<f32>(4.4, 16.2), vec2<f32>(7.2, 5.4), 3.6);
    return min(min(min(index_finger, mid_finger), min(ring_finger, pinky)), min(thumb, palm));
}

// Crisp text I-beam cursor SDF (hotspot at center).
fn sd_ibeam(p: vec2<f32>) -> f32 {
    let stem = sd_segment(p, vec2<f32>(0.0, -9.5), vec2<f32>(0.0, 9.5)) - 1.05;
    let top_bar = sd_segment(p, vec2<f32>(-4.2, -9.5), vec2<f32>(4.2, -9.5)) - 0.95;
    let bot_bar = sd_segment(p, vec2<f32>(-4.2, 9.5), vec2<f32>(4.2, 9.5)) - 0.95;
    return min(stem, min(top_bar, bot_bar));
}

fn sd_cursor_shape(p: vec2<f32>, shape: f32) -> f32 {
    if (shape > 1.5 && shape < 2.5) {
        return sd_ibeam(p);
    }
    if (shape > 0.5 && shape < 1.5) {
        return sd_pointer(p);
    }
    return sd_arrow(p);
}

fn draw_single_cursor(px: vec2<f32>, tip: vec2<f32>, size: f32, opacity: f32, shape: f32, base: vec3<f32>) -> vec3<f32> {
    var col = base;
    if (shape > 2.5) {
        // Minimal translucent spotlight dot + crisp halo ring
        let dist = length(px - tip);
        let r = 9.0 * size;
        let fill = clamp(r - dist + 0.5, 0.0, 1.0);
        let ring = clamp(1.35 * size - abs(dist - r) + 0.5, 0.0, 1.0);
        col = mix(col, vec3<f32>(0.08, 0.08, 0.10), fill * 0.42 * opacity);
        col = mix(col, vec3<f32>(1.0), ring * 0.92 * opacity);
        let core = clamp(2.6 * size - dist + 0.5, 0.0, 1.0);
        col = mix(col, vec3<f32>(1.0), core * opacity);
        return col;
    }
    let shadow_d = sd_cursor_shape((px - tip - vec2<f32>(0.0, 1.5 * size)) / size, shape) * size;
    col = mix(col, vec3<f32>(0.0), blurred_edge(shadow_d, 3.0 * size) * 0.35 * opacity);
    let d = sd_cursor_shape((px - tip) / size, shape) * size;
    let fill = clamp(0.5 - d, 0.0, 1.0);
    col = mix(col, vec3<f32>(10.0) / 255.0, fill * opacity);
    let stroke = clamp(0.5 - (abs(d) - 0.8 * size), 0.0, 1.0);
    col = mix(col, vec3<f32>(1.0), stroke * opacity);
    return col;
}

fn draw_cursor(px: vec2<f32>, tip: vec2<f32>, vel_px: vec2<f32>, size: f32, opacity: f32, shape: f32, base: vec3<f32>) -> vec3<f32> {
    let speed = length(vel_px);
    if (speed < 6.0) {
        return draw_single_cursor(px, tip, size, opacity, shape, base);
    }
    let clamped_vel = vel_px * min(1.0, 42.0 / speed);
    let jitter = ign(px, u.backdrop_params.w);
    var acc = vec3<f32>(0.0);
    let taps = 5;
    for (var i = 0; i < taps; i = i + 1) {
        let t = ((f32(i) + jitter) / f32(taps)) * 0.45;
        let sample_tip = tip - clamped_vel * t;
        acc = acc + draw_single_cursor(px, sample_tip, size, opacity, shape, base);
    }
    return acc / f32(taps);
}

fn browser_chrome(px: vec2<f32>) -> vec3<f32> {
    let h = u.browser_bar_height;
    let rel = px - vec2<f32>(u.frame_rect.x, u.frame_rect.y - h);
    let light = dot(u.color_a.rgb, vec3<f32>(0.2126, 0.7152, 0.0722)) > 0.65;
    let base = select(vec3<f32>(28.0, 28.0, 31.0), vec3<f32>(235.0, 235.0, 239.0), light) / 255.0;
    let tint = vec3<f32>(select(1.0, 0.0, light));
    var color = mix(base, tint, 0.08 * clamp(rel.y - h + 1.0, 0.0, 1.0));
    let pill_h = h * 0.56;
    let pill_w = min(u.frame_rect.z * 0.42, pill_h * 18.0);
    let pill_dist = sd_rounded_box(
        rel - vec2<f32>(u.frame_rect.z * 0.5, h * 0.5),
        vec2<f32>(pill_w, pill_h) * 0.5,
        pill_h * 0.5,
    );
    color = mix(color, tint, clamp(0.5 - pill_dist, 0.0, 1.0) * 0.07);
    let r = h * 0.13;
    let start = max(h * 0.62, u.cam_params.w * 0.7);
    const LIGHTS = array<vec3<f32>, 3>(
        vec3<f32>(255.0, 95.0, 87.0),
        vec3<f32>(254.0, 188.0, 46.0),
        vec3<f32>(40.0, 200.0, 64.0),
    );
    for (var i = 0u; i < 3u; i += 1u) {
        let c = vec2<f32>(start + f32(i) * r * 3.4, h * 0.5);
        color = mix(color, LIGHTS[i] / 255.0, disc(rel, c, r));
    }
    return color;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let px = in.uv * u.out_size;
    var color = sample_backdrop(px);

    let bar_half = vec2<f32>(0.0, u.browser_bar_height * 0.5);
    let f_center = u.frame_rect.xy + u.frame_rect.zw * 0.5 - bar_half;
    let f_half = u.frame_rect.zw * 0.5 + bar_half;
    let radius = u.cam_params.w;

    // Optional subtle 3D perspective tilt driven by frame tilt strength and camera focus offset.
    let tilt = clamp(u.vel_params.w, 0.0, 1.0);
    var eval_px = px;
    if (tilt > 0.001) {
        let cam0 = camera_at(0.0);
        let focus_off = (cam0.focus - vec2<f32>(0.5)) * clamp(cam0.scale - 1.0, 0.0, 1.5);
        let norm = (px - f_center) / max(f_half, vec2<f32>(1.0));
        let persp = 1.0 + tilt * (0.045 * norm.y - 0.055 * focus_off.x * norm.x - 0.045 * focus_off.y * norm.y);
        eval_px = f_center + (px - f_center) / max(persp, 0.78);
    }

    // Analytic Gaussian drop shadow, as the preview's canvas shadow on the frame.
    if (u.shadow_params.x > 0.0) {
        let d_shadow = sd_rounded_box(eval_px - (f_center + vec2<f32>(0.0, u.shadow_params.z)), f_half, radius);
        let shadow_a = blurred_edge(d_shadow, u.shadow_params.y) * u.shadow_params.x;
        color = mix(color, vec3<f32>(0.0), shadow_a * u.scene_alpha);
    }

    // Screen frame with crisp AA rounded corners over the preview's black underlay
    let d_frame = sd_rounded_box(eval_px - f_center, f_half, radius);
    let frame_alpha = 1.0 - smoothstep(-0.75, 0.75, d_frame);
    if (frame_alpha > 0.001 && eval_px.y < u.frame_rect.y && u.browser_bar_height > 0.0) {
        color = mix(color, browser_chrome(eval_px), frame_alpha * u.scene_alpha);
    } else if (frame_alpha > 0.001) {
        color = mix(color, vec3<f32>(0.0), frame_alpha * u.scene_alpha);
        let local_uv = (eval_px - u.frame_rect.xy) / u.frame_rect.zw;
        var screen_col = sample_screen_zoomed(local_uv, eval_px);

        // Cursor position and size in zoomed/cover-cropped frame space.
        let cam = camera_at(0.0);
        let src_uv_now = source_uv(local_uv, cam);
        screen_col = apply_video_masks(src_uv_now, screen_col);
        let cover = screen_cover_factor();
        let cur_local = (u.cursor_params.xy - cam.focus) * (vec2<f32>(cam.scale) / max(cover, vec2<f32>(1e-4))) + vec2<f32>(0.5, 0.5);
        let cur_px = u.frame_rect.xy + cur_local * u.frame_rect.zw;
        let cur_vel_px = u.cursor_vel.xy * (vec2<f32>(cam.scale) / max(cover, vec2<f32>(1e-4))) * u.frame_rect.zw;
        let unit = min(u.frame_rect.z, u.frame_rect.w) / 1080.0 * cam.scale;

        // Expanding click ripple
        let rp = u.cursor_fx.z;
        if (rp >= 0.0 && rp <= 1.0) {
            let eased = 1.0 - pow(1.0 - rp, 3.0);
            let ring_r = (8.0 + eased * 26.0) * unit * u.cursor_params.z;
            let dist = length(eval_px - cur_px);
            let fill_mask = clamp(ring_r - dist + 0.5, 0.0, 1.0);
            let ring_mask = clamp(unit - abs(dist - ring_r) + 0.5, 0.0, 1.0);
            let fade = 1.0 - rp;
            screen_col = mix(screen_col, vec3<f32>(1.0), fill_mask * fade * 0.14);
            screen_col = mix(screen_col, vec3<f32>(1.0), ring_mask * fade * 0.85);
        }

        // Shape-aware vector cursor with fast-flick motion blur (suppressed when cursor_baked_in = true)
        let opacity = u.cursor_fx.y;
        if (u.cursor_params.w > 0.5 && opacity > 0.01) {
            let size = unit * 1.45 * u.cursor_params.z * u.cursor_fx.x;
            if (size > 0.01) {
                screen_col = draw_cursor(eval_px, cur_px, cur_vel_px, size, opacity, u.cursor_fx.w, screen_col);
            }
        }

        // Subtle rim specular highlight when 3D tilt is enabled
        if (tilt > 0.001) {
            let rim = clamp(1.0 - abs(d_frame + 0.75), 0.0, 1.0);
            screen_col = mix(screen_col, vec3<f32>(1.0), rim * 0.14 * tilt);
        }

        color = mix(color, screen_col, frame_alpha * u.scene_alpha);
    }

    let wc_opacity = clamp(u.webcam_fx.x, 0.0, 1.0);
    if (u.webcam_flags.x > 0.5 && wc_opacity > 0.001) {
        let half_size = u.webcam_rect.zw * 0.5;
        let rel = px - (u.webcam_rect.xy + half_size);
        let radius_wc = min(u.webcam_crop.w, min(half_size.x, half_size.y));
        let shadow_dist = sd_rounded_box(rel - vec2<f32>(0.0, 8.0), half_size, radius_wc);
        color *= 1.0 - u.scene_alpha * wc_opacity * u.webcam_crop.z * (1.0 - smoothstep(-24.0, 24.0, shadow_dist));
        let dist = sd_rounded_box(rel, half_size, radius_wc);
        let coverage = clamp(0.5 - dist, 0.0, 1.0);
        if (coverage > 0.0) {
            let zoom = max(u.webcam_flags.w, 1e-4);
            let wc_size = max(u.webcam_rect.zw, vec2<f32>(1e-4));
            var local = (rel / wc_size - u.webcam_crop.xy * (zoom - 1.0)) / zoom;
            if (u.webcam_flags.y > 0.5) { local.x = -local.x; }
            let dims = max(vec2<f32>(textureDimensions(webcam_tex)), vec2<f32>(1.0));
            let box_aspect = wc_size.x / wc_size.y;
            let tex_aspect = dims.x / dims.y;
            var fit = vec2<f32>(1.0, 1.0);
            if (tex_aspect > box_aspect) {
                fit.x = box_aspect / tex_aspect;
            } else {
                fit.y = tex_aspect / box_aspect;
            }
            let half_uv = fit * 0.5 - vec2<f32>(0.5) / dims;
            let uv = vec2<f32>(0.5) + clamp(local * fit, -max(half_uv, vec2<f32>(0.0)), max(half_uv, vec2<f32>(0.0)));
            var camera = textureSampleLevel(webcam_tex, frame_samp, uv, 0.0);
            // Optional soft edge/background vignette blur around speaker perimeter
            let bg_blur = clamp(u.webcam_fx.y, 0.0, 1.0);
            if (bg_blur > 0.01) {
                let radial = length((rel / half_size) * vec2<f32>(1.0, 0.85));
                let edge_mask = smoothstep(0.55, 1.05, radial) * bg_blur;
                if (edge_mask > 0.01) {
                    let rad_uv = vec2<f32>(bg_blur * 0.018);
                    var bacc = camera.rgb;
                    bacc = bacc + textureSampleLevel(webcam_tex, frame_samp, clamp(uv + vec2<f32>(rad_uv.x, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
                    bacc = bacc + textureSampleLevel(webcam_tex, frame_samp, clamp(uv - vec2<f32>(rad_uv.x, 0.0), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
                    bacc = bacc + textureSampleLevel(webcam_tex, frame_samp, clamp(uv + vec2<f32>(0.0, rad_uv.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
                    bacc = bacc + textureSampleLevel(webcam_tex, frame_samp, clamp(uv - vec2<f32>(0.0, rad_uv.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
                    camera = vec4<f32>(mix(camera.rgb, bacc * 0.2, edge_mask), camera.a);
                }
            }
            let face_alpha = coverage * u.scene_alpha * wc_opacity;
            color = mix(color, vec3<f32>(21.0, 21.0, 23.0) / 255.0, face_alpha);
            color = mix(color, camera.rgb, camera.a * face_alpha);
            let rim = coverage - clamp(0.5 - (dist + 1.5), 0.0, 1.0);
            color = mix(color, vec3<f32>(1.0), rim * 0.22 * u.webcam_flags.z * u.scene_alpha * wc_opacity);
        }
    }
    let dip_black = clamp(u.webcam_fx.z, 0.0, 1.0);
    if (dip_black > 0.001) {
        color = mix(color, vec3<f32>(0.0), dip_black);
    }
    if (u.hud_alpha > 0.0) {
        let uv = (px - u.hud_rect.xy) / max(u.hud_rect.zw, vec2<f32>(1e-4));
        if (all(uv >= vec2<f32>(0.0)) && all(uv < vec2<f32>(1.0))) {
            // The pill texture stores premultiplied RGBA so filtered edges stay clean.
            let pill = textureSampleLevel(hud_tex, frame_samp, uv, 0.0);
            color = color * (1.0 - pill.a * u.hud_alpha) + pill.rgb * u.hud_alpha;
        }
    }
    if (u.caption_alpha > 0.0) {
        let uv = (px - u.caption_rect.xy) / max(u.caption_rect.zw, vec2<f32>(1e-4));
        if (all(uv >= vec2<f32>(0.0)) && all(uv < vec2<f32>(1.0))) {
            let cap = textureSampleLevel(caption_tex, frame_samp, uv, 0.0);
            color = color * (1.0 - cap.a * u.caption_alpha) + cap.rgb * u.caption_alpha;
        }
    }
    return vec4<f32>(color, 1.0);
}
