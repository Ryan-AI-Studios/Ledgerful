//! How a log line on standard error looks.

use std::io::IsTerminal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogFormat {
    /// Terminal color codes.
    pub ansi: bool,
    /// Time and module path in front of the message.
    pub detailed: bool,
}

impl LogFormat {
    /// The format for this process. `verbose` asks for the detailed one.
    pub fn detect(verbose: bool) -> Self {
        Self::choose(
            std::io::stderr().is_terminal(),
            // Present with any value, as in `color::init_color_support`.
            std::env::var_os("NO_COLOR").is_some(),
            verbose,
            std::env::var_os("RUST_LOG").is_some_and(|value| !value.is_empty()),
        )
    }

    fn choose(terminal: bool, no_color: bool, verbose: bool, rust_log: bool) -> Self {
        Self {
            ansi: terminal && !no_color,
            detailed: verbose || rust_log,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LogFormat;

    #[test]
    fn color_needs_a_terminal_without_no_color() {
        assert!(LogFormat::choose(true, false, false, false).ansi);
        assert!(!LogFormat::choose(true, true, false, false).ansi);
        assert!(!LogFormat::choose(false, false, false, false).ansi);
        assert!(!LogFormat::choose(false, false, true, true).ansi);
    }

    #[test]
    fn detail_needs_verbose_or_rust_log() {
        assert!(!LogFormat::choose(true, false, false, false).detailed);
        assert!(LogFormat::choose(false, false, true, false).detailed);
        assert!(LogFormat::choose(false, false, false, true).detailed);
    }
}
