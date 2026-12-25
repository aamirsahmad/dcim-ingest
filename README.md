# dcim-ingest

A fast, zero-runtime-dependency Rust CLI that automatically imports and organizes photos and videos from Sony A7IV (and other) SD cards by date.

## Installation

Install directly from [crates.io](https://crates.io/crates/dcim-ingest) on any macOS or Linux machine with Rust/Cargo:

```bash
cargo install dcim-ingest
```

Or install from a local checkout:

```bash
cargo install --path .
```

## Quick Start

```bash
# Preview what would be copied (auto-detects mounted SD card)
dcim-ingest --dry-run ~/Pictures/Camera

# Import photos and videos
dcim-ingest ~/Pictures/Camera
```

## Features

- **Auto-detects SD cards** on macOS (`/Volumes`) and Linux (`/media/$USER`, `/media`, `/mnt`, `/run/media/$USER`)
  - Photos from `DCIM/`
  - Videos from `PRIVATE/M4ROOT/CLIP/` (Sony AVCHD/XAVC layout)
- **Interactive Linux partition mounting**: if no mounted card is found on Linux, lists unmounted removable hotplug partitions via `lsblk` and offers to mount one with `udisksctl` (no root required)
- **Safe SD card ejection**: prompts to safely eject the SD card after copying completes, or ejects automatically with `--eject` (`-e`) via `diskutil eject` on macOS and `udisksctl unmount` + `udisksctl power-off` on Linux (use `--no-eject` to skip the prompt)
- **Date-based organization**: `YEAR/MONTH/DAY/pictures/` and `YEAR/MONTH/DAY/videos/`
  - Photos use EXIF `DateTimeOriginal` (with `DateTimeDigitized`, `DateTime`, and file mtime fallbacks) — natively parses Sony `.ARW`, `.JPG`, `.DNG`, and `.TIF`/`.TIFF` in pure Rust
  - Videos use file modification time
- **MD5 duplicate detection & collision handling**: skips identical files and appends `_1`, `_2`, ... when distinct files share a name
- **Preserves file timestamps** (access & modification times)
- **Progress bar & colored output** (respects `NO_COLOR` and non-TTY streams)
- **Cross-platform** single static-like binary for macOS and Linux

## Usage

```bash
# Auto-detect SD card (prompts to eject after copying)
dcim-ingest ~/Pictures/Camera

# Import and automatically eject the SD card when done
dcim-ingest --eject ~/Pictures/Camera

# Dry run
dcim-ingest --dry-run ~/Pictures/Camera

# Specify sources manually
dcim-ingest \
  --source /Volumes/SD_CARD/DCIM \
  --video-source /Volumes/SD_CARD/PRIVATE/M4ROOT/CLIP \
  ~/Pictures/Camera

# Verbose logging
dcim-ingest -v ~/Pictures/Camera
```

### Options

| Flag | Short | Description |
| --- | --- | --- |
| `<DESTINATION>` | | Destination directory for organized photos and videos |
| `--source <PATH>` | `-s` | Photo source directory (`DCIM`). Auto-detected if omitted |
| `--video-source <PATH>` | | Video source directory (`PRIVATE/M4ROOT/CLIP`). Auto-detected if omitted |
| `--dry-run` | `-n` | Show what would be copied without actually copying |
| `--eject` | `-e` | Eject the SD card automatically after copying without prompting |
| `--no-eject` | | Do not prompt to eject the SD card after copying |
| `--verbose` | `-v` | Enable verbose debug logging |
| `--help` | `-h` | Show help message |
| `--version` | `-V` | Show version |

## Supported File Formats

- **Photos**: `ARW`, `JPG`, `JPEG`, `DNG`, `TIF`, `TIFF`
- **Videos**: `MP4`, `MOV`, `MTS`, `M2TS`

## Why Are Videos in a Different Location?

Sony cameras use the AVCHD/XAVC folder structure: photos are stored under `DCIM/`, while videos are stored under `PRIVATE/M4ROOT/CLIP/`.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo install --path .
```

## Publishing to crates.io

```bash
# Authenticate once with your crates.io API token
cargo login

# Verify the package contents and build cleanly
cargo publish --dry-run

# Publish
cargo publish
```

## License

MIT License — see [LICENSE](LICENSE).
