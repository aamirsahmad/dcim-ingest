use std::path::PathBuf;

use clap::Parser;

/// Import and organize photos and videos from Sony A7IV (and other) SD cards by date.
#[derive(Debug, Parser)]
#[command(
    name = "dcim-ingest",
    version,
    about = "Import and organize photos and videos from Sony A7IV SD card by date",
    after_help = "\
Examples:
  # Auto-detect SD card and import to ~/Pictures/Camera
  dcim-ingest ~/Pictures/Camera

  # Specify sources manually
  dcim-ingest --source /Volumes/SD_CARD/DCIM --video-source /Volumes/SD_CARD/PRIVATE/M4ROOT/CLIP ~/Pictures/Camera

  # Dry run to see what would be copied
  dcim-ingest --dry-run ~/Pictures/Camera"
)]
pub struct Cli {
    /// Destination directory for organized photos and videos
    pub destination: PathBuf,

    /// Source directory for photos (DCIM folder). If not provided, will auto-detect SD card
    #[arg(short = 's', long = "source")]
    pub source: Option<PathBuf>,

    /// Source directory for videos (PRIVATE/M4ROOT/CLIP). If not provided, will auto-detect
    #[arg(long = "video-source")]
    pub video_source: Option<PathBuf>,

    /// Show what would be copied without actually copying
    #[arg(short = 'n', long = "dry-run")]
    pub dry_run: bool,

    /// Enable verbose logging
    #[arg(short = 'v', long = "verbose")]
    pub verbose: bool,
}
