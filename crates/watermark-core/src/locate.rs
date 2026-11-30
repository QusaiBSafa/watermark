use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

/// Paths to the FFmpeg binaries the app will use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

/// A hardware encoder that passed a real test encode on this machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HwEncoder {
    /// `videotoolbox`, `nvenc`, `vaapi` or `qsv`.
    pub kind: String,
    pub h264: String,
    pub hevc: Option<String>,
    /// VAAPI render node, e.g. `/dev/dri/renderD128`.
    pub device: Option<String>,
}

/// What the installed FFmpeg can do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Env {
    pub tools: Tools,
    /// First line of `ffmpeg -version`.
    pub version: String,
    /// Major version, or 99 for git builds.
    pub major: u32,
    /// Names of all encoders this build has.
    pub encoders: Vec<String>,
    pub hw: Option<HwEncoder>,
}

impl Env {
    pub fn has(&self, encoder: &str) -> bool {
        self.encoders.iter().any(|e| e == encoder)
    }
}

fn is_file(p: &Path) -> bool {
    p.is_file()
}

/// Find `ffmpeg` and `ffprobe`.
///
/// Search order: the user's custom path (a file or a folder), a copy bundled
/// next to the app executable, then `PATH` and the usual install folders
/// (GUI apps on macOS don't inherit the shell's `PATH`, so Homebrew's folders
/// are listed explicitly).
pub fn find_tools(custom: Option<&str>, bundled_dir: Option<&Path>) -> Result<Tools, String> {
    let mut dirs: Vec<PathBuf> = Vec::new();

    if let Some(c) = custom.map(str::trim).filter(|c| !c.is_empty()) {
        let p = PathBuf::from(c);
        if is_file(&p) {
            let probe = p.with_file_name(format!("ffprobe{EXE}"));
            if !is_file(&probe) {
                return Err(format!("Found {} but no ffprobe next to it.", p.display()));
            }
            return Ok(Tools { ffmpeg: p, ffprobe: probe });
        }
        if p.is_dir() {
            dirs.push(p);
        } else {
            return Err(format!("The FFmpeg path {c} does not exist."));
        }
    }
    if let Some(d) = bundled_dir {
        dirs.push(d.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/snap/bin", "/opt/local/bin"] {
        dirs.push(PathBuf::from(d));
    }

    for d in dirs {
        let ffmpeg = d.join(format!("ffmpeg{EXE}"));
        let ffprobe = d.join(format!("ffprobe{EXE}"));
        if is_file(&ffmpeg) && is_file(&ffprobe) {
            return Ok(Tools { ffmpeg, ffprobe });
        }
    }
    Err("FFmpeg was not found. Install it (Ubuntu: `sudo apt install ffmpeg`, macOS: `brew install ffmpeg`) or set its path in Settings.".into())
}

/// Parse the major version from `ffmpeg version 6.1.1-3ubuntu5 ...`,
/// `ffmpeg version n7.1 ...` or a git build (`N-11xxxx-g...`, treated as newest).
pub fn parse_major(version_line: &str) -> u32 {
    let v = version_line.split_whitespace().nth(2).unwrap_or("");
    let v = v.trim_start_matches('n');
    v.split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|d| d.parse().ok())
        .filter(|_| !v.starts_with('N'))
        .unwrap_or(99)
}

/// Parse encoder names from `ffmpeg -hide_banner -encoders`.
pub fn parse_encoders(out: &str) -> Vec<String> {
    out.lines()
        .skip_while(|l| !l.trim_start().starts_with("------"))
        .skip(1)
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let flags = it.next()?;
            if flags.len() == 6 {
                it.next().map(str::to_owned)
            } else {
                None
            }
        })
        .collect()
}

fn run_ok(ffmpeg: &Path, args: &[&str]) -> bool {
    Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn test_encode(ffmpeg: &Path, pre: &[&str], vf: &str, encoder: &str) -> bool {
    let mut args: Vec<&str> = vec!["-hide_banner", "-loglevel", "error"];
    args.extend_from_slice(pre);
    args.extend_from_slice(&["-f", "lavfi", "-i", "color=black:s=256x256:r=25:d=0.2", "-vf", vf, "-frames:v", "2", "-c:v", encoder, "-f", "null", "-"]);
    run_ok(ffmpeg, &args)
}

/// Try the hardware encoders this build lists, and keep the first that
/// actually works (a listed encoder may have no GPU or driver behind it).
pub fn detect_hw(ffmpeg: &Path, encoders: &[String]) -> Option<HwEncoder> {
    let has = |e: &str| encoders.iter().any(|x| x == e);
    let hevc = |e: &str| has(e).then(|| e.to_string());

    if has("h264_videotoolbox") && test_encode(ffmpeg, &[], "format=nv12", "h264_videotoolbox") {
        return Some(HwEncoder { kind: "videotoolbox".into(), h264: "h264_videotoolbox".into(), hevc: hevc("hevc_videotoolbox"), device: None });
    }
    if has("h264_nvenc") && test_encode(ffmpeg, &[], "format=yuv420p", "h264_nvenc") {
        return Some(HwEncoder { kind: "nvenc".into(), h264: "h264_nvenc".into(), hevc: hevc("hevc_nvenc"), device: None });
    }
    if has("h264_vaapi") {
        for n in 128..=131 {
            let dev = format!("/dev/dri/renderD{n}");
            if Path::new(&dev).exists() && test_encode(ffmpeg, &["-vaapi_device", &dev], "format=nv12,hwupload", "h264_vaapi") {
                return Some(HwEncoder { kind: "vaapi".into(), h264: "h264_vaapi".into(), hevc: hevc("hevc_vaapi"), device: Some(dev) });
            }
        }
    }
    if has("h264_qsv") && test_encode(ffmpeg, &[], "format=nv12", "h264_qsv") {
        return Some(HwEncoder { kind: "qsv".into(), h264: "h264_qsv".into(), hevc: hevc("hevc_qsv"), device: None });
    }
    None
}

/// Find FFmpeg and work out what it supports.
pub fn detect_env(custom: Option<&str>, bundled_dir: Option<&Path>) -> Result<Env, String> {
    let tools = find_tools(custom, bundled_dir)?;
    let out = Command::new(&tools.ffmpeg)
        .args(["-hide_banner", "-version"])
        .output()
        .map_err(|e| format!("Could not run {}: {e}", tools.ffmpeg.display()))?;
    let version = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").to_string();
    let enc_out = Command::new(&tools.ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .output()
        .map_err(|e| format!("Could not list encoders: {e}"))?;
    let encoders = parse_encoders(&String::from_utf8_lossy(&enc_out.stdout));
    let hw = detect_hw(&tools.ffmpeg, &encoders);
    Ok(Env { major: parse_major(&version), tools, version, encoders, hw })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_major("ffmpeg version 6.1.1-3ubuntu5 Copyright (c) 2000-2023"), 6);
        assert_eq!(parse_major("ffmpeg version 4.4.2-0ubuntu0.22.04.1 Copyright"), 4);
        assert_eq!(parse_major("ffmpeg version n7.1 Copyright"), 7);
        assert_eq!(parse_major("ffmpeg version N-117000-gabcdef Copyright"), 99);
    }

    #[test]
    fn encoders() {
        let out = "Encoders:\n V..... = Video\n ------\n V....D libx264              libx264 H.264\n A....D aac                  AAC\n V....D h264_vaapi           H.264/AVC (VAAPI)\n";
        assert_eq!(parse_encoders(out), vec!["libx264", "aac", "h264_vaapi"]);
    }
}
