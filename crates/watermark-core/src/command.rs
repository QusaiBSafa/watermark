//! Turns settings + a probed source into FFmpeg arguments.
//!
//! The rules that keep quality:
//! * only the video stream is re-encoded; audio, subtitles, chapters and
//!   metadata are stream-copied whenever the output container allows it;
//! * the source codec, bit depth, pixel format, colour tags and frame timing
//!   are kept;
//! * the logo is scaled once with Lanczos and composited with its alpha.

use crate::locate::Env;
use crate::probe::ProbeInfo;
use crate::settings::{Anchor, OutputFormat, Quality, Settings};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// A ready-to-run FFmpeg invocation.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub args: Vec<String>,
    pub output: PathBuf,
    /// Video encoder chosen, e.g. `libx264`.
    pub encoder: String,
    /// Things the user should know (fallbacks, dropped streams, ...).
    pub notes: Vec<String>,
}

/// Output container family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    Mp4,
    Mov,
    Mkv,
    Webm,
}

impl Container {
    fn from_ext(ext: &str) -> Option<Self> {
        match ext {
            "mp4" | "m4v" => Some(Self::Mp4),
            "mov" => Some(Self::Mov),
            "mkv" => Some(Self::Mkv),
            "webm" => Some(Self::Webm),
            _ => None,
        }
    }
    fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
        }
    }
    fn audio_copy_ok(self, codec: &str) -> bool {
        match self {
            Self::Mkv => true,
            Self::Webm => matches!(codec, "opus" | "vorbis"),
            Self::Mp4 => matches!(codec, "aac" | "mp3" | "ac3" | "eac3" | "opus" | "flac" | "alac"),
            Self::Mov => matches!(codec, "aac" | "mp3" | "ac3" | "eac3" | "alac") || codec.starts_with("pcm_"),
        }
    }
}

fn input_ext(input: &Path) -> String {
    input.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// The container we will write, plus a note if we had to change it.
fn target_container(input: &Path, settings: &Settings) -> (Container, Option<String>) {
    match settings.output_format {
        OutputFormat::Mp4 => (Container::Mp4, None),
        OutputFormat::Mov => (Container::Mov, None),
        OutputFormat::Mkv => (Container::Mkv, None),
        OutputFormat::KeepSource => {
            let ext = input_ext(input);
            match Container::from_ext(&ext) {
                Some(c) => (c, None),
                None => (Container::Mp4, Some(format!("Saved as MP4 because .{ext} isn't a supported output container."))),
            }
        }
    }
}

/// `dir/stem{suffix}.ext`, made unique so it never overwrites anything,
/// least of all the source.
pub fn output_path_for(input: &Path, settings: &Settings) -> PathBuf {
    let (container, _) = target_container(input, settings);
    let keep_ext = settings.output_format == OutputFormat::KeepSource && input_ext(input) == "m4v";
    let ext = if keep_ext { "m4v" } else { container.ext() };
    let dir = settings
        .output_dir
        .as_deref()
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| input.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
    let suffix = if settings.suffix.is_empty() { "_wm" } else { settings.suffix.as_str() };
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("{stem}{suffix}.{ext}") } else { format!("{stem}{suffix}_{n}.{ext}") };
        let p = dir.join(name);
        if !p.exists() && p != input {
            return p;
        }
        n += 1;
    }
}

fn anchor_xy(anchor: Anchor, mx: u32, my: u32) -> (String, String) {
    let left = mx.to_string();
    let right = format!("W-w-{mx}");
    let hcenter = "(W-w)/2".to_string();
    let top = my.to_string();
    let bottom = format!("H-h-{my}");
    let vcenter = "(H-h)/2".to_string();
    use Anchor::*;
    match anchor {
        TopLeft => (left, top),
        TopCenter => (hcenter, top),
        TopRight => (right, top),
        CenterLeft => (left, vcenter),
        Center => (hcenter, vcenter),
        CenterRight => (right, vcenter),
        BottomLeft => (left, bottom),
        BottomCenter => (hcenter, bottom),
        BottomRight => (right, bottom),
    }
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The `enable=` expression for the time range, if any.
fn enable_expr(settings: &Settings) -> Option<String> {
    let start = settings.start.filter(|s| *s > 0.0);
    let end = settings.end.filter(|e| *e > 0.0);
    match (start, end) {
        (Some(s), Some(e)) => Some(format!("between(t,{},{})", fmt_num(s), fmt_num(e))),
        (Some(s), None) => Some(format!("gte(t,{})", fmt_num(s))),
        (None, Some(e)) => Some(format!("lte(t,{})", fmt_num(e))),
        (None, None) => None,
    }
}

fn is_animated_logo(logo: &Path) -> bool {
    matches!(input_ext(logo).as_str(), "gif")
}

/// Overlay's internal format. Matching the source's layout matters: with
/// `format=auto` FFmpeg converts the whole frame (e.g. to 4:4:4 and back),
/// which changes pixels far away from the logo.
fn overlay_format(probe: &ProbeInfo, ffmpeg_major: u32) -> &'static str {
    let deep_ok = ffmpeg_major >= 5;
    match probe.pix_fmt.as_str() {
        "yuv420p" | "yuvj420p" | "nv12" => "yuv420",
        "yuv422p" | "yuvj422p" => "yuv422",
        "yuv444p" | "yuvj444p" => "yuv444",
        "yuv420p10le" if deep_ok => "yuv420p10",
        "yuv422p10le" if deep_ok => "yuv422p10",
        "yuv444p10le" if deep_ok => "yuv444p10",
        "gbrp" => "gbrp",
        _ => "auto",
    }
}

/// Logo branch + overlay, ending in `[ov]`.
fn overlay_graph(probe: &ProbeInfo, settings: &Settings, logo: &Path, ffmpeg_major: u32) -> String {
    let (w, _) = probe.display_size();
    let w = w.max(2) as f64;
    let logo_w = ((w * settings.scale_pct.clamp(0.5, 100.0) / 100.0).round() as u32).max(2);
    let mx = (w * settings.margin_x_pct.clamp(0.0, 50.0) / 100.0).round() as u32;
    let my = (w * settings.margin_y_pct.clamp(0.0, 50.0) / 100.0).round() as u32;
    let (x, y) = anchor_xy(settings.anchor, mx, my);

    let mut logo_chain = format!("[1:v]format=rgba,scale={logo_w}:-1:flags=lanczos");
    let opacity = settings.opacity.clamp(0.0, 1.0);
    if opacity < 0.999 {
        logo_chain.push_str(&format!(",colorchannelmixer=aa={}", fmt_num(opacity)));
    }
    logo_chain.push_str("[wm]");

    let mut ov = format!("[0:{}][wm]overlay=x={x}:y={y}:format={}", probe.video_index, overlay_format(probe, ffmpeg_major));
    if is_animated_logo(logo) {
        ov.push_str(":shortest=1");
    }
    if let Some(e) = enable_expr(settings) {
        ov.push_str(&format!(":enable='{e}'"));
    }
    ov.push_str("[ov]");
    format!("{logo_chain};{ov}")
}

/// Pixel format a software encoder should write, keeping the source's
/// depth and chroma layout when the encoder can.
fn sw_pix_fmt(probe: &ProbeInfo, encoder: &str) -> String {
    let src = probe.pix_fmt.as_str();
    let plain = if probe.bit_depth() > 8 { "yuv420p10le" } else { "yuv420p" };
    match encoder {
        "libsvtav1" => plain.into(),
        "libopenh264" | "mpeg4" => "yuv420p".into(),
        "ffv1" => src.into(),
        _ => {
            let keep = (src.starts_with("yuv") && !src.starts_with("yuva") && !src.contains("16")) || src.starts_with("gray");
            if keep {
                src.replace("yuvj", "yuv")
            } else {
                plain.into()
            }
        }
    }
}

fn prores_profile(probe: &ProbeInfo) -> u8 {
    match probe.profile.as_deref().unwrap_or("").to_ascii_lowercase().as_str() {
        p if p.contains("proxy") => 0,
        p if p.contains("lt") => 1,
        p if p.contains("4444") && p.contains("xq") => 5,
        p if p.contains("4444") => 4,
        p if p.contains("hq") => 3,
        _ => 3,
    }
}

/// Bitrate target for hardware encoders: 1.5x the source, never below 2 Mb/s.
fn hw_bitrate(probe: &ProbeInfo) -> u64 {
    let (w, h) = probe.display_size();
    let guess = (w as u64 * h as u64 * 30 / 5).max(1); // ~0.2 bits/pixel at 30 fps
    let src = probe.video_bit_rate.or(probe.bit_rate).unwrap_or(guess);
    (src * 3 / 2).max(2_000_000)
}

struct VideoPlan {
    encoder: String,
    opts: Vec<String>,
    /// Appended to the filter graph after the overlay.
    tail: String,
    pre_input: Vec<String>,
    container: Container,
}

fn sv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn plan_video(probe: &ProbeInfo, settings: &Settings, env: &Env, mut container: Container, notes: &mut Vec<String>) -> VideoPlan {
    let codec = probe.video_codec.as_str();
    let deep = probe.bit_depth() > 8;
    let fmt_tail = |enc: &str| format!(",format={}", sw_pix_fmt(probe, enc));

    // Fast: hardware encoder.
    if settings.quality == Quality::Fast {
        match (&env.hw, container) {
            (Some(hw), c) if c != Container::Webm => {
                let use_hevc = (codec == "hevc" || deep) && hw.hevc.is_some();
                let enc = if use_hevc { hw.hevc.clone().unwrap() } else { hw.h264.clone() };
                let br = hw_bitrate(probe);
                let mut opts = vec!["-b:v".into(), br.to_string(), "-maxrate".into(), (br * 2).to_string(), "-bufsize".into(), (br * 2).to_string()];
                if use_hevc && matches!(container, Container::Mp4 | Container::Mov) {
                    opts.extend(sv(&["-tag:v", "hvc1"]));
                }
                let (tail, pre) = match hw.kind.as_str() {
                    "vaapi" => (
                        format!(",format={},hwupload", if use_hevc && deep { "p010le" } else { "nv12" }),
                        vec!["-vaapi_device".into(), hw.device.clone().unwrap_or_else(|| "/dev/dri/renderD128".into())],
                    ),
                    "nvenc" => {
                        opts.extend(sv(&["-preset", "p6"]));
                        (format!(",format={}", if use_hevc && deep { "p010le" } else { "yuv420p" }), vec![])
                    }
                    _ => (format!(",format={}", if use_hevc && deep { "p010le" } else { "nv12" }), vec![]),
                };
                if deep && !use_hevc {
                    notes.push("Your GPU's encoder has no HEVC, so this 10-bit video is saved as 8-bit H.264.".into());
                }
                return VideoPlan { encoder: enc, opts, tail, pre_input: pre, container };
            }
            (Some(_), _) => notes.push("Hardware encoders can't write WebM, so this file uses the software encoder.".into()),
            (None, _) => notes.push("No working hardware encoder was found, so Fast mode uses a faster software preset.".into()),
        }
    }
    let fast = settings.quality == Quality::Fast;
    let preset = if fast { "veryfast" } else { "slow" };

    // Lossless.
    if settings.quality == Quality::Lossless {
        if container == Container::Webm && env.has("libvpx-vp9") {
            let enc = "libvpx-vp9";
            return VideoPlan { encoder: enc.into(), opts: sv(&["-lossless", "1", "-row-mt", "1"]), tail: fmt_tail(enc), pre_input: vec![], container };
        }
        if !deep && env.has("libx264") && container != Container::Webm {
            let enc = "libx264";
            notes.push("Lossless H.264 is very large and won't play in QuickTime or browsers; use VLC or mpv.".into());
            return VideoPlan { encoder: enc.into(), opts: sv(&["-qp", "0", "-preset", "veryfast"]), tail: fmt_tail(enc), pre_input: vec![], container };
        }
        if deep && env.has("libx265") && container != Container::Webm {
            let enc = "libx265";
            let mut opts = sv(&["-x265-params", "lossless=1", "-preset", "fast"]);
            if matches!(container, Container::Mp4 | Container::Mov) {
                opts.extend(sv(&["-tag:v", "hvc1"]));
            }
            return VideoPlan { encoder: enc.into(), opts, tail: fmt_tail(enc), pre_input: vec![], container };
        }
        if container != Container::Mkv {
            notes.push("Saved as MKV, because the lossless FFV1 codec needs it.".into());
        }
        container = Container::Mkv;
        let enc = "ffv1";
        return VideoPlan { encoder: enc.into(), opts: sv(&["-level", "3", "-g", "1", "-slices", "16", "-slicecrc", "1"]), tail: fmt_tail(enc), pre_input: vec![], container };
    }

    // Visually lossless (and Fast without hardware): same codec family as the source.
    let crf_x264 = if fast { "20" } else { "17" };
    let crf_x265 = if fast { "22" } else { "18" };

    let vp9_source = codec == "vp9" || codec == "vp8";
    let prefer_av1 = codec == "av1" && env.has("libsvtav1");
    if (container == Container::Webm || (vp9_source && container != Container::Mov)) && !prefer_av1 && env.has("libvpx-vp9") {
        let enc = "libvpx-vp9";
        let cpu = if fast { "4" } else { "2" };
        return VideoPlan { encoder: enc.into(), opts: sv(&["-crf", "15", "-b:v", "0", "-row-mt", "1", "-deadline", "good", "-cpu-used", cpu]), tail: fmt_tail(enc), pre_input: vec![], container };
    }
    if codec == "av1" && env.has("libsvtav1") && container != Container::Mov {
        let enc = "libsvtav1";
        return VideoPlan { encoder: enc.into(), opts: sv(&["-crf", "20", "-preset", if fast { "8" } else { "5" }]), tail: fmt_tail(enc), pre_input: vec![], container };
    }
    if container == Container::Webm {
        // No VP9/AV1 encoder in this build: fall back to MKV + H.264.
        notes.push("This FFmpeg has no VP9 encoder, so the file is saved as MKV with H.264.".into());
        container = Container::Mkv;
    }
    if codec == "prores" && matches!(container, Container::Mov | Container::Mkv) && env.has("prores_ks") {
        let p = prores_profile(probe);
        let pix = if p >= 4 { "yuva444p10le" } else { "yuv422p10le" };
        return VideoPlan { encoder: "prores_ks".into(), opts: vec!["-profile:v".into(), p.to_string(), "-vendor".into(), "apl0".into()], tail: format!(",format={pix}"), pre_input: vec![], container };
    }
    if (codec == "hevc" || deep) && env.has("libx265") {
        let enc = "libx265";
        let mut opts = sv(&["-crf", crf_x265, "-preset", preset]);
        if matches!(container, Container::Mp4 | Container::Mov) {
            opts.extend(sv(&["-tag:v", "hvc1"]));
        }
        if probe.is_hdr() {
            notes.push("HDR colour tags are kept, but HDR10 mastering metadata may be dropped.".into());
        }
        return VideoPlan { encoder: enc.into(), opts, tail: fmt_tail(enc), pre_input: vec![], container };
    }
    if env.has("libx264") {
        let enc = "libx264";
        return VideoPlan { encoder: enc.into(), opts: sv(&["-crf", crf_x264, "-preset", preset]), tail: fmt_tail(enc), pre_input: vec![], container };
    }
    if let Some(hw) = &env.hw {
        if container != Container::Webm {
            notes.push("This FFmpeg has no x264, so the hardware H.264 encoder is used.".into());
            let br = hw_bitrate(probe);
            let mut pre = vec![];
            let tail = if hw.kind == "vaapi" {
                pre = vec!["-vaapi_device".into(), hw.device.clone().unwrap_or_default()];
                ",format=nv12,hwupload".to_string()
            } else {
                ",format=nv12".to_string()
            };
            return VideoPlan { encoder: hw.h264.clone(), opts: vec!["-b:v".into(), br.to_string()], tail, pre_input: pre, container };
        }
    }
    if env.has("libopenh264") {
        let enc = "libopenh264";
        notes.push("This FFmpeg has no x264, so OpenH264 is used at a high bitrate. Quality may be lower.".into());
        let br = hw_bitrate(probe) * 2;
        return VideoPlan { encoder: enc.into(), opts: vec!["-b:v".into(), br.to_string()], tail: fmt_tail(enc), pre_input: vec![], container };
    }
    notes.push("This FFmpeg has no H.264 encoder, so MPEG-4 Part 2 is used. Install a full FFmpeg for better results.".into());
    VideoPlan { encoder: "mpeg4".into(), opts: sv(&["-q:v", "1"]), tail: fmt_tail("mpeg4"), pre_input: vec![], container }
}

fn color_args(probe: &ProbeInfo) -> Vec<String> {
    let mut a = vec![];
    let mut push = |flag: &str, v: &Option<String>| {
        if let Some(v) = v {
            a.push(flag.to_string());
            a.push(v.clone());
        }
    };
    push("-color_primaries", &probe.color_primaries);
    push("-color_trc", &probe.color_transfer);
    push("-colorspace", &probe.color_space);
    push("-color_range", &probe.color_range);
    a
}

/// Build the full FFmpeg command for one video.
pub fn build_job(input: &Path, logo: &Path, settings: &Settings, probe: &ProbeInfo, env: &Env) -> Job {
    let mut notes = vec![];
    let (container0, note) = target_container(input, settings);
    notes.extend(note);
    let plan = plan_video(probe, settings, env, container0, &mut notes);
    let container = plan.container;

    let mut output = output_path_for(input, settings);
    if output.extension().and_then(|e| e.to_str()) != Some(container.ext()) && !(container == Container::Mp4 && output.extension().and_then(|e| e.to_str()) == Some("m4v")) {
        let mut s = settings.clone();
        s.output_format = match container {
            Container::Mp4 => OutputFormat::Mp4,
            Container::Mov => OutputFormat::Mov,
            Container::Mkv => OutputFormat::Mkv,
            Container::Webm => OutputFormat::KeepSource,
        };
        output = output_path_for(input, &s);
    }

    let graph = format!("{}{}[vout]", overlay_graph(probe, settings, logo, env.major).trim_end_matches("[ov]"), plan.tail);

    let mut a: Vec<String> = sv(&["-hide_banner", "-nostdin", "-y", "-loglevel", "warning"]);
    a.extend(plan.pre_input.clone());
    a.push("-i".into());
    a.push(input.to_string_lossy().into_owned());
    if is_animated_logo(logo) {
        a.extend(sv(&["-ignore_loop", "0"]));
    }
    a.push("-i".into());
    a.push(logo.to_string_lossy().into_owned());
    a.extend(["-filter_complex".into(), graph]);
    a.extend(sv(&["-map", "[vout]", "-map", "0:a?"]));

    // Subtitles: copy only when the container family stays the same.
    let same_family = Container::from_ext(&input_ext(input)) == Some(container);
    let keep_subs = same_family && !probe.subtitle_codecs.is_empty();
    if keep_subs {
        a.extend(sv(&["-map", "0:s?", "-c:s", "copy"]));
    } else if !probe.subtitle_codecs.is_empty() {
        notes.push("Subtitle tracks were left out because the output container is different.".into());
    }
    a.extend(sv(&["-map_metadata", "0", "-map_chapters", "0"]));

    a.extend(["-c:v".into(), plan.encoder.clone()]);
    a.extend(plan.opts.clone());
    a.extend(color_args(probe));

    // Audio: copy untouched unless the container can't hold the codec.
    if probe.audio_codecs.iter().all(|c| container.audio_copy_ok(c)) {
        a.extend(sv(&["-c:a", "copy"]));
    } else if container == Container::Webm {
        a.extend(sv(&["-c:a", "libopus", "-b:a", "256k"]));
        notes.push("Audio was re-encoded to Opus because WebM can't hold the original codec.".into());
    } else {
        a.extend(sv(&["-c:a", "aac", "-b:a", "320k"]));
        notes.push(format!("Audio was re-encoded to AAC 320k because {} can't hold the original codec.", container.ext().to_uppercase()));
    }

    // Keep every frame's original timestamp (no dropped or duplicated frames).
    if env.major >= 5 {
        a.extend(sv(&["-fps_mode", "passthrough"]));
    } else {
        a.extend(sv(&["-vsync", "passthrough"]));
    }
    if matches!(container, Container::Mp4 | Container::Mov) {
        a.extend(sv(&["-movflags", "+faststart"]));
    }
    a.extend(sv(&["-progress", "pipe:1", "-nostats"]));
    a.push(output.to_string_lossy().into_owned());

    Job { args: a, output, encoder: plan.encoder, notes }
}

/// Arguments that render one preview frame at `time` seconds to `out_png`,
/// at most 1280 px wide.
pub fn build_preview(input: &Path, logo: &Path, settings: &Settings, probe: &ProbeInfo, time: f64, out_png: &Path) -> Vec<String> {
    let t = time.clamp(0.0, (probe.duration - 0.05).max(0.0));
    let graph = format!(
        "{}{}[vout]",
        overlay_graph(probe, settings, logo, 99).trim_end_matches("[ov]"),
        ",scale='min(1280,iw)':-2:flags=bicubic,format=rgb24"
    );
    let mut a = sv(&["-hide_banner", "-nostdin", "-y", "-loglevel", "error", "-copyts", "-ss"]);
    a.push(fmt_num(t));
    a.push("-i".into());
    a.push(input.to_string_lossy().into_owned());
    if is_animated_logo(logo) {
        a.extend(sv(&["-ignore_loop", "0"]));
    }
    a.push("-i".into());
    a.push(logo.to_string_lossy().into_owned());
    a.extend(["-filter_complex".into(), graph]);
    a.extend(sv(&["-map", "[vout]", "-frames:v", "1", "-update", "1", "-f", "image2", "-c:v", "png"]));
    a.push(out_png.to_string_lossy().into_owned());
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::locate::{HwEncoder, Tools};

    fn env(encoders: &[&str], hw: Option<HwEncoder>) -> Env {
        Env {
            tools: Tools { ffmpeg: "ffmpeg".into(), ffprobe: "ffprobe".into() },
            version: "ffmpeg version 6.1".into(),
            major: 6,
            encoders: encoders.iter().map(|s| s.to_string()).collect(),
            hw,
        }
    }

    fn h264_1080p() -> ProbeInfo {
        ProbeInfo {
            format_name: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            duration: 10.0,
            video_codec: "h264".into(),
            width: 1920,
            height: 1080,
            pix_fmt: "yuv420p".into(),
            color_primaries: Some("bt709".into()),
            color_transfer: Some("bt709".into()),
            color_space: Some("bt709".into()),
            color_range: Some("tv".into()),
            audio_codecs: vec!["aac".into()],
            ..Default::default()
        }
    }

    fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter().position(|a| a == flag).map(|i| args[i + 1].as_str())
    }

    #[test]
    fn default_job_keeps_codec_audio_and_color() {
        let s = Settings::default();
        let job = build_job(Path::new("/v/clip.mp4"), Path::new("/v/logo.png"), &s, &h264_1080p(), &env(&["libx264", "libx265"], None));
        assert_eq!(job.encoder, "libx264");
        assert_eq!(arg_after(&job.args, "-crf"), Some("17"));
        assert_eq!(arg_after(&job.args, "-c:a"), Some("copy"));
        assert_eq!(arg_after(&job.args, "-colorspace"), Some("bt709"));
        assert_eq!(arg_after(&job.args, "-fps_mode"), Some("passthrough"));
        assert_eq!(arg_after(&job.args, "-map_metadata"), Some("0"));
        assert_eq!(job.output, PathBuf::from("/v/clip_wm.mp4"));
        // 15% of 1920 = 288 px logo, 3% margin = 58 px, bottom right.
        let g = arg_after(&job.args, "-filter_complex").unwrap();
        assert_eq!(g, "[1:v]format=rgba,scale=288:-1:flags=lanczos[wm];[0:0][wm]overlay=x=W-w-58:y=H-h-58:format=yuv420,format=yuv420p[vout]");
        assert!(job.notes.is_empty(), "{:?}", job.notes);
    }

    #[test]
    fn opacity_time_range_and_anchor() {
        let s = Settings { anchor: Anchor::TopCenter, opacity: 0.5, start: Some(2.0), end: Some(7.5), ..Default::default() };
        let job = build_job(Path::new("/v/a.mp4"), Path::new("/v/l.png"), &s, &h264_1080p(), &env(&["libx264"], None));
        let g = arg_after(&job.args, "-filter_complex").unwrap();
        assert!(g.contains("colorchannelmixer=aa=0.5"), "{g}");
        assert!(g.contains("overlay=x=(W-w)/2:y=58:format=yuv420:enable='between(t,2,7.5)'"), "{g}");
    }

    #[test]
    fn hevc_10bit_uses_x265_with_hvc1_tag() {
        let p = ProbeInfo { video_codec: "hevc".into(), pix_fmt: "yuv420p10le".into(), ..h264_1080p() };
        let job = build_job(Path::new("/v/a.mov"), Path::new("/v/l.png"), &Settings::default(), &p, &env(&["libx264", "libx265"], None));
        assert_eq!(job.encoder, "libx265");
        assert_eq!(arg_after(&job.args, "-tag:v"), Some("hvc1"));
        assert!(arg_after(&job.args, "-filter_complex").unwrap().ends_with("format=yuv420p10le[vout]"));
        assert_eq!(job.output, PathBuf::from("/v/a_wm.mov"));
    }

    #[test]
    fn rotated_video_uses_display_width() {
        let p = ProbeInfo { rotation: 90, ..h264_1080p() };
        let job = build_job(Path::new("/v/a.mp4"), Path::new("/v/l.png"), &Settings::default(), &p, &env(&["libx264"], None));
        // Display width is 1080, so the logo is 162 px.
        assert!(arg_after(&job.args, "-filter_complex").unwrap().contains("scale=162:-1"));
    }

    #[test]
    fn pcm_audio_into_mp4_is_reencoded() {
        let p = ProbeInfo { audio_codecs: vec!["pcm_s16le".into()], subtitle_codecs: vec!["subrip".into()], ..h264_1080p() };
        let s = Settings { output_format: OutputFormat::Mp4, ..Default::default() };
        let job = build_job(Path::new("/v/a.mkv"), Path::new("/v/l.png"), &s, &p, &env(&["libx264"], None));
        assert_eq!(arg_after(&job.args, "-c:a"), Some("aac"));
        assert!(!job.args.iter().any(|a| a == "0:s?"));
        assert_eq!(job.notes.len(), 2);
        assert_eq!(job.output, PathBuf::from("/v/a_wm.mp4"));
    }

    #[test]
    fn mkv_keeps_subtitles() {
        let p = ProbeInfo { subtitle_codecs: vec!["subrip".into()], ..h264_1080p() };
        let job = build_job(Path::new("/v/a.mkv"), Path::new("/v/l.png"), &Settings::default(), &p, &env(&["libx264"], None));
        assert_eq!(arg_after(&job.args, "-c:s"), Some("copy"));
        assert!(!job.args.iter().any(|a| a == "-movflags"));
    }

    #[test]
    fn lossless_modes() {
        let s = Settings { quality: Quality::Lossless, ..Default::default() };
        let job = build_job(Path::new("/v/a.mp4"), Path::new("/v/l.png"), &s, &h264_1080p(), &env(&["libx264", "ffv1"], None));
        assert_eq!(arg_after(&job.args, "-qp"), Some("0"));
        // No x264: falls back to FFV1 in MKV.
        let job = build_job(Path::new("/v/a.mp4"), Path::new("/v/l.png"), &s, &h264_1080p(), &env(&["ffv1"], None));
        assert_eq!(job.encoder, "ffv1");
        assert_eq!(job.output, PathBuf::from("/v/a_wm.mkv"));
    }

    #[test]
    fn fast_mode_uses_vaapi_when_detected() {
        let hw = HwEncoder { kind: "vaapi".into(), h264: "h264_vaapi".into(), hevc: Some("hevc_vaapi".into()), device: Some("/dev/dri/renderD128".into()) };
        let s = Settings { quality: Quality::Fast, ..Default::default() };
        let job = build_job(Path::new("/v/a.mp4"), Path::new("/v/l.png"), &s, &h264_1080p(), &env(&["libx264"], Some(hw)));
        assert_eq!(job.encoder, "h264_vaapi");
        assert_eq!(arg_after(&job.args, "-vaapi_device"), Some("/dev/dri/renderD128"));
        assert!(arg_after(&job.args, "-filter_complex").unwrap().ends_with("format=nv12,hwupload[vout]"));
        // Fast without hardware falls back to a fast x264 preset.
        let job = build_job(Path::new("/v/a.mp4"), Path::new("/v/l.png"), &s, &h264_1080p(), &env(&["libx264"], None));
        assert_eq!(arg_after(&job.args, "-preset"), Some("veryfast"));
    }

    #[test]
    fn old_ffmpeg_uses_vsync() {
        let mut e = env(&["libx264"], None);
        e.major = 4;
        let job = build_job(Path::new("/v/a.mp4"), Path::new("/v/l.png"), &Settings::default(), &h264_1080p(), &e);
        assert_eq!(arg_after(&job.args, "-vsync"), Some("passthrough"));
    }

    #[test]
    fn unknown_container_becomes_mp4() {
        let job = build_job(Path::new("/v/a.avi"), Path::new("/v/l.png"), &Settings::default(), &h264_1080p(), &env(&["libx264"], None));
        assert_eq!(job.output, PathBuf::from("/v/a_wm.mp4"));
        assert_eq!(job.notes.len(), 1);
    }

    #[test]
    fn output_dir_and_suffix() {
        let s = Settings { output_dir: Some("/out".into()), suffix: "-logo".into(), ..Default::default() };
        assert_eq!(output_path_for(Path::new("/v/a.mp4"), &s), PathBuf::from("/out/a-logo.mp4"));
    }
}
