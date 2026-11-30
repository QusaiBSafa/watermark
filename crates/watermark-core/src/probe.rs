use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

/// What we need to know about a source file to re-encode it faithfully.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeInfo {
    /// ffprobe's container name list, e.g. `mov,mp4,m4a,3gp,3g2,mj2`.
    pub format_name: String,
    /// Seconds. 0 when unknown.
    pub duration: f64,
    /// Whole-file bitrate in bits/s, when known.
    pub bit_rate: Option<u64>,
    /// Absolute stream index of the main video stream (cover art skipped).
    pub video_index: usize,
    pub video_codec: String,
    pub profile: Option<String>,
    /// Coded size, before rotation.
    pub width: u32,
    pub height: u32,
    /// Rotation from the display matrix, in degrees (0, 90, 180, 270).
    pub rotation: i32,
    pub pix_fmt: String,
    pub frame_rate: Option<String>,
    pub video_bit_rate: Option<u64>,
    pub color_range: Option<String>,
    pub color_space: Option<String>,
    pub color_transfer: Option<String>,
    pub color_primaries: Option<String>,
    pub audio_codecs: Vec<String>,
    pub subtitle_codecs: Vec<String>,
}

impl ProbeInfo {
    /// Size as shown on screen (FFmpeg auto-rotates on decode, so the
    /// overlay works in these coordinates).
    pub fn display_size(&self) -> (u32, u32) {
        if self.rotation.rem_euclid(180) == 90 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }

    /// Bit depth guessed from the pixel format name.
    pub fn bit_depth(&self) -> u8 {
        for d in ["16", "12", "10"] {
            if self.pix_fmt.contains(&format!("p{d}")) || self.pix_fmt.ends_with(&format!("{d}le")) || self.pix_fmt.ends_with(&format!("{d}be")) {
                return d.parse().unwrap();
            }
        }
        8
    }

    pub fn is_hdr(&self) -> bool {
        matches!(self.color_transfer.as_deref(), Some("smpte2084") | Some("arib-std-b67"))
    }

    /// True when ffprobe names one of these containers.
    pub fn container_is(&self, names: &[&str]) -> bool {
        self.format_name.split(',').any(|f| names.contains(&f))
    }
}

/// Run `ffprobe` on `path`.
pub fn probe(ffprobe: &Path, path: &Path) -> Result<ProbeInfo, String> {
    let out = Command::new(ffprobe)
        .args(["-v", "error", "-show_format", "-show_streams", "-of", "json"])
        .arg(path)
        .output()
        .map_err(|e| format!("Could not run ffprobe ({}): {e}", ffprobe.display()))?;
    if !out.status.success() {
        return Err(format!(
            "ffprobe could not read {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_probe_json(&String::from_utf8_lossy(&out.stdout))
}

fn s(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| !s.is_empty() && *s != "unknown" && *s != "N/A")
        .map(str::to_owned)
}

fn num<T: std::str::FromStr>(v: &Value) -> Option<T> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

/// Parse `ffprobe -show_format -show_streams -of json` output.
pub fn parse_probe_json(json: &str) -> Result<ProbeInfo, String> {
    let root: Value = serde_json::from_str(json).map_err(|e| format!("Bad ffprobe output: {e}"))?;
    let streams = root["streams"].as_array().cloned().unwrap_or_default();
    let format = &root["format"];

    let video = streams
        .iter()
        .find(|st| st["codec_type"] == "video" && st["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0)
        .ok_or("This file has no video stream.")?;

    let rotation = video["side_data_list"]
        .as_array()
        .and_then(|l| l.iter().find_map(|sd| sd["rotation"].as_f64()))
        .or_else(|| num::<f64>(&video["tags"]["rotate"]))
        .map(|r| (r.round() as i32).rem_euclid(360))
        .unwrap_or(0);

    let codecs_of = |kind: &str| -> Vec<String> {
        streams
            .iter()
            .filter(|st| st["codec_type"] == kind)
            .map(|st| s(&st["codec_name"]).unwrap_or_else(|| "unknown".into()))
            .collect()
    };

    let duration = num::<f64>(&format["duration"])
        .or_else(|| num::<f64>(&video["duration"]))
        .unwrap_or(0.0);

    Ok(ProbeInfo {
        format_name: s(&format["format_name"]).unwrap_or_default(),
        duration,
        bit_rate: num(&format["bit_rate"]),
        video_index: video["index"].as_u64().unwrap_or(0) as usize,
        video_codec: s(&video["codec_name"]).unwrap_or_else(|| "unknown".into()),
        profile: s(&video["profile"]),
        width: video["width"].as_u64().unwrap_or(0) as u32,
        height: video["height"].as_u64().unwrap_or(0) as u32,
        rotation,
        pix_fmt: s(&video["pix_fmt"]).unwrap_or_else(|| "yuv420p".into()),
        frame_rate: s(&video["avg_frame_rate"]).filter(|r| r != "0/0").or_else(|| s(&video["r_frame_rate"])),
        video_bit_rate: num(&video["bit_rate"]),
        color_range: s(&video["color_range"]),
        color_space: s(&video["color_space"]),
        color_transfer: s(&video["color_transfer"]),
        color_primaries: s(&video["color_primaries"]),
        audio_codecs: codecs_of("audio"),
        subtitle_codecs: codecs_of("subtitle"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rotated_iphone_clip() {
        let json = r#"{
          "streams": [
            {"index":0,"codec_type":"video","codec_name":"hevc","profile":"Main 10","width":1920,"height":1080,
             "pix_fmt":"yuv420p10le","avg_frame_rate":"30/1","color_range":"tv","color_space":"bt2020nc",
             "color_transfer":"arib-std-b67","color_primaries":"bt2020","disposition":{"attached_pic":0},
             "side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}]},
            {"index":1,"codec_type":"audio","codec_name":"aac"},
            {"index":2,"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1}}
          ],
          "format": {"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"12.5","bit_rate":"9000000"}
        }"#;
        let p = parse_probe_json(json).unwrap();
        assert_eq!(p.video_index, 0);
        assert_eq!(p.rotation, 270);
        assert_eq!(p.display_size(), (1080, 1920));
        assert_eq!(p.bit_depth(), 10);
        assert!(p.is_hdr());
        assert!(p.container_is(&["mp4"]));
        assert_eq!(p.audio_codecs, vec!["aac"]);
        assert_eq!(p.duration, 12.5);
    }

    #[test]
    fn skips_cover_art() {
        let json = r#"{"streams":[
            {"index":0,"codec_type":"video","codec_name":"png","disposition":{"attached_pic":1}},
            {"index":1,"codec_type":"video","codec_name":"h264","width":640,"height":360,"pix_fmt":"yuv420p","disposition":{"attached_pic":0}}
          ],"format":{"format_name":"matroska,webm","duration":"3.0"}}"#;
        let p = parse_probe_json(json).unwrap();
        assert_eq!(p.video_index, 1);
        assert_eq!(p.bit_depth(), 8);
        assert_eq!(p.color_space, None);
    }

    #[test]
    fn errors_without_video() {
        let json = r#"{"streams":[{"index":0,"codec_type":"audio","codec_name":"mp3"}],"format":{}}"#;
        assert!(parse_probe_json(json).is_err());
    }
}
