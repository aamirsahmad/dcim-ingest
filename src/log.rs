use std::time::Duration;

use indicatif::ProgressBar;
use owo_colors::{OwoColorize, Stream};

/// Minimal, modern CLI output helper with optional verbose diagnostics and progress-bar awareness.
#[derive(Debug, Clone, Copy)]
pub struct Logger {
    verbose: bool,
}

impl Logger {
    pub fn new(verbose: bool) -> Self {
        Self { verbose }
    }

    pub fn is_verbose(&self) -> bool {
        self.verbose
    }

    fn emit(pb: Option<&ProgressBar>, line: &str) {
        if let Some(bar) = pb {
            if !bar.is_hidden() {
                bar.println(line);
                return;
            }
        }
        eprintln!("{line}");
    }

    /// Print a diagnostic line only when `--verbose` is enabled.
    pub fn verbose(&self, message: &str) {
        self.verbose_with_bar(None, message);
    }

    pub fn verbose_with_bar(&self, pb: Option<&ProgressBar>, message: &str) {
        if !self.verbose {
            return;
        }
        let line = format!(
            "  {} {}",
            "·".if_supports_color(Stream::Stderr, |t| t.dimmed()),
            message.if_supports_color(Stream::Stderr, |t| t.dimmed()),
        );
        Self::emit(pb, &line);
    }

    /// Alias kept for debug-level diagnostics (only shown with `--verbose`).
    pub fn debug(&self, message: &str) {
        self.verbose(message);
    }

    pub fn debug_with_bar(&self, pb: Option<&ProgressBar>, message: &str) {
        self.verbose_with_bar(pb, message);
    }

    /// Print an unconditional informational line.
    pub fn info(&self, message: &str) {
        Self::emit(None, message);
    }

    pub fn info_with_bar(&self, pb: Option<&ProgressBar>, message: &str) {
        Self::emit(pb, message);
    }

    /// Print a warning line.
    pub fn warn(&self, message: &str) {
        self.warn_with_bar(None, message);
    }

    pub fn warn_with_bar(&self, pb: Option<&ProgressBar>, message: &str) {
        let icon = "!".if_supports_color(Stream::Stderr, |t| t.yellow());
        let line = format!("{icon} {message}");
        Self::emit(pb, &line);
    }

    /// Print an error line.
    pub fn error(&self, message: &str) {
        self.error_with_bar(None, message);
    }

    pub fn error_with_bar(&self, pb: Option<&ProgressBar>, message: &str) {
        let icon = "✗".if_supports_color(Stream::Stderr, |t| t.red());
        let line = format!("{icon} {message}");
        Self::emit(pb, &line);
    }
}

/// Format a byte count into a human-readable string (e.g. `412.5 MB`, `1.84 GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Format an elapsed duration cleanly (e.g. `120ms`, `4.2s`, `1m 12s`).
pub fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs_f64();
    if secs < 1.0 {
        format!("{}ms", duration.as_millis())
    } else if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let total_secs = duration.as_secs();
        let mins = total_secs / 60;
        let rem = total_secs % 60;
        format!("{mins}m {rem}s")
    }
}
