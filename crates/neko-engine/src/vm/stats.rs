//! Performance numbers of Android (FPS, CPU, memory) for the player's
//! performance panel. Nothing is collected in the background: the player takes
//! a sample once a second only while the panel is open.
//!
//! - FPS: SurfaceFlinger's timestamps of the frames shown for the foreground
//!   app's window (`dumpsys SurfaceFlinger --latency`, no root needed). Games
//!   draw into a SurfaceView, which is preferred over the app's main window.
//! - CPU: Android's CPU time from `/proc/stat` (all cores together).
//! - Memory: `MemTotal` minus `MemAvailable` from `/proc/meminfo`.

use std::io;
use std::time::{Duration, Instant};

use super::adbd::AdbdLink;

/// How long a found window layer is trusted before looking again (the
/// foreground app may have changed).
const LAYER_RECHECK: Duration = Duration::from_secs(3);

/// One sample. `None` until there are two samples to compare (CPU, FPS), or
/// when no app window is found (FPS).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuestStats {
    pub fps: Option<f32>,
    pub cpu_percent: Option<f32>,
    pub ram_used_mb: u32,
    pub ram_total_mb: u32,
}

pub struct StatsSampler {
    link: AdbdLink,
    layer: Option<String>,
    layer_found_at: Option<Instant>,
    previous_cpu: Option<(u64, u64)>,
    /// Newest frame time counted so far (ns, Android's clock).
    last_frame: i64,
    previous_at: Option<Instant>,
}

impl StatsSampler {
    /// A sampler on `link` (developer tools; the player uses `Vm::stats_sampler`).
    pub fn for_link(link: AdbdLink) -> Self {
        Self::new(link)
    }

    pub(super) fn new(link: AdbdLink) -> Self {
        Self { link, layer: None, layer_found_at: None, previous_cpu: None, last_frame: 0, previous_at: None }
    }

    /// Takes one sample (one round trip to Android, two when the window layer
    /// is looked up again).
    pub fn sample(&mut self) -> io::Result<GuestStats> {
        if self.layer_found_at.is_none_or(|at| at.elapsed() > LAYER_RECHECK) {
            let found = self.link.with(|a| a.shell(FIND_LAYER))?;
            let layer = pick_layer(&found);
            if layer != self.layer {
                self.last_frame = 0;
            }
            self.layer = layer;
            self.layer_found_at = Some(Instant::now());
        }
        let mut command = String::from("head -1 /proc/stat; grep -E '^(MemTotal|MemAvailable):' /proc/meminfo");
        if let Some(layer) = &self.layer {
            // The layer name comes from SurfaceFlinger; quotes inside it cannot occur
            // in Android window names, but are left out to be safe.
            command.push_str(&format!("; echo LATENCY; dumpsys SurfaceFlinger --latency '{}'", layer.replace('\'', "")));
        }
        let out = self.link.with(|a| a.shell(&command))?;
        let now = Instant::now();
        let elapsed = self.previous_at.map(|at| now.duration_since(at).as_secs_f32());
        self.previous_at = Some(now);

        let mut lines = out.lines();
        let cpu = lines.next().and_then(parse_cpu);
        let cpu_percent = match (cpu, self.previous_cpu) {
            (Some((total, idle)), Some((total0, idle0))) if total > total0 => {
                Some(100.0 * (1.0 - (idle.saturating_sub(idle0)) as f32 / (total - total0) as f32))
            }
            _ => None,
        };
        self.previous_cpu = cpu.or(self.previous_cpu);
        let (ram_total_mb, ram_used_mb) = parse_memory(&out);

        let fps = out.split_once("LATENCY").and_then(|(_, latency)| {
            let (count, newest) = count_new_frames(latency, self.last_frame);
            let first = self.last_frame == 0;
            if newest > self.last_frame {
                self.last_frame = newest;
            }
            match (first, elapsed) {
                (false, Some(secs)) if secs > 0.0 => Some(count as f32 / secs),
                _ => None,
            }
        });
        Ok(GuestStats { fps, cpu_percent, ram_used_mb, ram_total_mb })
    }
}

/// Lists the foreground app's package and SurfaceFlinger's layers.
const FIND_LAYER: &str = "dumpsys activity activities | grep -m1 topResumedActivity; \
    dumpsys SurfaceFlinger --list";

/// The layer whose frames tell the app's FPS: the app's SurfaceView (games),
/// else its main window ("VRI-<package>/…").
fn pick_layer(found: &str) -> Option<String> {
    let package = found
        .lines()
        .find(|l| l.contains("topResumedActivity"))
        .and_then(|l| l.split_whitespace().find(|w| w.contains('/')))?
        .split('/')
        .next()?
        .to_owned();
    let names: Vec<&str> = found
        .lines()
        .map(|l| {
            let l = l.trim();
            // Newer Android prints "RequestedLayerState{<name> parentId=…}".
            let l = l.strip_prefix("RequestedLayerState{").unwrap_or(l);
            l.split(" parentId=").next().unwrap_or(l).trim_end_matches('}')
        })
        .collect();
    let surface_view = format!("SurfaceView[{package}/");
    names
        .iter()
        .find(|n| n.contains(&surface_view) && n.contains("(BLAST)"))
        .or_else(|| names.iter().find(|n| n.starts_with(&format!("VRI-{package}/"))))
        .map(|n| (*n).to_owned())
}

/// (total, idle) CPU time from the first line of /proc/stat.
fn parse_cpu(line: &str) -> Option<(u64, u64)> {
    let mut fields = line.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let values: Vec<u64> = fields.filter_map(|f| f.parse().ok()).collect();
    if values.len() < 5 {
        return None;
    }
    // user nice system idle iowait irq softirq steal …; idle includes iowait.
    let total = values.iter().take(8).sum();
    Some((total, values[3] + values[4]))
}

/// (total, used) memory in MB.
fn parse_memory(text: &str) -> (u32, u32) {
    let value = |key: &str| {
        text.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let (total, available) = (value("MemTotal:"), value("MemAvailable:"));
    ((total / 1024) as u32, (total.saturating_sub(available) / 1024) as u32)
}

/// Frames shown after `after` (ns) in `dumpsys SurfaceFlinger --latency`
/// output, and the newest frame time. Lines are "desired actual ready"; frames
/// not shown yet have 0 or i64::MAX.
fn count_new_frames(latency: &str, after: i64) -> (u32, i64) {
    let mut count = 0;
    let mut newest = after;
    for line in latency.lines() {
        let fields: Vec<i64> = line.split_whitespace().filter_map(|f| f.parse().ok()).collect();
        let [_, shown, _] = fields[..] else { continue };
        if shown <= 0 || shown == i64::MAX {
            continue;
        }
        if shown > after {
            count += 1;
            newest = newest.max(shown);
        }
    }
    (count, newest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_games_surface_view() {
        let found = "      topResumedActivity=ActivityRecord{204578396 u0 com.YoStarEN.AzurLane/com.manjuu.azurlane.MainActivity t7}\n\
            RequestedLayerState{VRI-com.YoStarEN.AzurLane/com.manjuu.azurlane.MainActivity#102 parentId=101}\n\
            RequestedLayerState{8001d63 SurfaceView[com.YoStarEN.AzurLane/com.manjuu.azurlane.MainActivity](BLAST)#106 parentId=105}\n\
            RequestedLayerState{Background for 8001d63 SurfaceView[com.YoStarEN.AzurLane/com.manjuu.azurlane.MainActivity]#107 parentId=105}\n";
        assert_eq!(
            pick_layer(found).as_deref(),
            Some("8001d63 SurfaceView[com.YoStarEN.AzurLane/com.manjuu.azurlane.MainActivity](BLAST)#106")
        );
        let launcher = "topResumedActivity=ActivityRecord{1 u0 com.google.android.apps.nexuslauncher/.NexusLauncherActivity t6}\n\
            RequestedLayerState{VRI-com.google.android.apps.nexuslauncher/com.google.android.apps.nexuslauncher.NexusLauncherActivity#40 parentId=39}\n";
        assert_eq!(
            pick_layer(launcher).as_deref(),
            Some("VRI-com.google.android.apps.nexuslauncher/com.google.android.apps.nexuslauncher.NexusLauncherActivity#40")
        );
        assert_eq!(pick_layer("nothing here"), None);
    }

    #[test]
    fn reads_cpu_and_memory() {
        assert_eq!(parse_cpu("cpu  177612 2764 55504 776492 71009 11490 476 0 0 0"), Some((1095347, 847501)));
        assert_eq!(parse_cpu("cpu0 1 2 3 4 5"), None);
        let meminfo = "MemTotal:        8128108 kB\nMemAvailable:    4249632 kB\n";
        assert_eq!(parse_memory(meminfo), (7937, 3787));
    }

    #[test]
    fn counts_frames_shown_since_the_last_sample() {
        let latency = "16666666\n100\t1000\t90\n200\t2000\t190\n300\t9223372036854775807\t290\n0\t0\t0\n";
        assert_eq!(count_new_frames(latency, 0), (2, 2000));
        assert_eq!(count_new_frames(latency, 1000), (1, 2000));
        assert_eq!(count_new_frames(latency, 2000), (0, 2000));
    }
}
