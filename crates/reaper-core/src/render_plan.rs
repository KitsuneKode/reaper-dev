//! One description of an export that the GPU export (`reaper-render`) and the ffmpeg
//! fallback both read: which source moment each output frame shows, the part of the
//! recording it shows after reframing and zoom, where the cursor is drawn, the camera's
//! reads, and which effects the fallback cannot draw.

use std::path::Path;

use reaper_scene::{
    camera_runs, evaluate_frame, evaluate_transition, CameraPath, CameraRun, CursorTrack,
    EditDecisionList, EvaluatedFrame, FramePlan, ReframeTrack, SceneCursorSample, SceneZoom,
    TransitionFx,
};
use serde::Serialize;

use crate::format::{self, Layout};
use crate::project::VideoProject;
use crate::telemetry::{TelemetrySidecar, ZoomKeyframe};

/// Cursor size at 1080 output pixels of frame height, before cursor scale and zoom.
const CURSOR_UNIT_SIZE: f64 = 1.45;

pub struct RenderPlan {
    pub fps: u32,
    pub edl: EditDecisionList,
    pub frames: FramePlan,
    pub layout: Layout,
    pub camera_runs: Vec<CameraRun>,
    pub cursor: CursorTrack,
    camera: CameraPath,
    reframe: ReframeTrack,
    transition: String,
    smooth_cursor: bool,
    draw_cursor: bool,
    cursor_scale: f64,
    cursor_shape: Option<u8>,
    click_ripples: bool,
}

/// What one output frame shows.
#[derive(Debug, Clone, Copy)]
pub struct PlannedFrame {
    pub index: u64,
    pub speed: f64,
    pub ev: EvaluatedFrame,
    /// The reframe crop `[left, top, width, height]` of the recording, before zoom.
    pub view: [f64; 4],
    pub fx: TransitionFx,
}

/// The cursor as it lands on the frame: tip in frame pixels, its size and look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorPose {
    pub tip: [f64; 2],
    /// Motion over one output frame, in frame pixels.
    pub vel: [f64; 2],
    /// Frame pixels per 1080th of the frame height, zoom included.
    pub unit: f64,
    pub cursor_scale: f64,
    pub click_scale: f64,
    pub opacity: f64,
    pub shape: u8,
    /// False when the recording already shows the pointer; a click ripple still draws.
    pub draw: bool,
    pub ripple: Option<f64>,
}

impl CursorPose {
    pub fn size(&self) -> f64 {
        self.unit * CURSOR_UNIT_SIZE * self.cursor_scale * self.click_scale
    }
}

/// An effect the ffmpeg fallback leaves out, named for the person exporting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FallbackGap {
    pub id: &'static str,
    pub label: &'static str,
}

pub fn scene_zooms(zooms: &[ZoomKeyframe]) -> Vec<SceneZoom> {
    zooms
        .iter()
        .map(|z| SceneZoom {
            id: z.id.clone(),
            start_ms: z.start_ms,
            end_ms: z.end_ms,
            target_x: z.target_x,
            target_y: z.target_y,
            scale: z.scale,
            easing: format!("{:?}", z.easing).to_lowercase(),
            instant: z.instant,
        })
        .collect()
}

/// The project's cursor telemetry, inline or from its sidecar file.
pub fn telemetry_of(project: &VideoProject) -> Option<TelemetrySidecar> {
    if let Some(t) = &project.telemetry {
        return Some(t.clone());
    }
    let path = crate::project::owned_media_path(project.telemetry_path.as_deref()?)?;
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn cursor_samples(telemetry: Option<&TelemetrySidecar>) -> Vec<SceneCursorSample> {
    telemetry
        .map(|t| {
            t.samples
                .iter()
                .map(|s| SceneCursorSample {
                    t_ms: s.t_ms,
                    x: s.x,
                    y: s.y,
                    clicked: s.clicked && s.button.as_deref() != Some("dwell"),
                    shape: s.shape.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn project_edl(project: &VideoProject) -> EditDecisionList {
    EditDecisionList::build_with_ramps(
        project.trim.start_ms,
        project.trim.end_ms,
        &project.trim.cuts,
        project.trim.speed,
        &project.trim.speed_ramps,
    )
}

impl RenderPlan {
    pub fn new(
        project: &VideoProject,
        layout: Layout,
        fps: u32,
        telemetry: Option<&TelemetrySidecar>,
    ) -> Self {
        let edl = project_edl(project);
        let frames = FramePlan::new(&edl, fps);
        let zooms = scene_zooms(&project.zooms);
        let cursor = CursorTrack::new(cursor_samples(telemetry));
        let reframe = ReframeTrack::build(
            project.trim.start_ms,
            project.trim.end_ms,
            &zooms,
            cursor.samples(),
            layout.view,
        );
        let camera_runs = camera_runs(project.camera_sync.as_ref(), &frames);
        Self {
            fps,
            camera_runs,
            camera: CameraPath::new(&zooms),
            draw_cursor: !project.cursor_baked_in && !cursor.is_empty(),
            cursor,
            reframe,
            transition: project.transition.clone(),
            smooth_cursor: project.smooth_cursor,
            cursor_scale: project.cursor_scale,
            cursor_shape: match project.cursor_style.as_str() {
                "default" | "" => None,
                other => Some(reaper_scene::cursor_shape_id(other)),
            },
            click_ripples: project.click_ripples,
            edl,
            frames,
            layout,
        }
    }

    pub fn total_frames(&self) -> u64 {
        self.frames.total_frames
    }

    /// True when any frame can show a cursor or a click ripple.
    pub fn draws_cursor(&self) -> bool {
        !self.cursor.is_empty() && (self.draw_cursor || self.click_ripples)
    }

    /// Output frame `index`. At an exact cut the frame belongs to the incoming segment.
    pub fn frame(&self, index: u64) -> PlannedFrame {
        let segs = &self.frames.segments;
        let at = segs
            .partition_point(|s| s.end_frame <= index)
            .min(segs.len().saturating_sub(1));
        let seg = &segs[at];
        let segment = EditDecisionList {
            segments_ms: vec![(seg.start_ms, seg.end_ms)],
            timed_segments: vec![(seg.start_ms, seg.end_ms, seg.speed)],
            speed: seg.speed,
            output_duration_ms: self.edl.output_duration_ms,
        };
        let local_out_ms =
            (index as f64 * 1000.0 / f64::from(self.fps) - seg.out_start_ms).max(0.0);
        let ev = evaluate_frame(
            &segment,
            &self.camera,
            &self.cursor,
            self.smooth_cursor,
            local_out_ms,
        );
        PlannedFrame {
            index,
            speed: seg.speed,
            view: self.reframe.view_rect(ev.source_t_ms, self.layout.view),
            fx: evaluate_transition(&self.edl, ev.source_t_ms, &self.transition),
            ev,
        }
    }

    /// Where the cursor lands in frame `f`, as the compositor draws it.
    pub fn cursor_pose(&self, f: &PlannedFrame) -> Option<CursorPose> {
        if self.cursor.is_empty() {
            return None;
        }
        let (scale, focus) = f.camera();
        let [u0, v0, vw, vh] = f.view;
        let (fw, fh) = (self.layout.frame.w, self.layout.frame.h);
        let local = |x: f64, y: f64| {
            [
                ((x - u0) / vw - focus[0]) * scale + 0.5,
                ((y - v0) / vh - focus[1]) * scale + 0.5,
            ]
        };
        let tip = local(f.ev.cursor_x, f.ev.cursor_y);
        let per_frame = f.speed / f64::from(self.fps.max(1));
        let unit = fh / 1080.0 * scale;
        Some(CursorPose {
            tip: [tip[0] * fw, tip[1] * fh],
            vel: [
                f.ev.cursor_vel_x / vw * per_frame * scale * fw,
                f.ev.cursor_vel_y / vh * per_frame * scale * fh,
            ],
            unit,
            cursor_scale: self.cursor_scale,
            click_scale: f.ev.cursor_click_scale,
            opacity: f.ev.cursor_opacity,
            shape: self.cursor_shape.unwrap_or(f.ev.cursor_shape),
            draw: self.draw_cursor,
            ripple: f.ev.ripple_progress.filter(|_| self.click_ripples),
        })
    }
}

impl PlannedFrame {
    /// Zoom inside the reframe crop: `(scale, focus)` with the focus kept far enough from
    /// the edges that the zoomed view never leaves the recording.
    pub fn camera(&self) -> (f64, [f64; 2]) {
        let [u0, v0, vw, vh] = self.view;
        let scale = (self.ev.scale * self.fx.zoom_boost).max(1.0);
        let half = 0.5 / scale;
        let focus = [
            ((self.ev.center_x - u0) / vw).clamp(half, 1.0 - half),
            ((self.ev.center_y - v0) / vh).clamp(half, 1.0 - half),
        ];
        (scale, focus)
    }

    /// The part of the recording the frame shows, `[left, top, width, height]` in 0..1.
    pub fn visible_rect(&self) -> [f64; 4] {
        let [u0, v0, vw, vh] = self.view;
        let (scale, focus) = self.camera();
        let half = 0.5 / scale;
        [
            u0 + (focus[0] - half) * vw,
            v0 + (focus[1] - half) * vh,
            vw / scale,
            vh / scale,
        ]
    }
}

/// Effects in `project` the ffmpeg fallback does not draw. Empty means both exporters
/// produce the same picture.
pub fn fallback_gaps(
    project: &VideoProject,
    telemetry: Option<&TelemetrySidecar>,
) -> Vec<FallbackGap> {
    let mut gaps = Vec::new();
    let mut gap = |id, label| gaps.push(FallbackGap { id, label });
    if project.frame.tilt > 0.001
        || project.frame.pitch.abs() > 0.05
        || project.frame.yaw.abs() > 0.05
        || project.frame.roll.abs() > 0.05
    {
        gap("tilt", "3D tilt");
    }
    if project.backdrop.halftone {
        gap("halftone", "Halftone backdrop");
    }
    if project.show_keystrokes && telemetry.is_some_and(|t| !t.keystrokes.is_empty()) {
        gap("keystrokes", "Keystroke overlay");
    }
    let webcam = &project.webcam;
    let camera_shown = webcam.enabled
        && project
            .webcam_path
            .as_deref()
            .is_some_and(|p| Path::new(p).is_file());
    if camera_shown {
        if !webcam.keyframes.is_empty() || (webcam.auto_shrink_on_zoom && !project.zooms.is_empty())
        {
            gap("camera-motion", "Camera bubble moving or resizing");
        }
        if webcam.border {
            gap("camera-border", "Camera border");
        }
        if webcam.crop_zoom > 1.001 {
            gap("camera-crop", "Camera crop zoom");
        }
        if webcam.bg_blur > 0.001 {
            gap("camera-blur", "Camera background blur");
        }
    }
    gaps
}

/// Browser bar height in output pixels for a frame `frame_w` wide.
pub fn browser_bar_height(frame_w: f64) -> f64 {
    (frame_w * format::BROWSER_BAR_RATIO).round()
}
