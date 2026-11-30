use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

id_type!(
    /// A T3 Code project id.
    ProjectId
);
id_type!(
    /// A T3 Code thread (chat) id.
    ThreadId
);

/// T3 decodes ids and paths with a trimming schema, so `" a"` reaches its handlers as `"a"`.
/// Every string the policy reasons about must already be in that form, or the check and the
/// server would look at different values.
pub fn is_canonical(value: &str) -> bool {
    !value.is_empty() && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrimmed_and_empty_strings_are_not_canonical() {
        assert!(is_canonical("thread-1"));
        for bad in [
            "",
            " t",
            "t ",
            "\tt",
            "t\n",
            "\u{feff}t",
            "t\u{a0}",
            "\u{2003}t",
        ] {
            assert!(!is_canonical(bad), "{bad:?}");
        }
    }
}
