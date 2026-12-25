use std::path::PathBuf;

use clap::Parser;

use crate::device::EjectMode;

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

  # Import and automatically eject the SD card when done
  dcim-ingest --eject ~/Pictures/Camera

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

    /// Eject the SD card automatically after copying without prompting
    #[arg(short = 'e', long = "eject")]
    pub eject: bool,

    /// Do not prompt to eject the SD card after copying
    #[arg(long = "no-eject", conflicts_with = "eject")]
    pub no_eject: bool,

    /// Enable verbose logging
    #[arg(short = 'v', long = "verbose")]
    pub verbose: bool,
}

impl Cli {
    /// Resolve the effective post-import eject mode from `--eject` / `--no-eject`.
    pub fn eject_mode(&self) -> EjectMode {
        if self.eject {
            EjectMode::Always
        } else if self.no_eject {
            EjectMode::Never
        } else {
            EjectMode::Prompt
        }
    }
}
