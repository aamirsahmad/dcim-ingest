use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use owo_colors::{OwoColorize, Stream};

use dcim_ingest::cli::Cli;
use dcim_ingest::device::{find_sd_card_paths, prompt_and_mount_sd_card};
use dcim_ingest::importer::{ImportConfig, MediaImporter};
use dcim_ingest::log::Logger;

fn main() -> ExitCode {
    let args = Cli::parse();
    let logger = Logger::new(args.verbose);

    let (source, video_source) = match args.source {
        Some(src) => (src, args.video_source),
        None => {
            let mut found = find_sd_card_paths(&[], &logger);

            if found.dcim.is_none() {
                if let Some(mounted_root) = prompt_and_mount_sd_card() {
                    found = find_sd_card_paths(&[mounted_root], &logger);
                }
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

            let video: Option<PathBuf> = args.video_source.or(found.video);
            (dcim, video)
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
    if importer.import_media() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
