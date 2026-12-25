use std::fs::{self, File, FileTimes};
use std::io::Cursor;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use chrono::{Datelike, NaiveDate, Timelike};
use clap::Parser;
use tempfile::tempdir;

use dcim_ingest::cli::Cli;
use dcim_ingest::device::{
    EjectMode, EjectTarget, PostImportEjectAction, RemovablePartition, decide_post_import_eject,
    find_sd_card_in_dirs, is_udisksctl_power_off_unsupported, macos_volume_root, parse_df_device,
    parse_diskutil_info, parse_eject_target_from_lsblk, parse_udisksctl_mount_point,
    parse_unmounted_removable_partitions, prompt_yes_no_with_io,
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
    let found = find_sd_card_in_dirs(&[empty_vol, card_root.clone()], &logger);
    assert_eq!(found.mount_root.as_deref(), Some(card_root.as_path()));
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
    assert!(help_stdout.contains("--eject"));
    assert!(help_stdout.contains("--no-eject"));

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

    // --no-eject succeeds cleanly
    let no_eject = Command::new(bin)
        .args([
            "--no-eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(no_eject.status.success());

    // --dry-run --eject succeeds without ejecting
    let dry_eject = Command::new(bin)
        .args([
            "--dry-run",
            "--eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(dry_eject.status.success());

    // --eject on a non-removable local temp directory reports an error and exits non-zero
    let local_eject = Command::new(bin)
        .args([
            "--eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!local_eject.status.success());
    let local_stderr = String::from_utf8_lossy(&local_eject.stderr);
    assert!(
        local_stderr.contains("Could not find a removable device to eject"),
        "unexpected stderr: {local_stderr}"
    );

    // --eject and --no-eject conflict
    let conflict = Command::new(bin)
        .args(["--eject", "--no-eject", dest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
}

#[test]
fn parses_cli_eject_flags() {
    let default_cli = Cli::try_parse_from(["dcim-ingest", "/tmp/dest"]).unwrap();
    assert_eq!(default_cli.eject_mode(), EjectMode::Prompt);

    let long_eject = Cli::try_parse_from(["dcim-ingest", "--eject", "/tmp/dest"]).unwrap();
    assert_eq!(long_eject.eject_mode(), EjectMode::Always);

    let short_eject = Cli::try_parse_from(["dcim-ingest", "-e", "/tmp/dest"]).unwrap();
    assert_eq!(short_eject.eject_mode(), EjectMode::Always);

    let no_eject = Cli::try_parse_from(["dcim-ingest", "--no-eject", "/tmp/dest"]).unwrap();
    assert_eq!(no_eject.eject_mode(), EjectMode::Never);

    assert!(Cli::try_parse_from(["dcim-ingest", "--eject", "--no-eject", "/tmp/dest"]).is_err());
}

#[test]
fn decides_post_import_eject_action_across_scenarios() {
    // --no-eject always skips
    assert_eq!(
        decide_post_import_eject(EjectMode::Never, false, 0, true),
        PostImportEjectAction::Skip
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Never, true, 2, false),
        PostImportEjectAction::Skip
    );

    // Dry-run never actually ejects or prompts; reports only when --eject is set
    assert_eq!(
        decide_post_import_eject(EjectMode::Prompt, true, 0, true),
        PostImportEjectAction::Skip
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Always, true, 0, true),
        PostImportEjectAction::DryRunReport
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Always, true, 0, false),
        PostImportEjectAction::DryRunReport
    );

    // Copy errors prevent ejection
    assert_eq!(
        decide_post_import_eject(EjectMode::Always, false, 1, false),
        PostImportEjectAction::SkipDueToErrors { fail_exit: true }
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Prompt, false, 1, true),
        PostImportEjectAction::SkipDueToErrors { fail_exit: false }
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Prompt, false, 1, false),
        PostImportEjectAction::Skip
    );

    // Normal successful import
    assert_eq!(
        decide_post_import_eject(EjectMode::Always, false, 0, false),
        PostImportEjectAction::AutoEject
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Always, false, 0, true),
        PostImportEjectAction::AutoEject
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Prompt, false, 0, true),
        PostImportEjectAction::PromptAndEject
    );
    assert_eq!(
        decide_post_import_eject(EjectMode::Prompt, false, 0, false),
        PostImportEjectAction::Skip
    );
}

#[test]
fn parses_linux_lsblk_eject_targets() {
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
                    },
                    {
                        "name": "/dev/nvme0n1p2",
                        "size": "500G",
                        "fstype": "ext4",
                        "label": "home",
                        "mountpoint": "/home",
                        "rm": false,
                        "hotplug": false
                    }
                ]
            },
            {
                "name": "/dev/sdb",
                "size": "16M",
                "fstype": "vfat",
                "label": "FIRMWARE",
                "mountpoint": "/mnt/firmware",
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
                        "size": "120G",
                        "fstype": "exfat",
                        "label": "SONY_A7IV",
                        "mountpoint": "/run/media/aamir/SONY_A7IV",
                        "rm": true,
                        "hotplug": false
                    },
                    {
                        "name": "/dev/sdc2",
                        "size": "8G",
                        "fstype": "vfat",
                        "label": "EXTRA",
                        "mountpoint": "/run/media/aamir/EXTRA",
                        "rm": true,
                        "hotplug": false
                    },
                    {
                        "name": "/dev/sdc3",
                        "size": "16M",
                        "fstype": "vfat",
                        "label": null,
                        "mountpoint": null,
                        "rm": true,
                        "hotplug": false
                    }
                ]
            },
            {
                "name": "/dev/sdd",
                "size": "64G",
                "fstype": "exfat",
                "label": "SUPERFLOPPY",
                "mountpoint": "/run/media/aamir/SUPERFLOPPY",
                "rm": true,
                "hotplug": true
            },
            {
                "name": "/dev/mmcblk0",
                "size": "256G",
                "fstype": null,
                "label": null,
                "mountpoint": null,
                "rm": false,
                "hotplug": true,
                "children": [
                    {
                        "name": "/dev/mmcblk0p1",
                        "size": "256G",
                        "fstype": "exfat",
                        "label": "SDXC",
                        "mountpoint": "/media/aamir/SDXC",
                        "rm": false,
                        "hotplug": true
                    }
                ]
            },
            {
                "name": "/dev/zram0",
                "size": "8G",
                "fstype": "swap",
                "label": "zram0",
                "mountpoint": "[SWAP]",
                "rm": false,
                "hotplug": false
            }
        ]
    }"#;

    // Multi-partition USB SD card resolves to whole disk + all mounted partitions
    let target = parse_eject_target_from_lsblk(json, Path::new("/run/media/aamir/SONY_A7IV/DCIM"))
        .expect("expected removable target");
    assert_eq!(
        target,
        EjectTarget {
            device: "/dev/sdc".to_string(),
            mount_point: Path::new("/run/media/aamir/SONY_A7IV").to_path_buf(),
            mounted_partitions: vec!["/dev/sdc1".to_string(), "/dev/sdc2".to_string()],
            label: Some("SONY_A7IV".to_string()),
        }
    );

    // Whole-disk removable filesystem (no partition table)
    let whole_disk =
        parse_eject_target_from_lsblk(json, Path::new("/run/media/aamir/SUPERFLOPPY")).unwrap();
    assert_eq!(whole_disk.device, "/dev/sdd");
    assert_eq!(whole_disk.mounted_partitions, vec!["/dev/sdd"]);

    // Built-in MMC/SD card reader
    let mmc =
        parse_eject_target_from_lsblk(json, Path::new("/media/aamir/SDXC/DCIM/100MSDCF")).unwrap();
    assert_eq!(mmc.device, "/dev/mmcblk0");
    assert_eq!(mmc.mounted_partitions, vec!["/dev/mmcblk0p1"]);
    assert_eq!(mmc.label.as_deref(), Some("SDXC"));

    // Internal disk paths must return None
    assert_eq!(
        parse_eject_target_from_lsblk(json, Path::new("/home/aamir/Pictures/DCIM")),
        None
    );
    assert_eq!(
        parse_eject_target_from_lsblk(json, Path::new("/tmp/DCIM")),
        None
    );

    // Non-hotplug peripheral firmware disk (rm=true, hotplug=false) must return None
    assert_eq!(
        parse_eject_target_from_lsblk(json, Path::new("/mnt/firmware/DCIM")),
        None
    );

    // Invalid JSON returns None
    assert_eq!(
        parse_eject_target_from_lsblk("not json", Path::new("/run/media/aamir/SONY_A7IV")),
        None
    );
}

#[test]
fn parses_macos_df_volumes_and_diskutil_info() {
    let df_out = "\
Filesystem   512-blocks     Used Available Capacity Mounted on
/dev/disk4s1  249737216 12345678 237391538     5%   /Volumes/MY SD CARD
";
    assert_eq!(parse_df_device(df_out).as_deref(), Some("/dev/disk4s1"));
    assert_eq!(
        parse_df_device("Filesystem 512-blocks\nmap auto_home 0 0 0 100% /home\n"),
        None
    );

    assert_eq!(
        macos_volume_root(Path::new("/Volumes/SONY_SD/DCIM/100MSDCF")),
        Some(Path::new("/Volumes/SONY_SD").to_path_buf())
    );
    assert_eq!(
        macos_volume_root(Path::new("/Volumes/MY SD CARD")),
        Some(Path::new("/Volumes/MY SD CARD").to_path_buf())
    );
    assert_eq!(macos_volume_root(Path::new("/Users/aamir/DCIM")), None);
    assert_eq!(macos_volume_root(Path::new("/Volumes")), None);

    // External USB SD card
    let usb_card = "\
   Device Identifier:         disk4s1
   Device Node:               /dev/disk4s1
   Whole:                     No
   Part of Whole:             disk4

   Volume Name:               SONY_SD
   Mounted:                   Yes
   Mount Point:               /Volumes/SONY_SD

   Device Location:           External
   Removable Media:           Removable
";
    assert_eq!(
        parse_diskutil_info(usb_card),
        Some(EjectTarget {
            device: "/dev/disk4".to_string(),
            mount_point: Path::new("/Volumes/SONY_SD").to_path_buf(),
            mounted_partitions: vec!["/dev/disk4s1".to_string()],
            label: Some("SONY_SD".to_string()),
        })
    );

    // Built-in MacBook Pro SDXC reader (Internal location, Removable media)
    let builtin_sd = "\
   Device Identifier:         disk5s1
   Device Node:               /dev/disk5s1
   Part of Whole:             disk5
   Volume Name:               Untitled
   Mounted:                   Yes
   Mount Point:               /Volumes/Untitled
   Protocol:                  Secure Digital
   Device Location:           Internal
   Removable Media:           Removable
";
    let builtin_target = parse_diskutil_info(builtin_sd).unwrap();
    assert_eq!(builtin_target.device, "/dev/disk5");
    assert_eq!(builtin_target.mount_point, Path::new("/Volumes/Untitled"));

    // Internal system volume must return None
    let internal_vol = "\
   Device Identifier:         disk3s5
   Device Node:               /dev/disk3s5
   Part of Whole:             disk3
   Volume Name:               Data
   Mounted:                   Yes
   Mount Point:               /System/Volumes/Data
   Device Location:           Internal
   Removable Media:           Fixed
";
    assert_eq!(parse_diskutil_info(internal_vol), None);

    // Unmounted removable disk must return None
    let unmounted = "\
   Device Identifier:         disk4s1
   Device Node:               /dev/disk4s1
   Part of Whole:             disk4
   Volume Name:               SONY_SD
   Mounted:                   No
   Mount Point:               /Volumes/SONY_SD
   Device Location:           External
   Removable Media:           Removable
";
    assert_eq!(parse_diskutil_info(unmounted), None);
}

#[test]
fn detects_udisksctl_power_off_unsupported_errors() {
    assert!(is_udisksctl_power_off_unsupported(
        "Error powering off drive: GDBus.Error:org.freedesktop.UDisks2.Error.NotSupported: Drive cannot be powered off"
    ));
    assert!(is_udisksctl_power_off_unsupported(
        "Device is not power-off-able"
    ));
    assert!(!is_udisksctl_power_off_unsupported(
        "Error powering off drive: target is busy"
    ));
}

#[test]
fn prompts_yes_no_with_validation_and_default_no() {
    let mut out = Vec::new();
    assert!(prompt_yes_no_with_io(
        "Eject? [y/N]: ",
        &mut Cursor::new("y\n"),
        &mut out
    ));

    out.clear();
    assert!(prompt_yes_no_with_io(
        "Eject? [y/N]: ",
        &mut Cursor::new("  YES \n"),
        &mut out
    ));

    out.clear();
    assert!(!prompt_yes_no_with_io(
        "Eject? [y/N]: ",
        &mut Cursor::new("\n"),
        &mut out
    ));

    out.clear();
    assert!(!prompt_yes_no_with_io(
        "Eject? [y/N]: ",
        &mut Cursor::new("n\n"),
        &mut out
    ));

    out.clear();
    assert!(!prompt_yes_no_with_io(
        "Eject? [y/N]: ",
        &mut Cursor::new(""),
        &mut out
    ));

    // Invalid answer re-prompts until valid
    out.clear();
    assert!(prompt_yes_no_with_io(
        "Eject? [y/N]: ",
        &mut Cursor::new("maybe\nyes\n"),
        &mut out
    ));
    let output_str = String::from_utf8_lossy(&out);
    assert!(output_str.contains("Please enter y or n."));
}

#[cfg(target_os = "linux")]
#[test]
fn cli_eject_flag_runs_udisksctl_unmount_and_power_off() {
    use std::os::unix::fs::PermissionsExt;

    let bin = env!("CARGO_BIN_EXE_dcim-ingest");
    let tmp = tempdir().unwrap();
    let card_root = tmp.path().join("SD_MOUNT");
    let dcim = card_root.join("DCIM");
    let dest = tmp.path().join("Dest");
    let fake_bin = tmp.path().join("fake_bin");
    let call_log = tmp.path().join("udisksctl.log");

    fs::create_dir_all(&dcim).unwrap();
    fs::create_dir_all(&fake_bin).unwrap();
    fs::write(
        dcim.join("DSC0001.JPG"),
        build_minimal_jpeg_with_exif("2025:12:01 10:00:00"),
    )
    .unwrap();

    let canonical_card = fs::canonicalize(&card_root).unwrap();
    let lsblk_script = format!(
        r#"#!/bin/sh
cat <<'EOF'
{{
  "blockdevices": [
    {{
      "name": "/dev/sdc",
      "size": "128G",
      "fstype": null,
      "label": null,
      "mountpoint": null,
      "rm": true,
      "hotplug": true,
      "children": [
        {{
          "name": "/dev/sdc1",
          "size": "120G",
          "fstype": "exfat",
          "label": "SONY_SD",
          "mountpoint": "{}",
          "rm": true,
          "hotplug": true
        }},
        {{
          "name": "/dev/sdc2",
          "size": "8G",
          "fstype": "vfat",
          "label": "EXTRA",
          "mountpoint": "/mnt/extra",
          "rm": true,
          "hotplug": true
        }}
      ]
    }}
  ]
}}
EOF
"#,
        canonical_card.display()
    );
    let lsblk_path = fake_bin.join("lsblk");
    fs::write(&lsblk_path, lsblk_script).unwrap();
    fs::set_permissions(&lsblk_path, fs::Permissions::from_mode(0o755)).unwrap();

    let udisksctl_script = format!(
        r#"#!/bin/sh
echo "$@" >> "{}"
if [ "$MOCK_UDISKSCTL_MODE" = "busy" ] && [ "$1" = "unmount" ]; then
  echo "Error unmounting: target is busy" >&2
  exit 1
fi
if [ "$MOCK_UDISKSCTL_MODE" = "no-power-off" ] && [ "$1" = "power-off" ]; then
  echo "Error powering off drive: org.freedesktop.UDisks2.Error.NotSupported" >&2
  exit 1
fi
exit 0
"#,
        call_log.display()
    );
    let udisksctl_path = fake_bin.join("udisksctl");
    fs::write(&udisksctl_path, udisksctl_script).unwrap();
    fs::set_permissions(&udisksctl_path, fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let test_path = format!("{}:{orig_path}", fake_bin.display());

    // 1) --dry-run --eject reports would-eject and never invokes udisksctl
    let dry = Command::new(bin)
        .env("PATH", &test_path)
        .args([
            "--dry-run",
            "--eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(dry.status.success());
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry_stdout.contains("Would eject"),
        "expected dry-run eject message, got: {dry_stdout}"
    );
    assert!(!call_log.exists(), "udisksctl must not run during dry-run");

    // 2) Real run with --eject unmounts both partitions then powers off /dev/sdc
    let run = Command::new(bin)
        .env("PATH", &test_path)
        .args([
            "--eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let log_contents = fs::read_to_string(&call_log).unwrap();
    assert_eq!(
        log_contents,
        "unmount -b /dev/sdc1\nunmount -b /dev/sdc2\npower-off -b /dev/sdc\n"
    );
    let run_stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run_stdout.contains("Ejected"),
        "expected Ejected message, got: {run_stdout}"
    );

    // 3) Power-off unsupported still succeeds after clean unmount
    fs::remove_file(&call_log).unwrap();
    let no_po = Command::new(bin)
        .env("PATH", &test_path)
        .env("MOCK_UDISKSCTL_MODE", "no-power-off")
        .args([
            "--eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        no_po.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&no_po.stderr)
    );
    let no_po_stdout = String::from_utf8_lossy(&no_po.stdout);
    assert!(
        no_po_stdout.contains("safe to remove"),
        "expected safe to remove message, got: {no_po_stdout}"
    );

    // 4) Unmount failure aborts before power-off and exits non-zero
    fs::remove_file(&call_log).unwrap();
    let busy = Command::new(bin)
        .env("PATH", &test_path)
        .env("MOCK_UDISKSCTL_MODE", "busy")
        .args([
            "--eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!busy.status.success());
    let busy_log = fs::read_to_string(&call_log).unwrap();
    assert_eq!(busy_log, "unmount -b /dev/sdc1\n");
    let busy_stderr = String::from_utf8_lossy(&busy.stderr);
    assert!(busy_stderr.contains("target is busy"));
}

#[cfg(target_os = "macos")]
#[test]
fn cli_eject_flag_runs_diskutil_eject() {
    use std::os::unix::fs::PermissionsExt;

    let bin = env!("CARGO_BIN_EXE_dcim-ingest");
    let tmp = tempdir().unwrap();
    let card_root = tmp.path().join("SD_MOUNT");
    let dcim = card_root.join("DCIM");
    let dest = tmp.path().join("Dest");
    let fake_bin = tmp.path().join("fake_bin");
    let call_log = tmp.path().join("diskutil.log");

    fs::create_dir_all(&dcim).unwrap();
    fs::create_dir_all(&fake_bin).unwrap();
    fs::write(
        dcim.join("DSC0001.JPG"),
        build_minimal_jpeg_with_exif("2025:12:01 10:00:00"),
    )
    .unwrap();

    let canonical_card = fs::canonicalize(&card_root).unwrap();
    let df_script = format!(
        r#"#!/bin/sh
echo "Filesystem 512-blocks Used Available Capacity Mounted on"
echo "/dev/disk4s1 249737216 12345678 237391538 5% {}"
"#,
        canonical_card.display()
    );
    let df_path = fake_bin.join("df");
    fs::write(&df_path, df_script).unwrap();
    fs::set_permissions(&df_path, fs::Permissions::from_mode(0o755)).unwrap();

    let diskutil_script = format!(
        r#"#!/bin/sh
if [ "$1" = "info" ]; then
  cat <<'EOF'
   Device Identifier:         disk4s1
   Device Node:               /dev/disk4s1
   Part of Whole:             disk4
   Volume Name:               SONY_SD
   Mounted:                   Yes
   Mount Point:               {}
   Device Location:           External
   Removable Media:           Removable
EOF
  exit 0
fi
echo "$@" >> "{}"
exit 0
"#,
        canonical_card.display(),
        call_log.display()
    );
    let diskutil_path = fake_bin.join("diskutil");
    fs::write(&diskutil_path, diskutil_script).unwrap();
    fs::set_permissions(&diskutil_path, fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let test_path = format!("{}:{orig_path}", fake_bin.display());

    let run = Command::new(bin)
        .env("PATH", &test_path)
        .args([
            "--eject",
            "--source",
            dcim.to_str().unwrap(),
            dest.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let log_contents = fs::read_to_string(&call_log).unwrap();
    assert_eq!(log_contents, "eject /dev/disk4\n");
}
