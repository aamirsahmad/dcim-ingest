use std::fs::{self, File, FileTimes};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use md5::{Digest, Md5};
use walkdir::WalkDir;

use crate::log::Logger;

const PHOTO_EXTENSIONS: &[&str] = &["arw", "jpg", "jpeg", "dng", "tif", "tiff"];
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "mts", "m2ts"];
const SKIP_EXTENSIONS: &[&str] = &["xml", "bup", "ifo"];

/// Whether a discovered file is a photo or a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Photo,
    Video,
}

impl MediaType {
    /// Destination subfolder name (`pictures` or `videos`).
    pub fn subfolder(self) -> &'static str {
        match self {
            MediaType::Photo => "pictures",
            MediaType::Video => "videos",
        }
    }

    /// Emoji icon for progress bar display.
    pub fn icon(self) -> &'static str {
        match self {
            MediaType::Photo => "📷",
            MediaType::Video => "🎬",
        }
    }
}

/// A discovered media file paired with its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    pub path: PathBuf,
    pub media_type: MediaType,
}

fn lowercase_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

pub fn is_skipped_extension(path: &Path) -> bool {
    lowercase_extension(path).is_some_and(|ext| SKIP_EXTENSIONS.contains(&ext.as_str()))
}

pub fn is_photo_file(path: &Path) -> bool {
    !is_skipped_extension(path)
        && lowercase_extension(path).is_some_and(|ext| PHOTO_EXTENSIONS.contains(&ext.as_str()))
}

pub fn is_video_file(path: &Path) -> bool {
    !is_skipped_extension(path)
        && lowercase_extension(path).is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.as_str()))
}

/// Recursively discover photos in `photo_source` and videos in optional `video_source`.
/// Results are sorted by path for deterministic processing.
pub fn find_all_media(
    photo_source: &Path,
    video_source: Option<&Path>,
    logger: &Logger,
) -> Vec<MediaFile> {
    let mut files = Vec::new();

    logger.verbose(&format!("Scanning photos in {}", photo_source.display()));
    for entry in WalkDir::new(photo_source).follow_links(false) {
        match entry {
            Ok(e) if e.file_type().is_file() && is_photo_file(e.path()) => {
                files.push(MediaFile {
                    path: e.into_path(),
                    media_type: MediaType::Photo,
                });
            }
            Ok(_) => {}
            Err(err) => {
                logger.error(&format!("Error scanning photo directory: {err}"));
            }
        }
    }

    if let Some(video_dir) = video_source {
        if video_dir.exists() {
            logger.verbose(&format!("Scanning videos in {}", video_dir.display()));
            for entry in WalkDir::new(video_dir).follow_links(false) {
                match entry {
                    Ok(e) if e.file_type().is_file() && is_video_file(e.path()) => {
                        files.push(MediaFile {
                            path: e.into_path(),
                            media_type: MediaType::Video,
                        });
                    }
                    Ok(_) => {}
                    Err(err) => {
                        logger.error(&format!("Error scanning video directory: {err}"));
                    }
                }
            }
        }
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Extract creation date of a media file.
/// - Videos: file modification time (local timezone).
/// - Photos: EXIF `DateTimeOriginal` -> `DateTimeDigitized` -> `DateTime`, falling back to mtime.
pub fn get_media_date(
    path: &Path,
    media_type: MediaType,
    logger: &Logger,
) -> Option<NaiveDateTime> {
    if media_type == MediaType::Photo {
        if let Some(exif_dt) = read_exif_date(path, logger) {
            return Some(exif_dt);
        }
    }

    read_file_mtime(path, logger)
}

fn read_exif_date(path: &Path, logger: &Logger) -> Option<NaiveDateTime> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            logger.debug(&format!(
                "Could not open {} for EXIF reading: {err}",
                file_name_lossy(path)
            ));
            return None;
        }
    };

    let mut reader = BufReader::new(file);
    let exif_data = match exif::Reader::new().read_from_container(&mut reader) {
        Ok(data) => data,
        Err(err) => {
            logger.debug(&format!(
                "Could not read EXIF from {}: {err}",
                file_name_lossy(path)
            ));
            return None;
        }
    };

    let preferred_tags = [
        exif::Tag::DateTimeOriginal,
        exif::Tag::DateTimeDigitized,
        exif::Tag::DateTime,
    ];

    for tag in preferred_tags {
        if let Some(field) = exif_data.get_field(tag, exif::In::PRIMARY) {
            if let exif::Value::Ascii(ref entries) = field.value {
                for raw in entries {
                    if let Ok(dt) = exif::DateTime::from_ascii(raw) {
                        if let Some(naive) = NaiveDate::from_ymd_opt(
                            i32::from(dt.year),
                            u32::from(dt.month),
                            u32::from(dt.day),
                        )
                        .and_then(|d| {
                            d.and_hms_opt(
                                u32::from(dt.hour),
                                u32::from(dt.minute),
                                u32::from(dt.second),
                            )
                        }) {
                            return Some(naive);
                        }
                    }

                    if let Ok(s) = std::str::from_utf8(raw) {
                        if let Some(naive) = parse_exif_date_str(s) {
                            return Some(naive);
                        }
                    }
                }
            }

            let display = field.display_value().to_string();
            if let Some(naive) = parse_exif_date_str(&display) {
                return Some(naive);
            }
        }
    }

    None
}

fn parse_exif_date_str(s: &str) -> Option<NaiveDateTime> {
    let trimmed = s.trim().trim_matches('"');
    NaiveDateTime::parse_from_str(trimmed, "%Y:%m:%d %H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S"))
        .ok()
}

fn read_file_mtime(path: &Path, logger: &Logger) -> Option<NaiveDateTime> {
    match fs::metadata(path).and_then(|m| m.modified()) {
        Ok(modified) => {
            let local_dt: DateTime<Local> = modified.into();
            Some(local_dt.naive_local())
        }
        Err(err) => {
            logger.error(&format!(
                "Could not get date for {}: {err}",
                file_name_lossy(path)
            ));
            None
        }
    }
}

/// Compute the 16-byte MD5 digest of a file using streaming 64 KiB reads.
pub fn file_md5(path: &Path) -> io::Result<[u8; 16]> {
    let mut file = File::open(path)?;
    let mut hasher = Md5::new();
    let mut buf = [0u8; 64 * 1024];

    loop {
        let bytes_read = file.read(&mut buf)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buf[..bytes_read]);
    }

    Ok(hasher.finalize().into())
}

/// Copy `src` to `dst`, preserving access and modification timestamps (like Python's `shutil.copy2`).
/// Returns the number of bytes copied.
pub fn copy_preserving_times(src: &Path, dst: &Path) -> io::Result<u64> {
    let src_meta = fs::metadata(src)?;
    let mut src_file = File::open(src)?;
    let mut dst_file = File::create(dst)?;

    let bytes_copied = io::copy(&mut src_file, &mut dst_file)?;

    let mut times = FileTimes::new();
    if let Ok(mtime) = src_meta.modified() {
        times = times.set_modified(mtime);
    }
    if let Ok(atime) = src_meta.accessed() {
        times = times.set_accessed(atime);
    }
    // Best-effort timestamp preservation (some filesystems may restrict setting atime/mtime).
    let _ = dst_file.set_times(times);

    Ok(bytes_copied)
}

pub fn file_name_lossy(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| path.to_string_lossy())
}
