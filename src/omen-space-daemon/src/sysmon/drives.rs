//! Storage drives: which ones exist (internal and external) and how full they are.
//!
//! The functions here are deliberately pure: they take a sysfs root and plain strings instead of
//! reading the live system, so the unit tests below can run them against fake trees. The thin
//! wrappers at the bottom (`current_drives`, `current_usage`, `current_drives_and_usage`,
//! `refresh_specs`) bind them to the real `/sys`, `/run/udev/data`, `/proc/1/mountinfo` and
//! `statvfs`. Nothing here spawns a process: the GUI's hardware-specs call has a timeout, and
//! sysfs/udev reads are sub-millisecond.
//!
//! Known limits (documented, not bugs):
//! * A filesystem that spans several disks (md, LVM, multi-device btrfs) is attributed to the
//!   first underlying disk.
//! * The daemon's unit sets `ProtectHome=read-only`, which can hide a separate `/home` partition
//!   from `/proc/self/mountinfo`; `/proc/1/mountinfo` and `/proc/1/root` are used when readable.

use omen_types::{DriveInfo, DriveKind, DriveUsage, HardwareSpecs};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// sysfs reports sizes in 512-byte units regardless of the device's logical sector size.
const SECTOR_BYTES: u64 = 512;
/// How many mountpoints are reported per drive (one per mounted filesystem on it).
const MAX_REPORTED_MOUNTS: usize = 6;
/// Guard against dm/md stacking cycles.
const MAX_STACK_DEPTH: usize = 8;

/// Block device name prefixes that are never a physical internal drive: loop and RAM disks,
/// compressed RAM (zram swap), device-mapper / md / ZFS volumes, optical, floppy, network and
/// null block devices.
const EXCLUDED_PREFIXES: [&str; 11] = [
    "loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd", "nullb", "zd", "rbd",
];

// ── Enumeration ──────────────────────────────────────────────────────────────

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Collapse the kernel's space padding ("SAMSUNG X   "), strip embedded NUL bytes,
/// and collapse any runs of blanks.
fn tidy(text: &str) -> String {
    text.replace('\0', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Decode udev `\xHH` hex escapes (e.g. `WDC\x20\x20WDS400T2B0A-00SM50`).
fn unescape_udev_enc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            if let Some(val) = std::str::from_utf8(&bytes[i + 2..=i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Default)]
struct UdevProps {
    id_model_enc: Option<String>,
    id_model: Option<String>,
    id_vendor_enc: Option<String>,
    id_vendor: Option<String>,
    id_ata: bool,
}

fn read_udev_block_props(udev_data_dir: &Path, devnum: &str) -> Option<UdevProps> {
    let text = fs::read_to_string(udev_data_dir.join(format!("b{devnum}"))).ok()?;
    let mut props = UdevProps::default();
    for line in text.lines() {
        let Some(kv) = line.strip_prefix("E:") else {
            continue;
        };
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        match k {
            "ID_MODEL_ENC" => props.id_model_enc = Some(v.to_string()),
            "ID_MODEL" => props.id_model = Some(v.to_string()),
            "ID_VENDOR_ENC" => props.id_vendor_enc = Some(v.to_string()),
            "ID_VENDOR" => props.id_vendor = Some(v.to_string()),
            "ID_ATA" => props.id_ata = v.trim() == "1",
            _ => {}
        }
    }
    Some(props)
}

fn is_generic_vendor(vendor: &str) -> bool {
    matches!(
        vendor.trim().to_ascii_lowercase().as_str(),
        "" | "ata" | "generic" | "scsi" | "unknown"
    )
}

fn combine_vendor_model(vendor: Option<&str>, model: Option<&str>) -> String {
    let v = vendor.map(tidy).unwrap_or_default();
    let m = model.map(tidy).unwrap_or_default();
    let v = if is_generic_vendor(&v) {
        String::new()
    } else {
        v
    };
    match (v.is_empty(), m.is_empty()) {
        (true, true) => String::new(),
        (true, false) => m,
        (false, true) => v,
        (false, false) => {
            if m.to_ascii_lowercase().starts_with(&v.to_ascii_lowercase()) {
                m
            } else {
                format!("{v} {m}")
            }
        }
    }
}

/// Find the USB device directory (e.g. `.../usb4/4-2`) for a device on a USB bus.
fn usb_ancestor_dir(real_device_path: &Path) -> Option<PathBuf> {
    for anc in real_device_path.ancestors() {
        let Some(name) = anc.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(parent_name) = anc
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
        else {
            continue;
        };
        if is_usb_bus_component(parent_name) && name.contains('-') && !name.contains(':') {
            return Some(anc.to_path_buf());
        }
    }
    None
}

fn decode_udev_field(enc: Option<&str>, plain: Option<&str>) -> Option<String> {
    if let Some(raw) = enc {
        let s = tidy(&unescape_udev_enc(raw));
        if !s.is_empty() {
            return Some(s);
        }
    }
    if let Some(raw) = plain {
        let normalized = if raw.contains(' ') {
            raw.to_string()
        } else {
            raw.replace('_', " ")
        };
        let s = tidy(&normalized);
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn resolve_model(
    device: &Path,
    device_real: &Path,
    external: bool,
    udev: Option<&UdevProps>,
) -> String {
    let udev_model = udev.and_then(|u| {
        decode_udev_field(u.id_model_enc.as_deref(), u.id_model.as_deref())
    });
    let udev_vendor = udev.and_then(|u| {
        decode_udev_field(u.id_vendor_enc.as_deref(), u.id_vendor.as_deref())
    });

    if external {
        if let Some(model) = udev_model {
            if udev.is_some_and(|u| u.id_ata) {
                return model;
            }
            return combine_vendor_model(udev_vendor.as_deref(), Some(&model));
        }
        let sysfs_vm = combine_vendor_model(
            read_trimmed(&device.join("vendor")).as_deref(),
            read_trimmed(&device.join("model")).as_deref(),
        );
        if !sysfs_vm.is_empty() {
            return sysfs_vm;
        }
        if let Some(usb_dir) = usb_ancestor_dir(device_real) {
            let usb_vm = combine_vendor_model(
                read_trimmed(&usb_dir.join("manufacturer")).as_deref(),
                read_trimmed(&usb_dir.join("product")).as_deref(),
            );
            if !usb_vm.is_empty() {
                return usb_vm;
            }
        }
        return read_trimmed(&device.join("name"))
            .map(|m| tidy(&m))
            .unwrap_or_default();
    }

    read_trimmed(&device.join("model"))
        .or_else(|| read_trimmed(&device.join("name")))
        .map(|m| tidy(&m))
        .filter(|m| !m.is_empty())
        .or(udev_model)
        .unwrap_or_default()
}

/// NVMe multipath "head" nodes such as `nvme0c0n1` back a visible `nvme0n1`; skip them.
fn is_nvme_multipath_node(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("nvme") else {
        return false;
    };
    let Some((ctrl, tail)) = rest.split_once('c') else {
        return false;
    };
    !ctrl.is_empty() && ctrl.bytes().all(|b| b.is_ascii_digit()) && tail.contains('n')
}

fn is_excluded_name(name: &str) -> bool {
    EXCLUDED_PREFIXES.iter().any(|p| name.starts_with(p))
        || is_nvme_multipath_node(name)
        || (name.starts_with("mmcblk") && (name.contains("boot") || name.contains("rpmb")))
}

fn is_usb_bus_component(comp: &str) -> bool {
    comp.len() > 3 && comp.starts_with("usb") && comp[3..].bytes().all(|b| b.is_ascii_digit())
}

fn is_firewire_bus_component(comp: &str) -> bool {
    comp.len() > 2 && comp.starts_with("fw") && comp[2..].bytes().all(|b| b.is_ascii_digit())
}

/// True for devices living under `/devices/virtual/`.
fn is_virtual_device(real_device_path: &Path) -> bool {
    real_device_path
        .to_string_lossy()
        .contains("/devices/virtual/")
}

/// True for devices hanging off a USB bus.
fn is_usb_device(real_device_path: &Path) -> bool {
    real_device_path
        .components()
        .any(|c| is_usb_bus_component(&c.as_os_str().to_string_lossy()))
}

/// True for devices hanging off a FireWire bus.
fn is_firewire_device(real_device_path: &Path) -> bool {
    real_device_path
        .components()
        .any(|c| is_firewire_bus_component(&c.as_os_str().to_string_lossy()))
}

/// Parse a PCI BDF address (`HHHH:HH:HH.H`) numerically into `(domain, bus, device, function)`.
fn parse_pci_bdf(component: &str) -> Option<(u32, u8, u8, u8)> {
    let (domain_s, rest) = component.split_once(':')?;
    let (bus_s, rest) = rest.split_once(':')?;
    let (dev_s, func_s) = rest.split_once('.')?;
    if domain_s.is_empty() || bus_s.is_empty() || dev_s.is_empty() || func_s.is_empty() {
        return None;
    }
    Some((
        u32::from_str_radix(domain_s, 16).ok()?,
        u8::from_str_radix(bus_s, 16).ok()?,
        u8::from_str_radix(dev_s, 16).ok()?,
        u8::from_str_radix(func_s, 16).ok()?,
    ))
}

/// True when an ancestor PCI device is marked external/untrusted (Thunderbolt/USB4 enclosures).
fn is_external_pci_device(sys_root: &Path, real_device_path: &Path) -> bool {
    let devices_root = fs::canonicalize(sys_root.join("devices"))
        .unwrap_or_else(|_| sys_root.join("devices"));
    for anc in real_device_path.ancestors() {
        if !anc.starts_with(&devices_root) {
            break;
        }
        let Some(name) = anc.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if parse_pci_bdf(name).is_some()
            && (read_trimmed(&anc.join("untrusted")).as_deref() == Some("1")
                || read_trimmed(&anc.join("removable")).as_deref() == Some("removable"))
        {
            return true;
        }
    }
    false
}

fn classify(name: &str, rotational: bool, is_usb: bool, is_sd: bool) -> DriveKind {
    if name.starts_with("nvme") {
        DriveKind::Nvme
    } else if name.starts_with("mmcblk") && is_sd {
        DriveKind::Sd
    } else if name.starts_with("mmcblk") {
        DriveKind::Emmc
    } else if is_usb {
        DriveKind::Usb
    } else if rotational {
        DriveKind::Hdd
    } else {
        DriveKind::Ssd
    }
}

/// Probe one `/sys/block/<name>` entry; `None` if it is virtual, optical, hidden, or empty.
fn probe_disk(
    sys_root: &Path,
    block_dir: &Path,
    name: &str,
    udev_data_dir: Option<&Path>,
) -> Option<(DriveInfo, PathBuf)> {
    if is_excluded_name(name) {
        return None;
    }
    let dir = block_dir.join(name);
    if read_trimmed(&dir.join("hidden")).as_deref() == Some("1") {
        return None;
    }
    let sectors: u64 = read_trimmed(&dir.join("size"))?.parse().ok()?;
    if sectors == 0 {
        return None;
    }
    // A real drive has a `device` link to its controller; purely virtual block devices do not.
    let device = dir.join("device");
    let device_real = fs::canonicalize(&device).ok()?;
    if is_virtual_device(&device_real) {
        return None;
    }
    let removable = read_trimmed(&dir.join("removable")).as_deref() == Some("1");
    let is_usb = is_usb_device(&device_real);
    // eMMC reports type MMC; SD cards (also `mmcblk*`) report SD and are removable media.
    let is_sd =
        name.starts_with("mmcblk") && read_trimmed(&device.join("type")).as_deref() != Some("MMC");
    let external = is_usb
        || is_firewire_device(&device_real)
        || is_sd
        || removable
        || is_external_pci_device(sys_root, &device_real);

    let devnum = read_trimmed(&dir.join("dev"));
    let udev = udev_data_dir
        .zip(devnum.as_deref())
        .and_then(|(udev_dir, majmin)| read_udev_block_props(udev_dir, majmin));

    let rotational = read_trimmed(&dir.join("queue/rotational")).as_deref() == Some("1");
    let model = resolve_model(&device, &device_real, external, udev.as_ref());
    Some((
        DriveInfo {
            name: name.to_string(),
            model,
            kind: classify(name, rotational, is_usb, is_sd),
            size_bytes: sectors.saturating_mul(SECTOR_BYTES),
            external,
            is_os: false,
        },
        device_real,
    ))
}

/// Order device names the way people expect: NVMe first, then SATA/SCSI, then eMMC; digits
/// compare numerically (`nvme2n1 < nvme10n1`) and `sdb < sdaa` (shorter letter run first).
fn name_order_key(name: &str) -> (u8, Vec<(u8, usize, String, u64)>) {
    let family = if name.starts_with("nvme") {
        0
    } else if name.starts_with("mmcblk") {
        2
    } else if name.starts_with("sd") || name.starts_with("vd") || name.starts_with("hd") {
        1
    } else {
        3
    };
    let mut tokens = Vec::new();
    let mut chars = name.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut n: u64 = 0;
            while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
                n = n.saturating_mul(10).saturating_add(d as u64);
                chars.next();
            }
            tokens.push((1, 0, String::new(), n));
        } else {
            let mut text = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_ascii_digit() {
                    break;
                }
                text.push(c);
                chars.next();
            }
            tokens.push((0, text.len(), text, 0));
        }
    }
    (family, tokens)
}

type HwSlotKey = (
    Vec<(u32, u8, u8, u8)>,
    Option<u32>,
    Vec<u32>,
    Option<u32>,
);

/// Map physical disk name -> OS rank (`0` = hosts `/`, `1` = hosts `/boot*`).
fn os_ranks_from_mounts(sys_root: &Path, mounts: &[MountEntry]) -> HashMap<String, u8> {
    let mut ranks: HashMap<String, u8> = HashMap::new();
    for m in mounts {
        let rank = match m.mountpoint.as_str() {
            "/" => 0,
            "/boot" | "/boot/efi" | "/efi" => 1,
            _ => continue,
        };
        if let Some(disk) = resolve_physical_disk(sys_root, m) {
            ranks
                .entry(disk)
                .and_modify(|existing| *existing = (*existing).min(rank))
                .or_insert(rank);
        }
    }
    ranks
}

fn nvme_nsid(block_entry_dir: &Path, name: &str) -> Option<u32> {
    if let Some(nsid) = read_trimmed(&block_entry_dir.join("nsid")).and_then(|s| s.parse().ok()) {
        return Some(nsid);
    }
    let rest = name.strip_prefix("nvme")?;
    let (_, nsid_s) = rest.split_once('n')?;
    nsid_s.parse().ok()
}

/// Stable physical topology key derived from sysfs hardware paths, independent of volatile
/// kernel enumeration indices (`nvme0`/`nvme1`, `sda`/`sdb`, `usb4`). Returns `None` for
/// synthetic test paths without bus addresses so natural name sorting is preserved.
fn hw_slot_key(device_real: &Path, block_entry_dir: &Path, name: &str) -> Option<HwSlotKey> {
    let mut pci_chain = Vec::new();
    let mut ata_port = None;
    let mut usb_ports = Vec::new();

    let comps: Vec<String> = device_real
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();

    for (i, comp) in comps.iter().enumerate() {
        if let Some(bdf) = parse_pci_bdf(comp) {
            pci_chain.push(bdf);
        }
        if let Some(port_s) = comp.strip_prefix("ata") {
            if !port_s.is_empty() && port_s.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(port) = port_s.parse::<u32>() {
                    ata_port = Some(port);
                }
            }
        }
        if i > 0 && is_usb_bus_component(&comps[i - 1]) && !comp.contains(':') {
            if let Some((_, port_chain)) = comp.split_once('-') {
                let parsed: Vec<u32> = port_chain
                    .split('.')
                    .filter_map(|p| p.parse::<u32>().ok())
                    .collect();
                if !parsed.is_empty() {
                    usb_ports = parsed;
                }
            }
        }
    }

    if pci_chain.is_empty() && ata_port.is_none() && usb_ports.is_empty() {
        return None;
    }

    let nsid = if name.starts_with("nvme") {
        nvme_nsid(block_entry_dir, name)
    } else {
        None
    };

    Some((pci_chain, ata_port, usb_ports, nsid))
}

fn family_rank(d: &DriveInfo) -> u8 {
    if d.external {
        match d.kind {
            DriveKind::Nvme => 0,
            DriveKind::Usb => 1,
            DriveKind::Sd => 2,
            _ => 3,
        }
    } else {
        match d.kind {
            DriveKind::Nvme => 0,
            DriveKind::Ssd | DriveKind::Hdd => 1,
            DriveKind::Emmc => 2,
            _ => 3,
        }
    }
}

/// Every physical drive under `sys_root` (internal first with OS drive first, then external),
/// sorted deterministically across reboots.
pub fn list_drives(
    sys_root: &Path,
    udev_data_dir: Option<&Path>,
    mounts: &[MountEntry],
) -> Vec<DriveInfo> {
    let block_dir = sys_root.join("block");
    let Ok(entries) = fs::read_dir(&block_dir) else {
        return Vec::new();
    };
    let os_ranks = os_ranks_from_mounts(sys_root, mounts);
    let mut probed: Vec<(DriveInfo, Option<HwSlotKey>)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (mut info, device_real) = probe_disk(sys_root, &block_dir, &name, udev_data_dir)?;
            let rank = os_ranks.get(&info.name).copied().unwrap_or(2);
            info.is_os = rank == 0;
            let slot_key = hw_slot_key(&device_real, &block_dir.join(&name), &name);
            Some((info, slot_key))
        })
        .collect();

    probed.sort_by(|(a, a_slot), (b, b_slot)| {
        let a_os = os_ranks.get(&a.name).copied().unwrap_or(2);
        let b_os = os_ranks.get(&b.name).copied().unwrap_or(2);
        (
            a.external,
            a_os,
            family_rank(a),
            a_slot.is_none(),
            a_slot,
            name_order_key(&a.name),
        )
            .cmp(&(
                b.external,
                b_os,
                family_rank(b),
                b_slot.is_none(),
                b_slot,
                name_order_key(&b.name),
            ))
    });

    probed.into_iter().map(|(d, _)| d).collect()
}

/// Every internal physical drive under `sys_root` (normally `/sys`), in natural order.
#[cfg(test)]
pub fn list_internal_drives(sys_root: &Path) -> Vec<DriveInfo> {
    list_drives(sys_root, None, &[])
        .into_iter()
        .filter(|d| !d.external)
        .collect()
}

// ── Mount table ──────────────────────────────────────────────────────────────

/// One mounted block-device filesystem from `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    /// `major:minor` of the mount (anonymous `0:N` for btrfs).
    pub dev: String,
    pub mountpoint: String,
    pub fstype: String,
    /// The mount source, e.g. `/dev/nvme0n1p2`.
    pub source: String,
}

/// Undo the kernel's octal escaping of mount fields (`\040` space, `\011` tab, `\134` backslash).
pub fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..=i + 3]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value = (bytes[i + 1] - b'0') as u32 * 64
                + (bytes[i + 2] - b'0') as u32 * 8
                + (bytes[i + 3] - b'0') as u32;
            out.push((value & 0xFF) as u8);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `/proc/self/mountinfo`, keeping only filesystems backed by a `/dev/...` source and
/// dropping read-only media (squashfs, iso9660, udf) that are not "drive usage".
pub fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            // "36 35 98:0 /root /mnt rw,noatime shared:1 - ext3 /dev/root rw"
            let (left, right) = line.split_once(" - ")?;
            let mut left = left.split_whitespace();
            let dev = left.nth(2)?;
            let mountpoint = left.nth(1)?;
            let mut right = right.split_whitespace();
            let fstype = right.next()?;
            let source = right.next()?;
            if !source.starts_with("/dev/") || matches!(fstype, "squashfs" | "iso9660" | "udf") {
                return None;
            }
            Some(MountEntry {
                dev: dev.to_string(),
                mountpoint: unescape_mount_field(mountpoint),
                fstype: fstype.to_string(),
                source: unescape_mount_field(source),
            })
        })
        .collect()
}

// ── Mount source -> physical disk ────────────────────────────────────────────

/// Kernel block device name for a mount source, without touching `/dev`.
fn block_name_from_source(sys_root: &Path, source: &str) -> Option<String> {
    let base = source.strip_prefix("/dev/")?;
    if let Some(mapper) = base.strip_prefix("mapper/") {
        // /dev/mapper/<name> -> the dm-N whose `dm/name` is <name>
        let entries = fs::read_dir(sys_root.join("block")).ok()?;
        return entries.flatten().find_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n.starts_with("dm-")
                && read_trimmed(&e.path().join("dm/name")).as_deref() == Some(mapper))
            .then_some(n)
        });
    }
    if base.contains('/') {
        // /dev/disk/by-uuid/... and friends are symlinks to the real node.
        return fs::canonicalize(source)
            .ok()?
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
    }
    Some(base.to_string())
}

/// Fallback for sources that are not real nodes (e.g. `/dev/root`): use the mount's major:minor.
fn block_name_from_devnum(sys_root: &Path, devnum: &str) -> Option<String> {
    if devnum.starts_with("0:") {
        return None; // anonymous device (btrfs, nfs...), nothing to look up
    }
    fs::canonicalize(sys_root.join("dev/block").join(devnum))
        .ok()?
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

/// Walk from a block device (partition, dm, md or whole disk) down to the physical disk.
fn physical_disk_of(sys_root: &Path, name: &str, depth: usize) -> Option<String> {
    if depth > MAX_STACK_DEPTH {
        return None;
    }
    let block_dir = sys_root.join("block");
    let top = block_dir.join(name);
    if top.exists() {
        // Whole device. dm/md devices list what they are built on under `slaves/`.
        let mut slaves: Vec<String> = fs::read_dir(top.join("slaves"))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        slaves.sort_by_key(|a| name_order_key(a));
        return match slaves.first() {
            Some(slave) => physical_disk_of(sys_root, slave, depth + 1),
            None => Some(name.to_string()),
        };
    }
    // A partition: its directory sits inside the parent disk's directory.
    for entry in fs::read_dir(&block_dir).ok()?.flatten() {
        if entry.path().join(name).is_dir() {
            let parent = entry.file_name().to_string_lossy().into_owned();
            return physical_disk_of(sys_root, &parent, depth + 1);
        }
    }
    None
}

/// The physical disk a mount lives on, or `None` for virtual/unknown sources.
pub fn resolve_physical_disk(sys_root: &Path, mount: &MountEntry) -> Option<String> {
    let name = block_name_from_source(sys_root, &mount.source)
        .filter(|n| {
            sys_root.join("class/block").join(n).exists() || sys_root.join("block").join(n).exists()
        })
        .or_else(|| block_name_from_devnum(sys_root, &mount.dev))?;
    physical_disk_of(sys_root, &name, 0)
}

// ── Usage ────────────────────────────────────────────────────────────────────

/// Used/total bytes of one filesystem, computed the way `df` does (used = blocks - free blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsUsage {
    pub used: u64,
    pub total: u64,
}

/// Ordering key that prefers `/` over `/boot` over `/var/log` (fewest path components, then
/// shortest text).
fn mount_rank(mountpoint: &str) -> (usize, usize) {
    (
        mountpoint.split('/').filter(|c| !c.is_empty()).count(),
        mountpoint.len(),
    )
}

/// Per-drive usage, one entry per drive in `drives` (same order). Mounts are grouped by source
/// so that e.g. seven btrfs subvolume mounts of one partition count once, and each source
/// contributes one representative mountpoint to `DriveUsage::mounts`. For each source the
/// first mountpoint whose `statvfs` succeeds is used, because some mountpoints can be
/// unreadable from inside the service's sandbox. A drive with nothing mounted keeps zeros.
pub fn drive_usage(
    drives: &[DriveInfo],
    mounts: &[MountEntry],
    sys_root: &Path,
    statvfs: &dyn Fn(&str) -> Option<FsUsage>,
) -> Vec<DriveUsage> {
    let mut usage: Vec<DriveUsage> = drives
        .iter()
        .map(|d| DriveUsage {
            name: d.name.clone(),
            usage_complete: Some(true),
            info: Some(d.clone()),
            ..Default::default()
        })
        .collect();

    let mut order: Vec<&str> = Vec::new();
    let mut by_source: HashMap<&str, Vec<&MountEntry>> = HashMap::new();
    for m in mounts {
        by_source
            .entry(m.source.as_str())
            .or_insert_with(|| {
                order.push(m.source.as_str());
                Vec::new()
            })
            .push(m);
    }

    for source in order {
        let group = &by_source[source];
        let Some(disk) = resolve_physical_disk(sys_root, group[0]) else {
            continue;
        };
        let Some(slot) = usage.iter_mut().find(|u| u.name == disk) else {
            continue; // a USB or virtual disk: not one of the internal drives
        };
        // One mountpoint per filesystem is enough for the tooltip: the shortest one, so seven
        // btrfs subvolumes (or the service sandbox's own bind mounts such as
        // `/etc/omen-space`) do not crowd out the partitions that matter.
        if let Some(shortest) = group.iter().min_by_key(|m| mount_rank(&m.mountpoint)) {
            if slot.mounts.len() < MAX_REPORTED_MOUNTS
                && !slot.mounts.contains(&shortest.mountpoint)
            {
                slot.mounts.push(shortest.mountpoint.clone());
            }
        }
        if let Some(fs) = group.iter().find_map(|m| statvfs(&m.mountpoint)) {
            slot.used_bytes = slot.used_bytes.saturating_add(fs.used);
            slot.total_bytes = slot.total_bytes.saturating_add(fs.total);
        } else {
            slot.usage_complete = Some(false);
        }
    }
    usage
}

// ── Legacy fields for clients that predate per-drive support ─────────────────

/// Decimal gigabytes, matching how drives are sold and the old "1024 GB NVMe" text.
pub fn size_gb(bytes: u64) -> u64 {
    (bytes as f64 / 1e9).round() as u64
}

/// The old single-line `ssd_spec` text, describing the first internal (OS) drive; empty if
/// there is none (the GUI then shows its own "Unknown" default instead of the old fake "NVMe SSD").
pub fn legacy_ssd_spec(drives: &[DriveInfo]) -> String {
    let Some(first) = drives.iter().find(|d| !d.external).or_else(|| drives.first()) else {
        return String::new();
    };
    let model = if first.model.is_empty() {
        first.kind.label()
    } else {
        first.model.as_str()
    };
    format!(
        "{}  ·  {} GB {}",
        model,
        size_gb(first.size_bytes),
        first.kind.label()
    )
}

/// `(used_gb, total_gb, fraction)` of the first internal (OS) drive, for the old scalar `disk_*`
/// fields. They describe the same drive as `legacy_ssd_spec`, so an old GUI's label and bar agree.
pub fn legacy_disk_fields(usage: &[DriveUsage]) -> (f64, f64, f64) {
    let Some(first) = usage
        .iter()
        .find(|u| u.info.as_ref().is_none_or(|i| !i.external))
        .or_else(|| usage.first())
    else {
        return (0.0, 0.0, 0.0);
    };
    let used = first.used_bytes as f64 / 1e9;
    let total = first.total_bytes as f64 / 1e9;
    let frac = if first.total_bytes > 0 {
        (used / total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (used, total, frac)
}

// ── Bindings to the live system ──────────────────────────────────────────────

fn read_live_mounts() -> Vec<MountEntry> {
    let text = fs::read_to_string("/proc/1/mountinfo")
        .or_else(|_| fs::read_to_string("/proc/self/mountinfo"))
        .unwrap_or_default();
    parse_mountinfo(&text)
}

/// All detected drives (internal first with OS drive first, then external) on the live system.
pub fn current_drives() -> Vec<DriveInfo> {
    let mounts = read_live_mounts();
    list_drives(Path::new("/sys"), Some(Path::new("/run/udev/data")), &mounts)
}

/// Live per-drive usage for `drives` (one entry each, same order).
#[cfg(test)]
pub fn current_usage(drives: &[DriveInfo]) -> Vec<DriveUsage> {
    let mounts = read_live_mounts();
    drive_usage(drives, &mounts, Path::new("/sys"), &statvfs_bytes)
}

/// Live drives and per-drive usage computed from a single `/proc/1/mountinfo` read.
pub fn current_drives_and_usage() -> (Vec<DriveInfo>, Vec<DriveUsage>) {
    let mounts = read_live_mounts();
    let sys = Path::new("/sys");
    let drives = list_drives(sys, Some(Path::new("/run/udev/data")), &mounts);
    let usage = drive_usage(&drives, &mounts, sys, &statvfs_bytes);
    (drives, usage)
}

/// Refresh the drive-related fields of a (possibly cached) specs struct in place.
pub fn refresh_specs(specs: &mut HardwareSpecs) {
    specs.drives = current_drives();
    specs.ssd_spec = legacy_ssd_spec(&specs.drives);
}

fn statvfs_one(mountpoint: &str) -> Option<FsUsage> {
    let path = std::ffi::CString::new(mountpoint).ok()?;
    // SAFETY: `path` is a valid NUL-terminated string and `stat` is a zeroed plain-old-data
    // struct that statvfs(3) fills in; neither outlives this call.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let frsize = stat.f_frsize as u64;
    let total = (stat.f_blocks as u64).saturating_mul(frsize);
    if total == 0 {
        return None;
    }
    let free = (stat.f_bfree as u64).saturating_mul(frsize);
    Some(FsUsage {
        used: total.saturating_sub(free),
        total,
    })
}

fn statvfs_bytes(mountpoint: &str) -> Option<FsUsage> {
    let host_path = if mountpoint == "/" {
        "/proc/1/root".to_string()
    } else {
        format!("/proc/1/root{}", mountpoint)
    };
    statvfs_one(&host_path).or_else(|| statvfs_one(mountpoint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use omen_types::{HardwareSpecs, SystemStats};
    use serde::Deserialize;
    use std::cell::Cell;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    /// A fake `/sys` (plus `dev/block`) under a unique temp dir, removed on drop.
    struct Tree {
        root: PathBuf,
    }

    impl Tree {
        fn new(tag: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("omen-drives-{}-{}", std::process::id(), tag));
            let _ = fs::remove_dir_all(&root);
            for d in ["block", "class/block", "dev/block"] {
                fs::create_dir_all(root.join(d)).unwrap();
            }
            Tree { root }
        }

        fn sys(&self) -> &Path {
            &self.root
        }

        /// A disk. `hw` is the controller directory under `devices/` that the disk's `device`
        /// link points at (it holds `model`, `type`, ...).
        fn disk(&self, name: &str, hw: &str, sectors: u64, rotational: bool, model: Option<&str>) {
            let ctrl = self.root.join("devices").join(hw);
            fs::create_dir_all(&ctrl).unwrap();
            if let Some(m) = model {
                fs::write(ctrl.join("model"), format!("{m}\n")).unwrap();
            }
            let dir = ctrl.join(name);
            fs::create_dir_all(dir.join("queue")).unwrap();
            fs::write(dir.join("size"), format!("{sectors}\n")).unwrap();
            fs::write(dir.join("removable"), "0\n").unwrap();
            fs::write(
                dir.join("queue/rotational"),
                if rotational { "1\n" } else { "0\n" },
            )
            .unwrap();
            symlink(&ctrl, dir.join("device")).unwrap();
            symlink(&dir, self.root.join("block").join(name)).unwrap();
            symlink(&dir, self.root.join("class/block").join(name)).unwrap();
        }

        fn hw_attr(&self, hw: &str, file: &str, value: &str) {
            fs::write(
                self.root.join("devices").join(hw).join(file),
                format!("{value}\n"),
            )
            .unwrap();
        }

        fn disk_attr(&self, name: &str, file: &str, value: &str) {
            fs::write(
                self.root.join("block").join(name).join(file),
                format!("{value}\n"),
            )
            .unwrap();
        }

        fn partition(&self, disk: &str, name: &str, number: u32) {
            let dir = fs::canonicalize(self.root.join("block").join(disk))
                .unwrap()
                .join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("partition"), format!("{number}\n")).unwrap();
            symlink(&dir, self.root.join("class/block").join(name)).unwrap();
        }

        /// A device-mapper node `dm-N` named `mapper` (as in /dev/mapper/<mapper>) built on `slave`.
        fn dm(&self, name: &str, mapper: &str, slave: &str) {
            let dir = self.root.join("devices/virtual/block").join(name);
            fs::create_dir_all(dir.join("dm")).unwrap();
            fs::create_dir_all(dir.join("slaves").join(slave)).unwrap();
            fs::write(dir.join("dm/name"), format!("{mapper}\n")).unwrap();
            symlink(&dir, self.root.join("block").join(name)).unwrap();
            symlink(&dir, self.root.join("class/block").join(name)).unwrap();
        }

        /// `/sys/dev/block/<major:minor>` -> the named block device.
        fn devnum(&self, majmin: &str, class_name: &str) {
            let target = fs::canonicalize(self.root.join("class/block").join(class_name)).unwrap();
            symlink(target, self.root.join("dev/block").join(majmin)).unwrap();
        }

        fn devnum_attr(&self, disk: &str, majmin: &str) {
            self.disk_attr(disk, "dev", majmin);
        }

        fn udev_dir(&self) -> PathBuf {
            self.root.join("udev_data")
        }

        fn udev_file(&self, majmin: &str, content: &str) {
            let dir = self.udev_dir();
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("b{majmin}")), content).unwrap();
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    const NVME0_HW: &str = "pci0000:00/0000:00:01.2/0000:02:00.0/nvme/nvme0";
    const NVME1_HW: &str = "pci0000:00/0000:00:02.1/0000:06:00.0/nvme/nvme1";

    /// This machine: two NVMe drives, a 4 GB vfat /boot + btrfs root on the first, ext4 on the
    /// second, plus zram swap. Sizes and model strings (with the kernel's padding) are real.
    fn this_machine(tag: &str) -> Tree {
        let t = Tree::new(tag);
        t.disk(
            "nvme0n1",
            NVME0_HW,
            2_000_409_264,
            false,
            Some("SAMSUNG MZVL81T0HFLB-00BH1              "),
        );
        t.disk(
            "nvme1n1",
            NVME1_HW,
            3_907_029_168,
            false,
            Some("Sabrent Rocket Q4                       "),
        );
        t.partition("nvme0n1", "nvme0n1p1", 1);
        t.partition("nvme0n1", "nvme0n1p2", 2);
        t.partition("nvme1n1", "nvme1n1p1", 1);
        t.disk("zram0", "virtual/block/zram0", 63_735_808, false, None);
        t
    }

    /// The real block-device lines of this machine's /proc/self/mountinfo (plus pseudo noise).
    const THIS_MACHINE_MOUNTINFO: &str = "\
22 1 0:21 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw
23 1 0:22 / /sys rw,nosuid,nodev,noexec,relatime shared:2 - sysfs sysfs rw
24 1 0:5 / /dev rw,nosuid shared:3 - devtmpfs dev rw,size=4096k
40 1 0:33 /@ / rw,noatime shared:1 - btrfs /dev/nvme0n1p2 rw,compress=zstd:1,ssd,discard=async,space_cache=v2,subvolid=256,subvol=/@
55 40 0:33 /@home /home rw,noatime shared:71 - btrfs /dev/nvme0n1p2 rw,compress=zstd:1,ssd,discard=async,space_cache=v2,subvolid=257,subvol=/@home
60 40 0:33 /@root /root rw,noatime shared:75 - btrfs /dev/nvme0n1p2 rw,compress=zstd:1,ssd,discard=async,space_cache=v2,subvolid=258,subvol=/@root
61 40 0:33 /@srv /srv rw,noatime shared:117 - btrfs /dev/nvme0n1p2 rw,compress=zstd:1,ssd,discard=async,space_cache=v2,subvolid=259,subvol=/@srv
72 40 0:33 /@cache /var/cache rw,noatime shared:125 - btrfs /dev/nvme0n1p2 rw,compress=zstd:1,ssd,discard=async,space_cache=v2,subvolid=260,subvol=/@cache
126 40 0:33 /@log /var/log rw,noatime shared:129 - btrfs /dev/nvme0n1p2 rw,compress=zstd:1,ssd,discard=async,space_cache=v2,subvolid=262,subvol=/@log
134 40 0:33 /@tmp /var/tmp rw,noatime shared:133 - btrfs /dev/nvme0n1p2 rw,compress=zstd:1,ssd,discard=async,space_cache=v2,subvolid=261,subvol=/@tmp
165 40 259:3 / /boot rw,relatime shared:137 - vfat /dev/nvme0n1p1 rw,fmask=0077,dmask=0077,codepage=437,iocharset=ascii,shortname=mixed,utf8,errors=remount-ro
180 40 259:2 / /mnt/games rw,nosuid,nodev,noatime shared:145 - ext4 /dev/nvme1n1p1 rw
200 1 0:50 / /run/user/1000 rw,nosuid,nodev,relatime shared:150 - tmpfs tmpfs rw,size=3M
";

    fn table(rows: &[(&str, u64, u64)]) -> HashMap<String, FsUsage> {
        rows.iter()
            .map(|(mp, used, total)| {
                (
                    mp.to_string(),
                    FsUsage {
                        used: *used,
                        total: *total,
                    },
                )
            })
            .collect()
    }

    // ── enumeration ──

    #[test]
    fn this_machine_lists_both_nvme_drives_and_hides_zram() {
        let t = this_machine("machine");
        let drives = list_internal_drives(t.sys());
        assert_eq!(drives.len(), 2, "zram0 must not be listed: {drives:?}");
        assert_eq!(drives[0].name, "nvme0n1");
        assert_eq!(
            drives[0].model, "SAMSUNG MZVL81T0HFLB-00BH1",
            "kernel padding must be trimmed"
        );
        assert_eq!(drives[0].kind, DriveKind::Nvme);
        assert_eq!(drives[0].size_bytes, 1_024_209_543_168);
        assert_eq!(drives[1].name, "nvme1n1");
        assert_eq!(drives[1].model, "Sabrent Rocket Q4");
        assert_eq!(drives[1].size_bytes, 2_000_398_934_016);
    }

    #[test]
    fn sata_ssd_and_hdd_are_told_apart_by_rotational() {
        let t = Tree::new("sata");
        t.disk(
            "sda",
            "pci0000:00/0000:00:17.0/ata1/host0/target0:0:0/0:0:0:0",
            976_773_168,
            false,
            Some("Samsung SSD  860 EVO 500GB"),
        );
        t.disk(
            "sdb",
            "pci0000:00/0000:00:17.0/ata2/host1/target1:0:0/1:0:0:0",
            3_907_029_168,
            true,
            Some("WDC WD20SPZX-22UA7T0"),
        );
        let drives = list_internal_drives(t.sys());
        assert_eq!(
            (drives[0].kind, drives[0].model.as_str()),
            (DriveKind::Ssd, "Samsung SSD 860 EVO 500GB")
        );
        assert_eq!(
            (drives[1].kind, drives[1].name.as_str()),
            (DriveKind::Hdd, "sdb")
        );
        assert_eq!(
            DriveKind::Hdd.label(),
            "HDD",
            "an HDD must never be labelled SSD"
        );
    }

    #[test]
    fn emmc_is_listed_from_its_name_and_boot_partitions_and_sd_cards_are_not() {
        let t = Tree::new("mmc");
        t.disk(
            "mmcblk0",
            "platform/soc/mmc_host/mmc0/mmc0:0001",
            15_269_888,
            false,
            None,
        );
        t.hw_attr("platform/soc/mmc_host/mmc0/mmc0:0001", "type", "MMC");
        t.hw_attr("platform/soc/mmc_host/mmc0/mmc0:0001", "name", "DG4064");
        t.disk(
            "mmcblk0boot0",
            "platform/soc/mmc_host/mmc0/mmc0:0001",
            8192,
            false,
            None,
        );
        t.disk(
            "mmcblk0rpmb",
            "platform/soc/mmc_host/mmc0/mmc0:0001",
            128,
            false,
            None,
        );
        t.disk(
            "mmcblk1",
            "platform/soc/mmc_host/mmc1/mmc1:aaaa",
            62_333_952,
            false,
            None,
        );
        t.hw_attr("platform/soc/mmc_host/mmc1/mmc1:aaaa", "type", "SD");
        let drives = list_internal_drives(t.sys());
        assert_eq!(drives.len(), 1, "{drives:?}");
        assert_eq!(
            (
                drives[0].name.as_str(),
                drives[0].kind,
                drives[0].model.as_str()
            ),
            ("mmcblk0", DriveKind::Emmc, "DG4064")
        );
    }

    #[test]
    fn usb_and_removable_disks_are_hidden() {
        let t = Tree::new("usb");
        t.disk(
            "sda",
            "pci0000:00/0000:00:17.0/ata1/host0/target0:0:0/0:0:0:0",
            1_000_000,
            false,
            Some("Internal SSD"),
        );
        t.disk(
            "sdb",
            "pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.0/host4/target4:0:0/4:0:0:0",
            1_000_000,
            false,
            Some("Portable SSD"),
        );
        t.disk(
            "sdc",
            "pci0000:00/0000:00:17.0/ata3/host2/target2:0:0/2:0:0:0",
            1_000_000,
            false,
            Some("Card Reader"),
        );
        t.disk_attr("sdc", "removable", "1");
        let names: Vec<_> = list_internal_drives(t.sys())
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, vec!["sda"]);
    }

    #[test]
    fn virtual_optical_empty_and_multipath_devices_are_hidden() {
        let t = Tree::new("virt");
        t.disk("nvme0n1", NVME0_HW, 1_000_000, false, Some("Real NVMe"));
        t.disk(
            "nvme0c0n1",
            NVME0_HW,
            1_000_000,
            false,
            Some("Multipath head"),
        );
        t.disk_attr("nvme0c0n1", "hidden", "1");
        t.disk(
            "sr0",
            "pci0000:00/0000:00:17.0/ata4/host3/target3:0:0/3:0:0:0",
            2_097_151,
            false,
            Some("DVD"),
        );
        t.disk("loop0", "virtual/block/loop0", 1_000_000, false, None);
        t.disk("ram0", "virtual/block/ram0", 65_536, false, None);
        t.disk("nbd0", "virtual/block/nbd0", 1_000_000, false, None);
        t.disk(
            "sdz",
            "pci0000:00/0000:00:17.0/ata5/host4/target4:0:0/4:0:0:0",
            0,
            false,
            Some("Empty tray"),
        );
        t.dm("dm-0", "cryptroot", "nvme0n1");
        let names: Vec<_> = list_internal_drives(t.sys())
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, vec!["nvme0n1"]);
    }

    #[test]
    fn namespaces_of_one_controller_are_separate_rows_in_natural_order() {
        let t = Tree::new("ns");
        for name in ["nvme10n1", "nvme2n1", "nvme0n2", "nvme0n1"] {
            t.disk(name, &format!("pci/{name}"), 1_000_000, false, Some("NVMe"));
        }
        t.disk("sdaa", "pci/sdaa", 1_000_000, false, Some("SATA"));
        t.disk("sdb", "pci/sdb", 1_000_000, false, Some("SATA"));
        let names: Vec<_> = list_internal_drives(t.sys())
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(
            names,
            vec!["nvme0n1", "nvme0n2", "nvme2n1", "nvme10n1", "sdb", "sdaa"]
        );
    }

    #[test]
    fn a_drive_without_a_model_does_not_panic() {
        let t = Tree::new("nomodel");
        t.disk("nvme0n1", NVME0_HW, 1_000_000, false, None);
        let d = list_internal_drives(t.sys());
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].model, "");
        assert_eq!(
            legacy_ssd_spec(&d),
            "NVMe  ·  1 GB NVMe",
            "falls back to the kind when the model is unknown"
        );
    }

    #[test]
    fn missing_sysfs_yields_no_drives() {
        assert!(list_internal_drives(Path::new("/nonexistent/omen-sys")).is_empty());
    }

    // ── mount table ──

    #[test]
    fn mount_fields_are_octal_unescaped() {
        assert_eq!(unescape_mount_field(r"/mnt/My\040Games"), "/mnt/My Games");
        assert_eq!(unescape_mount_field(r"a\011b\134c"), "a\tb\\c");
        assert_eq!(unescape_mount_field(r"/plain"), "/plain");
        assert_eq!(
            unescape_mount_field(r"bad\9escape\04"),
            r"bad\9escape\04",
            "malformed escapes stay as they are"
        );
    }

    #[test]
    fn mountinfo_keeps_only_block_device_filesystems() {
        let mounts = parse_mountinfo(THIS_MACHINE_MOUNTINFO);
        assert_eq!(
            mounts.len(),
            9,
            "7 btrfs subvolumes + /boot + /mnt/games: {mounts:?}"
        );
        assert!(mounts.iter().all(|m| m.source.starts_with("/dev/nvme")));
        let games = mounts
            .iter()
            .find(|m| m.mountpoint == "/mnt/games")
            .unwrap();
        assert_eq!(
            (games.fstype.as_str(), games.dev.as_str()),
            ("ext4", "259:2")
        );
    }

    #[test]
    fn mountinfo_handles_spaces_in_mountpoint_and_source_and_optional_tags() {
        let text = "\
50 1 8:17 / /mnt/My\\040Games rw,relatime - ext4 /dev/disk/by-label/My\\040Games rw
51 1 8:33 / /mnt/plain rw,relatime shared:5 master:6 - xfs /dev/sdc1 rw
52 1 7:0 / /snap/x ro - squashfs /dev/loop0 ro
53 1 11:0 / /run/media/cd ro - iso9660 /dev/sr0 ro
54 1 0:60 / /mnt/nas rw - nfs4 server:/export rw
";
        let m = parse_mountinfo(text);
        assert_eq!(m.len(), 2, "{m:?}");
        assert_eq!(m[0].mountpoint, "/mnt/My Games");
        assert_eq!(m[0].source, "/dev/disk/by-label/My Games");
        assert_eq!(m[1].mountpoint, "/mnt/plain");
    }

    // ── mount source -> physical disk ──

    #[test]
    fn partitions_and_whole_disk_filesystems_resolve_to_their_disk() {
        let t = this_machine("resolve");
        t.disk("sda", "pci/sda", 1_000_000, false, Some("Whole disk fs"));
        let m = |src: &str, dev: &str| MountEntry {
            dev: dev.into(),
            mountpoint: "/x".into(),
            fstype: "ext4".into(),
            source: src.into(),
        };
        assert_eq!(
            resolve_physical_disk(t.sys(), &m("/dev/nvme0n1p2", "0:33")).as_deref(),
            Some("nvme0n1")
        );
        assert_eq!(
            resolve_physical_disk(t.sys(), &m("/dev/nvme1n1p1", "259:2")).as_deref(),
            Some("nvme1n1")
        );
        assert_eq!(
            resolve_physical_disk(t.sys(), &m("/dev/sda", "8:0")).as_deref(),
            Some("sda")
        );
        assert_eq!(
            resolve_physical_disk(t.sys(), &m("/dev/zram0", "254:0")).as_deref(),
            Some("zram0"),
            "resolves, but is not an internal drive so it never gets a row"
        );
        assert_eq!(resolve_physical_disk(t.sys(), &m("/dev/nope", "0:1")), None);
    }

    #[test]
    fn luks_and_lvm_stacks_resolve_down_to_the_physical_disk() {
        let t = this_machine("luks");
        t.dm("dm-0", "luks-1234", "nvme0n1p2");
        t.dm("dm-1", "vg0-root", "dm-0");
        let m = |src: &str| MountEntry {
            dev: "254:1".into(),
            mountpoint: "/".into(),
            fstype: "ext4".into(),
            source: src.into(),
        };
        assert_eq!(
            resolve_physical_disk(t.sys(), &m("/dev/mapper/luks-1234")).as_deref(),
            Some("nvme0n1")
        );
        assert_eq!(
            resolve_physical_disk(t.sys(), &m("/dev/mapper/vg0-root")).as_deref(),
            Some("nvme0n1")
        );
        assert_eq!(
            resolve_physical_disk(t.sys(), &m("/dev/dm-1")).as_deref(),
            Some("nvme0n1")
        );
    }

    #[test]
    fn a_stacking_cycle_cannot_loop_forever() {
        let t = Tree::new("cycle");
        t.dm("dm-0", "a", "dm-1");
        t.dm("dm-1", "b", "dm-0");
        let m = MountEntry {
            dev: "254:0".into(),
            mountpoint: "/".into(),
            fstype: "ext4".into(),
            source: "/dev/dm-0".into(),
        };
        assert_eq!(resolve_physical_disk(t.sys(), &m), None);
    }

    #[test]
    fn dev_root_falls_back_to_the_mount_major_minor() {
        let t = this_machine("devroot");
        t.devnum("259:4", "nvme0n1p2");
        let m = MountEntry {
            dev: "259:4".into(),
            mountpoint: "/".into(),
            fstype: "ext4".into(),
            source: "/dev/root".into(),
        };
        assert_eq!(
            resolve_physical_disk(t.sys(), &m).as_deref(),
            Some("nvme0n1")
        );
    }

    // ── usage ──

    #[test]
    fn this_machine_usage_counts_btrfs_subvolumes_once_and_matches_df() {
        let t = this_machine("usage");
        let drives = list_internal_drives(t.sys());
        let mounts = parse_mountinfo(THIS_MACHINE_MOUNTINFO);
        // `df -B1` on this machine
        let fs_table = table(&[
            ("/", 46_900_000_000, 1_019_900_000_000),
            ("/boot", 628_000_000, 4_298_000_000),
            ("/mnt/games", 218_836_664_320, 1_967_845_998_592),
        ]);
        let calls = Cell::new(0);
        let stat = |mp: &str| {
            calls.set(calls.get() + 1);
            fs_table.get(mp).copied()
        };
        let usage = drive_usage(&drives, &mounts, t.sys(), &stat);

        assert_eq!(usage.len(), 2);
        assert_eq!(usage[0].name, "nvme0n1");
        assert_eq!(
            usage[0].used_bytes,
            46_900_000_000 + 628_000_000,
            "root + /boot, subvolumes not repeated"
        );
        assert_eq!(usage[0].total_bytes, 1_019_900_000_000 + 4_298_000_000);
        assert_eq!(usage[1].name, "nvme1n1");
        assert_eq!(
            (usage[1].used_bytes, usage[1].total_bytes),
            (218_836_664_320, 1_967_845_998_592)
        );
        assert_eq!(calls.get(), 3, "one statvfs per source, not per mount");
        assert_eq!(
            usage[0].mounts,
            vec!["/", "/boot"],
            "one mountpoint per filesystem, not one per subvolume"
        );
        assert_eq!(usage[1].mounts, vec!["/mnt/games"]);
    }

    #[test]
    fn bind_mounts_of_the_service_sandbox_do_not_show_up_as_mounts() {
        let t = this_machine("sandbox");
        // What the daemon itself sees under `ReadWritePaths=` / `PrivateTmp=`
        let mounts = parse_mountinfo("\
404 28 0:33 /@ / ro - btrfs /dev/nvme0n1p2 rw,subvol=/@
526 404 0:33 /@tmp /var/tmp rw - btrfs /dev/nvme0n1p2 rw,subvol=/@tmp
529 404 0:33 /@/etc/omen-space /etc/omen-space rw - btrfs /dev/nvme0n1p2 rw,subvol=/@
518 404 0:33 /@/var/lib/omen-space-daemon /var/lib/omen-space-daemon rw - btrfs /dev/nvme0n1p2 rw,subvol=/@
527 404 259:3 / /boot ro - vfat /dev/nvme0n1p1 rw
");
        let usage = drive_usage(&list_internal_drives(t.sys()), &mounts, t.sys(), &|_| {
            Some(FsUsage { used: 1, total: 2 })
        });
        assert_eq!(usage[0].mounts, vec!["/", "/boot"]);
        assert!(
            mount_rank("/") < mount_rank("/boot") && mount_rank("/boot") < mount_rank("/var/log")
        );
    }

    #[test]
    fn statvfs_falls_through_to_the_next_mountpoint_of_the_same_device() {
        let t = Tree::new("fallthrough");
        t.disk("sda", "pci/sda", 1_000_000, false, Some("SATA"));
        t.partition("sda", "sda1", 1);
        let mounts = parse_mountinfo(
            "\
10 1 8:1 / /mnt/hidden rw - ext4 /dev/sda1 rw
11 1 8:1 / /mnt/visible rw - ext4 /dev/sda1 rw
",
        );
        let fs_table = table(&[("/mnt/visible", 5, 10)]); // /mnt/hidden fails, as under ProtectHome
        let usage = drive_usage(&list_internal_drives(t.sys()), &mounts, t.sys(), &|mp| {
            fs_table.get(mp).copied()
        });
        assert_eq!((usage[0].used_bytes, usage[0].total_bytes), (5, 10));
    }

    #[test]
    fn luks_root_usage_lands_on_the_underlying_drive() {
        let t = this_machine("luksusage");
        t.dm("dm-0", "cryptroot", "nvme0n1p2");
        let mounts = parse_mountinfo("40 1 254:0 / / rw - ext4 /dev/mapper/cryptroot rw\n");
        let fs_table = table(&[("/", 100, 400)]);
        let usage = drive_usage(&list_internal_drives(t.sys()), &mounts, t.sys(), &|mp| {
            fs_table.get(mp).copied()
        });
        assert_eq!((usage[0].used_bytes, usage[0].total_bytes), (100, 400));
        assert_eq!(usage[1].total_bytes, 0);
    }

    #[test]
    fn a_drive_with_nothing_mounted_reports_zero_and_external_disks_are_ignored() {
        let t = this_machine("unmounted");
        t.disk(
            "sdb",
            "pci0000:00/0000:00:14.0/usb1/1-1/host5/target5:0:0/5:0:0:0",
            1_000_000,
            false,
            Some("Stick"),
        );
        t.partition("sdb", "sdb1", 1);
        let mounts = parse_mountinfo("60 1 8:17 / /run/media/stick rw - vfat /dev/sdb1 rw\n");
        let usage = drive_usage(&list_internal_drives(t.sys()), &mounts, t.sys(), &|_| {
            Some(FsUsage { used: 1, total: 2 })
        });
        assert_eq!(
            usage.len(),
            2,
            "one entry per internal drive, none for the USB stick"
        );
        assert!(usage
            .iter()
            .all(|u| u.total_bytes == 0 && u.mounts.is_empty()));
    }

    #[test]
    fn missing_filesystem_statistics_do_not_look_like_empty_block_capacity() {
        let t = Tree::new("unreadable-regression");
        t.disk("sda", "pci/sda", 1_000_000, false, Some("SATA"));
        let mounts = parse_mountinfo("10 1 8:0 / /mnt/private rw - ext4 /dev/sda rw\n");
        let usage = drive_usage(&list_internal_drives(t.sys()), &mounts, t.sys(), &|_| None);
        assert_eq!((usage[0].used_bytes, usage[0].total_bytes), (0, 0));
        assert_eq!(usage[0].usage_complete, Some(false));
    }
    #[test]
    fn mixed_readable_and_unreadable_filesystems_are_explicitly_partial() {
        let t = this_machine("partial-regression");
        let mounts=parse_mountinfo("10 1 259:2 / / rw - ext4 /dev/nvme0n1p2 rw\n11 1 259:1 / /boot rw - vfat /dev/nvme0n1p1 rw\n");
        let usage = drive_usage(&list_internal_drives(t.sys()), &mounts, t.sys(), &|p| {
            if p == "/" {
                Some(FsUsage {
                    used: 100,
                    total: 400,
                })
            } else {
                None
            }
        });
        assert_eq!((usage[0].used_bytes, usage[0].total_bytes), (100, 400));
        assert_eq!(usage[0].usage_complete, Some(false));
    }

    // ── legacy fields ──

    #[test]
    fn legacy_ssd_spec_keeps_the_exact_old_text_for_the_first_drive() {
        let t = this_machine("legacy");
        let drives = list_internal_drives(t.sys());
        assert_eq!(
            legacy_ssd_spec(&drives),
            "SAMSUNG MZVL81T0HFLB-00BH1  ·  1024 GB NVMe"
        );
        assert_eq!(legacy_ssd_spec(&[]), "");
        let hdd = DriveInfo {
            name: "sdb".into(),
            model: "WDC WD20SPZX".into(),
            kind: DriveKind::Hdd,
            size_bytes: 2_000_398_934_016,
            ..Default::default()
        };
        assert_eq!(legacy_ssd_spec(&[hdd]), "WDC WD20SPZX  ·  2000 GB HDD");
    }

    #[test]
    fn legacy_disk_fields_describe_the_first_drive_in_decimal_gb() {
        let usage = vec![
            DriveUsage {
                name: "a".into(),
                used_bytes: 48_000_000_000,
                total_bytes: 1_024_000_000_000,
                mounts: vec![],
                ..Default::default()
            },
            DriveUsage {
                name: "b".into(),
                used_bytes: 9,
                total_bytes: 10,
                mounts: vec![],
                ..Default::default()
            },
        ];
        let (used, total, frac) = legacy_disk_fields(&usage);
        assert!((used - 48.0).abs() < 1e-9 && (total - 1024.0).abs() < 1e-9);
        assert!((frac - 48.0 / 1024.0).abs() < 1e-9);
        assert_eq!(legacy_disk_fields(&[]), (0.0, 0.0, 0.0));
        let unmounted = [DriveUsage::default()];
        assert_eq!(
            legacy_disk_fields(&unmounted),
            (0.0, 0.0, 0.0),
            "no NaN from a zero total"
        );
    }

    // ── wire compatibility (old daemon <-> new GUI, and the reverse) ──

    const OLD_SPECS: &str = r#"{"product_name":"OMEN Gaming Laptop 16-ap0xxx","cpu_spec":"AMD Ryzen 9 8940HX","gpu_spec":"RTX 5060","ram_spec":"30 GB RAM","ssd_spec":"SAMSUNG MZVL81T0HFLB-00BH1  ·  1024 GB NVMe","os_spec":"CachyOS","bios_version":"F.13","ec_version":"99.24","vbios_version":"98.06","nvidia_driver":"615.71.09","kernel_version":"7.2.9"}"#;
    const OLD_STATS: &str = r#"{"cpu_temp":55,"cpu_load":0.1,"cpu_pwr":12.0,"fan_rpm":2400,"fan1_rpm":2400,"fan2_rpm":2400,"gpu_temp":44,"gpu_load":0.0,"gpu_pwr":10.0,"ram_used_gb":9.0,"ram_total_gb":30.0,"ram_frac":0.3,"disk_used_gb":248.0,"disk_total_gb":2787.0,"disk_frac":0.09,"total_pwr":40.0,"cpu_throttle_count":0}"#;

    #[test]
    fn json_from_an_old_daemon_still_parses_with_no_drives() {
        let specs: HardwareSpecs = serde_json::from_str(OLD_SPECS).expect("old specs must parse");
        assert_eq!(specs.product_name, "OMEN Gaming Laptop 16-ap0xxx");
        assert!(
            specs.drives.is_empty(),
            "a missing list must default to empty, not fail the parse"
        );
        assert!(specs.ssd_spec.contains("SAMSUNG"));
        let stats: SystemStats = serde_json::from_str(OLD_STATS).expect("old stats must parse");
        assert_eq!(stats.cpu_temp, 55);
        assert!(stats.drives.is_empty());
        assert!((stats.disk_total_gb - 2787.0).abs() < f64::EPSILON);
    }

    #[test]
    fn new_json_round_trips_and_still_carries_the_legacy_fields() {
        let t = this_machine("json");
        let mut specs = HardwareSpecs::default();
        specs.drives = list_internal_drives(t.sys());
        specs.ssd_spec = legacy_ssd_spec(&specs.drives);
        let json = serde_json::to_string(&specs).unwrap();
        assert!(
            json.contains(r#""ssd_spec":"SAMSUNG MZVL81T0HFLB-00BH1  ·  1024 GB NVMe""#),
            "old GUIs still read this: {json}"
        );
        assert!(json.contains(r#""kind":"nvme""#));
        assert_eq!(
            serde_json::from_str::<HardwareSpecs>(&json).unwrap().drives,
            specs.drives
        );

        let stats = SystemStats {
            drives: vec![DriveUsage {
                name: "nvme0n1".into(),
                used_bytes: 48,
                total_bytes: 1024,
                mounts: vec!["/".into()],
                ..Default::default()
            }],
            disk_total_gb: 1.0,
            ..Default::default()
        };
        let json = serde_json::to_string(&stats).unwrap();
        assert!(
            json.contains("\"disk_total_gb\""),
            "old GUIs still read the scalar fields"
        );
        assert_eq!(
            serde_json::from_str::<SystemStats>(&json).unwrap().drives,
            stats.drives
        );
    }

    #[test]
    fn an_old_client_ignores_the_new_fields_and_a_new_client_survives_unknown_kinds() {
        #[derive(Deserialize)]
        struct OldSpecs {
            ssd_spec: String,
            product_name: String,
        }
        let mut specs = HardwareSpecs {
            ssd_spec: "x".into(),
            product_name: "p".into(),
            ..Default::default()
        };
        specs.drives.push(DriveInfo::default());
        let old: OldSpecs = serde_json::from_str(&serde_json::to_string(&specs).unwrap())
            .expect("unknown `drives` must be ignored");
        assert_eq!(
            (old.ssd_spec.as_str(), old.product_name.as_str()),
            ("x", "p")
        );

        let future: DriveInfo = serde_json::from_str(r#"{"name":"x","kind":"optane","extra":1}"#)
            .expect("unknown kind and fields must not fail");
        assert_eq!(future.kind, DriveKind::Other);
    }

    // ── deterministic NVMe ordering & external drives ──

    #[test]
    fn swapped_nvme_kernel_names_still_put_os_drive_first() {
        let t = Tree::new("swapped-nvme");
        // Secondary drive enumerated as nvme0n1 on PCI 06:00.0
        t.disk(
            "nvme0n1",
            "pci0000:00/0000:00:02.1/0000:06:00.0/nvme/nvme0",
            3_907_029_168,
            false,
            Some("Sabrent Rocket Q4"),
        );
        // OS drive enumerated as nvme1n1 on PCI 02:00.0
        t.disk(
            "nvme1n1",
            "pci0000:00/0000:00:01.2/0000:02:00.0/nvme/nvme1",
            2_000_409_264,
            false,
            Some("SAMSUNG MZVL81T0HFLB-00BH1"),
        );
        t.partition("nvme0n1", "nvme0n1p1", 1);
        t.partition("nvme1n1", "nvme1n1p1", 1);
        t.partition("nvme1n1", "nvme1n1p2", 2);

        let mounts = parse_mountinfo(
            "\
42 1 0:36 /@ / rw - btrfs /dev/nvme1n1p2 rw,subvol=/@
173 42 0:49 / /mnt/data rw - btrfs /dev/nvme0n1p1 rw
181 42 259:3 / /boot rw - vfat /dev/nvme1n1p1 rw
",
        );

        let drives = list_drives(t.sys(), None, &mounts);
        assert_eq!(drives.len(), 2);
        assert_eq!(drives[0].name, "nvme1n1");
        assert_eq!(drives[0].model, "SAMSUNG MZVL81T0HFLB-00BH1");
        assert!(drives[0].is_os);
        assert!(!drives[0].external);

        assert_eq!(drives[1].name, "nvme0n1");
        assert_eq!(drives[1].model, "Sabrent Rocket Q4");
        assert!(!drives[1].is_os);
        assert!(!drives[1].external);

        assert_eq!(
            legacy_ssd_spec(&drives),
            "SAMSUNG MZVL81T0HFLB-00BH1  ·  1024 GB NVMe"
        );
        let usage = drive_usage(&drives, &mounts, t.sys(), &|mp| match mp {
            "/" => Some(FsUsage {
                used: 100,
                total: 1000,
            }),
            "/boot" => Some(FsUsage {
                used: 10,
                total: 100,
            }),
            "/mnt/data" => Some(FsUsage {
                used: 500,
                total: 2000,
            }),
            _ => None,
        });
        assert_eq!(usage[0].name, "nvme1n1");
        assert_eq!(usage[0].used_bytes, 110);
        let (used_gb, total_gb, _) = legacy_disk_fields(&usage);
        assert!((used_gb - 110.0 / 1e9).abs() < 1e-9);
        assert!((total_gb - 1100.0 / 1e9).abs() < 1e-9);
    }

    #[test]
    fn os_drive_in_higher_pci_slot_still_sorts_first() {
        let t = Tree::new("os-high-slot");
        t.disk(
            "nvme0n1",
            "pci0000:00/0000:00:02.1/0000:06:00.0/nvme/nvme0",
            2_000_409_264,
            false,
            Some("OS Drive"),
        );
        t.disk(
            "nvme1n1",
            "pci0000:00/0000:00:01.2/0000:02:00.0/nvme/nvme1",
            2_000_409_264,
            false,
            Some("Secondary Drive"),
        );
        t.partition("nvme0n1", "nvme0n1p1", 1);
        let mounts = parse_mountinfo("40 1 259:1 / / rw - ext4 /dev/nvme0n1p1 rw\n");
        let drives = list_drives(t.sys(), None, &mounts);
        assert_eq!(drives[0].name, "nvme0n1");
        assert!(drives[0].is_os);
        assert_eq!(drives[1].name, "nvme1n1");
        assert!(!drives[1].is_os);
    }

    #[test]
    fn pci_slot_order_keeps_nvme_stable_without_mounts() {
        let t = Tree::new("pci-slot-no-mounts");
        t.disk(
            "nvme0n1",
            "pci0000:00/0000:00:02.1/0000:06:00.0/nvme/nvme0",
            1_000_000,
            false,
            Some("Slot 06"),
        );
        t.disk(
            "nvme1n1",
            "pci0000:00/0000:00:01.2/0000:02:00.0/nvme/nvme1",
            1_000_000,
            false,
            Some("Slot 02"),
        );
        let drives = list_drives(t.sys(), None, &[]);
        assert_eq!(drives[0].name, "nvme1n1");
        assert_eq!(drives[1].name, "nvme0n1");
    }

    #[test]
    fn luks_root_marks_underlying_nvme_as_os_and_sorts_first() {
        let t = Tree::new("luks-os-order");
        t.disk(
            "nvme0n1",
            "pci0000:00/0000:00:02.1/0000:06:00.0/nvme/nvme0",
            2_000_000,
            false,
            Some("Data"),
        );
        t.disk(
            "nvme1n1",
            "pci0000:00/0000:00:01.2/0000:02:00.0/nvme/nvme1",
            1_000_000,
            false,
            Some("Encrypted OS"),
        );
        t.partition("nvme1n1", "nvme1n1p2", 2);
        t.dm("dm-0", "cryptroot", "nvme1n1p2");
        let mounts = parse_mountinfo("40 1 254:0 / / rw - ext4 /dev/mapper/cryptroot rw\n");
        let drives = list_drives(t.sys(), None, &mounts);
        assert_eq!(drives[0].name, "nvme1n1");
        assert!(drives[0].is_os);
        assert_eq!(drives[1].name, "nvme0n1");
        assert!(!drives[1].is_os);
    }

    #[test]
    fn usb_sata_bridge_uses_udev_sat_model_and_reports_usage() {
        let t = Tree::new("usb-sat");
        t.disk(
            "nvme0n1",
            NVME0_HW,
            2_000_409_264,
            false,
            Some("Internal OS"),
        );
        t.partition("nvme0n1", "nvme0n1p1", 1);

        // Sabrent JMS579 USB-to-SATA bridge: blank sysfs model, rotational=1, removable=0
        t.disk(
            "sda",
            "pci0000:00/0000:00:08.1/0000:07:00.4/usb4/4-2/4-2:1.0/host0/target0:0:0/0:0:0:0",
            7_814_037_168,
            true,
            Some("        \0"),
        );
        t.hw_attr(
            "pci0000:00/0000:00:08.1/0000:07:00.4/usb4/4-2/4-2:1.0/host0/target0:0:0/0:0:0:0",
            "vendor",
            "SABRENT ",
        );
        t.devnum_attr("sda", "8:0");
        t.partition("sda", "sda1", 1);
        t.udev_file(
            "8:0",
            "\
E:ID_ATA=1
E:ID_MODEL=WDC_WDS400T2B0A-00SM50
E:ID_MODEL_ENC=WDC\\x20\\x20WDS400T2B0A-00SM50\\x20\\x20\\x20
E:ID_USB_VENDOR=SABRENT
E:ID_USB_MODEL=JMS579
",
        );

        let mounts = parse_mountinfo(
            "\
40 1 259:1 / / rw - ext4 /dev/nvme0n1p1 rw
177 40 8:1 / /mnt/external-vm rw - ext4 /dev/sda1 rw
",
        );
        let drives = list_drives(t.sys(), Some(&t.udev_dir()), &mounts);
        assert_eq!(drives.len(), 2);
        assert_eq!(drives[0].name, "nvme0n1");
        assert!(!drives[0].external);

        assert_eq!(drives[1].name, "sda");
        assert!(drives[1].external);
        assert!(!drives[1].is_os);
        assert_eq!(drives[1].kind, DriveKind::Usb);
        assert_eq!(drives[1].model, "WDC WDS400T2B0A-00SM50");

        let usage = drive_usage(&drives, &mounts, t.sys(), &|mp| match mp {
            "/" => Some(FsUsage {
                used: 100,
                total: 1000,
            }),
            "/mnt/external-vm" => Some(FsUsage {
                used: 300,
                total: 4000,
            }),
            _ => None,
        });
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[1].mounts, vec!["/mnt/external-vm"]);
        assert_eq!(usage[1].used_bytes, 300);
        assert_eq!(usage[1].info.as_ref(), Some(&drives[1]));
    }

    #[test]
    fn external_usb_flash_sd_card_and_thunderbolt_nvme_are_detected_while_empty_reader_is_hidden()
    {
        let t = Tree::new("ext-all");
        // USB flash drive with removable=1 and manufacturer/product on USB parent
        let usb_dev = "pci0000:00/0000:00:14.0/usb1/1-2";
        t.disk(
            "sdb",
            &format!("{usb_dev}/1-2:1.0/host1/target1:0:0/1:0:0:0"),
            125_000_000,
            false,
            None,
        );
        t.disk_attr("sdb", "removable", "1");
        t.hw_attr(usb_dev, "manufacturer", "SanDisk");
        t.hw_attr(usb_dev, "product", "Ultra Fit");

        // Empty USB card reader (size = 0) must stay hidden
        t.disk(
            "sdc",
            "pci0000:00/0000:00:14.0/usb1/1-3/1-3:1.0/host2/target2:0:0/2:0:0:0",
            0,
            false,
            Some("Card Reader"),
        );
        t.disk_attr("sdc", "removable", "1");

        // SD card
        t.disk(
            "mmcblk1",
            "platform/soc/mmc_host/mmc1/mmc1:aaaa",
            62_333_952,
            false,
            None,
        );
        t.hw_attr("platform/soc/mmc_host/mmc1/mmc1:aaaa", "type", "SD");
        t.hw_attr("platform/soc/mmc_host/mmc1/mmc1:aaaa", "name", "SD64G");

        // Thunderbolt/USB4 PCIe NVMe enclosure (untrusted=1 on PCI device)
        let tb_pci = "pci0000:00/0000:00:03.1/0000:09:00.0";
        t.disk(
            "nvme2n1",
            &format!("{tb_pci}/nvme/nvme2"),
            1_000_000,
            false,
            Some("TB4 Enclosure"),
        );
        t.hw_attr(tb_pci, "untrusted", "1");

        let drives = list_drives(t.sys(), None, &[]);
        assert_eq!(drives.len(), 3, "{drives:?}");
        // External order: Ext NVMe, USB, SD
        assert_eq!((drives[0].name.as_str(), drives[0].kind, drives[0].external), ("nvme2n1", DriveKind::Nvme, true));
        assert_eq!((drives[1].name.as_str(), drives[1].kind, drives[1].external, drives[1].model.as_str()), ("sdb", DriveKind::Usb, true, "SanDisk Ultra Fit"));
        assert_eq!((drives[2].name.as_str(), drives[2].kind, drives[2].external, drives[2].model.as_str()), ("mmcblk1", DriveKind::Sd, true, "SD64G"));
    }

    /// Prints what this very machine reports. Run with:
    /// `cargo test -p omen-space-daemon host_smoke -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn host_smoke() {
        let drives = current_drives();
        let usage = current_usage(&drives);
        println!("drives: {}", serde_json::to_string_pretty(&drives).unwrap());
        println!("usage:  {}", serde_json::to_string_pretty(&usage).unwrap());
        println!(
            "legacy: {:?} {:?}",
            legacy_ssd_spec(&drives),
            legacy_disk_fields(&usage)
        );
        assert_eq!(drives.len(), usage.len());
    }
}
