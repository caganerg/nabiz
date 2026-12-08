//! Disk usage: the block-device filesystems in `/proc/mounts`, each sized
//! with `statvfs`.
//!
//! `statvfs` can block for as long as a device does not answer (a failing
//! USB disk, a stalled controller). The TUI therefore reads disks through a
//! [`Reader`] on a thread of its own, so a hung disk freezes only the disks
//! card, never the screen or the `q` key.

use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::Duration;

use crate::plain::ratio;
use crate::sysfs::Fs;

/// One mounted filesystem. Sizes in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    /// Where it is mounted, e.g. `/` or `/home`.
    pub mount: String,
    /// The block device, e.g. `/dev/nvme0n1p2`.
    pub device: String,
    /// The short name shown for it; see [`device_name`].
    pub name: String,
    pub total: u64,
    pub used: u64,
    /// Free space an unprivileged user may still use.
    pub avail: u64,
}

impl Disk {
    /// The device's short name, e.g. `nvme0n1p2` or `vg-data`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Fullness as `df` reports it: `used / (used + avail)`, so the space
    /// reserved for root counts as unavailable rather than free.
    pub fn frac(&self) -> f32 {
        ratio(self.used, self.used.saturating_add(self.avail))
    }
}

/// A mount worth showing, before it is sized.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    device: String,
    point: String,
}

/// Filesystems that live on a block device but aren't a disk the user
/// fills: read-only images and the like.
const SKIP_FSTYPES: [&str; 3] = ["squashfs", "iso9660", "udf"];

/// Real disks from `/proc/mounts`: backed by a `/dev/` block device (no loop
/// devices), not under `/boot`, each device once (bind mounts and btrfs
/// subvolumes repeat it; the first mount wins).
fn parse_mounts(s: &str) -> Vec<Mount> {
    let mut out: Vec<Mount> = Vec::new();
    for line in s.lines() {
        let mut fields = line.split_whitespace();
        let (Some(device), Some(point), Some(fstype)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (device, point) = (unescape(device), unescape(point));
        let boot = point == "/boot" || point.starts_with("/boot/");
        if !device.starts_with("/dev/")
            || device.starts_with("/dev/loop")
            || boot
            || SKIP_FSTYPES.contains(&fstype)
            || out.iter().any(|m| m.device == device)
        {
            continue;
        }
        out.push(Mount { device, point });
    }
    out
}

/// `/proc/mounts` writes space, tab, newline and backslash as `\ooo`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .filter(|d| b[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)))
            .and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 8).ok());
        match octal {
            Some(c) => {
                out.push(c);
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

const SYS_BLOCK: &str = "/sys/block";

/// The short name a disk is shown by: the last component of its device path,
/// as `lsblk` lists it (`/dev/nvme0n1p2` is `nvme0n1p2`, `/dev/mapper/vg-data`
/// is `vg-data`). A dm-crypt device is the exception: distributions name it
/// `luks-<uuid>`, which says nothing, so it is shown by the device it
/// decrypts instead (`nvme0n1p3`, or the LVM name when it sits on LVM).
fn device_name(fs: &impl Fs, device: &str) -> String {
    let short = device.rsplit('/').next().unwrap_or(device);
    let mapped = device.starts_with("/dev/mapper/") || short.starts_with("dm-");
    mapped
        .then(|| crypt_backing(fs, short))
        .flatten()
        .unwrap_or_else(|| short.to_owned())
}

/// The device under the dm-crypt target called `name` (its mapper name or
/// its `dm-N` kernel name), or `None` when it is not a crypt target, sits
/// on more than one device, or sysfs can't say.
fn crypt_backing(fs: &impl Fs, name: &str) -> Option<String> {
    let root = Path::new(SYS_BLOCK);
    let dm_name = |dm: &str| {
        fs.read(&root.join(dm).join("dm/name"))
            .ok()
            .map(|n| n.trim().to_owned())
    };
    let dm = fs
        .list(root)
        .ok()?
        .into_iter()
        .filter(|e| e.starts_with("dm-"))
        .find(|e| e == name || dm_name(e).as_deref() == Some(name))?;
    let uuid = fs.read(&root.join(&dm).join("dm/uuid")).ok()?;
    if !uuid.trim().starts_with("CRYPT-") {
        return None;
    }
    match fs.list(&root.join(&dm).join("slaves")).ok()?.as_slice() {
        // LUKS on LVM: name the logical volume, not `dm-1`.
        [slave] if slave.starts_with("dm-") => dm_name(slave),
        [slave] => Some(slave.clone()),
        _ => None,
    }
}

/// Every disk, `/` first and then the largest first. Mounts that can't be
/// sized (or report zero size) are left out. `None` only when
/// `/proc/mounts` itself is unreadable.
pub fn read_disks(fs: &impl Fs) -> Option<Vec<Disk>> {
    let mounts = fs.read(Path::new("/proc/mounts")).ok()?;
    let mut disks: Vec<Disk> = parse_mounts(&mounts)
        .into_iter()
        .filter_map(|m| {
            let space = fs.space(Path::new(&m.point)).ok()?;
            (space.total > 0).then(|| Disk {
                used: space.total.saturating_sub(space.free),
                avail: space.avail.min(space.free),
                total: space.total,
                name: device_name(fs, &m.device),
                mount: m.point,
                device: m.device,
            })
        })
        .collect();
    disks.sort_by_key(|d| (d.mount != "/", std::cmp::Reverse(d.total)));
    Some(disks)
}

/// Reads disks on a background thread, on request.
///
/// At most one request waits while a read is running, so a hung read never
/// piles up work; the results that do arrive are kept in order and
/// [`Reader::latest`] hands back the newest.
pub struct Reader {
    request: SyncSender<()>,
    results: Receiver<Option<Vec<Disk>>>,
}

impl Reader {
    pub fn spawn<F: Fs + Send + 'static>(fs: F) -> std::io::Result<Self> {
        let (request, requests) = mpsc::sync_channel::<()>(1);
        let (done, results) = mpsc::channel();
        thread::Builder::new().name("disks".into()).spawn(move || {
            // Ends when the Reader is dropped (or stops listening).
            while requests.recv().is_ok() {
                if done.send(read_disks(&fs)).is_err() {
                    break;
                }
            }
        })?;
        Ok(Reader { request, results })
    }

    /// Asks for a fresh reading. Never blocks: if a read is still running
    /// and another request already waits, this one is dropped.
    pub fn request(&self) {
        let _ = self.request.try_send(());
    }

    /// The newest reading that arrived since the last call, if any.
    pub fn latest(&self) -> Option<Option<Vec<Disk>>> {
        self.results.try_iter().last()
    }

    /// Waits at most `timeout` for a reading, so the first frame can show
    /// disks without waiting on one that hangs.
    pub fn wait(&self, timeout: Duration) -> Option<Option<Vec<Disk>>> {
        let first = self.results.recv_timeout(timeout).ok()?;
        Some(self.latest().unwrap_or(first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::MemFs;

    const GIB: u64 = 1 << 30;

    const MOUNTS: &str = "\
sysfs /sys sysfs rw,nosuid 0 0
proc /proc proc rw 0 0
/dev/nvme0n1p2 / btrfs rw,subvol=/@ 0 0
tmpfs /run tmpfs rw 0 0
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
/dev/loop0 /snap/core/1 squashfs ro 0 0
/dev/nvme0n1p2 /home btrfs rw,subvol=/@home 0 0
/dev/sda1 /media/cagan/Yedek\\040Disk ext4 rw 0 0
/dev/sr0 /media/cdrom iso9660 ro 0 0
/dev/mapper/vg-data /data ext4 rw 0 0
";

    #[test]
    fn keeps_only_real_disks_once() {
        let points: Vec<String> = parse_mounts(MOUNTS).into_iter().map(|m| m.point).collect();
        assert_eq!(points, ["/", "/media/cagan/Yedek Disk", "/data"]);
    }

    #[test]
    fn unescapes_octal() {
        assert_eq!(unescape("/a\\040b\\011c\\134d"), "/a b\tc\\d");
        // Not an escape: left as is.
        assert_eq!(unescape("/x\\9y\\04"), "/x\\9y\\04");
    }

    #[test]
    fn sizes_and_orders() {
        let fs = MemFs::new()
            .with("/proc/mounts", MOUNTS)
            .with_space("/", 200 * GIB, 50 * GIB)
            .with_space("/media/cagan/Yedek Disk", 1000 * GIB, 900 * GIB)
            .with_space("/data", 0, 0);
        let disks = read_disks(&fs).unwrap();
        let points: Vec<&str> = disks.iter().map(|d| d.mount.as_str()).collect();
        // /data has zero size and is dropped; / leads despite being smaller.
        assert_eq!(points, ["/", "/media/cagan/Yedek Disk"]);
        assert_eq!(disks[0].used, 50 * GIB);
        assert_eq!(disks[0].device, "/dev/nvme0n1p2");
        assert!((disks[1].frac() - 0.9).abs() < 1e-6);
        assert_eq!(read_disks(&MemFs::new()), None);
    }

    #[test]
    fn name_is_the_last_device_component() {
        let fs = MemFs::new();
        assert_eq!(device_name(&fs, "/dev/nvme0n1p2"), "nvme0n1p2");
        assert_eq!(device_name(&fs, "/dev/sda1"), "sda1");
        // No sysfs to consult: keep the mapper name.
        assert_eq!(device_name(&fs, "/dev/mapper/vg-data"), "vg-data");
    }

    const LUKS: &str = "luks-9f3a1c2e-5b7d-4e8f-a0b1-c2d3e4f50617";

    /// dm-0: LVM `fedora-root` on sda2; dm-1: LUKS on nvme0n1p3;
    /// dm-2: LUKS on top of the LVM volume dm-0.
    fn dm_fs() -> MemFs {
        MemFs::new()
            .with("/sys/block/dm-0/dm/name", "fedora-root\n")
            .with("/sys/block/dm-0/dm/uuid", "LVM-abc123\n")
            .with("/sys/block/dm-0/slaves/sda2/dev", "8:2\n")
            .with("/sys/block/dm-1/dm/name", &format!("{LUKS}\n"))
            .with("/sys/block/dm-1/dm/uuid", "CRYPT-LUKS2-9f3a1c2e-luks\n")
            .with("/sys/block/dm-1/slaves/nvme0n1p3/dev", "259:3\n")
            .with("/sys/block/dm-2/dm/name", "luks-home\n")
            .with("/sys/block/dm-2/dm/uuid", "CRYPT-LUKS2-0000-luks-home\n")
            .with("/sys/block/dm-2/slaves/dm-0/dev", "253:0\n")
            .with("/sys/block/nvme0n1/dev", "259:0\n")
    }

    #[test]
    fn luks_is_named_by_the_device_it_decrypts() {
        let fs = dm_fs();
        assert_eq!(
            device_name(&fs, &format!("/dev/mapper/{LUKS}")),
            "nvme0n1p3"
        );
        // Some systems list the kernel name in /proc/mounts.
        assert_eq!(device_name(&fs, "/dev/dm-1"), "nvme0n1p3");
        // LUKS on LVM names the logical volume.
        assert_eq!(device_name(&fs, "/dev/mapper/luks-home"), "fedora-root");
        // Plain LVM keeps its own, already meaningful name.
        assert_eq!(device_name(&fs, "/dev/mapper/fedora-root"), "fedora-root");
        // Unknown mapper device: unchanged.
        assert_eq!(device_name(&fs, "/dev/mapper/other"), "other");
    }

    #[test]
    fn luks_root_end_to_end() {
        let fs = dm_fs()
            .with(
                "/proc/mounts",
                &format!("/dev/mapper/{LUKS} / btrfs rw 0 0\n"),
            )
            .with_space("/", 100 * GIB, 10 * GIB);
        let disks = read_disks(&fs).unwrap();
        assert_eq!(disks[0].name(), "nvme0n1p3");
        assert_eq!(disks[0].device, format!("/dev/mapper/{LUKS}"));
    }

    #[test]
    fn reserved_blocks_count_as_used_space() {
        // ext4's 5% root reserve: df shows 50 / (50 + 45) = 53%.
        let d = Disk {
            mount: "/".into(),
            device: "/dev/sda1".into(),
            name: "sda1".into(),
            total: 100,
            used: 50,
            avail: 45,
        };
        assert!((d.frac() - 50.0 / 95.0).abs() < 1e-6);
    }

    /// A filesystem whose `statvfs` blocks until told to go on, like a disk
    /// that stopped answering.
    struct HungFs {
        inner: MemFs,
        go: std::sync::Mutex<Receiver<()>>,
    }

    impl Fs for HungFs {
        fn read(&self, path: &Path) -> std::io::Result<String> {
            self.inner.read(path)
        }
        fn list(&self, dir: &Path) -> std::io::Result<Vec<String>> {
            self.inner.list(dir)
        }
        fn space(&self, mount: &Path) -> std::io::Result<crate::sysfs::Space> {
            let _ = self.go.lock().unwrap().recv();
            self.inner.space(mount)
        }
    }

    #[test]
    fn reader_reads_on_request() {
        let fs = MemFs::new()
            .with("/proc/mounts", MOUNTS)
            .with_space("/", 200 * GIB, 50 * GIB);
        let reader = Reader::spawn(fs).unwrap();
        assert_eq!(reader.latest(), None);
        reader.request();
        let disks = reader.wait(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].name(), "nvme0n1p2");
    }

    #[test]
    fn hung_disk_never_blocks_the_caller() {
        let (go, wait) = mpsc::channel();
        let fs = HungFs {
            inner: MemFs::new()
                .with("/proc/mounts", "/dev/sda1 / ext4 rw 0 0\n")
                .with_space("/", 100 * GIB, 10 * GIB),
            go: std::sync::Mutex::new(wait),
        };
        let reader = Reader::spawn(fs).unwrap();
        // The first read hangs; more requests return at once and don't queue.
        for _ in 0..100 {
            reader.request();
        }
        assert_eq!(reader.wait(Duration::from_millis(50)), None);
        assert_eq!(reader.latest(), None);
        // The disk answers again: the hung read and at most one queued
        // request complete, and the newest result is handed back.
        for _ in 0..2 {
            go.send(()).unwrap();
        }
        let disks = reader.wait(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(disks[0].used, 10 * GIB);
    }
}
