use anyhow::{bail, ensure, Context, Result};
use reaper_core::export::video_bitrate_args;
use std::ffi::OsString;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};

use crate::TempFile;

const PIPE_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const KERNEL_PIPE_BYTES: usize = 1024 * 1024;

pub(crate) const EXPORT_AUDIO_BITRATE_BPS: u32 = 192_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoder {
    Nvenc(&'static str),
    Vaapi(&'static str),
    Qsv(&'static str),
    X264,
    X265,
    SvtAv1,
    Gif,
}

impl Encoder {
    fn codec(self) -> &'static str {
        match self {
            Self::Nvenc(codec) | Self::Vaapi(codec) | Self::Qsv(codec) => codec,
            Self::X264 => "libx264",
            Self::X265 => "libx265",
            Self::SvtAv1 => "libsvtav1",
            Self::Gif => "ffv1",
        }
    }

    fn uses_render_node(self) -> bool {
        matches!(self, Self::Vaapi(_) | Self::Qsv(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BitDepth {
    Eight,
    Ten,
}

fn candidates(preset: &str) -> Result<impl Iterator<Item = (Encoder, BitDepth)>> {
    use Encoder::{Gif, Nvenc, Qsv, SvtAv1, Vaapi, X264, X265};
    const H264: &[Encoder] = &[
        Nvenc("h264_nvenc"),
        Vaapi("h264_vaapi"),
        Qsv("h264_qsv"),
        X264,
    ];
    let (preferred, fallback): (&[_], &[_]) = match preset {
        "share" => (&[], H264),
        "sharp" => (
            &[
                Nvenc("hevc_nvenc"),
                Vaapi("hevc_vaapi"),
                Qsv("hevc_qsv"),
                X265,
            ],
            &[X264],
        ),
        "showcase" => (
            &[
                Nvenc("av1_nvenc"),
                Vaapi("av1_vaapi"),
                Qsv("av1_qsv"),
                SvtAv1,
            ],
            H264,
        ),
        "gif" => (&[], &[Gif]),
        _ => bail!("unknown export preset: {preset}"),
    };
    Ok(preferred
        .iter()
        .copied()
        .map(|codec| (codec, BitDepth::Ten))
        .chain(
            preferred
                .iter()
                .chain(fallback)
                .copied()
                .map(|codec| (codec, BitDepth::Eight)),
        ))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    encoder: Encoder,
    depth: BitDepth,
    device: Option<PathBuf>,
}

fn vaapi_driver_for_device(device: &Path) -> Option<&'static str> {
    let name = device.file_name()?.to_str()?;
    let vendor = std::fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor")).ok()?;
    match vendor.trim().to_ascii_lowercase().as_str() {
        "0x8086" => Some("iHD"),
        "0x1002" => Some("radeonsi"),
        _ => None,
    }
}

fn is_nvidia_render_node(device: &Path) -> bool {
    let Some(name) = device.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    std::fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor"))
        .map(|v| v.trim().eq_ignore_ascii_case("0x10de"))
        .unwrap_or(false)
}

impl Selection {
    pub(crate) fn is_ten_bit(&self) -> bool {
        self.depth == BitDepth::Ten
    }
    fn command(&self) -> Command {
        let mut cmd = ffmpeg();
        let device_option = |kind: &str, name: &str| -> OsString {
            let mut option = OsString::from(format!("{kind}={name}"));
            if let Some(path) = &self.device {
                option.push(":");
                option.push(path);
            }
            option
        };
        if let Some(dev) = &self.device {
            if matches!(self.encoder, Encoder::Vaapi(_) | Encoder::Qsv(_)) {
                if let Some(drv) = vaapi_driver_for_device(dev) {
                    cmd.env("LIBVA_DRIVER_NAME", drv);
                }
            }
        }
        match self.encoder {
            Encoder::Vaapi(_) => {
                cmd.arg("-init_hw_device")
                    .arg(device_option("vaapi", "encode"))
                    .args(["-filter_hw_device", "encode"]);
            }
            Encoder::Qsv(_) if self.device.is_some() => {
                cmd.arg("-init_hw_device")
                    .arg(device_option("vaapi", "va"))
                    .args([
                        "-init_hw_device",
                        "qsv=encode@va",
                        "-filter_hw_device",
                        "encode",
                    ]);
            }
            Encoder::Qsv(_) => {
                cmd.args([
                    "-init_hw_device",
                    "qsv=encode:hw",
                    "-filter_hw_device",
                    "encode",
                ]);
            }
            _ => {}
        }
        cmd
    }

    fn video_options(&self, cmd: &mut Command, bitrate: Option<u32>) {
        let codec = self.encoder.codec();
        cmd.args(["-map", "0:v:0", "-c:v", codec]);
        let setup: &[_] = match self.encoder {
            Encoder::Nvenc(_) => &[
                "-preset",
                "p5",
                "-tune",
                "hq",
                "-rc",
                "vbr",
                "-spatial-aq",
                "1",
            ],
            Encoder::Qsv(_) => &["-preset", "medium"],
            Encoder::X264 => &["-preset", "fast"],
            Encoder::X265 => &["-preset", "fast", "-x265-params", "log-level=error"],
            Encoder::SvtAv1 => &["-preset", "8"],
            Encoder::Vaapi(_) => &[],
            Encoder::Gif => {
                cmd.args(["-pix_fmt", "bgra", "-f", "nut"]);
                return;
            }
        };
        cmd.args(setup);
        if let Some(bps) = bitrate {
            cmd.args(video_bitrate_args(bps));
        } else {
            let quality: &[_] = match self.encoder {
                Encoder::Nvenc(_) => &["-cq", "18", "-b:v", "0"],
                Encoder::Vaapi(_) | Encoder::Qsv(_) => &["-global_quality", "20"],
                Encoder::X264 | Encoder::X265 => &["-crf", "18"],
                Encoder::SvtAv1 => &["-crf", "22"],
                Encoder::Gif => &[],
            };
            cmd.args(quality);
        }

        let format = match (self.depth, self.encoder) {
            (BitDepth::Ten, Encoder::X265 | Encoder::SvtAv1) => "yuv420p10le",
            (BitDepth::Ten, _) => "p010le",
            (BitDepth::Eight, Encoder::Vaapi(_) | Encoder::Qsv(_)) => "nv12",
            (BitDepth::Eight, _) => "yuv420p",
        };
        let conversion = format!(
            "scale=out_color_matrix=bt709:out_range=limited:flags=lanczos+accurate_rnd+full_chroma_int,format={format}"
        );
        let filter = match self.encoder {
            Encoder::Vaapi(_) => format!("{conversion},hwupload"),
            Encoder::Qsv(_) => format!("{conversion},hwupload=extra_hw_frames=64"),
            _ => {
                cmd.args(["-pix_fmt", format]);
                conversion
            }
        };
        if self.encoder == Encoder::Nvenc("hevc_nvenc") && self.depth == BitDepth::Ten {
            cmd.args(["-profile:v", "main10"]);
        }
        cmd.arg("-vf").arg(filter).args([
            "-colorspace",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_range",
            "tv",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ]);
        if codec.starts_with("hevc_") || self.encoder == Encoder::X265 {
            cmd.args(["-tag:v", "hvc1"]);
        }
    }

    fn probe(&self, size: (u32, u32), fps: u32, bitrate: Option<u32>) -> Result<()> {
        let out = TempFile::unique("reaper-encoder-probe", "mp4")?;
        let mut cmd = self.command();
        let input_fmt = if self.depth == BitDepth::Ten {
            "rgba64le"
        } else {
            "rgba"
        };
        cmd.args(["-f", "lavfi", "-i"])
            .arg(format!(
                "color=c=gray:s={}x{}:r={fps},format={input_fmt}",
                size.0, size.1
            ))
            .args(["-frames:v", "2"]);
        self.video_options(&mut cmd, bitrate);
        let result = cmd
            .arg(&out.path)
            .stdin(Stdio::null())
            .output()
            .context("starting FFmpeg encoder probe")?;
        ensure!(
            result.status.success(),
            "{}: {}",
            self.encoder.codec(),
            String::from_utf8_lossy(&result.stderr).trim()
        );
        if self.depth == BitDepth::Ten {
            let format = Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "stream=pix_fmt",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(&out.path)
                .stdin(Stdio::null())
                .output()
                .context("checking encoder probe bit depth")?;
            ensure!(
                format.status.success()
                    && String::from_utf8_lossy(&format.stdout).trim() == "yuv420p10le",
                "{} did not produce 10-bit video",
                self.encoder.codec(),
            );
        }
        Ok(())
    }
}

fn render_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().as_encoded_bytes().starts_with(b"renderD"))
        .map(|entry| entry.path())
        .filter(|path| !is_nvidia_render_node(path))
        .collect();
    nodes.sort_unstable();
    nodes
}

fn pick_encoder(
    preset: &str,
    devices: &[PathBuf],
    mut probe: impl FnMut(&Selection) -> Result<()>,
) -> Result<Selection> {
    let mut failures = Vec::new();
    for (encoder, depth) in candidates(preset)? {
        let devices: Vec<_> = if encoder.uses_render_node() && !devices.is_empty() {
            devices.iter().cloned().map(Some).collect()
        } else {
            vec![None]
        };
        for device in devices {
            let selection = Selection {
                encoder,
                depth,
                device,
            };
            if encoder == Encoder::Gif {
                return Ok(selection);
            }
            match probe(&selection) {
                Ok(()) => return Ok(selection),
                Err(e) => failures.push(match &selection.device {
                    Some(device) => format!("{}: {e}", device.display()),
                    None => e.to_string(),
                }),
            }
        }
    }
    bail!("no usable encoder for {preset}: {}", failures.join("; "))
}

fn ffmpeg() -> Command {
    let mut command = if Path::new("/usr/bin/setpriv").is_file() {
        let mut c = Command::new("/usr/bin/setpriv");
        c.args(["--pdeathsig=TERM", "--", "ffmpeg"]);
        c
    } else {
        Command::new("ffmpeg")
    };
    command.args(["-y", "-loglevel", "error"]);
    command
}

pub(crate) struct VideoEncoder {
    process: Child,
    input: Option<BufWriter<ChildStdin>>,
    gif_frames: Option<TempFile>,
    high_bit_depth: bool,
}

impl VideoEncoder {
    pub(crate) fn select_depth_for_preset(
        preset: &str,
        size: (u32, u32),
        fps: u32,
        bitrate: Option<u32>,
    ) -> Result<Selection> {
        pick_encoder(preset, &render_nodes(), |encoder| {
            encoder.probe(size, fps, bitrate)
        })
    }

    pub(crate) fn open_selected(
        selected: &Selection,
        size: (u32, u32),
        fps: u32,
        output: &Path,
        audio: Option<(&Path, &str)>,
        bitrate: Option<u32>,
        use_16bit_input: bool,
    ) -> Result<Self> {
        let high_bit_depth = selected.depth == BitDepth::Ten && use_16bit_input;
        let in_pix_fmt = if high_bit_depth { "rgba64le" } else { "rgba" };
        let mut cmd = selected.command();
        cmd.args(["-f", "rawvideo", "-pix_fmt", in_pix_fmt, "-video_size"])
            .arg(format!("{}x{}", size.0, size.1))
            .arg("-framerate")
            .arg(fps.to_string())
            .args(["-i", "pipe:0"]);
        if let Some((path, _)) = audio {
            cmd.arg("-i").arg(path);
        }
        selected.video_options(&mut cmd, bitrate);
        if let Some((_, filter)) = audio {
            cmd.args(["-map", "1:a:0", "-af", filter, "-c:a", "aac", "-b:a"])
                .arg(EXPORT_AUDIO_BITRATE_BPS.to_string());
        }
        let gif_frames = (selected.encoder == Encoder::Gif)
            .then(|| TempFile::unique("reaper-gif-frames", "nut"))
            .transpose()?;
        let destination = gif_frames
            .as_ref()
            .map_or(output, |frames| frames.path.as_path());
        eprintln!(
            "reaper-render: encoding with {} ({}){}",
            selected.encoder.codec(),
            if high_bit_depth {
                "16-bit->10-bit"
            } else {
                "8-bit"
            },
            selected
                .device
                .as_ref()
                .map_or_else(String::new, |path| format!(" on {}", path.display()))
        );
        let process = cmd
            .arg(destination)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .context("starting FFmpeg encoder")?;
        let mut enc = Self {
            process,
            input: None,
            gif_frames,
            high_bit_depth,
        };
        let stdin = enc.process.stdin.take().context("missing encoder stdin")?;
        let _ = rustix::pipe::fcntl_setpipe_size(&stdin, KERNEL_PIPE_BYTES);
        enc.input = Some(BufWriter::with_capacity(PIPE_BUFFER_BYTES, stdin));
        Ok(enc)
    }

    pub(crate) fn is_high_bit_depth(&self) -> bool {
        self.high_bit_depth
    }

    pub(crate) fn input(&mut self) -> Result<&mut BufWriter<ChildStdin>> {
        self.input.as_mut().context("missing encoder input")
    }

    pub(crate) fn finish(mut self, output: &Path) -> Result<()> {
        let mut input = self.input.take().context("missing encoder input")?;
        let flushed = input.flush();
        drop(input);
        let status = self.process.wait()?;
        ensure!(status.success(), "FFmpeg video encoder failed ({status})");
        flushed.context("writing final video frame")?;
        if let Some(frames) = &self.gif_frames {
            encode_gif(&frames.path, output)?;
        }
        Ok(())
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        if !matches!(self.process.try_wait(), Ok(Some(_))) {
            let _ = self.process.kill();
            self.input.take();
            let _ = self.process.wait();
        }
    }
}

fn encode_gif(frames: &Path, output: &Path) -> Result<()> {
    let palette = TempFile::unique("reaper-gif-palette", "png")?;
    let status = ffmpeg()
        .arg("-i")
        .arg(frames)
        .args([
            "-vf",
            "palettegen=stats_mode=diff",
            "-frames:v",
            "1",
            "-update",
            "1",
        ])
        .arg(&palette.path)
        .stdin(Stdio::null())
        .status()
        .context("starting GIF palette generation")?;
    ensure!(
        status.success(),
        "FFmpeg GIF palette generation failed ({status})"
    );
    let status = ffmpeg()
        .arg("-i")
        .arg(frames)
        .arg("-i")
        .arg(&palette.path)
        .args([
            "-lavfi",
            "paletteuse=dither=sierra2_4a:diff_mode=rectangle",
            "-f",
            "gif",
        ])
        .arg(output)
        .stdin(Stdio::null())
        .status()
        .context("starting GIF encoding")?;
    ensure!(status.success(), "FFmpeg GIF encoding failed ({status})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_target_reserves_audio_and_selects_bitrate_rate_control() -> Result<()> {
        use reaper_core::export::video_bitrate_budget;

        let budget = video_bitrate_budget(10.0, 60.0, EXPORT_AUDIO_BITRATE_BPS)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(budget, 1_027_200);
        assert_eq!(video_bitrate_budget(10.0, 60.0, 0), Ok(1_200_000));
        assert_eq!(
            video_bitrate_budget(10.0, 600.0, EXPORT_AUDIO_BITRATE_BPS),
            Ok(350_000)
        );
        assert!(video_bitrate_budget(0.0, 60.0, 0).is_err());

        for (encoder, depth) in candidates("showcase")? {
            let selection = Selection {
                encoder,
                depth,
                device: None,
            };
            let mut cmd = selection.command();
            selection.video_options(&mut cmd, Some(budget));
            let args: Vec<_> = cmd.get_args().collect();
            for (flag, value) in [
                ("-b:v", "1027200"),
                ("-maxrate", "1027200"),
                ("-bufsize", "2054400"),
            ] {
                assert!(
                    args.windows(2).any(|pair| pair == [flag, value]),
                    "{encoder:?} missing {flag}"
                );
            }
            assert!(!args.iter().any(|arg| ["-cq", "-crf", "-global_quality"]
                .iter()
                .any(|flag| *arg == *flag)));
        }
        Ok(())
    }

    #[test]
    fn share_probes_in_order_through_nvidia_vaapi_qsv_and_x264() -> Result<()> {
        let choices = ["h264_nvenc", "h264_vaapi", "h264_qsv", "libx264"];
        let devices = [PathBuf::from("/dev/dri/renderD128")];
        for (idx, expected) in choices.iter().enumerate() {
            let mut probed = Vec::new();
            let selected = pick_encoder("share", &devices, |candidate| {
                let codec = candidate.encoder.codec();
                probed.push(codec);
                ensure!(codec == *expected, "unavailable");
                Ok(())
            })?;
            assert_eq!(probed, choices[..=idx]);
            assert_eq!(selected.encoder.codec(), *expected);
            assert_eq!(
                selected.device.as_ref(),
                selected.encoder.uses_render_node().then_some(&devices[0])
            );
        }
        Ok(())
    }

    #[test]
    fn sharp_and_showcase_fall_back_to_h264_and_gif_bypasses_codec_probe() -> Result<()> {
        let mut probed = Vec::new();
        for preset in ["sharp", "showcase"] {
            let selected = pick_encoder(preset, &[], |candidate| {
                probed.push((candidate.encoder.codec(), candidate.depth));
                ensure!(candidate.encoder == Encoder::X264, "unavailable");
                Ok(())
            })?;
            assert_eq!(selected.encoder, Encoder::X264);
            assert_eq!(selected.depth, BitDepth::Eight);
        }
        assert_eq!(
            probed,
            [
                ("hevc_nvenc", BitDepth::Ten),
                ("hevc_vaapi", BitDepth::Ten),
                ("hevc_qsv", BitDepth::Ten),
                ("libx265", BitDepth::Ten),
                ("hevc_nvenc", BitDepth::Eight),
                ("hevc_vaapi", BitDepth::Eight),
                ("hevc_qsv", BitDepth::Eight),
                ("libx265", BitDepth::Eight),
                ("libx264", BitDepth::Eight),
                ("av1_nvenc", BitDepth::Ten),
                ("av1_vaapi", BitDepth::Ten),
                ("av1_qsv", BitDepth::Ten),
                ("libsvtav1", BitDepth::Ten),
                ("av1_nvenc", BitDepth::Eight),
                ("av1_vaapi", BitDepth::Eight),
                ("av1_qsv", BitDepth::Eight),
                ("libsvtav1", BitDepth::Eight),
                ("h264_nvenc", BitDepth::Eight),
                ("h264_vaapi", BitDepth::Eight),
                ("h264_qsv", BitDepth::Eight),
                ("libx264", BitDepth::Eight),
            ]
        );
        assert!(candidates("share")?.all(|(_, d)| d == BitDepth::Eight));
        assert_eq!(
            pick_encoder("gif", &[], |_| bail!("unexpected probe"))?.encoder,
            Encoder::Gif
        );
        Ok(())
    }
}
