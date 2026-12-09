//! The crate's error type.

/// What can go wrong reading or folding a recorded run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A recorded body is not the shape its format promises.
    #[error("malformed {format} body: {what}")]
    Malformed {
        /// The wire format being read.
        format: &'static str,
        /// What was missing or wrong.
        what: String,
    },
    /// A file could not be read.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: std::path::PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// A file is not valid JSON.
    #[error("{}: {source}", path.display())]
    Json {
        /// The file.
        path: std::path::PathBuf,
        /// Where and why parsing failed.
        source: serde_json::Error,
    },
    /// The database refused a read or a write.
    #[error(transparent)]
    Store(#[from] dr_strange_core::Error),
    /// A normalisation rule's pattern does not compile.
    #[error("normalisation pattern `{pattern}`: {source}")]
    Pattern {
        /// The pattern as written.
        pattern: String,
        /// Why it was refused.
        source: regex::Error,
    },
}

/// The crate's result type.
pub type Result<T> = std::result::Result<T, Error>;
