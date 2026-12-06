//! Style presets: the look of a take, saved to apply to another.
//!
//! A preset holds only what styles a take: backdrop, frame, format, cursor, caption style,
//! the camera's shape and placement, and how the mix is processed. Nothing that belongs to
//! one recording (narration takes, the music file, camera keyframes, crop, cuts, zooms,
//! captions) has a field here, so a preset can't carry it to another take.

use crate::project::{
    ensure_private_dir, new_id, now_iso, validate_project_id, write_file_durable, BackdropConfig,
    CaptionStyle, FrameStyle, WebcamConfig,
};
use reaper_audio::AudioMixConfig;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// The most presets kept; saving one more is refused.
pub const MAX_PRESETS: usize = 64;
/// The longest name, in characters.
pub const MAX_NAME_CHARS: usize = 60;
const SUFFIX: &str = ".preset.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioPreset {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub look: StudioLook,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioLook {
    pub backdrop: BackdropConfig,
    pub frame: FrameStyle,
    #[serde(default)]
    pub format: Option<String>,
    pub transition: String,
    pub smooth_cursor: bool,
    pub click_ripples: bool,
    pub show_keystrokes: bool,
    pub cursor_scale: f64,
    pub cursor_style: String,
    pub caption_style: CaptionStyle,
    #[serde(default)]
    pub webcam: WebcamLook,
    #[serde(default)]
    pub audio: MixLook,
}

/// The camera's look, without whether this take has a camera, its keyframes or its crop.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WebcamLook {
    pub shape: String,
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub mirror: bool,
    pub auto_shrink_on_zoom: bool,
    pub border: bool,
    pub bg_blur: f64,
    pub layout: String,
}

impl Default for WebcamLook {
    fn default() -> Self {
        let w = WebcamConfig::default();
        Self {
            shape: w.shape,
            x: w.x,
            y: w.y,
            size: w.size,
            mirror: w.mirror,
            auto_shrink_on_zoom: w.auto_shrink_on_zoom,
            border: w.border,
            bg_blur: w.bg_blur,
            layout: w.layout,
        }
    }
}

/// How the mix is processed, without the take's narration or music file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MixLook {
    pub denoise_mic: bool,
    pub highpass_mic: bool,
    pub normalize_lufs: bool,
    pub target_lufs: f64,
    pub mic_gain: f32,
    pub system_gain: f32,
    pub music_gain: f32,
    pub auto_duck_music: bool,
    pub duck_depth_db: f32,
    pub duck_attack_ms: f32,
    pub duck_release_ms: f32,
}

impl Default for MixLook {
    fn default() -> Self {
        let m = AudioMixConfig::default();
        Self {
            denoise_mic: m.denoise_mic,
            highpass_mic: m.highpass_mic,
            normalize_lufs: m.normalize_lufs,
            target_lufs: m.target_lufs,
            mic_gain: m.mic_gain,
            system_gain: m.system_gain,
            music_gain: m.music_gain,
            auto_duck_music: m.auto_duck_music,
            duck_depth_db: m.duck_depth_db,
            duck_attack_ms: m.duck_attack_ms,
            duck_release_ms: m.duck_release_ms,
        }
    }
}

/// What the Studio sends to save a preset.
#[derive(Debug, Deserialize)]
pub struct NewPreset {
    pub name: String,
    pub look: StudioLook,
}

pub fn presets_dir() -> PathBuf {
    let dir = crate::project::data_dir().join("presets");
    ensure_private_dir(&dir);
    dir
}

/// Every readable preset in `dir`, by name.
pub fn list_presets(dir: &Path) -> Vec<StudioPreset> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut presets: Vec<StudioPreset> = entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(SUFFIX)))
        .filter_map(|e| fs::read(e.path()).ok())
        .filter_map(|raw| serde_json::from_slice(&raw).ok())
        .collect();
    presets.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.created_at.cmp(&b.created_at))
    });
    presets
}

fn clean_name(raw: &str) -> Result<String, String> {
    let name: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err("Name the preset first.".into());
    }
    if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(format!(
            "A preset name is at most {MAX_NAME_CHARS} characters."
        ));
    }
    Ok(name)
}

fn finite_look(look: &StudioLook) -> bool {
    let f = &look.frame;
    let w = &look.webcam;
    let a = &look.audio;
    [
        look.backdrop.angle,
        look.backdrop.noise,
        look.backdrop.image_blur,
        f.padding,
        f.radius,
        f.shadow,
        f.inset,
        f.tilt,
        f.pitch,
        f.yaw,
        f.roll,
        look.cursor_scale,
        look.caption_style.font_scale,
        w.x,
        w.y,
        w.size,
        w.bg_blur,
        a.target_lufs,
    ]
    .iter()
    .all(|v| v.is_finite())
        && [
            a.mic_gain,
            a.system_gain,
            a.music_gain,
            a.duck_depth_db,
            a.duck_attack_ms,
            a.duck_release_ms,
        ]
        .iter()
        .all(|v| v.is_finite())
}

/// Saves `new` as a preset with a fresh id and returns it.
pub fn save_preset(dir: &Path, new: NewPreset) -> Result<StudioPreset, String> {
    let name = clean_name(&new.name)?;
    if !finite_look(&new.look) {
        return Err("That look has a value out of range.".into());
    }
    if list_presets(dir).len() >= MAX_PRESETS {
        return Err(format!(
            "There are already {MAX_PRESETS} presets. Delete one first."
        ));
    }
    let preset = StudioPreset {
        id: new_id("preset"),
        name,
        created_at: now_iso(),
        look: new.look,
    };
    ensure_private_dir(dir);
    let json = serde_json::to_vec_pretty(&preset).map_err(|e| e.to_string())?;
    write_file_durable(&dir.join(format!("{}{SUFFIX}", preset.id)), &json)
        .map_err(|e| e.to_string())?;
    Ok(preset)
}

/// Deletes a preset by id; false when there was none.
pub fn delete_preset(dir: &Path, id: &str) -> Result<bool, String> {
    let safe = validate_project_id(id)?;
    let path = dir.join(format!("{safe}{SUFFIX}"));
    if !path.is_file() {
        return Ok(false);
    }
    fs::remove_file(&path).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(new_id("reaper-presets-test"));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn look() -> StudioLook {
        StudioLook {
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            format: Some("youtube".into()),
            transition: "fade".into(),
            smooth_cursor: true,
            click_ripples: false,
            show_keystrokes: true,
            cursor_scale: 1.4,
            cursor_style: "dot".into(),
            caption_style: CaptionStyle::default(),
            webcam: WebcamLook::default(),
            audio: MixLook {
                duck_depth_db: -18.0,
                ..MixLook::default()
            },
        }
    }

    #[test]
    fn a_saved_preset_lists_back_by_name() {
        let dir = Dir::new();
        let b = save_preset(
            &dir.0,
            NewPreset {
                name: "  Bright   talk ".into(),
                look: look(),
            },
        )
        .unwrap();
        save_preset(
            &dir.0,
            NewPreset {
                name: "alpha".into(),
                look: look(),
            },
        )
        .unwrap();
        assert_eq!(b.name, "Bright talk");
        let names: Vec<_> = list_presets(&dir.0).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["alpha", "Bright talk"]);
        assert_eq!(
            serde_json::to_value(&list_presets(&dir.0)[1]).unwrap(),
            serde_json::to_value(&b).unwrap()
        );
        assert!(delete_preset(&dir.0, &b.id).unwrap());
        assert!(!delete_preset(&dir.0, &b.id).unwrap());
        assert_eq!(list_presets(&dir.0).len(), 1);
    }

    #[test]
    fn a_preset_never_carries_a_takes_own_audio_or_camera_moves() {
        let body = serde_json::json!({
            "name": "smuggle",
            "id": "../../escape",
            "look": {
                "backdrop": BackdropConfig::default(),
                "frame": FrameStyle::default(),
                "transition": "fade",
                "smooth_cursor": true,
                "click_ripples": true,
                "show_keystrokes": false,
                "cursor_scale": 1.0,
                "cursor_style": "dot",
                "caption_style": CaptionStyle::default(),
                "webcam": {"shape": "square", "enabled": true, "crop_x": 0.4,
                    "keyframes": [{"id": "k", "start_ms": 0, "end_ms": 10, "mode": "hidden"}]},
                "audio": {"denoise_mic": false, "music_path": "/home/me/song.mp3",
                    "voiceovers": [{"id": "v", "path": "/x.webm", "start_ms": 0}]},
                "captions": [{"start_ms": 0, "end_ms": 1, "text": "secret"}],
            }
        });
        let dir = Dir::new();
        let saved = save_preset(&dir.0, serde_json::from_value(body).unwrap()).unwrap();
        assert!(saved.id.starts_with("preset-"));
        let stored = fs::read_to_string(dir.0.join(format!("{}{SUFFIX}", saved.id))).unwrap();
        for leak in [
            "music_path",
            "voiceovers",
            "keyframes",
            "crop_x",
            "enabled",
            "secret",
        ] {
            assert!(
                !stored.contains(leak),
                "{leak} reached the preset: {stored}"
            );
        }
        assert_eq!(saved.look.webcam.shape, "square");
        assert!(!saved.look.audio.denoise_mic);
    }

    #[test]
    fn names_values_and_ids_are_checked() {
        let dir = Dir::new();
        let named = |name: &str| NewPreset {
            name: name.into(),
            look: look(),
        };
        assert!(save_preset(&dir.0, named("   ")).is_err());
        assert!(save_preset(&dir.0, named(&"x".repeat(MAX_NAME_CHARS + 1))).is_err());
        assert!(save_preset(&dir.0, named(&"é".repeat(MAX_NAME_CHARS))).is_ok());
        let mut bad = look();
        bad.cursor_scale = f64::NAN;
        assert!(save_preset(
            &dir.0,
            NewPreset {
                name: "nan".into(),
                look: bad
            }
        )
        .is_err());
        assert!(delete_preset(&dir.0, "../projects/x").is_err());
        assert!(delete_preset(&dir.0, "a.b").is_err());
    }

    #[test]
    fn saving_stops_at_the_limit() {
        let dir = Dir::new();
        for i in 0..MAX_PRESETS {
            save_preset(
                &dir.0,
                NewPreset {
                    name: format!("p{i}"),
                    look: look(),
                },
            )
            .unwrap();
        }
        let err = save_preset(
            &dir.0,
            NewPreset {
                name: "one more".into(),
                look: look(),
            },
        )
        .unwrap_err();
        assert!(err.contains("Delete one"), "{err}");
    }
}
