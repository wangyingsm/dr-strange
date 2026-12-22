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
    /// A new run's name is already on the plane, so the call was not recorded.
    #[error("run `{0}` is already on the plane; this call was not recorded")]
    RunTaken(String),
    /// No runs have been imported into the plane asked about.
    #[error("no plane `{0}`: import runs into it with `drsg replay import <export> --apply`")]
    NoRuns(String),
    /// The database refused a read or a write.
    #[error(transparent)]
    Store(#[from] dr_strange_core::Error),
    /// A `[[replay.check]]` cannot be used as written.
    #[error("check `{name}`: {what}")]
    Check {
        /// The check's name, as written.
        name: String,
        /// What is wrong with it.
        what: String,
    },
    /// A `compare` side is not a selector.
    #[error("selector: {0}")]
    Selector(String),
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
