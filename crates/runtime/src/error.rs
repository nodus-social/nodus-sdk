//! Errors crossing the SDK boundary.
//!
//! Cache failures are not defined here: they belong to `nodus-persist`, and this
//! crate only wraps them so a view handles one error type.

use core::fmt;

pub use nodus_persist::PersistenceError;

/// Why an SDK operation failed.
///
/// The instance's own error type is carried unchanged so a caller can inspect
/// the transport failure without the SDK translating it into a shared enum.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SdkError<I> {
    /// The instance rejected or failed the request.
    #[error("instance request failed: {0:?}")]
    Instance(I),
    /// Cached state could not be read or written.
    #[error(transparent)]
    Persistence(#[from] nodus_persist::PersistenceError),
    /// The operation needs a signed-in session and there is none.
    #[error("not signed in")]
    NotSignedIn,
}

impl<I: fmt::Debug> SdkError<I> {
    /// The instance error, when this is one.
    #[must_use]
    pub fn instance(&self) -> Option<&I> {
        match self {
            Self::Instance(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_failures_carry_the_transport_error() {
        let error: SdkError<&str> = SdkError::Instance("down");
        assert_eq!(error.instance(), Some(&"down"));

        let persistence = SdkError::<&str>::Persistence(PersistenceError::Serde("bad".to_owned()));
        assert_eq!(persistence.instance(), None);
    }
}
