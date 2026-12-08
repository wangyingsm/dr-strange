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
