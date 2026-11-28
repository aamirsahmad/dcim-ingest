use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{Datelike, NaiveDate, Timelike};
use tempfile::tempdir;

use dcim_ingest::device::{
    RemovablePartition, find_sd_card_in_dirs, parse_udisksctl_mount_point,
    parse_unmounted_removable_partitions,
};
use dcim_ingest::importer::{ImportConfig, MediaImporter};
use dcim_ingest::log::Logger;
use dcim_ingest::media::{
    MediaType, file_md5, find_all_media, get_media_date, is_photo_file, is_video_file,
};

/// Build a minimal valid little-endian TIFF container (the container format used by `.ARW`,
/// `.DNG`, and `.TIF`) containing an Exif IFD with `DateTimeOriginal` set to `datetime_ascii`
/// (must be 19 ASCII bytes like `"2025:11:28 14:30:45"`).
fn build_minimal_tiff_with_exif(datetime_ascii: &str) -> Vec<u8> {
    assert_eq!(datetime_ascii.len(), 19);
    let mut tiff = Vec::new();

    // TIFF header (8 bytes): "II" (little-endian), magic 42, offset to IFD0 = 8
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());

    // IFD0 at offset 8: 1 entry (ExifIFDPointer tag 0x8769) + 4-byte next-IFD offset = 2 + 12 + 4 = 18 bytes
    // So Exif IFD starts at offset 8 + 18 = 26
    tiff.extend_from_slice(&1u16.to_le_bytes());
    // Tag 0x8769 (ExifIFDPointer), type 4 (LONG), count 1, value = 26
    tiff.extend_from_slice(&0x8769u16.to_le_bytes());
    tiff.extend_from_slice(&4u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&26u32.to_le_bytes());
    // Next IFD offset = 0
    tiff.extend_from_slice(&0u32.to_le_bytes());

    // Exif IFD at offset 26: 1 entry (DateTimeOriginal tag 0x9003) + 4-byte next-IFD = 18 bytes
    // Date string (20 bytes including NUL) starts at offset 26 + 18 = 44
    tiff.extend_from_slice(&1u16.to_le_bytes());
    // Tag 0x9003 (DateTimeOriginal), type 2 (ASCII), count 20, offset = 44
    tiff.extend_from_slice(&0x9003u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&20u32.to_le_bytes());
    tiff.extend_from_slice(&44u32.to_le_bytes());
    // Next IFD offset = 0
    tiff.extend_from_slice(&0u32.to_le_bytes());

    // ASCII datetime payload at offset 44 (20 bytes)
    tiff.extend_from_slice(datetime_ascii.as_bytes());
    tiff.push(0);

    tiff
}

/// Wrap a minimal TIFF EXIF payload inside a valid JPEG file (SOI + APP1 Exif + EOI).
fn build_minimal_jpeg_with_exif(datetime_ascii: &str) -> Vec<u8> {
    let tiff = build_minimal_tiff_with_exif(datetime_ascii);
    let mut app1_payload = Vec::new();
    app1_payload.extend_from_slice(b"Exif\0\0");
    app1_payload.extend_from_slice(&tiff);

    let app1_len = (app1_payload.len() + 2) as u16;

    let mut jpeg = Vec::new();
    jpeg.extend_from_slice(&[0xFF, 0xD8]); // SOI
    jpeg.extend_from_slice(&[0xFF, 0xE1]); // APP1
    jpeg.extend_from_slice(&app1_len.to_be_bytes());
    jpeg.extend_from_slice(&app1_payload);
    jpeg.extend_from_slice(&[0xFF, 0xD9]); // EOI
    jpeg
}

#[test]
fn parses_lsblk_unmounted_hotplug_partitions() {
    let json = r#"{
        "blockdevices": [
            {
                "name": "/dev/nvme0n1",
                "size": "1T",
                "fstype": null,
                "label": null,
                "mountpoint": null,
                "rm": false,
                "hotplug": false,
                "children": [
                    {
                        "name": "/dev/nvme0n1p1",
                        "size": "1T",
                        "fstype": "ext4",
                        "label": "root",
                        "mountpoint": "/",
                        "rm": false,
                        "hotplug": false
                    }
                ]
            },
            {
                "name": "/dev/sda",
                "size": "16M",
                "fstype": "vfat",
                "label": "FIRMWARE",
                "mountpoint": null,
                "rm": true,
                "hotplug": false
            },
            {
                "name": "/dev/sdc",
                "size": "128G",
                "fstype": null,
                "label": null,
                "mountpoint": null,
                "rm": true,
                "hotplug": true,
                "children": [
                    {
                        "name": "/dev/sdc1",
                        "size": "128G",
                        "fstype": "exfat",
                        "label": "SONY_A7IV",
                        "mountpoint": null,
                        "rm": true,
                        "hotplug": false
                    },
                    {
                        "name": "/dev/sdc2",
                        "size": "16M",
                        "fstype": "vfat",
                        "label": "MOUNTED",
                        "mountpoint": "/run/media/aamir/MOUNTED",
                        "rm": true,
                        "hotplug": true
                    }
                ]
            },
            {
                "name": "/dev/sdd1",
                "size": "64G",
                "fstype": "vfat",
                "label": "",
                "mountpoint": null,
                "rm": "1",
                "hotplug": "1"
            }
        ]
    }"#;

    let parts = parse_unmounted_removable_partitions(json);
    assert_eq!(
        parts,
        vec![
            RemovablePartition {
                name: "/dev/sdc1".to_string(),
                size: "128G".to_string(),
                fstype: "exfat".to_string(),
                label: Some("SONY_A7IV".to_string()),
            },
            RemovablePartition {
                name: "/dev/sdd1".to_string(),
                size: "64G".to_string(),
                fstype: "vfat".to_string(),
                label: None,
            },
        ]
    );
}

#[test]
fn parses_udisksctl_mount_output() {
    assert_eq!(
        parse_udisksctl_mount_point("Mounted /dev/sdc1 at /run/media/aamir/SONY_SD.\n"),
        Some(Path::new("/run/media/aamir/SONY_SD").to_path_buf())
    );
    assert_eq!(
        parse_udisksctl_mount_point("Mounted /dev/sdb1 at /media/user/My SD Card"),
        Some(Path::new("/media/user/My SD Card").to_path_buf())
    );
    assert_eq!(parse_udisksctl_mount_point("unexpected output"), None);
}

#[test]
fn finds_sd_card_dcim_and_video_folders() {
    let tmp = tempdir().unwrap();
    let card_root = tmp.path().join("SONY_SD");
    let dcim = card_root.join("DCIM");
    let video = card_root.join("PRIVATE").join("M4ROOT").join("CLIP");
    fs::create_dir_all(&dcim).unwrap();
    fs::create_dir_all(&video).unwrap();

    let empty_vol = tmp.path().join("OTHER_DRIVE");
    fs::create_dir_all(&empty_vol).unwrap();

    let logger = Logger::new(false);
    let found = find_sd_card_in_dirs(&[empty_vol, card_root], &logger);
    assert_eq!(found.dcim.as_deref(), Some(dcim.as_path()));
    assert_eq!(found.video.as_deref(), Some(video.as_path()));
}

#[test]
fn classifies_media_extensions_case_insensitively() {
    for photo in [
        "DSC00001.ARW",
        "dsc00001.arw",
        "img.jpg",
        "IMG.JPEG",
        "raw.DNG",
        "scan.tif",
        "scan.TIFF",
    ] {
        assert!(is_photo_file(Path::new(photo)), "{photo} should be photo");
        assert!(
            !is_video_file(Path::new(photo)),
            "{photo} should not be video"
        );
    }

    for video in ["C0001.MP4", "clip.mov", "00001.MTS", "00002.m2ts"] {
        assert!(is_video_file(Path::new(video)), "{video} should be video");
        assert!(
            !is_photo_file(Path::new(video)),
            "{video} should not be photo"
        );
    }

    for ignored in [
        "C0001M01.XML",
        "INDEX.BDM",
        "CLIP.BUP",
        "VIDEO.IFO",
        "notes.txt",
    ] {
        assert!(!is_photo_file(Path::new(ignored)));
        assert!(!is_video_file(Path::new(ignored)));
    }
}

#[test]
fn reads_exif_date_from_jpeg_and_tiff_arw() {
    let tmp = tempdir().unwrap();
    let logger = Logger::new(true);

    let jpg_path = tmp.path().join("DSC0001.JPG");
    fs::write(
        &jpg_path,
        build_minimal_jpeg_with_exif("2025:11:28 14:30:45"),
    )
    .unwrap();

    let arw_path = tmp.path().join("DSC0001.ARW");
    fs::write(
        &arw_path,
        build_minimal_tiff_with_exif("2026:03:07 09:15:02"),
    )
    .unwrap();

    let jpg_dt = get_media_date(&jpg_path, MediaType::Photo, &logger).unwrap();
    assert_eq!(
        jpg_dt,
        NaiveDate::from_ymd_opt(2025, 11, 28)
            .unwrap()
            .and_hms_opt(14, 30, 45)
            .unwrap()
    );

    let arw_dt = get_media_date(&arw_path, MediaType::Photo, &logger).unwrap();
    assert_eq!(arw_dt.year(), 2026);
    assert_eq!(arw_dt.month(), 3);
    assert_eq!(arw_dt.day(), 7);
    assert_eq!(arw_dt.hour(), 9);
    assert_eq!(arw_dt.minute(), 15);
    assert_eq!(arw_dt.second(), 2);
}

#[test]
fn end_to_end_import_organizes_deduplicates_and_handles_collisions() {
    let tmp = tempdir().unwrap();
    let dcim = tmp.path().join("SD/DCIM/100MSDCF");
    let clip = tmp.path().join("SD/PRIVATE/M4ROOT/CLIP");
    let dest = tmp.path().join("Library");
    fs::create_dir_all(&dcim).unwrap();
    fs::create_dir_all(&clip).unwrap();

    // Photo 1: JPEG with EXIF date 2025-11-28
    let photo1 = dcim.join("DSC00001.JPG");
    let jpg_bytes = build_minimal_jpeg_with_exif("2025:11:28 14:30:45");
    fs::write(&photo1, &jpg_bytes).unwrap();
    let fixed_mtime = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    File::options()
        .write(true)
        .open(&photo1)
        .unwrap()
        .set_times(FileTimes::new().set_modified(fixed_mtime))
        .unwrap();

    // Photo 2: Sony ARW (TIFF) with EXIF date 2025-11-28
    let photo2 = dcim.join("DSC00001.ARW");
    fs::write(&photo2, build_minimal_tiff_with_exif("2025:11:28 14:30:45")).unwrap();

    // Sidecar XML (should be ignored)
    fs::write(clip.join("C0001M01.XML"), b"<NonRealTimeMeta/>").unwrap();

    // Video 1: MP4 (uses mtime)
    let video1 = clip.join("C0001.MP4");
    fs::write(&video1, b"fake-mp4-video-content").unwrap();

    let logger = Logger::new(false);
    let discovered = find_all_media(&tmp.path().join("SD/DCIM"), Some(&clip), &logger);
    assert_eq!(discovered.len(), 3);

    // 1) Dry run creates nothing
    let mut dry_importer = MediaImporter::new(ImportConfig {
        source: tmp.path().join("SD/DCIM"),
        video_source: Some(clip.clone()),
        destination: dest.clone(),
        dry_run: true,
        verbose: true,
    });
    assert!(dry_importer.import_media());
    assert_eq!(dry_importer.stats().copied, 3);
    assert_eq!(dry_importer.stats().skipped, 0);
    assert_eq!(dry_importer.stats().total_size, 0);
    assert!(!dest.exists());

    // 2) Real import copies all 3 files
    let mut importer = MediaImporter::new(ImportConfig {
        source: tmp.path().join("SD/DCIM"),
        video_source: Some(clip.clone()),
        destination: dest.clone(),
        dry_run: false,
        verbose: false,
    });
    assert!(importer.import_media());
    assert_eq!(importer.stats().copied, 3);
    assert_eq!(importer.stats().skipped, 0);
    assert_eq!(importer.stats().errors, 0);
    assert!(importer.stats().total_size > 0);

    let expected_jpg = dest.join("2025/11/28/pictures/DSC00001.JPG");
    let expected_arw = dest.join("2025/11/28/pictures/DSC00001.ARW");
    assert!(expected_jpg.exists());
    assert!(expected_arw.exists());
    assert_eq!(file_md5(&photo1).unwrap(), file_md5(&expected_jpg).unwrap());
    // Verify mtime was preserved
    assert_eq!(
        fs::metadata(&expected_jpg).unwrap().modified().unwrap(),
        fixed_mtime
    );

    // 3) Second run skips all 3 as duplicates
    let mut repeat = MediaImporter::new(ImportConfig {
        source: tmp.path().join("SD/DCIM"),
        video_source: Some(clip.clone()),
        destination: dest.clone(),
        dry_run: false,
        verbose: true,
    });
    assert!(repeat.import_media());
    assert_eq!(repeat.stats().copied, 0);
    assert_eq!(repeat.stats().skipped, 3);
    assert_eq!(repeat.stats().errors, 0);

    // 4) Same filename + SAME date + DIFFERENT content (same byte length!) -> creates _1 suffix
    let modified_jpg = build_minimal_jpeg_with_exif("2025:11:28 14:30:46");
    assert_eq!(modified_jpg.len(), jpg_bytes.len());
    fs::write(&photo1, &modified_jpg).unwrap();

    let mut collision = MediaImporter::new(ImportConfig {
        source: tmp.path().join("SD/DCIM"),
        video_source: Some(clip.clone()),
        destination: dest.clone(),
        dry_run: false,
        verbose: true,
    });
    assert!(collision.import_media());
    assert_eq!(collision.stats().copied, 1);
    assert_eq!(collision.stats().skipped, 2);
    let suffixed = dest.join("2025/11/28/pictures/DSC00001_1.JPG");
    assert!(suffixed.exists());
    assert_eq!(file_md5(&photo1).unwrap(), file_md5(&suffixed).unwrap());

    // 5) Re-running again recognizes the suffixed copy as a duplicate and skips it
    let mut repeat_after_collision = MediaImporter::new(ImportConfig {
        source: tmp.path().join("SD/DCIM"),
        video_source: Some(clip),
        destination: dest,
        dry_run: false,
        verbose: false,
    });
    assert!(repeat_after_collision.import_media());
    assert_eq!(repeat_after_collision.stats().copied, 0);
    assert_eq!(repeat_after_collision.stats().skipped, 3);
}

#[test]
fn cli_binary_smoke_test() {
    let bin = env!("CARGO_BIN_EXE_dcim-ingest");

    let help = Command::new(bin).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("dcim-ingest"));
    assert!(help_stdout.contains("--dry-run"));
    assert!(help_stdout.contains("--video-source"));

    let tmp = tempdir().unwrap();
    let dcim = tmp.path().join("DCIM");
    let dest = tmp.path().join("Dest");
    fs::create_dir_all(&dcim).unwrap();
    fs::write(
        dcim.join("TEST.JPG"),
        build_minimal_jpeg_with_exif("2025:12:01 10:00:00"),
    )
    .unwrap();

    let run = Command::new(bin)
        .args(["--source", dcim.to_str().unwrap(), dest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(dest.join("2025/12/01/pictures/TEST.JPG").exists());
}
