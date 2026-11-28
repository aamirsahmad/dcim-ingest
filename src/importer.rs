use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use indicatif::{ProgressBar, ProgressStyle};
use owo_colors::{OwoColorize, Stream};

use crate::log::{format_bytes, format_duration, Logger};
use crate::media::{
    copy_preserving_times, file_md5, file_name_lossy, find_all_media, get_media_date, MediaFile,
    MediaType,
};

/// Configuration for a media import run.
#[derive(Debug, Clone)]
pub struct ImportConfig {
    pub source: PathBuf,
    pub video_source: Option<PathBuf>,
    pub destination: PathBuf,
    pub dry_run: bool,
    pub verbose: bool,
}

/// Summary statistics for an import run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportStats {
    pub copied: u64,
    pub skipped: u64,
    pub errors: u64,
    pub total_size: u64,
}

/// Outcome of resolving a destination path against existing files.
#[derive(Debug, PartialEq, Eq)]
enum DestinationResolution {
    /// Target file does not yet exist and should be copied to this path.
    CopyTo(PathBuf),
    /// An identical file already exists at this path.
    Duplicate(PathBuf),
}

/// Handles importing and organizing photos and videos from an SD card.
pub struct MediaImporter {
    config: ImportConfig,
    logger: Logger,
    stats: ImportStats,
}

impl MediaImporter {
    pub fn new(config: ImportConfig) -> Self {
        let logger = Logger::new(config.verbose);
        Self {
            config,
            logger,
            stats: ImportStats::default(),
        }
    }

    pub fn stats(&self) -> &ImportStats {
        &self.stats
    }

    /// Run the full media import process. Returns `true` on success.
    pub fn import_media(&mut self) -> bool {
        let started = Instant::now();

        if !self.config.source.exists() {
            self.logger.error(&format!(
                "Source directory does not exist: {}",
                self.config.source.display()
            ));
            return false;
        }

        // Transient scanning spinner (hidden in verbose mode to keep logs clean)
        let scan_spinner = if self.config.verbose {
            ProgressBar::hidden()
        } else {
            let sp = ProgressBar::new_spinner();
            let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
                .unwrap_or_else(|_| ProgressStyle::default_spinner())
                .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", ""]);
            sp.set_style(style);
            sp.set_message("Scanning media...");
            sp.enable_steady_tick(Duration::from_millis(80));
            sp
        };

        let files = find_all_media(
            &self.config.source,
            self.config.video_source.as_deref(),
            &self.logger,
        );
        scan_spinner.finish_and_clear();

        if files.is_empty() {
            self.logger.warn("No photos or videos found.");
            return false;
        }

        let photo_count = files
            .iter()
            .filter(|f| f.media_type == MediaType::Photo)
            .count();
        let video_count = files
            .iter()
            .filter(|f| f.media_type == MediaType::Video)
            .count();

        self.print_header(photo_count, video_count);

        let pb = if self.config.dry_run {
            ProgressBar::hidden()
        } else {
            let bar = ProgressBar::new(files.len() as u64);
            let style = ProgressStyle::with_template(
                "{spinner:.cyan} {bar:32.cyan/dim} {pos}/{len}  {msg:.dim}  [{elapsed_precise}<{eta_precise}]",
            )
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", " "])
            .progress_chars("━╸─");
            bar.set_style(style);
            bar.enable_steady_tick(Duration::from_millis(80));
            bar
        };

        for media in &files {
            let file_name = file_name_lossy(&media.path);
            let truncated: String = file_name.chars().take(32).collect();
            pb.set_message(truncated);

            self.organize_media(media, Some(&pb));
            pb.inc(1);
        }

        pb.finish_and_clear();
        self.print_summary(started.elapsed());
        true
    }

    fn print_header(&self, photo_count: usize, video_count: usize) {
        let counts = format_media_counts(photo_count, video_count);
        let dry_badge = if self.config.dry_run {
            format!(
                "  {}",
                "[dry-run]".if_supports_color(Stream::Stdout, |t| t.yellow())
            )
        } else {
            String::new()
        };

        if let Some(shared_root) = self.shared_sd_root() {
            println!(
                "{}  {}  {}{}",
                "Source".if_supports_color(Stream::Stdout, |t| t.dimmed()),
                shared_root.display(),
                format!("({counts})").if_supports_color(Stream::Stdout, |t| t.dimmed()),
                dry_badge,
            );
        } else {
            println!(
                "{}  {}  {}{}",
                "Photos".if_supports_color(Stream::Stdout, |t| t.dimmed()),
                self.config.source.display(),
                format!("({counts})").if_supports_color(Stream::Stdout, |t| t.dimmed()),
                dry_badge,
            );
            if let Some(ref video) = self.config.video_source {
                println!(
                    "{}  {}",
                    "Videos".if_supports_color(Stream::Stdout, |t| t.dimmed()),
                    video.display(),
                );
            }
        }

        println!(
            "{}    {}",
            "Dest".if_supports_color(Stream::Stdout, |t| t.dimmed()),
            self.config.destination.display(),
        );

        if self.config.verbose && self.shared_sd_root().is_some() {
            self.logger
                .verbose(&format!("Photos: {}", self.config.source.display()));
            if let Some(ref video) = self.config.video_source {
                self.logger.verbose(&format!("Videos: {}", video.display()));
            }
        }

        if self.config.dry_run {
            println!();
        }
    }

    /// If `source` is `<root>/DCIM` and `video_source` is either absent or `<root>/PRIVATE/M4ROOT/CLIP`,
    /// return `<root>` so the compact header displays a single clean SD card root path.
    fn shared_sd_root(&self) -> Option<&Path> {
        let is_dcim = self
            .config
            .source
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("DCIM"));
        if !is_dcim {
            return None;
        }
        let root = self.config.source.parent()?;

        if let Some(ref video) = self.config.video_source {
            let expected_video = root.join("PRIVATE").join("M4ROOT").join("CLIP");
            if video != &expected_video {
                return None;
            }
        }

        Some(root)
    }

    /// Copy a single media file to its date-organized destination.
    /// Returns `true` if copied (or would be copied in dry-run mode), `false` if skipped or errored.
    pub fn organize_media(&mut self, media: &MediaFile, pb: Option<&ProgressBar>) -> bool {
        let media_path = &media.path;
        let file_name = file_name_lossy(media_path).into_owned();

        let Some(media_date) = get_media_date(media_path, media.media_type, &self.logger) else {
            self.logger.warn_with_bar(
                pb,
                &format!("Skipping {file_name} — could not determine date"),
            );
            self.stats.skipped += 1;
            return false;
        };

        let year = media_date.format("%Y").to_string();
        let month = media_date.format("%m").to_string();
        let day = media_date.format("%d").to_string();
        let subfolder = media.media_type.subfolder();

        let dest_dir = self
            .config
            .destination
            .join(&year)
            .join(&month)
            .join(&day)
            .join(subfolder);

        let dest_file = match self.resolve_destination(media_path, &dest_dir, pb) {
            Ok(DestinationResolution::CopyTo(path)) => path,
            Ok(DestinationResolution::Duplicate(existing)) => {
                let rel = existing
                    .strip_prefix(&self.config.destination)
                    .unwrap_or(&existing);
                self.logger.verbose_with_bar(
                    pb,
                    &format!("skip  {file_name} (duplicate of {})", rel.display()),
                );
                self.stats.skipped += 1;
                return false;
            }
            Err(err) => {
                self.logger.error_with_bar(
                    pb,
                    &format!("Error checking destination for {file_name}: {err}"),
                );
                self.stats.errors += 1;
                return false;
            }
        };

        let rel_path = dest_file
            .strip_prefix(&self.config.destination)
            .unwrap_or(&dest_file);

        if self.config.dry_run {
            let plus = "+".if_supports_color(Stream::Stdout, |t| t.green());
            let arrow = "→".if_supports_color(Stream::Stdout, |t| t.dimmed());
            println!("  {plus} {file_name}  {arrow}  {}", rel_path.display());
        } else {
            if let Err(err) = fs::create_dir_all(&dest_dir) {
                self.logger
                    .error_with_bar(pb, &format!("Error creating {}: {err}", dest_dir.display()));
                self.stats.errors += 1;
                return false;
            }

            match copy_preserving_times(media_path, &dest_file) {
                Ok(bytes_copied) => {
                    self.stats.total_size += bytes_copied;
                    self.logger.verbose_with_bar(
                        pb,
                        &format!(
                            "copy  {file_name} → {} ({})",
                            rel_path.display(),
                            format_bytes(bytes_copied),
                        ),
                    );
                }
                Err(err) => {
                    self.logger
                        .error_with_bar(pb, &format!("Failed to copy {file_name}: {err}"));
                    self.stats.errors += 1;
                    return false;
                }
            }
        }

        self.stats.copied += 1;
        true
    }

    /// Resolve destination filename:
    /// - If `dest_dir/<name>` doesn't exist, copy there.
    /// - If it exists with the same size and same MD5 hash, treat as duplicate (skip).
    /// - Otherwise try `<stem>_1.<ext>`, `<stem>_2.<ext>`, ... skipping if any existing
    ///   suffixed candidate matches size and MD5 hash, until a free path is found.
    fn resolve_destination(
        &self,
        src_path: &Path,
        dest_dir: &Path,
        pb: Option<&ProgressBar>,
    ) -> std::io::Result<DestinationResolution> {
        let file_name = src_path.file_name().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "source path has no filename",
            )
        })?;
        let candidate = dest_dir.join(file_name);

        if !candidate.exists() {
            return Ok(DestinationResolution::CopyTo(candidate));
        }

        let src_size = fs::metadata(src_path)?.len();
        let mut src_hash: Option<[u8; 16]> = None;

        if Self::is_same_file(
            src_path,
            src_size,
            &mut src_hash,
            &candidate,
            pb,
            &self.logger,
        )? {
            return Ok(DestinationResolution::Duplicate(candidate));
        }

        let stem = src_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = src_path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();

        let mut counter: u64 = 1;
        loop {
            let suffixed = dest_dir.join(format!("{stem}_{counter}{ext}"));
            if !suffixed.exists() {
                return Ok(DestinationResolution::CopyTo(suffixed));
            }
            if Self::is_same_file(
                src_path,
                src_size,
                &mut src_hash,
                &suffixed,
                pb,
                &self.logger,
            )? {
                return Ok(DestinationResolution::Duplicate(suffixed));
            }
            counter += 1;
        }
    }

    fn is_same_file(
        src_path: &Path,
        src_size: u64,
        src_hash_cache: &mut Option<[u8; 16]>,
        dest_path: &Path,
        pb: Option<&ProgressBar>,
        logger: &Logger,
    ) -> std::io::Result<bool> {
        let dest_size = fs::metadata(dest_path)?.len();
        if dest_size != src_size {
            return Ok(false);
        }

        let src_digest = match *src_hash_cache {
            Some(digest) => digest,
            None => {
                let digest = file_md5(src_path)?;
                *src_hash_cache = Some(digest);
                digest
            }
        };

        let dest_digest = file_md5(dest_path)?;
        if src_digest == dest_digest {
            return Ok(true);
        }

        logger.verbose_with_bar(
            pb,
            &format!(
                "collision  {} matches size of {} with different MD5; renaming",
                file_name_lossy(src_path),
                dest_path.display()
            ),
        );
        Ok(false)
    }

    /// Print a clean, single-line summary of the import run.
    pub fn print_summary(&self, elapsed: Duration) {
        let sep = format!(
            " {} ",
            "·".if_supports_color(Stream::Stdout, |t| t.dimmed())
        );
        let mut parts: Vec<String> = Vec::new();

        if self.config.dry_run {
            parts.push(format!(
                "{}",
                format!("{} would copy", self.stats.copied)
                    .if_supports_color(Stream::Stdout, |t| t.green())
            ));
        } else if self.stats.copied > 0 {
            let size = format_bytes(self.stats.total_size);
            parts.push(format!(
                "{} {}",
                format!("{} copied", self.stats.copied)
                    .if_supports_color(Stream::Stdout, |t| t.green()),
                format!("({size})").if_supports_color(Stream::Stdout, |t| t.dimmed()),
            ));
        } else if self.stats.skipped > 0 && self.stats.errors == 0 {
            parts.push(format!(
                "{}",
                "up to date".if_supports_color(Stream::Stdout, |t| t.green())
            ));
        } else {
            parts.push("0 copied".to_string());
        }

        if self.stats.skipped > 0 {
            parts.push(format!(
                "{}",
                format!("{} skipped", self.stats.skipped)
                    .if_supports_color(Stream::Stdout, |t| t.dimmed())
            ));
        }

        if self.stats.errors > 0 {
            let label = if self.stats.errors == 1 {
                "1 error".to_string()
            } else {
                format!("{} errors", self.stats.errors)
            };
            parts.push(format!(
                "{}",
                label.if_supports_color(Stream::Stdout, |t| t.red())
            ));
        }

        let detail = parts.join(&sep);
        let dur = format_duration(elapsed);

        println!();
        if self.config.dry_run {
            println!(
                "{} {}{sep}{detail}",
                "✓".if_supports_color(Stream::Stdout, |t| t.green()),
                "Dry run".if_supports_color(Stream::Stdout, |t| t.bold()),
            );
        } else if self.stats.errors > 0 {
            println!(
                "{} {} {}{sep}{detail}",
                "!".if_supports_color(Stream::Stdout, |t| t.yellow()),
                "Finished".if_supports_color(Stream::Stdout, |t| t.bold()),
                format!("in {dur}").if_supports_color(Stream::Stdout, |t| t.dimmed()),
            );
        } else {
            println!(
                "{} {} {}{sep}{detail}",
                "✓".if_supports_color(Stream::Stdout, |t| t.green()),
                "Done".if_supports_color(Stream::Stdout, |t| t.bold()),
                format!("in {dur}").if_supports_color(Stream::Stdout, |t| t.dimmed()),
            );
        }
    }
}

fn format_media_counts(photos: usize, videos: usize) -> String {
    let p_label = if photos == 1 { "photo" } else { "photos" };
    let v_label = if videos == 1 { "video" } else { "videos" };

    match (photos, videos) {
        (p, 0) => format!("{p} {p_label}"),
        (0, v) => format!("{v} {v_label}"),
        (p, v) => format!("{p} {p_label}, {v} {v_label}"),
    }
}
