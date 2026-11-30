//! End-to-end tests that run the real FFmpeg on generated clips.
//! Skipped (with a message) when FFmpeg isn't installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use watermark_core::*;

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("wm-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn ff(env: &Env, args: &[&str]) -> String {
    let out = Command::new(&env.tools.ffmpeg).args(args).output().unwrap();
    assert!(out.status.success(), "ffmpeg {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn setup(name: &str) -> Option<(Env, PathBuf, PathBuf, PathBuf)> {
    let env = match detect_env(None, None) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("skipping: {e}");
            return None;
        }
    };
    let dir = tmpdir(name);
    let video = dir.join("source.mp4");
    let logo = dir.join("logo.png");
    // 3 s, 640x360 H.264 + AAC with a title tag and BT.709 tags.
    ff(&env, &[
        "-y", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=25:d=3",
        "-f", "lavfi", "-i", "sine=f=440:d=3",
        "-c:v", "libx264", "-crf", "23", "-pix_fmt", "yuv420p",
        "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
        "-c:a", "aac", "-shortest", "-metadata", "title=Holiday clip",
        video.to_str().unwrap(),
    ]);
    // Solid red 100x50 logo with alpha.
    ff(&env, &["-y", "-loglevel", "error", "-f", "lavfi", "-i", "color=red:s=100x50", "-frames:v", "1", "-pix_fmt", "rgba", logo.to_str().unwrap()]);
    Some((env, dir, video, logo))
}

fn md5_of(env: &Env, file: &Path, extra: &[&str]) -> String {
    let mut a = vec!["-loglevel", "error", "-i", file.to_str().unwrap()];
    a.extend_from_slice(extra);
    a.extend_from_slice(&["-f", "md5", "-"]);
    ff(env, &a).trim().to_string()
}

fn pixel(env: &Env, file: &Path, x: u32, y: u32) -> [u8; 3] {
    let out = Command::new(&env.tools.ffmpeg)
        .args(["-loglevel", "error", "-ss", "1", "-i", file.to_str().unwrap(), "-frames:v", "1",
               "-vf", &format!("crop=1:1:{x}:{y},format=rgb24"), "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    [out.stdout[0], out.stdout[1], out.stdout[2]]
}

#[test]
fn burns_logo_and_keeps_everything_else() {
    let Some((env, _dir, video, logo)) = setup("default") else { return };
    let src = probe(&env.tools.ffprobe, &video).unwrap();
    let settings = Settings::default(); // bottom-right, 15% width, 3% margin
    let job = build_job(&video, &logo, &settings, &src, &env);
    let reg = JobRegistry::default();
    let mut reports = vec![];
    let out = run_job(&reg, "j1", &env.tools.ffmpeg, &job, src.duration, |p| reports.push(p)).unwrap();

    assert!(reports.last().unwrap().done, "progress should end with done");
    let dst = probe(&env.tools.ffprobe, &out).unwrap();
    assert_eq!((dst.width, dst.height), (640, 360));
    assert_eq!(dst.video_codec, "h264");
    assert_eq!(dst.pix_fmt, "yuv420p");
    assert_eq!(dst.color_primaries.as_deref(), Some("bt709"));
    assert_eq!(dst.audio_codecs, vec!["aac"]);
    assert!((dst.duration - src.duration).abs() < 0.1, "{} vs {}", dst.duration, src.duration);

    // Audio is stream-copied: packets are byte-identical.
    let a_in = md5_of(&env, &video, &["-map", "0:a", "-c", "copy"]);
    let a_out = md5_of(&env, &out, &["-map", "0:a", "-c", "copy"]);
    assert_eq!(a_in, a_out, "audio must be copied untouched");

    // Metadata survives.
    let tags = Command::new(&env.tools.ffprobe)
        .args(["-v", "error", "-show_entries", "format_tags=title", "-of", "default=nw=1:nk=1", out.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&tags.stdout).trim(), "Holiday clip");

    // Logo (96x48 at 15% of 640) sits 19 px from the bottom-right corner.
    let [r, g, b] = pixel(&env, &out, 640 - 19 - 48, 360 - 19 - 24);
    assert!(r > 200 && g < 60 && b < 60, "expected red logo, got {r},{g},{b}");
    // Same frame count as the source.
    let frames = |f: &Path| ff(&env, &["-loglevel", "error", "-i", f.to_str().unwrap(), "-map", "0:v", "-f", "framemd5", "-"]).lines().filter(|l| !l.starts_with('#')).count();
    assert_eq!(frames(&video), frames(&out));
}

#[test]
fn lossless_mode_is_bit_exact_outside_the_logo() {
    let Some((env, _dir, video, logo)) = setup("lossless") else { return };
    if !env.has("libx264") {
        eprintln!("skipping: no libx264");
        return;
    }
    let src = probe(&env.tools.ffprobe, &video).unwrap();
    let settings = Settings { quality: Quality::Lossless, anchor: Anchor::BottomRight, ..Default::default() };
    let job = build_job(&video, &logo, &settings, &src, &env);
    let out = run_job(&JobRegistry::default(), "j2", &env.tools.ffmpeg, &job, src.duration, |_| {}).unwrap();
    // The top-left 320x180 never has the logo: decoded pixels must match exactly.
    let crop = ["-map", "0:v", "-vf", "crop=320:180:0:0"];
    assert_eq!(md5_of(&env, &video, &crop), md5_of(&env, &out, &crop));
}

#[test]
fn time_range_and_opacity() {
    let Some((env, _dir, video, logo)) = setup("range") else { return };
    let src = probe(&env.tools.ffprobe, &video).unwrap();
    let settings = Settings { anchor: Anchor::TopLeft, start: Some(2.0), opacity: 0.5, ..Default::default() };
    let job = build_job(&video, &logo, &settings, &src, &env);
    let out = run_job(&JobRegistry::default(), "j3", &env.tools.ffmpeg, &job, src.duration, |_| {}).unwrap();
    // At t=1 the logo isn't shown yet: the pixel matches the source.
    let before_src = pixel(&env, &video, 40, 30);
    let before_out = pixel(&env, &out, 40, 30);
    for i in 0..3 {
        assert!((before_src[i] as i32 - before_out[i] as i32).abs() < 12, "{before_src:?} vs {before_out:?}");
    }
}

#[test]
fn preview_renders_png() {
    let Some((env, dir, video, logo)) = setup("preview") else { return };
    let src = probe(&env.tools.ffprobe, &video).unwrap();
    let png = dir.join("preview.png");
    let args = build_preview(&video, &logo, &Settings::default(), &src, 1.0, &png);
    run_to_completion(&env.tools.ffmpeg, &args).unwrap();
    let bytes = std::fs::read(&png).unwrap();
    assert_eq!(&bytes[1..4], b"PNG");
}

#[test]
fn cancel_stops_and_removes_output() {
    let Some((env, dir, _video, logo)) = setup("cancel") else { return };
    // A longer, bigger clip so the encode is still running when we cancel.
    let long = dir.join("long.mp4");
    ff(&env, &["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=30", "-c:v", "libx264", "-preset", "ultrafast", long.to_str().unwrap()]);
    let src = probe(&env.tools.ffprobe, &long).unwrap();
    let job = build_job(&long, &logo, &Settings::default(), &src, &env);
    let reg = std::sync::Arc::new(JobRegistry::default());
    let r2 = reg.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        r2.cancel("long")
    });
    let res = run_job(&reg, "long", &env.tools.ffmpeg, &job, src.duration, |_| {});
    assert!(canceller.join().unwrap(), "job should still be running when cancelled");
    assert_eq!(res.unwrap_err(), "Cancelled");
    assert!(!job.output.exists(), "partial output should be removed");
}

#[test]
fn hevc_10bit_mkv_with_subtitles_keeps_depth_and_subs() {
    let Some((env, dir, _video, logo)) = setup("hevc") else { return };
    if !env.has("libx265") {
        eprintln!("skipping: no libx265");
        return;
    }
    let srt = dir.join("subs.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:02,000\nHello\n").unwrap();
    let src_path = dir.join("hdr.mkv");
    ff(&env, &[
        "-y", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=2",
        "-f", "lavfi", "-i", "sine=f=220:d=2",
        "-i", srt.to_str().unwrap(),
        "-map", "0", "-map", "1", "-map", "2",
        "-c:v", "libx265", "-x265-params", "log-level=error", "-pix_fmt", "yuv420p10le",
        "-c:a", "flac", "-c:s", "srt",
        src_path.to_str().unwrap(),
    ]);
    let src = probe(&env.tools.ffprobe, &src_path).unwrap();
    let job = build_job(&src_path, &logo, &Settings::default(), &src, &env);
    assert_eq!(job.encoder, "libx265");
    let out = run_job(&JobRegistry::default(), "hevc", &env.tools.ffmpeg, &job, src.duration, |_| {}).unwrap();
    let dst = probe(&env.tools.ffprobe, &out).unwrap();
    assert_eq!(dst.video_codec, "hevc");
    assert_eq!(dst.pix_fmt, "yuv420p10le");
    assert_eq!(dst.audio_codecs, vec!["flac"]);
    assert_eq!(dst.subtitle_codecs, vec!["subrip"]);
    assert!(job.notes.is_empty(), "{:?}", job.notes);
}
