use serde::{Deserialize, Serialize};

/// Where the logo sits on the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// How the video stream is re-encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Quality {
    /// Same codec as the source at a very low CRF. Looks identical to the
    /// source, roughly the same size. The default.
    VisuallyLossless,
    /// Mathematically lossless (x264 `-qp 0`, or FFV1 in MKV). Every pixel
    /// outside the logo is bit-exact, but files are much larger.
    Lossless,
    /// Hardware encoder (VideoToolbox / NVENC / VAAPI) at high quality.
    /// Much faster, slightly larger for the same quality.
    Fast,
}

/// Which container the output uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    /// Same container as the input (mp4 stays mp4, mov stays mov, ...).
    KeepSource,
    Mp4,
    Mov,
    Mkv,
}

/// Everything the user can set for a job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub anchor: Anchor,
    /// Horizontal gap from the nearest edge, in % of the video width.
    pub margin_x_pct: f64,
    /// Vertical gap from the nearest edge, in % of the video width
    /// (width, not height, so both margins look equal).
    pub margin_y_pct: f64,
    /// Logo width as % of the video width.
    pub scale_pct: f64,
    /// 0.0 (invisible) to 1.0 (opaque).
    pub opacity: f64,
    /// Show the logo from this time (seconds). `None` = from the start.
    pub start: Option<f64>,
    /// Hide the logo after this time (seconds). `None` = until the end.
    pub end: Option<f64>,
    pub quality: Quality,
    pub output_format: OutputFormat,
    /// Folder for outputs. `None` = next to each source file.
    pub output_dir: Option<String>,
    /// Appended to the file name, e.g. `clip.mp4` -> `clip_wm.mp4`.
    pub suffix: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            anchor: Anchor::BottomRight,
            margin_x_pct: 3.0,
            margin_y_pct: 3.0,
            scale_pct: 15.0,
            opacity: 1.0,
            start: None,
            end: None,
            quality: Quality::VisuallyLossless,
            output_format: OutputFormat::KeepSource,
            output_dir: None,
            suffix: "_wm".into(),
        }
    }
}
