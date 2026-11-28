use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use owo_colors::{OwoColorize, Stream};
use serde::{Deserialize, Deserializer};

use crate::log::Logger;

/// Discovered photo and video source directories on an SD card.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SdCardPaths {
    pub dcim: Option<PathBuf>,
    pub video: Option<PathBuf>,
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

        if let Ok(index) = choice.parse::<usize>() {
            if (1..=partitions.len()).contains(&index) {
                let mp = mount_partition(&partitions[index - 1].name);
                println!();
                return mp;
            }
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
