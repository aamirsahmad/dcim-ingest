use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use owo_colors::{OwoColorize, Stream};

use dcim_ingest::cli::Cli;
use dcim_ingest::device::{
    EjectMode, PostImportEjectAction, decide_post_import_eject, eject_device, find_sd_card_paths,
    prompt_and_mount_sd_card, prompt_confirm_eject, resolve_eject_target,
};
use dcim_ingest::importer::{ImportConfig, MediaImporter};
use dcim_ingest::log::Logger;

fn main() -> ExitCode {
    let args = Cli::parse();
    let logger = Logger::new(args.verbose);
    let eject_mode = args.eject_mode();

    let (source, video_source, eject_lookup_path) = match args.source {
        Some(src) => {
            let lookup = src.clone();
            (src, args.video_source, lookup)
        }
        None => {
            let mut found = find_sd_card_paths(&[], &logger);

            if found.dcim.is_none()
                && let Some(mounted_root) = prompt_and_mount_sd_card()
            {
                found = find_sd_card_paths(&[mounted_root], &logger);
            }

            let Some(dcim) = found.dcim else {
                eprintln!(
                    "{} Could not find an SD card with a DCIM folder.",
                    "✗".if_supports_color(Stream::Stderr, |t| t.red()),
                );
                eprintln!(
                    "  Specify a path manually with {}",
                    "--source <PATH>".if_supports_color(Stream::Stderr, |t| t.cyan()),
                );
                return ExitCode::FAILURE;
            };

            let lookup = found.mount_root.unwrap_or_else(|| dcim.clone());
            let video: Option<PathBuf> = args.video_source.or(found.video);
            (dcim, video, lookup)
        }
    };

    let config = ImportConfig {
        source,
        video_source,
        destination: args.destination,
        dry_run: args.dry_run,
        verbose: args.verbose,
    };

    let mut importer = MediaImporter::new(config);
    if !importer.import_media() {
        return ExitCode::FAILURE;
    }

    if handle_post_import_eject(
        &eject_lookup_path,
        eject_mode,
        args.dry_run,
        importer.stats().errors,
        &logger,
    ) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn handle_post_import_eject(
    source_path: &Path,
    mode: EjectMode,
    dry_run: bool,
    import_errors: u64,
    logger: &Logger,
) -> bool {
    let is_interactive = io::stdin().is_terminal();

    match decide_post_import_eject(mode, dry_run, import_errors, is_interactive) {
        PostImportEjectAction::Skip => true,
        PostImportEjectAction::DryRunReport => {
            if let Some(target) = resolve_eject_target(source_path, logger) {
                println!(
                    "  {} Would eject {} {}  {}",
                    "·".if_supports_color(Stream::Stdout, |t| t.dimmed()),
                    target.mount_point.display(),
                    format!("({})", target.device)
                        .if_supports_color(Stream::Stdout, |t| t.dimmed()),
                    "[dry-run]".if_supports_color(Stream::Stdout, |t| t.yellow()),
                );
            } else {
                logger.warn(&format!(
                    "No removable device found to eject for {} [dry-run]",
                    source_path.display()
                ));
            }
            true
        }
        PostImportEjectAction::SkipDueToErrors { fail_exit } => {
            if fail_exit || resolve_eject_target(source_path, logger).is_some() {
                let noun = if import_errors == 1 { "file" } else { "files" };
                logger.warn(&format!(
                    "Skipping eject because {import_errors} {noun} failed to copy."
                ));
            }
            !fail_exit
        }
        PostImportEjectAction::AutoEject => match resolve_eject_target(source_path, logger) {
            Some(target) => eject_device(&target, logger),
            None => {
                logger.error(&format!(
                    "Could not find a removable device to eject for {}.",
                    source_path.display()
                ));
                false
            }
        },
        PostImportEjectAction::PromptAndEject => {
            let Some(target) = resolve_eject_target(source_path, logger) else {
                return true;
            };
            if prompt_confirm_eject(&target) {
                eject_device(&target, logger)
            } else {
                true
            }
        }
    }
}
