use crate::command::Job;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

/// A progress report parsed from `ffmpeg -progress pipe:1`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// 0 to 100.
    pub percent: f64,
    /// Seconds of output written so far.
    pub out_time: f64,
    /// Encoding speed relative to real time (2.0 = twice real time).
    pub speed: Option<f64>,
    /// Seconds left, estimated from the speed.
    pub eta: Option<f64>,
    pub done: bool,
}

/// Running FFmpeg processes, so a job can be cancelled from another thread.
#[derive(Default)]
pub struct JobRegistry {
    children: Mutex<HashMap<String, Child>>,
    cancelled: Mutex<HashSet<String>>,
}

impl JobRegistry {
    /// Stop a job. Returns false when no such job is running.
    pub fn cancel(&self, id: &str) -> bool {
        self.cancelled.lock().unwrap().insert(id.to_string());
        match self.children.lock().unwrap().get_mut(id) {
            Some(child) => child.kill().is_ok(),
            None => false,
        }
    }

    fn was_cancelled(&self, id: &str) -> bool {
        self.cancelled.lock().unwrap().contains(id)
    }
}

/// Accumulates `key=value` lines until a `progress=` line ends a block.
#[derive(Default)]
pub struct ProgressParser {
    out_time: f64,
    speed: Option<f64>,
}

fn parse_clock(v: &str) -> Option<f64> {
    let mut parts = v.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

impl ProgressParser {
    /// Feed one line; returns a report when a block is complete.
    pub fn feed(&mut self, line: &str, duration: f64) -> Option<Progress> {
        let (k, v) = line.trim().split_once('=')?;
        match k {
            // Both are microseconds (out_time_ms is misnamed in FFmpeg).
            "out_time_us" | "out_time_ms" => {
                if let Ok(us) = v.parse::<i64>() {
                    self.out_time = (us.max(0) as f64) / 1_000_000.0;
                }
            }
            "out_time" => {
                if let Some(t) = parse_clock(v) {
                    self.out_time = t.max(0.0);
                }
            }
            "speed" => self.speed = v.trim_end_matches('x').trim().parse().ok().filter(|s: &f64| *s > 0.0),
            "progress" => {
                let done = v == "end";
                let percent = if done {
                    100.0
                } else if duration > 0.0 {
                    (self.out_time / duration * 100.0).clamp(0.0, 99.9)
                } else {
                    0.0
                };
                let eta = match (self.speed, duration > 0.0) {
                    (Some(sp), true) if !done => Some(((duration - self.out_time) / sp).max(0.0)),
                    _ => None,
                };
                return Some(Progress { percent, out_time: self.out_time, speed: self.speed, eta, done });
            }
            _ => {}
        }
        None
    }
}

/// Run a watermark job to the end, calling `on_progress` as it goes.
///
/// On failure or cancel the partial output is deleted and the last lines of
/// FFmpeg's log are returned as the error.
pub fn run_job(
    registry: &JobRegistry,
    id: &str,
    ffmpeg: &Path,
    job: &Job,
    duration: f64,
    mut on_progress: impl FnMut(Progress),
) -> Result<PathBuf, String> {
    registry.cancelled.lock().unwrap().remove(id);
    let mut child = Command::new(ffmpeg)
        .args(&job.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start FFmpeg ({}): {e}", ffmpeg.display()))?;

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let log = std::thread::spawn(move || {
        let mut tail: VecDeque<String> = VecDeque::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tail.len() == 40 {
                tail.pop_front();
            }
            tail.push_back(line);
        }
        tail.into_iter().collect::<Vec<_>>().join("\n")
    });

    registry.children.lock().unwrap().insert(id.to_string(), child);
    if registry.was_cancelled(id) {
        registry.cancel(id);
    }

    let mut parser = ProgressParser::default();
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(p) = parser.feed(&line, duration) {
            on_progress(p);
        }
    }

    let mut child = registry.children.lock().unwrap().remove(id).expect("child registered");
    let status = child.wait().map_err(|e| e.to_string())?;
    let log = log.join().unwrap_or_default();

    let cancelled = registry.cancelled.lock().unwrap().remove(id);
    if cancelled || !status.success() {
        let _ = std::fs::remove_file(&job.output);
        return Err(if cancelled {
            "Cancelled".into()
        } else if log.trim().is_empty() {
            format!("FFmpeg failed ({status}).")
        } else {
            log
        });
    }
    Ok(job.output.clone())
}

/// Run FFmpeg with `args` and wait; used for previews.
pub fn run_to_completion(ffmpeg: &Path, args: &[String]) -> Result<(), String> {
    let out = Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not start FFmpeg ({}): {e}", ffmpeg.display()))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_blocks() {
        let mut p = ProgressParser::default();
        let block = "frame=50\nout_time_us=2500000\nout_time=00:00:02.500000\nspeed=2.5x\nprogress=continue\n";
        let mut last = None;
        for l in block.lines() {
            if let Some(r) = p.feed(l, 10.0) {
                last = Some(r);
            }
        }
        let r = last.unwrap();
        assert_eq!(r.percent, 25.0);
        assert_eq!(r.eta, Some(3.0));
        assert!(!r.done);
        let r = p.feed("progress=end", 10.0).unwrap();
        assert_eq!(r.percent, 100.0);
        assert!(r.done);
    }

    #[test]
    fn handles_na_speed_and_negative_time() {
        let mut p = ProgressParser::default();
        p.feed("out_time_us=-5000", 10.0);
        p.feed("speed=N/A", 10.0);
        let r = p.feed("progress=continue", 10.0).unwrap();
        assert_eq!(r.percent, 0.0);
        assert_eq!(r.speed, None);
    }
}
