use crate::{IndexesError, SquashBodyError};

/// Why `PlutusData` did not decode into a konduit type.
///
/// `of` names the type, or the constructor, being decoded. Errors in a field or a list item are
/// wrapped in [`DataError::Field`] or [`DataError::Item`], so the message reads as a path:
/// `field 1 of Opened: item 3: expected list for Used`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DataError {
    /// The data is not of the kind expected: `constr`, `list`, `integer` or `bytes`.
    #[error("expected {expected} for {of}")]
    Kind {
        of: &'static str,
        expected: &'static str,
    },

    #[error("expected {expected} fields for {of}, found {found}")]
    Fields {
        of: &'static str,
        expected: usize,
        found: usize,
    },

    #[error("expected {expected} bytes for {of}, found {found}")]
    Length {
        of: &'static str,
        expected: usize,
        found: usize,
    },

    #[error("expected constr 0..={max} for {of}, found {found}")]
    Variant {
        of: &'static str,
        max: u64,
        found: u64,
    },

    #[error("invalid indexes: {0}")]
    Indexes(IndexesError),

    #[error("invalid squash body: {0}")]
    SquashBody(SquashBodyError),

    /// Verified types are not decoded: decode the unverified form, then verify it.
    #[error("{of} cannot be decoded as verified")]
    Verified { of: &'static str },

    #[error("field {index} of {of}: {error}")]
    Field {
        of: &'static str,
        index: usize,
        error: Box<DataError>,
    },

    #[error("item {index}: {error}")]
    Item { index: usize, error: Box<DataError> },
}

impl DataError {
    /// Wraps an error in field `index` of `of`: use as `.map_err(DataError::field("Datum", 2))`.
    pub fn field(of: &'static str, index: usize) -> impl FnOnce(DataError) -> DataError {
        move |error| DataError::Field {
            of,
            index,
            error: Box::new(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let e = DataError::field("Opened", 1)(DataError::Item {
            index: 3,
            error: Box::new(DataError::Kind {
                of: "Used",
                expected: "list",
            }),
        });
        assert_eq!(
            e.to_string(),
            "field 1 of Opened: item 3: expected list for Used"
        );
        let e = DataError::Variant {
            of: "Stage",
            max: 2,
            found: 5,
        };
        assert_eq!(e.to_string(), "expected constr 0..=2 for Stage, found 5");
    }
}
