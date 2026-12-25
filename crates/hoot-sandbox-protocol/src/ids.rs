use std::fmt;

use serde::{Deserialize, Serialize};

/// The longest job, operation or instance ID.
pub const MAX_ID_LEN: usize = 64;

/// An ID that is empty, too long or has a character outside
/// `A-Z a-z 0-9 - _ . :`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidId {
    pub kind: &'static str,
}

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid {}: use 1 to {MAX_ID_LEN} characters from A-Z, a-z, 0-9, '-', '_', '.' and ':'",
            self.kind
        )
    }
}

impl std::error::Error for InvalidId {}

fn valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident, $kind:literal) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, InvalidId> {
                let value = value.into();
                if valid(&value) {
                    Ok(Self(value))
                } else {
                    Err(InvalidId { kind: $kind })
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidId;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id_type!(
    /// The sandbox job a VM belongs to. The daemon binds to the first job it
    /// sees and refuses every other.
    JobId,
    "job ID"
);
id_type!(
    /// One command, stable across transport retries.
    OperationId,
    "operation ID"
);
id_type!(
    /// One run of the daemon. A new value after a restart tells the host that
    /// earlier operations are gone and must not be replayed.
    InstanceId,
    "instance ID"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_validated_on_the_wire() {
        assert!(OperationId::new("op-1:a.b_c").is_ok());
        assert!(OperationId::new("").is_err());
        assert!(OperationId::new("a b").is_err());
        assert!(OperationId::new("x".repeat(MAX_ID_LEN + 1)).is_err());
        assert!(serde_json::from_str::<JobId>("\"../etc\"").is_err());
        assert_eq!(
            serde_json::from_str::<JobId>("\"job-1\"").unwrap().as_str(),
            "job-1"
        );
    }
}
