//! CPU, memory and disk usage of the machine, for clients' status bars
//! (notherdr's `server.resources`). One sampler per process, started on
//! first use, independent of how many terminals or clients there are;
//! readers only copy the cached values, so no system query ever runs on a
//! client's render loop.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Duration;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

/// Shown when no values are known.
pub const UNAVAILABLE: &str = "CPU -- | RAM -- | SSD --";

/// `None` means unknown, never zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceUsage {
    #[serde(default)]
    pub cpu_percent: Option<f32>,
    #[serde(default)]
    pub memory_used_bytes: Option<u64>,
    #[serde(default)]
    pub memory_total_bytes: Option<u64>,
    /// The disk holding the sampling process's working directory.
    #[serde(default)]
    pub disk_used_bytes: Option<u64>,
    #[serde(default)]
    pub disk_total_bytes: Option<u64>,
    /// The session server's open descriptors and their limit (only in the
    /// server's answer): at the limit it can start nothing and accept no
    /// client.
    #[serde(default)]
    pub server_descriptors: Option<u64>,
    #[serde(default)]
    pub server_descriptor_limit: Option<u64>,
}

/// Uses sysinfo's native implementations: no subprocesses, no process,
/// network or component inventories.
struct ResourceSampler {
    system: sysinfo::System,
    disks: sysinfo::Disks,
    directory: Option<PathBuf>,
}

impl ResourceSampler {
    fn new() -> Self {
        let mut system = sysinfo::System::new();
        system.refresh_cpu_usage();
        Self {
            system,
            disks: sysinfo::Disks::new_with_refreshed_list(),
            directory: std::env::current_dir().ok(),
        }
    }

    /// Call at least `sysinfo::MINIMUM_CPU_UPDATE_INTERVAL` after the
    /// previous sample.
    fn sample(&mut self) -> ResourceUsage {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.disks.refresh(true);
        let disk = self.directory.as_ref().and_then(|directory| {
            self.disks
                .iter()
                .filter(|disk| directory.starts_with(disk.mount_point()) && disk.total_space() > 0)
                .max_by_key(|disk| disk.mount_point().components().count())
        });
        let memory_total = self.system.total_memory();
        let cpu = self.system.global_cpu_usage();
        ResourceUsage {
            cpu_percent: (!self.system.cpus().is_empty() && cpu.is_finite())
                .then_some(cpu.clamp(0.0, 100.0)),
            memory_used_bytes: (memory_total > 0)
                .then_some(self.system.used_memory().min(memory_total)),
            memory_total_bytes: (memory_total > 0).then_some(memory_total),
            disk_used_bytes: disk
                .map(|disk| disk.total_space().saturating_sub(disk.available_space())),
            disk_total_bytes: disk.map(|disk| disk.total_space()),
            ..ResourceUsage::default()
        }
    }
}

static USAGE: LazyLock<Arc<RwLock<ResourceUsage>>> = LazyLock::new(|| {
    let usage = Arc::new(RwLock::new(ResourceUsage::default()));
    let sampled = Arc::clone(&usage);
    if let Err(error) = std::thread::Builder::new()
        .name("notmux-resource-sampler".into())
        .spawn(move || {
            let mut sampler = ResourceSampler::new();
            std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
            loop {
                let next = sampler.sample();
                *sampled.write().unwrap_or_else(|error| error.into_inner()) = next;
                std::thread::sleep(SAMPLE_INTERVAL);
            }
        })
    {
        log::warn!("resources: failed to start the sampler: {error}");
    }
    usage
});

/// The latest sample (all `None` until the first one, about 200 ms after
/// the first call).
pub fn cached_usage() -> ResourceUsage {
    USAGE
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// The status bar text: the full form, and a compact one for narrow bars.
/// Unknown or impossible values show as `--`.
pub fn format_usage(usage: &ResourceUsage) -> (String, String) {
    let cpu = usage
        .cpu_percent
        .filter(|cpu| cpu.is_finite() && (0.0..=100.0).contains(cpu))
        .map(|cpu| format!("{cpu:.0}%"))
        .unwrap_or_else(|| "--".into());
    let capacity = |used: Option<u64>, total: Option<u64>| match (used, total) {
        (Some(used), Some(total)) if total > 0 && used <= total => {
            let gib = 1024.0 * 1024.0 * 1024.0;
            (
                format!("{:.1}/{:.1} GiB", used as f64 / gib, total as f64 / gib),
                format!("{:.0}%", used as f64 / total as f64 * 100.0),
            )
        }
        _ => ("--".into(), "--".into()),
    };
    let (memory, memory_percent) = capacity(usage.memory_used_bytes, usage.memory_total_bytes);
    let (disk, disk_percent) = capacity(usage.disk_used_bytes, usage.disk_total_bytes);
    (
        format!("CPU {cpu} | RAM {memory} | SSD {disk}"),
        format!("CPU {cpu} | RAM {memory_percent} | SSD {disk_percent}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sampler_reports_bounded_values() {
        let mut sampler = ResourceSampler::new();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        let usage = sampler.sample();
        if let Some(cpu) = usage.cpu_percent {
            assert!(cpu.is_finite() && (0.0..=100.0).contains(&cpu));
        }
        if let (Some(used), Some(total)) = (usage.memory_used_bytes, usage.memory_total_bytes) {
            assert!(total > 0 && used <= total);
        }
        if let (Some(used), Some(total)) = (usage.disk_used_bytes, usage.disk_total_bytes) {
            assert!(total > 0 && used <= total);
        }
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(usage.memory_total_bytes.is_some(), "{usage:?}");
            assert!(usage.disk_total_bytes.is_some(), "{usage:?}");
        }
    }

    #[test]
    fn usage_formats_used_and_total() {
        let gib = 1024 * 1024 * 1024;
        let (full, compact) = format_usage(&ResourceUsage {
            cpu_percent: Some(12.4),
            memory_used_bytes: Some(8 * gib),
            memory_total_bytes: Some(32 * gib),
            disk_used_bytes: Some(240 * gib),
            disk_total_bytes: Some(512 * gib),
            ..ResourceUsage::default()
        });
        assert_eq!(full, "CPU 12% | RAM 8.0/32.0 GiB | SSD 240.0/512.0 GiB");
        assert_eq!(compact, "CPU 12% | RAM 25% | SSD 47%");
    }

    #[test]
    fn missing_and_invalid_values_are_not_shown_as_zero() {
        assert_eq!(format_usage(&ResourceUsage::default()).0, UNAVAILABLE);
        let usage = ResourceUsage {
            cpu_percent: Some(f32::NAN),
            memory_used_bytes: Some(10),
            memory_total_bytes: Some(0),
            disk_used_bytes: Some(20),
            disk_total_bytes: Some(10),
            ..ResourceUsage::default()
        };
        assert_eq!(format_usage(&usage).0, UNAVAILABLE);
    }
}
