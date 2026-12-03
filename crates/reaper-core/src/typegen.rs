use crate::capture::{
    AudioDeviceInfo, AudioInventory, CaptureCapabilities, CaptureMode, CaptureSource,
    MediaPrepProgress, RecordingStatus,
};
use crate::export::{ExportOptions, ExportPreset, ExportProgress, ExportResult};
use ts_rs::TS;

/// Generates a single consolidated TypeScript declarations file for core IPC protocol types.
pub fn render_reaper_core_bindings() -> String {
    let decls = [
        CaptureMode::decl(),
        CaptureSource::decl(),
        CaptureCapabilities::decl(),
        AudioDeviceInfo::decl(),
        AudioInventory::decl(),
        RecordingStatus::decl(),
        MediaPrepProgress::decl(),
        ExportPreset::decl(),
        ExportOptions::decl(),
        ExportProgress::decl(),
        ExportResult::decl(),
    ];
    let mut out = String::from(
        "// Generated from crates/reaper-core via ts-rs (`bun run typegen`). Do not hand-edit.\n\n",
    );
    for d in decls {
        out.push_str("export ");
        out.push_str(d.trim());
        out.push_str("\n\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn target_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("src")
            .join("lib")
            .join("generated")
            .join("reaper-core.ts")
    }

    fn normalize_ts(s: &str) -> String {
        s.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join(" ")
            .replace([';', ','], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn generated_ts_bindings_are_in_sync_with_reaper_core() -> Result<(), Box<dyn std::error::Error>>
    {
        let expected = normalize_ts(&render_reaper_core_bindings());
        let path = target_path();
        assert!(
            path.is_file(),
            "missing {} — run `bun run typegen`",
            path.display()
        );
        let actual = normalize_ts(&fs::read_to_string(&path)?);
        assert_eq!(
            actual, expected,
            "src/lib/generated/reaper-core.ts drifted from reaper-core — run `bun run typegen`"
        );
        Ok(())
    }

    #[test]
    #[ignore]
    fn export_ts_bindings() -> Result<(), Box<dyn std::error::Error>> {
        let path = target_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, render_reaper_core_bindings())?;
        Ok(())
    }
}
