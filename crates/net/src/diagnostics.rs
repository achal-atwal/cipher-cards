//! Diagnostics for apps (feature `diagnostics`): the `tracing` events of this crate,
//! libp2p and the app, written to a log file. Logging is off unless an app calls
//! [`log_to_file`] (its `--log <file>` flag), so nothing is written to disk by default.
//!
//! Events follow the redaction rule (`CONTEXT.md`): peer ids, seats, log positions, kinds
//! of input and errors only; never cards, keys, seeds, shares or decrypted values.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tracing_subscriber::EnvFilter;

/// The filter when `RUST_LOG` is unset: this crate's and libp2p's notable events, without
/// per-entry or per-connection detail.
pub const DEFAULT_FILTER: &str = "info";

/// Why logging could not start.
#[derive(Debug, thiserror::Error)]
pub enum DiagnosticsError {
    /// `RUST_LOG` is not a filter.
    #[error("RUST_LOG is not a log filter: {0}")]
    Filter(String),
    /// The log file cannot be opened for appending.
    #[error("cannot open the log file {path}: {source}")]
    Open {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// A global subscriber is already installed.
    #[error("logging is already on")]
    AlreadyOn,
}

/// The filter for `rust_log` (the `RUST_LOG` value; [`DEFAULT_FILTER`] if unset or empty),
/// in [`EnvFilter`] syntax: `info`, `cipher_cards_net=debug,libp2p=warn`, ….
pub fn filter(rust_log: Option<&str>) -> Result<EnvFilter, DiagnosticsError> {
    let directives = rust_log
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_FILTER);
    EnvFilter::try_new(directives).map_err(|e| DiagnosticsError::Filter(e.to_string()))
}

/// Appends every event passing `rust_log` (the `RUST_LOG` value, see [`filter`]) to
/// `path`, created if missing, as plain text (no colours), from now on and for the rest of
/// the process.
pub fn log_to_file(path: &Path, rust_log: Option<&str>) -> Result<(), DiagnosticsError> {
    let filter = filter(rust_log)?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| DiagnosticsError::Open {
            path: path.to_owned(),
            source,
        })?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(Mutex::new(file))
        .try_init()
        .map_err(|_| DiagnosticsError::AlreadyOn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_defaults_to_info_and_refuses_garbage() {
        assert_eq!(filter(None).unwrap().to_string(), DEFAULT_FILTER);
        assert_eq!(filter(Some("  ")).unwrap().to_string(), DEFAULT_FILTER);
        let custom = filter(Some("cipher_cards_net=trace,libp2p=warn")).unwrap();
        assert!(custom.to_string().contains("cipher_cards_net=trace"));
        assert!(matches!(
            filter(Some("cipher_cards_net=loud")),
            Err(DiagnosticsError::Filter(_))
        ));
    }

    #[test]
    fn a_log_file_that_cannot_be_opened_is_an_error() {
        let dir = std::env::temp_dir().join("cipher-cards-no-such-dir-for-logs");
        let error = log_to_file(&dir.join("sub").join("x.log"), None).unwrap_err();
        assert!(matches!(error, DiagnosticsError::Open { .. }));
    }
}
