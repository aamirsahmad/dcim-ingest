use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_colors::{OwoColorize, Stream};
use serde::{Deserialize, Deserializer};

use crate::log::Logger;

/// Discovered photo and video source directories on an SD card.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SdCardPaths {
    pub mount_root: Option<PathBuf>,
    pub dcim: Option<PathBuf>,
    pub video: Option<PathBuf>,
}

/// How to handle ejecting the SD card after a successful import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EjectMode {
    /// Prompt the user interactively after copying (default).
    Prompt,
    /// Eject automatically without prompting (`--eject`).
    Always,
    /// Do not eject or prompt (`--no-eject`).
    Never,
}

/// Action to take for SD card ejection after an import finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostImportEjectAction {
    /// Do nothing and succeed.
    Skip,
    /// Dry-run with `--eject`: report what would be ejected without ejecting.
    DryRunReport,
    /// Import had copy errors: warn and skip ejecting.
    SkipDueToErrors { fail_exit: bool },
    /// Prompt the user interactively and eject if confirmed.
    PromptAndEject,
    /// Eject immediately without prompting.
    AutoEject,
}

/// Decide what post-import eject action to take given CLI flags, TTY state, and import error count.
pub fn decide_post_import_eject(
    mode: EjectMode,
    dry_run: bool,
    import_errors: u64,
    is_interactive: bool,
) -> PostImportEjectAction {
    if mode == EjectMode::Never {
        return PostImportEjectAction::Skip;
    }
    if dry_run {
        return if mode == EjectMode::Always {
            PostImportEjectAction::DryRunReport
        } else {
            PostImportEjectAction::Skip
        };
    }
    if import_errors > 0 {
        return match mode {
            EjectMode::Always => PostImportEjectAction::SkipDueToErrors { fail_exit: true },
            EjectMode::Prompt if is_interactive => {
                PostImportEjectAction::SkipDueToErrors { fail_exit: false }
            }
            EjectMode::Prompt | EjectMode::Never => PostImportEjectAction::Skip,
        };
    }
    match mode {
        EjectMode::Always => PostImportEjectAction::AutoEject,
        EjectMode::Prompt if is_interactive => PostImportEjectAction::PromptAndEject,
        EjectMode::Prompt | EjectMode::Never => PostImportEjectAction::Skip,
    }
}

/// A removable storage device that can be safely ejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EjectTarget {
    /// Whole-disk device path to eject or power off (e.g. `/dev/sdc` on Linux, `/dev/disk4` on macOS).
    pub device: String,
    /// Mount point where the SD card was accessed (e.g. `/run/media/user/SD` or `/Volumes/SD`).
    pub mount_point: PathBuf,
    /// Mounted partition device paths on the same whole disk to unmount before powering off (Linux).
    pub mounted_partitions: Vec<String>,
    /// Optional volume label for display.
    pub label: Option<String>,
}

/// An unmounted removable block device partition returned by `lsblk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovablePartition {
    pub name: String,
    pub size: String,
    pub fstype: String,
    pub label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LsblkOutput {
    #[serde(default)]
    blockdevices: Vec<LsblkNode>,
}

#[derive(Debug, Deserialize)]
struct LsblkNode {
    name: String,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    fstype: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    mountpoint: Option<String>,
    #[serde(default, deserialize_with = "deserialize_lsblk_bool")]
    hotplug: bool,
    #[serde(default)]
    children: Option<Vec<LsblkNode>>,
}

/// Deserialize `lsblk` boolean fields which may be JSON booleans, integers (`0`/`1`),
/// strings (`"0"`/`"1"`/`"true"`/`"false"`), or `null` depending on `util-linux` version.
fn deserialize_lsblk_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    Ok(match val {
        serde_json::Value::Bool(b) => b,
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        serde_json::Value::String(s) => {
            matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true")
        }
        _ => false,
    })
}

/// Parse `lsblk -J` JSON output and return unmounted hotplug leaf partitions with a filesystem.
pub fn parse_unmounted_removable_partitions(json_str: &str) -> Vec<RemovablePartition> {
    let Ok(parsed) = serde_json::from_str::<LsblkOutput>(json_str) else {
        return Vec::new();
    };

    let mut result = Vec::new();
    walk_lsblk_nodes(&parsed.blockdevices, false, &mut result);
    result
}

fn walk_lsblk_nodes(
    nodes: &[LsblkNode],
    parent_removable: bool,
    out: &mut Vec<RemovablePartition>,
) {
    for node in nodes {
        // Use HOTPLUG rather than RM: some permanently attached USB devices
        // (e.g. tiny firmware disks inside peripherals) report RM=1 but HOTPLUG=0.
        let removable = node.hotplug || parent_removable;
        let children = node.children.as_deref().unwrap_or(&[]);

        let has_fstype = node
            .fstype
            .as_deref()
            .is_some_and(|fs| !fs.trim().is_empty());
        let is_mounted = node
            .mountpoint
            .as_deref()
            .is_some_and(|mp| !mp.trim().is_empty());

        if children.is_empty() && removable && has_fstype && !is_mounted {
            out.push(RemovablePartition {
                name: node.name.clone(),
                size: node.size.clone().unwrap_or_else(|| "?".to_string()),
                fstype: node.fstype.clone().unwrap_or_default(),
                label: node.label.clone().filter(|l| !l.trim().is_empty()),
            });
        }

        walk_lsblk_nodes(children, removable, out);
    }
}

/// List hotplug partitions (SD cards, USB sticks) that have a filesystem but are not mounted.
/// Linux only (uses `lsblk`).
pub fn list_unmounted_removable_partitions() -> Vec<RemovablePartition> {
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }

    #[cfg(target_os = "linux")]
    {
        let output = match Command::new("lsblk")
            .args([
                "-J",
                "-p",
                "-o",
                "NAME,SIZE,FSTYPE,LABEL,MOUNTPOINT,RM,HOTPLUG",
            ])
            .output()
        {
            Ok(out) if out.status.success() => out,
            _ => return Vec::new(),
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_unmounted_removable_partitions(&stdout)
    }
}

/// Extract the mount point from `udisksctl mount` output, e.g.:
/// `"Mounted /dev/sdc1 at /run/media/user/LABEL."` -> `Some("/run/media/user/LABEL")`.
pub fn parse_udisksctl_mount_point(stdout: &str) -> Option<PathBuf> {
    let trimmed = stdout.trim();
    let (_, rest) = trimmed.split_once(" at ")?;
    let mount_path = rest.trim().trim_end_matches('.');
    if mount_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(mount_path))
    }
}

/// Mount a block device via `udisksctl` (no root needed). Returns the mount point on success.
pub fn mount_partition(device: &str) -> Option<PathBuf> {
    let output = match Command::new("udisksctl")
        .args(["mount", "-b", device])
        .output()
    {
        Ok(out) => out,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            eprintln!(
                "{} udisksctl not found — mount manually: {}",
                "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                format!("sudo mount {device} /mnt").if_supports_color(Stream::Stderr, |t| t.cyan()),
            );
            return None;
        }
        Err(err) => {
            eprintln!(
                "{} Failed to run udisksctl for {device}: {err}",
                "✗".if_supports_color(Stream::Stderr, |t| t.red()),
            );
            return None;
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprintln!(
            "{} Failed to mount {device}: {}",
            "✗".if_supports_color(Stream::Stderr, |t| t.red()),
            stderr.trim(),
        );
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    let mount_point = parse_udisksctl_mount_point(trimmed);

    if let Some(ref mp) = mount_point {
        println!(
            "{} Mounted {} {}",
            "✓".if_supports_color(Stream::Stdout, |t| t.green()),
            device,
            format!("→ {}", mp.display()).if_supports_color(Stream::Stdout, |t| t.dimmed()),
        );
    } else {
        println!(
            "{} {}",
            "✓".if_supports_color(Stream::Stdout, |t| t.green()),
            trimmed,
        );
    }

    mount_point
}

/// Show unmounted removable partitions and let the user pick one to mount.
/// Returns `Some(mount_point)` if a partition was mounted.
pub fn prompt_and_mount_sd_card() -> Option<PathBuf> {
    let partitions = list_unmounted_removable_partitions();
    if partitions.is_empty() {
        return None;
    }

    let max_name = partitions.iter().map(|p| p.name.len()).max().unwrap_or(0);
    let max_size = partitions.iter().map(|p| p.size.len()).max().unwrap_or(0);
    let max_fs = partitions.iter().map(|p| p.fstype.len()).max().unwrap_or(0);

    println!(
        "{}",
        "No mounted SD card found. Unmounted removable drives:"
            .if_supports_color(Stream::Stdout, |t| t.bold()),
    );

    for (idx, part) in partitions.iter().enumerate() {
        let num = format!("[{}]", idx + 1);
        let label = match part.label.as_deref() {
            Some(l) => l.to_string(),
            None => format!(
                "{}",
                "(no label)".if_supports_color(Stream::Stdout, |t| t.dimmed())
            ),
        };
        println!(
            "  {}  {:<name_w$}  {:>size_w$}  {:<fs_w$}  {}",
            num.if_supports_color(Stream::Stdout, |t| t.cyan()),
            part.name,
            part.size.if_supports_color(Stream::Stdout, |t| t.dimmed()),
            part.fstype
                .if_supports_color(Stream::Stdout, |t| t.dimmed()),
            label,
            name_w = max_name,
            size_w = max_size,
            fs_w = max_fs,
        );
    }
    println!();

    if !io::stdin().is_terminal() {
        eprintln!(
            "{}",
            "Non-interactive session; skipping mount prompt."
                .if_supports_color(Stream::Stderr, |t| t.dimmed()),
        );
        return None;
    }

    let stdin = io::stdin();
    let mut input = String::new();
    let range = if partitions.len() == 1 {
        "1".to_string()
    } else {
        format!("1-{}", partitions.len())
    };

    loop {
        print!(
            "Mount drive {} ",
            format!("[{range}, q to quit]:").if_supports_color(Stream::Stdout, |t| t.dimmed()),
        );
        let _ = io::stdout().flush();

        input.clear();
        match stdin.read_line(&mut input) {
            Ok(0) | Err(_) => {
                println!();
                return None;
            }
            Ok(_) => {}
        }

        let choice = input.trim().to_ascii_lowercase();
        if choice.is_empty() || choice == "q" {
            return None;
        }

        if let Ok(index) = choice.parse::<usize>()
            && (1..=partitions.len()).contains(&index)
        {
            let mp = mount_partition(&partitions[index - 1].name);
            println!();
            return mp;
        }

        eprintln!(
            "{} Enter a number between 1 and {}, or q to quit.",
            "!".if_supports_color(Stream::Stderr, |t| t.yellow()),
            partitions.len(),
        );
    }
}

/// Search a list of candidate mounted root directories for `DCIM` and `PRIVATE/M4ROOT/CLIP`.
pub fn find_sd_card_in_dirs<P: AsRef<Path>>(roots: &[P], logger: &Logger) -> SdCardPaths {
    let mut found = SdCardPaths::default();

    for root in roots {
        let path = root.as_ref();
        if !path.is_dir() {
            continue;
        }

        let potential_dcim = path.join("DCIM");
        if found.dcim.is_none() && potential_dcim.is_dir() {
            logger.verbose(&format!("Found DCIM: {}", potential_dcim.display()));
            found.mount_root = Some(path.to_path_buf());
            found.dcim = Some(potential_dcim);
        }

        let potential_video = path.join("PRIVATE").join("M4ROOT").join("CLIP");
        if found.video.is_none() && potential_video.is_dir() {
            logger.verbose(&format!("Found video clips: {}", potential_video.display()));
            found.video = Some(potential_video);
        }

        if found.dcim.is_some() && found.video.is_some() {
            break;
        }
    }

    found
}

/// Automatically find `DCIM` and Sony video (`PRIVATE/M4ROOT/CLIP`) folders on mounted SD cards.
/// Works on macOS and Linux. Optionally accepts extra mount roots to inspect first.
pub fn find_sd_card_paths(extra_roots: &[PathBuf], logger: &Logger) -> SdCardPaths {
    logger.verbose("Searching mounted volumes for SD card...");

    let mut search_paths: Vec<PathBuf> = extra_roots.to_vec();

    #[cfg(target_os = "macos")]
    {
        collect_subdirs(Path::new("/Volumes"), &mut search_paths);
    }

    #[cfg(target_os = "linux")]
    {
        let mut parent_dirs = vec![PathBuf::from("/media"), PathBuf::from("/mnt")];
        if let Ok(username) = std::env::var("USER") {
            parent_dirs.insert(0, PathBuf::from(format!("/media/{username}")));
            parent_dirs.push(PathBuf::from(format!("/run/media/{username}")));
        }

        for dir in parent_dirs {
            collect_subdirs(&dir, &mut search_paths);
        }
    }

    find_sd_card_in_dirs(&search_paths, logger)
}

fn collect_subdirs(parent: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            out.push(entry.path());
        }
    }
}

struct LsblkMountMatch<'a> {
    top_disk: &'a LsblkNode,
    mount_point: PathBuf,
    label: Option<String>,
    removable: bool,
    depth: usize,
}

/// Resolve an [`EjectTarget`] from `lsblk -J` JSON output for a given path.
///
/// Finds the longest matching mount point containing `path`. Returns `None` if no mount point
/// matches or if the matched mount point does not belong to a hotplug/removable device.
pub fn parse_eject_target_from_lsblk(json_str: &str, path: &Path) -> Option<EjectTarget> {
    let parsed = serde_json::from_str::<LsblkOutput>(json_str).ok()?;
    let mut best: Option<LsblkMountMatch<'_>> = None;

    for top_disk in &parsed.blockdevices {
        find_best_lsblk_mount(top_disk, top_disk, false, path, &mut best);
    }

    let matched = best?;
    if !matched.removable {
        return None;
    }

    let mut mounted_partitions = Vec::new();
    collect_mounted_devices(matched.top_disk, &mut mounted_partitions);

    Some(EjectTarget {
        device: matched.top_disk.name.clone(),
        mount_point: matched.mount_point,
        mounted_partitions,
        label: matched.label,
    })
}

fn find_best_lsblk_mount<'a>(
    top_disk: &'a LsblkNode,
    node: &'a LsblkNode,
    parent_removable: bool,
    target_path: &Path,
    best: &mut Option<LsblkMountMatch<'a>>,
) {
    let removable = node.hotplug || parent_removable;

    if let Some(mp_str) = node.mountpoint.as_deref().map(str::trim)
        && mp_str.starts_with('/')
    {
        let mp_path = Path::new(mp_str);
        if target_path.starts_with(mp_path) {
            let depth = mp_path.components().count();
            let is_better = best.as_ref().is_none_or(|cur| depth > cur.depth);
            if is_better {
                *best = Some(LsblkMountMatch {
                    top_disk,
                    mount_point: mp_path.to_path_buf(),
                    label: node.label.clone().filter(|l| !l.trim().is_empty()),
                    removable,
                    depth,
                });
            }
        }
    }

    if let Some(children) = node.children.as_deref() {
        for child in children {
            find_best_lsblk_mount(top_disk, child, removable, target_path, best);
        }
    }
}

/// Collect all mounted block device paths under `node` in post-order (deepest children first)
/// so nested mounts are unmounted before their parents.
fn collect_mounted_devices(node: &LsblkNode, out: &mut Vec<String>) {
    if let Some(children) = node.children.as_deref() {
        for child in children {
            collect_mounted_devices(child, out);
        }
    }

    if node
        .mountpoint
        .as_deref()
        .map(str::trim)
        .is_some_and(|mp| mp.starts_with('/'))
    {
        out.push(node.name.clone());
    }
}

/// Extract the `/dev/...` device node from `df -P <path>` stdout.
pub fn parse_df_device(stdout: &str) -> Option<String> {
    let data_line = stdout.lines().filter(|l| !l.trim().is_empty()).nth(1)?;
    let device = data_line.split_whitespace().next()?;
    if device.starts_with("/dev/") {
        Some(device.to_string())
    } else {
        None
    }
}

/// If `path` is under `/Volumes/<name>`, return `/Volumes/<name>`.
pub fn macos_volume_root(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    let root = components.next()?;
    let volumes = components.next()?;
    let vol_name = components.next()?;

    if root.as_os_str() == "/" && volumes.as_os_str() == "Volumes" {
        Some(Path::new("/Volumes").join(vol_name.as_os_str()))
    } else {
        None
    }
}

/// Parse `diskutil info` output on macOS and return an [`EjectTarget`] if the volume is
/// mounted and belongs to a removable, ejectable, or external device.
pub fn parse_diskutil_info(stdout: &str) -> Option<EjectTarget> {
    let mut device_node: Option<String> = None;
    let mut part_of_whole: Option<String> = None;
    let mut volume_name: Option<String> = None;
    let mut mount_point: Option<String> = None;
    let mut mounted: Option<String> = None;
    let mut removable_media: Option<String> = None;
    let mut ejectable: Option<String> = None;
    let mut device_location: Option<String> = None;
    let mut internal: Option<String> = None;

    for line in stdout.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if val.is_empty() {
            continue;
        }

        match key {
            "Device Node" => device_node = Some(val.to_string()),
            "Part of Whole" => part_of_whole = Some(val.to_string()),
            "Volume Name" => volume_name = Some(val.to_string()),
            "Mount Point" => mount_point = Some(val.to_string()),
            "Mounted" => mounted = Some(val.to_string()),
            "Removable Media" => removable_media = Some(val.to_string()),
            "Ejectable" => ejectable = Some(val.to_string()),
            "Device Location" => device_location = Some(val.to_string()),
            "Internal" => internal = Some(val.to_string()),
            _ => {}
        }
    }

    if mounted
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("no"))
    {
        return None;
    }

    let mp_str = mount_point?;
    if mp_str == "/" || mp_str.starts_with("/System/") || mp_str == "/System" {
        return None;
    }

    let is_removable = removable_media
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("removable") || v.eq_ignore_ascii_case("yes"));
    let is_ejectable = ejectable
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("true"));
    let is_external = device_location
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("external"))
        || internal
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("false"));

    if !(is_removable || is_ejectable || is_external) {
        return None;
    }

    let device = match part_of_whole {
        Some(whole) if whole.starts_with("/dev/") => whole,
        Some(whole) => format!("/dev/{whole}"),
        None => device_node.clone().unwrap_or_else(|| mp_str.clone()),
    };

    let mounted_partitions = device_node.into_iter().collect();
    let label = volume_name.filter(|v| !v.to_ascii_lowercase().starts_with("not applicable"));

    Some(EjectTarget {
        device,
        mount_point: PathBuf::from(mp_str),
        mounted_partitions,
        label,
    })
}

/// Returns `true` if `udisksctl power-off` stderr indicates the drive hardware simply does not
/// support software power-off (common on built-in SD card readers after a clean unmount).
pub fn is_udisksctl_power_off_unsupported(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("notsupported")
        || lower.contains("not supported")
        || lower.contains("cannot be powered off")
        || lower.contains("power-off-able")
}

/// Resolve the ejectable removable device backing `path`, if any.
/// Returns `None` for local/internal filesystems or unsupported platforms.
pub fn resolve_eject_target(path: &Path, logger: &Logger) -> Option<EjectTarget> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    logger.verbose(&format!(
        "Resolving eject target for {}",
        canonical.display()
    ));

    #[cfg(target_os = "linux")]
    {
        let output = match Command::new("lsblk")
            .args([
                "-J",
                "-p",
                "-o",
                "NAME,SIZE,FSTYPE,LABEL,MOUNTPOINT,RM,HOTPLUG",
            ])
            .output()
        {
            Ok(out) if out.status.success() => out,
            Ok(out) => {
                logger.verbose(&format!(
                    "lsblk exited with {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
                return None;
            }
            Err(err) => {
                logger.verbose(&format!("Failed to run lsblk: {err}"));
                return None;
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_eject_target_from_lsblk(&stdout, &canonical)
    }

    #[cfg(target_os = "macos")]
    {
        let spec = Command::new("df")
            .arg("-P")
            .arg(&canonical)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| parse_df_device(&String::from_utf8_lossy(&out.stdout)))
            .or_else(|| macos_volume_root(&canonical).map(|p| p.to_string_lossy().into_owned()))?;

        let output = match Command::new("diskutil").args(["info", &spec]).output() {
            Ok(out) if out.status.success() => out,
            Ok(out) => {
                logger.verbose(&format!(
                    "diskutil info exited with {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
                return None;
            }
            Err(err) => {
                logger.verbose(&format!("Failed to run diskutil info: {err}"));
                return None;
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_diskutil_info(&stdout)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = canonical;
        None
    }
}

/// Prompt the user with a yes/no question (defaulting to No on empty input) using the provided I/O.
pub fn prompt_yes_no_with_io<R: BufRead, W: Write>(
    prompt: &str,
    reader: &mut R,
    writer: &mut W,
) -> bool {
    let mut input = String::new();

    loop {
        let _ = write!(writer, "{prompt}");
        let _ = writer.flush();

        input.clear();
        match reader.read_line(&mut input) {
            Ok(0) | Err(_) => {
                let _ = writeln!(writer);
                return false;
            }
            Ok(_) => {}
        }

        match input.trim().to_ascii_lowercase().as_str() {
            "" | "n" | "no" => return false,
            "y" | "yes" => return true,
            _ => {
                let _ = writeln!(
                    writer,
                    "{} Please enter y or n.",
                    "!".if_supports_color(Stream::Stdout, |t| t.yellow()),
                );
            }
        }
    }
}

/// Interactively ask the user whether to eject `target`. Returns `false` if stdin is not a TTY.
pub fn prompt_confirm_eject(target: &EjectTarget) -> bool {
    if !io::stdin().is_terminal() {
        return false;
    }

    println!();
    let prompt = format!(
        "Eject {} {} {} ",
        target.mount_point.display(),
        format!("({})", target.device).if_supports_color(Stream::Stdout, |t| t.dimmed()),
        "[y/N]:".if_supports_color(Stream::Stdout, |t| t.dimmed()),
    );

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut stdout = io::stdout();
    prompt_yes_no_with_io(&prompt, &mut reader, &mut stdout)
}

/// Safely unmount and eject `target`. Returns `true` on success.
pub fn eject_device(target: &EjectTarget, logger: &Logger) -> bool {
    #[cfg(target_os = "linux")]
    {
        let partitions: Vec<&str> = if target.mounted_partitions.is_empty() {
            vec![target.device.as_str()]
        } else {
            target
                .mounted_partitions
                .iter()
                .map(String::as_str)
                .collect()
        };

        for part in &partitions {
            logger.verbose(&format!("Running: udisksctl unmount -b {part}"));
            let output = match Command::new("udisksctl")
                .args(["unmount", "-b", part])
                .output()
            {
                Ok(out) => out,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    eprintln!(
                        "{} udisksctl not found — eject manually: {}",
                        "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                        format!("sudo umount {part}")
                            .if_supports_color(Stream::Stderr, |t| t.cyan()),
                    );
                    return false;
                }
                Err(err) => {
                    eprintln!(
                        "{} Failed to run udisksctl for {part}: {err}",
                        "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                    );
                    return false;
                }
            };

            if !output.status.success() {
                let err_msg = command_error_text(&output);
                eprintln!(
                    "{} Failed to unmount {part}: {err_msg}",
                    "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                );
                return false;
            }
        }

        logger.verbose(&format!(
            "Running: udisksctl power-off -b {}",
            target.device
        ));
        let power_off = match Command::new("udisksctl")
            .args(["power-off", "-b", &target.device])
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                eprintln!(
                    "{} Unmounted {}, but failed to power off {}: {err}",
                    "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                    target.mount_point.display(),
                    target.device,
                );
                return false;
            }
        };

        if power_off.status.success() {
            println!(
                "{} Ejected {} {}",
                "✓".if_supports_color(Stream::Stdout, |t| t.green()),
                target.mount_point.display(),
                format!("({})", target.device).if_supports_color(Stream::Stdout, |t| t.dimmed()),
            );
            return true;
        }

        let err_msg = command_error_text(&power_off);
        if is_udisksctl_power_off_unsupported(&err_msg) {
            println!(
                "{} Unmounted {} {} {}",
                "✓".if_supports_color(Stream::Stdout, |t| t.green()),
                target.mount_point.display(),
                format!("({})", target.device).if_supports_color(Stream::Stdout, |t| t.dimmed()),
                "— safe to remove".if_supports_color(Stream::Stdout, |t| t.dimmed()),
            );
            return true;
        }

        eprintln!(
            "{} Unmounted {}, but failed to power off {}: {err_msg}",
            "✗".if_supports_color(Stream::Stderr, |t| t.red()),
            target.mount_point.display(),
            target.device,
        );
        false
    }

    #[cfg(target_os = "macos")]
    {
        logger.verbose(&format!("Running: diskutil eject {}", target.device));
        let output = match Command::new("diskutil")
            .args(["eject", &target.device])
            .output()
        {
            Ok(out) => out,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                eprintln!(
                    "{} diskutil not found — eject manually from Finder",
                    "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                );
                return false;
            }
            Err(err) => {
                eprintln!(
                    "{} Failed to run diskutil for {}: {err}",
                    "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                    target.device,
                );
                return false;
            }
        };

        if output.status.success() {
            println!(
                "{} Ejected {} {}",
                "✓".if_supports_color(Stream::Stdout, |t| t.green()),
                target.mount_point.display(),
                format!("({})", target.device).if_supports_color(Stream::Stdout, |t| t.dimmed()),
            );
            true
        } else {
            let err_msg = command_error_text(&output);
            eprintln!(
                "{} Failed to eject {} ({}): {err_msg}",
                "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                target.mount_point.display(),
                target.device,
            );
            false
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (target, logger);
        eprintln!(
            "{} Ejecting devices is only supported on macOS and Linux.",
            "✗".if_supports_color(Stream::Stderr, |t| t.red()),
        );
        false
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn command_error_text(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    format!("exited with {}", output.status)
}
