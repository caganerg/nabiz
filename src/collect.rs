//! Ties the data sources together into a plain [`Snapshot`] the UI renders.
//! All I/O happens here; the UI never touches the filesystem.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::cpu::{self, CpuTracker};
use crate::disk::{self, Disk};
use crate::format;
use crate::mem::{self, MemInfo};
use crate::sysfs::Fs;
use crate::temp::{CoreTempSensors, CoreTemps, Reading};
use crate::topology::{CoreKind, Topology};

/// Where a logical CPU sits among its Hyper-Threading siblings, so the UI
/// can draw them as a visual pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadPos {
    /// The only thread on its physical core.
    Single,
    First,
    Middle,
    Last,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoreRow {
    pub cpu: usize,
    pub kind: CoreKind,
    pub package: Option<u32>,
    pub core_id: Option<u32>,
    /// `None` while measuring.
    pub usage: Option<f32>,
    /// `None` without coretemp or when this core has no sensor.
    pub temp: Option<Reading>,
    pub thread: ThreadPos,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub cpu_model: Option<String>,
    pub uptime: Option<Duration>,
    /// `None` while measuring or if `/proc/stat` is unreadable.
    pub overall: Option<f32>,
    /// Package temperatures by package id.
    pub packages: Vec<(u32, Reading)>,
    pub has_coretemp: bool,
    pub hybrid: bool,
    /// Ordered for display: by core kind, package, physical core, CPU.
    pub cores: Vec<CoreRow>,
    pub mem: Option<MemInfo>,
    /// Mounted disks, `/` first. `None` when `/proc/mounts` is unreadable.
    pub disks: Option<Vec<Disk>>,
}

impl Snapshot {
    /// True until the second `/proc/stat` sample arrives. False when
    /// `/proc/stat` is unreadable (no cores at all): that is "unavailable".
    pub fn measuring(&self) -> bool {
        self.overall.is_none()
            && !self.cores.is_empty()
            && self.cores.iter().all(|c| c.usage.is_none())
    }

    /// Number of distinct physical cores of `kind` (or of every kind).
    pub fn physical_cores(&self, kind: Option<CoreKind>) -> usize {
        let rows = self
            .cores
            .iter()
            .filter(|r| kind.is_none_or(|k| r.kind == k));
        rows.filter(|r| matches!(r.thread, ThreadPos::Single | ThreadPos::First))
            .count()
    }
}

/// Least time between two searches for coretemp while no temperature can be
/// read, so a machine without it (a VM) doesn't rescan hwmon every tick.
const REDISCOVER_AFTER: Duration = Duration::from_secs(5);

pub struct Collector<F: Fs> {
    fs: F,
    cpu_model: Option<String>,
    sensors: CoreTempSensors,
    /// When the sensors were last searched for.
    discovered: Instant,
    rediscover_after: Duration,
    topology: Topology,
    /// CPUs the topology was read for; reread when the online set changes.
    topology_cpus: Vec<usize>,
    tracker: CpuTracker,
    /// False when disks are read elsewhere (see [`disk::Reader`]).
    read_disks: bool,
}

impl<F: Fs> Collector<F> {
    pub fn new(fs: F) -> Self {
        let cpu_model = fs
            .read(Path::new("/proc/cpuinfo"))
            .ok()
            .and_then(|s| cpu::parse_model_name(&s));
        let sensors = CoreTempSensors::discover(&fs);
        Collector {
            fs,
            cpu_model,
            sensors,
            discovered: Instant::now(),
            rediscover_after: REDISCOVER_AFTER,
            topology: Topology::default(),
            topology_cpus: Vec::new(),
            tracker: CpuTracker::default(),
            read_disks: true,
        }
    }

    /// Leaves `disks` as `None` in every snapshot, for a caller that reads
    /// them on a [`disk::Reader`] so a hung disk can't block collection.
    pub fn without_disks(mut self) -> Self {
        self.read_disks = false;
        self
    }

    pub fn collect(&mut self) -> Snapshot {
        let usage = match cpu::read_stat(&self.fs) {
            Ok(sample) => self.tracker.update(sample),
            Err(_) => {
                self.tracker.reset();
                Default::default()
            }
        };

        let online: Vec<usize> = usage.per_cpu.keys().copied().collect();
        if online != self.topology_cpus {
            self.topology = Topology::read(&self.fs, &online);
            self.topology_cpus = online;
        }

        let temps = self.temperatures();
        let mut cores: Vec<CoreRow> = usage
            .per_cpu
            .iter()
            .map(|(&cpu, &usage)| {
                let topo = self.topology.get(cpu).copied();
                CoreRow {
                    cpu,
                    kind: topo.map_or(CoreKind::Uniform, |t| t.kind),
                    package: topo.and_then(|t| t.package_id),
                    core_id: topo.and_then(|t| t.core_id),
                    usage,
                    temp: topo.and_then(|t| temps.for_cpu(&t)),
                    thread: ThreadPos::Single,
                }
            })
            .collect();
        order_and_pair(&mut cores);

        Snapshot {
            cpu_model: self.cpu_model.clone(),
            uptime: self
                .fs
                .read(Path::new("/proc/uptime"))
                .ok()
                .and_then(|s| format::parse_uptime(&s)),
            overall: usage.overall,
            packages: temps.packages.into_iter().collect(),
            has_coretemp: !self.sensors.is_empty(),
            hybrid: self.topology.hybrid,
            cores,
            mem: mem::read_meminfo(&self.fs).ok(),
            disks: if self.read_disks {
                disk::read_disks(&self.fs)
            } else {
                None
            },
        }
    }

    /// Reads the coretemp sensors. When none can be read, searches for them
    /// again (at most every [`REDISCOVER_AFTER`]): coretemp may have been
    /// loaded after start-up, or reloaded under a new `hwmonN` number, which
    /// leaves every path found before pointing nowhere.
    fn temperatures(&mut self) -> CoreTemps {
        let temps = self.sensors.read(&self.fs);
        if !temps.is_empty() || self.discovered.elapsed() < self.rediscover_after {
            return temps;
        }
        self.sensors = CoreTempSensors::discover(&self.fs);
        self.discovered = Instant::now();
        self.sensors.read(&self.fs)
    }
}

/// Sorts rows so HT siblings are adjacent and marks their position.
fn order_and_pair(rows: &mut [CoreRow]) {
    rows.sort_by_key(|r| {
        (
            r.kind,
            r.package.unwrap_or(u32::MAX),
            // CPUs with no known core sort by their own number.
            r.core_id.map_or((1, r.cpu), |c| (0, c as usize)),
            r.cpu,
        )
    });
    let sibling = |a: &CoreRow, b: &CoreRow| {
        a.core_id.is_some() && (a.kind, a.package, a.core_id) == (b.kind, b.package, b.core_id)
    };
    for i in 0..rows.len() {
        let prev = i > 0 && sibling(&rows[i - 1], &rows[i]);
        let next = i + 1 < rows.len() && sibling(&rows[i], &rows[i + 1]);
        rows[i].thread = match (prev, next) {
            (false, false) => ThreadPos::Single,
            (false, true) => ThreadPos::First,
            (true, true) => ThreadPos::Middle,
            (true, false) => ThreadPos::Last,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;

    fn cpus(s: &Snapshot) -> Vec<usize> {
        s.cores.iter().map(|r| r.cpu).collect()
    }

    #[test]
    fn quad_core_ht_end_to_end() {
        let fs = fixtures::quad_core_ht();
        let mut c = Collector::new(&fs);
        let first = c.collect();
        assert!(first.measuring());
        assert_eq!(first.cores.len(), 8);

        fs.set("/proc/stat", &fixtures::stat_busy(8, 0.25));
        let s = c.collect();
        assert!(!s.measuring());
        assert_eq!(s.cpu_model.as_deref(), Some("Intel Core i7-7700 @ 3.60GHz"));
        assert_eq!(cpus(&s), vec![0, 4, 1, 5, 2, 6, 3, 7]);
        assert_eq!(s.cores[0].thread, ThreadPos::First);
        assert_eq!(s.cores[1].thread, ThreadPos::Last);
        assert_eq!(s.cores[0].temp, s.cores[1].temp);
        assert!(
            s.cores
                .iter()
                .all(|r| (r.usage.unwrap() - 0.25).abs() < 1e-6)
        );
        assert!((s.overall.unwrap() - 0.25).abs() < 1e-6);
        assert_eq!(s.physical_cores(None), 4);
        assert_eq!(s.packages.len(), 1);
        assert!(s.has_coretemp && !s.hybrid);
        assert_eq!(s.uptime, Some(Duration::from_secs(3 * 86400 + 3600)));
        assert!(s.mem.unwrap().swap().is_some());
        let disks = s.disks.unwrap();
        assert_eq!(disks.len(), 2);
        assert_eq!(disks[0].mount, "/");
    }

    #[test]
    fn hybrid_groups_p_before_e() {
        let fs = fixtures::hybrid();
        let s = Collector::new(&fs).collect();
        assert!(s.hybrid);
        assert_eq!(s.physical_cores(Some(CoreKind::Performance)), 6);
        assert_eq!(s.physical_cores(Some(CoreKind::Efficiency)), 8);
        let kinds: Vec<CoreKind> = s.cores.iter().map(|r| r.kind).collect();
        assert!(kinds.is_sorted());
        assert_eq!(s.cores[12].kind, CoreKind::Efficiency);
        assert_eq!(s.cores[12].thread, ThreadPos::Single);
        assert!(s.cores.iter().all(|r| r.temp.is_some()));
    }

    #[test]
    fn vm_without_coretemp_still_reports_everything_else() {
        let fs = fixtures::vm();
        let mut c = Collector::new(&fs);
        c.collect();
        fs.set("/proc/stat", &fixtures::stat_busy(4, 0.5));
        let s = c.collect();
        assert!(!s.has_coretemp);
        assert!(s.packages.is_empty());
        assert!(
            s.cores
                .iter()
                .all(|r| r.temp.is_none() && r.usage.is_some())
        );
        assert_eq!(s.cores.len(), 4);
        assert!(s.mem.is_some());
        // cpu3 has no topology: it is listed, unpaired, after known cores.
        assert_eq!(s.cores.last().unwrap().cpu, 3);
        assert_eq!(s.cores.last().unwrap().thread, ThreadPos::Single);
    }

    #[test]
    fn no_swap_system() {
        let fs = fixtures::no_swap();
        let s = Collector::new(&fs).collect();
        assert_eq!(s.mem.unwrap().swap(), None);
    }

    #[test]
    fn unreadable_files_degrade_fields() {
        let fs = fixtures::quad_core_ht();
        let mut c = Collector::new(&fs);
        fs.remove_prefix("/proc");
        let s = c.collect();
        assert!(s.cores.is_empty());
        assert!(!s.measuring());
        assert_eq!(s.overall, None);
        assert_eq!(s.mem, None);
        assert_eq!(s.disks, None);
        assert_eq!(s.uptime, None);
        // Temperatures still come from /sys.
        assert_eq!(s.packages.len(), 1);
    }

    #[test]
    fn hotplug_rereads_topology() {
        let fs = fixtures::quad_core_ht();
        let mut c = Collector::new(&fs);
        c.collect();
        // cpu5 goes offline: its stat line disappears.
        let stat = fixtures::stat_busy(8, 0.1)
            .lines()
            .filter(|l| !l.starts_with("cpu5 "))
            .collect::<Vec<_>>()
            .join("\n");
        fs.set("/proc/stat", &stat);
        let s = c.collect();
        assert_eq!(cpus(&s), vec![0, 4, 1, 2, 6, 3, 7]);
        // cpu1 lost its sibling and is now shown alone.
        assert_eq!(s.cores[2].thread, ThreadPos::Single);
        assert!(s.cores.iter().all(|r| r.usage.is_some()));
    }

    #[test]
    fn without_disks_skips_them() {
        let fs = fixtures::quad_core_ht();
        let s = Collector::new(&fs).without_disks().collect();
        assert_eq!(s.disks, None);
        assert!(s.mem.is_some());
    }

    /// Adds a coretemp instance with a package and one core sensor.
    fn add_coretemp(fs: &crate::sysfs::MemFs, hwmon: &str, milli: u32) {
        let base = format!("/sys/class/hwmon/{hwmon}");
        fs.set(&format!("{base}/name"), "coretemp\n");
        fs.set(&format!("{base}/temp1_label"), "Package id 0\n");
        fs.set(&format!("{base}/temp1_input"), &format!("{milli}\n"));
        fs.set(&format!("{base}/temp2_label"), "Core 0\n");
        fs.set(&format!("{base}/temp2_input"), &format!("{milli}\n"));
    }

    #[test]
    fn coretemp_loaded_after_start_is_found() {
        let fs = fixtures::vm();
        let mut c = Collector::new(&fs);
        assert!(!c.collect().has_coretemp);
        add_coretemp(&fs, "hwmon4", 52000);
        // Not searched again before REDISCOVER_AFTER has passed.
        assert!(c.collect().packages.is_empty());
        c.rediscover_after = Duration::ZERO;
        let s = c.collect();
        assert!(s.has_coretemp);
        assert_eq!(s.packages[0].1.celsius, 52.0);
        assert_eq!(s.cores[0].temp.unwrap().celsius, 52.0);
    }

    #[test]
    fn coretemp_reloaded_under_a_new_number_is_found() {
        let fs = fixtures::quad_core_ht();
        let mut c = Collector::new(&fs);
        c.rediscover_after = Duration::ZERO;
        assert_eq!(c.collect().packages[0].1.celsius, 45.0);
        // `rmmod coretemp; modprobe coretemp`: hwmon3 is gone, hwmon5 appears.
        fs.remove_prefix("/sys/class/hwmon/hwmon3");
        add_coretemp(&fs, "hwmon5", 47000);
        let s = c.collect();
        assert_eq!(s.packages[0].1.celsius, 47.0);
    }

    #[test]
    fn working_sensors_are_not_searched_again() {
        let fs = fixtures::quad_core_ht();
        let mut c = Collector::new(&fs);
        c.rediscover_after = Duration::ZERO;
        // A second coretemp instance appearing must not replace sensors that
        // still read fine.
        add_coretemp(&fs, "hwmon9", 99000);
        let s = c.collect();
        assert_eq!(s.packages.len(), 1);
        assert_eq!(s.packages[0].1.celsius, 45.0);
    }
}
