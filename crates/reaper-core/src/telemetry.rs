use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EasingStyle {
    Quick,
    #[default]
    Smooth,
    Mellow,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CursorSample {
    pub t_ms: u64,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub clicked: bool,
    #[serde(default)]
    pub button: Option<String>,
    #[serde(default)]
    pub monitor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KeystrokeEvent {
    pub t_ms: u64,
    pub label: String,
}

fn default_follow_cursor() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ZoomKeyframe {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub target_x: f64,
    pub target_y: f64,
    pub scale: f64,
    pub easing: EasingStyle,
    #[serde(default)]
    pub auto: bool,
    #[serde(default = "default_follow_cursor")]
    pub follow_cursor: bool,
    #[serde(default)]
    pub instant: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TelemetrySidecar {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub samples: Vec<CursorSample>,
    pub keystrokes: Vec<KeystrokeEvent>,
}

pub fn smooth_cursor_samples(samples: &[CursorSample], stiffness: f64) -> Vec<CursorSample> {
    if samples.len() <= 2 {
        return samples.to_vec();
    }
    let omega = stiffness.clamp(4.0, 40.0);
    let mut out = Vec::with_capacity(samples.len());
    let mut x = samples[0].x;
    let mut y = samples[0].y;
    let mut vx = 0.0;
    let mut vy = 0.0;
    out.push(samples[0].clone());

    for i in 1..samples.len() {
        let switched = match (&samples[i - 1].monitor, &samples[i].monitor) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        if switched {
            x = samples[i].x.clamp(0.0, 1.0);
            y = samples[i].y.clamp(0.0, 1.0);
            vx = 0.0;
            vy = 0.0;
        } else {
            let dt = ((samples[i].t_ms.saturating_sub(samples[i - 1].t_ms)) as f64 / 1000.0)
                .clamp(0.001, 0.1);
            let ax = omega * omega * (samples[i].x - x) - 2.0 * omega * vx;
            let ay = omega * omega * (samples[i].y - y) - 2.0 * omega * vy;
            vx += ax * dt;
            vy += ay * dt;
            x = (x + vx * dt).clamp(0.0, 1.0);
            y = (y + vy * dt).clamp(0.0, 1.0);
        }
        out.push(CursorSample {
            t_ms: samples[i].t_ms,
            x,
            y,
            clicked: samples[i].clicked,
            button: samples[i].button.clone(),
            monitor: samples[i].monitor.clone(),
            shape: samples[i].shape.clone(),
        });
    }
    out
}

pub fn generate_auto_zooms(
    samples: &[CursorSample],
    duration_ms: u64,
    default_scale: f64,
) -> Vec<ZoomKeyframe> {
    generate_auto_zooms_with_switches(samples, duration_ms, default_scale, &[])
}

fn monitor_window_at(
    t_ms: u64,
    duration_ms: u64,
    switches: &[crate::project::MonitorSwitch],
) -> (u64, u64) {
    if switches.is_empty() {
        return (0, duration_ms);
    }
    let mut start = 0u64;
    let mut end = duration_ms;
    for sw in switches {
        if sw.t_ms <= t_ms {
            start = start.max(sw.t_ms);
        } else {
            end = end.min(sw.t_ms);
        }
    }
    (start, end)
}

pub fn generate_auto_zooms_with_switches(
    samples: &[CursorSample],
    duration_ms: u64,
    default_scale: f64,
    monitor_switches: &[crate::project::MonitorSwitch],
) -> Vec<ZoomKeyframe> {
    let clicks: Vec<&CursorSample> = samples
        .iter()
        .filter(|s| {
            s.clicked
                && !matches!(
                    s.button.as_deref(),
                    Some("dwell") | Some("middle") | Some("wheel")
                )
                && duration_ms.saturating_sub(s.t_ms) >= 1000
        })
        .collect();
    if clicks.is_empty() {
        return Vec::new();
    }
    let scale = default_scale.clamp(1.2, 4.0);
    let max_end = duration_ms.saturating_sub(800).max(1000);
    let merge_gap_ms = 2500u64;
    let pre_ms = 300u64;
    let post_ms = 2500u64;
    let min_range_ms = 1000u64;
    let switch_margin_ms = 160u64;
    let max_bbox_w = 0.50 / scale;
    let max_bbox_h = 0.70 / scale;

    struct Cluster {
        start_ms: u64,
        end_ms: u64,
        min_x: f64,
        max_x: f64,
        min_y: f64,
        max_y: f64,
        monitor: Option<String>,
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    for click in clicks {
        let (mon_start, mon_end) = monitor_window_at(click.t_ms, duration_ms, monitor_switches);
        let seg_min = if mon_start > 0 {
            mon_start.saturating_add(switch_margin_ms)
        } else {
            0
        };
        let seg_max = if mon_end < duration_ms {
            mon_end.saturating_sub(switch_margin_ms)
        } else {
            max_end
        };
        let start = click.t_ms.saturating_sub(pre_ms).max(seg_min);
        let end = (click.t_ms + post_ms)
            .min(max_end)
            .min(seg_max)
            .max((start + min_range_ms).min(seg_max).min(duration_ms));
        if end <= start.saturating_add(300) {
            continue;
        }
        let cx = click.x.clamp(0.05, 0.95);
        let cy = click.y.clamp(0.05, 0.95);
        if let Some(last) = clusters.last_mut() {
            let same_monitor = last.monitor == click.monitor;
            let next_min_x = last.min_x.min(cx);
            let next_max_x = last.max_x.max(cx);
            let next_min_y = last.min_y.min(cy);
            let next_max_y = last.max_y.max(cy);
            let fits_bbox =
                (next_max_x - next_min_x) <= max_bbox_w && (next_max_y - next_min_y) <= max_bbox_h;
            if same_monitor && start <= last.end_ms + merge_gap_ms && fits_bbox {
                last.end_ms = last.end_ms.max(end).min(seg_max);
                last.min_x = next_min_x;
                last.max_x = next_max_x;
                last.min_y = next_min_y;
                last.max_y = next_max_y;
                continue;
            }
            // Prevent distant consecutive clusters from overlapping (which teleports camera focus).
            if start < last.end_ms {
                let split = start.max(last.start_ms.saturating_add(400));
                last.end_ms = split;
            }
        }
        let adjusted_start = clusters.last().map_or(start, |prev| start.max(prev.end_ms));
        if end <= adjusted_start.saturating_add(300) {
            continue;
        }
        clusters.push(Cluster {
            start_ms: adjusted_start,
            end_ms: end,
            min_x: cx,
            max_x: cx,
            min_y: cy,
            max_y: cy,
            monitor: click.monitor.clone(),
        });
    }

    clusters
        .into_iter()
        .enumerate()
        .map(|(idx, c)| ZoomKeyframe {
            id: format!("auto-zoom-{}", idx + 1),
            start_ms: c.start_ms,
            end_ms: c.end_ms,
            target_x: ((c.min_x + c.max_x) * 0.5).clamp(0.08, 0.92),
            target_y: ((c.min_y + c.max_y) * 0.5).clamp(0.08, 0.92),
            scale,
            easing: EasingStyle::Smooth,
            auto: true,
            follow_cursor: true,
            instant: false,
        })
        .collect()
}

/// Click-clustered auto-zooms plus click-free typing-burst zooms (`>= 4` keystrokes
/// inside a 1.8 s window without an overlapping click zoom), respecting monitor switches.
pub fn generate_auto_zooms_with_telemetry(
    samples: &[CursorSample],
    keystrokes: &[KeystrokeEvent],
    duration_ms: u64,
    default_scale: f64,
    monitor_switches: &[crate::project::MonitorSwitch],
) -> Vec<ZoomKeyframe> {
    let mut zooms =
        generate_auto_zooms_with_switches(samples, duration_ms, default_scale, monitor_switches);
    if keystrokes.len() < 4 || samples.is_empty() || duration_ms < 2000 {
        return zooms;
    }
    let typing_scale = (default_scale * 0.88).clamp(1.3, 1.8);
    let switch_margin_ms = 160u64;
    let max_end = duration_ms.saturating_sub(800).max(1000);
    let mut i = 0usize;
    let mut burst_idx = 0usize;
    while i < keystrokes.len() {
        let mut j = i;
        while j + 1 < keystrokes.len()
            && keystrokes[j + 1].t_ms.saturating_sub(keystrokes[j].t_ms) <= 900
        {
            j += 1;
        }
        let count = j - i + 1;
        let span = keystrokes[j].t_ms.saturating_sub(keystrokes[i].t_ms);
        if count >= 4 && span <= 15_000 {
            let b_start = keystrokes[i].t_ms;
            let b_end = keystrokes[j].t_ms;
            let (mon_start, mon_end) = monitor_window_at(b_start, duration_ms, monitor_switches);
            let seg_min = if mon_start > 0 {
                mon_start.saturating_add(switch_margin_ms)
            } else {
                0
            };
            let seg_max = if mon_end < duration_ms {
                mon_end.saturating_sub(switch_margin_ms)
            } else {
                max_end
            };
            let z_start = b_start.saturating_sub(250).max(seg_min);
            let z_end = (b_end + 1200).min(max_end).min(seg_max);
            let overlaps_existing = zooms
                .iter()
                .any(|z| z_start < z.end_ms + 300 && z_end + 300 > z.start_ms);
            if !overlaps_existing && z_end > z_start.saturating_add(800) {
                let pos = samples
                    .iter()
                    .rev()
                    .find(|s| s.t_ms <= b_start)
                    .or_else(|| samples.first());
                if let Some(p) = pos {
                    burst_idx += 1;
                    zooms.push(ZoomKeyframe {
                        id: format!("auto-type-{burst_idx}"),
                        start_ms: z_start,
                        end_ms: z_end,
                        target_x: p.x.clamp(0.12, 0.88),
                        target_y: p.y.clamp(0.12, 0.88),
                        scale: typing_scale,
                        easing: EasingStyle::Mellow,
                        auto: true,
                        follow_cursor: true,
                        instant: false,
                    });
                }
            }
        }
        i = j + 1;
    }
    zooms.sort_by_key(|z| z.start_ms);
    zooms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_smoothing_damps_cursor_jitter() {
        let raw = vec![
            CursorSample {
                t_ms: 0,
                x: 0.2,
                y: 0.2,
                clicked: false,
                button: None,
                monitor: None,
                shape: None,
            },
            CursorSample {
                t_ms: 16,
                x: 0.8,
                y: 0.8,
                clicked: false,
                button: None,
                monitor: None,
                shape: None,
            },
            CursorSample {
                t_ms: 32,
                x: 0.2,
                y: 0.2,
                clicked: false,
                button: None,
                monitor: None,
                shape: None,
            },
        ];
        let smoothed = smooth_cursor_samples(&raw, 14.0);
        assert_eq!(smoothed.len(), 3);
        assert!(smoothed[1].x < 0.6);
        assert!(smoothed[1].x > 0.2);
    }

    #[test]
    fn dwell_only_telemetry_does_not_generate_a_zoom() {
        let dwell = CursorSample {
            t_ms: 1000,
            x: 0.3,
            y: 0.4,
            clicked: true,
            button: Some("dwell".into()),
            monitor: None,
            shape: None,
        };
        assert!(generate_auto_zooms(&[dwell], 10_000, 2.0).is_empty());
    }

    #[test]
    fn auto_zoom_clusters_nearby_clicks_and_splits_distant_ones() {
        let samples = vec![
            CursorSample {
                t_ms: 1000,
                x: 0.30,
                y: 0.40,
                clicked: true,
                button: Some("left".into()),
                monitor: None,
                shape: None,
            },
            CursorSample {
                t_ms: 1500,
                x: 0.90,
                y: 0.90,
                clicked: true,
                button: Some("dwell".into()),
                monitor: None,
                shape: None,
            },
            CursorSample {
                t_ms: 1900,
                x: 0.34,
                y: 0.42,
                clicked: true,
                button: Some("left".into()),
                monitor: None,
                shape: None,
            },
            CursorSample {
                t_ms: 6500,
                x: 0.80,
                y: 0.70,
                clicked: true,
                button: Some("left".into()),
                monitor: None,
                shape: None,
            },
            CursorSample {
                t_ms: 9500,
                x: 0.50,
                y: 0.50,
                clicked: true,
                button: Some("left".into()),
                monitor: None,
                shape: None,
            },
        ];
        let zooms = generate_auto_zooms(&samples, 10_000, 2.0);
        assert_eq!(zooms.len(), 2);
        assert_eq!(zooms[0].start_ms, 700);
        assert_eq!(zooms[0].end_ms, 4400);
        assert!((zooms[0].target_x - 0.32).abs() < 1e-6);
        assert_eq!(zooms[1].start_ms, 6200);
        assert_eq!(zooms[1].end_ms, 9000);
    }

    #[test]
    fn auto_zoom_respects_monitor_switches_and_never_merges_across_displays() {
        let samples = vec![
            CursorSample {
                t_ms: 2000,
                x: 0.30,
                y: 0.40,
                clicked: true,
                button: Some("left".into()),
                monitor: Some("DP-3".into()),
                shape: None,
            },
            CursorSample {
                t_ms: 4800,
                x: 0.32,
                y: 0.42,
                clicked: true,
                button: Some("left".into()),
                monitor: Some("eDP-1".into()),
                shape: None,
            },
        ];
        let switches = vec![crate::project::MonitorSwitch {
            t_ms: 4000,
            from_monitor: "DP-3".into(),
            to_monitor: "eDP-1".into(),
        }];
        let zooms = generate_auto_zooms_with_switches(&samples, 10_000, 1.8, &switches);
        assert_eq!(zooms.len(), 2);
        assert!(zooms[0].end_ms <= 3840);
        assert!(zooms[1].start_ms >= 4160);
    }

    #[test]
    fn typing_burst_creates_click_free_mellow_zoom() {
        let samples = vec![CursorSample {
            t_ms: 1000,
            x: 0.35,
            y: 0.55,
            clicked: false,
            button: None,
            monitor: Some("DP-3".into()),
            shape: None,
        }];
        let keys = vec![
            KeystrokeEvent {
                t_ms: 2000,
                label: "c".into(),
            },
            KeystrokeEvent {
                t_ms: 2150,
                label: "a".into(),
            },
            KeystrokeEvent {
                t_ms: 2300,
                label: "r".into(),
            },
            KeystrokeEvent {
                t_ms: 2450,
                label: "g".into(),
            },
            KeystrokeEvent {
                t_ms: 2600,
                label: "o".into(),
            },
        ];
        let zooms = generate_auto_zooms_with_telemetry(&samples, &keys, 8_000, 1.65, &[]);
        assert_eq!(zooms.len(), 1);
        assert_eq!(zooms[0].easing, EasingStyle::Mellow);
        assert!(zooms[0].follow_cursor);
    }

    #[test]
    fn telemetry_journal_recovers_monotonic_events_and_ignores_truncated_tail(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "reaper-journal-{}.jsonl",
            uuid::Uuid::new_v4().simple()
        ));
        {
            let mut writer = TelemetryJournalWriter::create(&path)?;
            writer.append(&TelemetryJournalEntry::Cursor {
                mono_us: 1_500_000,
                x: 0.25,
                y: 0.75,
                clicked: true,
                button: Some("left".into()),
                monitor: Some("DP-3".into()),
                shape: Some("pointer".into()),
            })?;
            writer.append(&TelemetryJournalEntry::Keystroke {
                mono_us: 2_000_000,
                label: "Ctrl + K".into(),
            })?;
            writer.flush()?;
        }
        // Simulate a partial write right before power loss / SIGKILL.
        let mut raw = std::fs::OpenOptions::new().append(true).open(&path)?;
        std::io::Write::write_all(&mut raw, b"{\"kind\":\"cursor\",\"mono_us\":25")?;
        drop(raw);

        let recovered = read_telemetry_journal(&path, 1_000_000, 1920, 1080, 60, 3_000);
        let _ = std::fs::remove_file(&path);
        assert_eq!(recovered.samples.len(), 1);
        assert_eq!(recovered.samples[0].t_ms, 500);
        assert!(recovered.samples[0].clicked);
        assert_eq!(recovered.keystrokes.len(), 1);
        assert_eq!(recovered.keystrokes[0].t_ms, 1000);
        assert_eq!(recovered.keystrokes[0].label, "Ctrl + K");
        Ok(())
    }
}

/// Append-only monotonic-clock telemetry journal entry (Milestone 3 foundation pulled forward
/// into Alpha v1 so crash recovery retains cursor/click/keystroke/frame-PTS alignment).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TelemetryJournalEntry {
    Cursor {
        mono_us: u64,
        x: f64,
        y: f64,
        clicked: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        button: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        monitor: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shape: Option<String>,
    },
    Keystroke {
        mono_us: u64,
        label: String,
    },
    FramePts {
        frame_idx: u64,
        mono_us: u64,
    },
}

pub struct TelemetryJournalWriter {
    writer: std::io::BufWriter<std::fs::File>,
}

impl TelemetryJournalWriter {
    pub fn create(path: &std::path::Path) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            writer: std::io::BufWriter::new(file),
        })
    }

    pub fn append(&mut self, entry: &TelemetryJournalEntry) -> std::io::Result<()> {
        use std::io::Write;
        serde_json::to_writer(&mut self.writer, entry)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        self.writer.write_all(b"\n")
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        use std::io::Write;
        self.writer.flush()
    }
}

/// Reads an append-only monotonic JSONL telemetry journal, safely ignoring any truncated final
/// line caused by an abrupt process crash or power loss.
pub fn read_telemetry_journal(
    path: &std::path::Path,
    origin_mono_us: u64,
    width: u32,
    height: u32,
    fps: u32,
    duration_ms: u64,
) -> TelemetrySidecar {
    let mut samples = Vec::new();
    let mut keystrokes = Vec::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return TelemetrySidecar::default();
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<TelemetryJournalEntry>(trimmed) else {
            continue;
        };
        match entry {
            TelemetryJournalEntry::Cursor {
                mono_us,
                x,
                y,
                clicked,
                button,
                monitor,
                shape,
            } => {
                samples.push(CursorSample {
                    t_ms: mono_us.saturating_sub(origin_mono_us) / 1000,
                    x,
                    y,
                    clicked,
                    button,
                    monitor,
                    shape,
                });
            }
            TelemetryJournalEntry::Keystroke { mono_us, label } => {
                keystrokes.push(KeystrokeEvent {
                    t_ms: mono_us.saturating_sub(origin_mono_us) / 1000,
                    label,
                });
            }
            TelemetryJournalEntry::FramePts { .. } => {}
        }
    }
    TelemetrySidecar {
        version: 1,
        width,
        height,
        fps,
        duration_ms,
        samples,
        keystrokes,
    }
}
