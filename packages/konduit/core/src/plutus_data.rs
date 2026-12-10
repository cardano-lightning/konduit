//! Helpers for `TryFrom<PlutusData>`: each fails with a [`DataError`] naming the type decoded.

use crate::DataError;
use cardano_sdk::PlutusData;

pub(crate) fn kind(of: &'static str, expected: &'static str) -> DataError {
    DataError::Kind { of, expected }
}

pub(crate) fn uint(data: &PlutusData<'_>, of: &'static str) -> Result<u64, DataError> {
    data.as_integer().ok_or(kind(of, "integer"))
}

pub(crate) fn bytes<'a>(data: &'a PlutusData<'a>, of: &'static str) -> Result<&'a [u8], DataError> {
    data.as_bytes().ok_or(kind(of, "bytes"))
}

pub(crate) fn array<const N: usize>(
    data: &PlutusData<'_>,
    of: &'static str,
) -> Result<[u8; N], DataError> {
    let bytes = bytes(data, of)?;
    <[u8; N]>::try_from(bytes).map_err(|_| DataError::Length {
        of,
        expected: N,
        found: bytes.len(),
    })
}

pub(crate) fn list<'a>(
    data: &'a PlutusData<'a>,
    of: &'static str,
) -> Result<Vec<PlutusData<'a>>, DataError> {
    Ok(data.as_list().ok_or(kind(of, "list"))?.collect())
}

/// Exactly `N` items, as the fields of `of`.
pub(crate) fn fields<'a, const N: usize>(
    items: Vec<PlutusData<'a>>,
    of: &'static str,
) -> Result<[PlutusData<'a>; N], DataError> {
    <[PlutusData<'a>; N]>::try_from(items).map_err(|items| DataError::Fields {
        of,
        expected: N,
        found: items.len(),
    })
}

/// A list of exactly `N` items, as the fields of `of`.
pub(crate) fn record<'a, const N: usize>(
    data: &'a PlutusData<'a>,
    of: &'static str,
) -> Result<[PlutusData<'a>; N], DataError> {
    fields(list(data, of)?, of)
}

/// A constructor's index and fields.
pub(crate) fn constr<'a>(
    data: &'a PlutusData<'a>,
    of: &'static str,
) -> Result<(u64, Vec<PlutusData<'a>>), DataError> {
    let (index, fields) = data.as_constr().ok_or(kind(of, "constr"))?;
    Ok((index, fields.collect()))
}

/// Every item of a list, decoded by `decode`.
pub(crate) fn items<'a, T>(
    data: &'a PlutusData<'a>,
    of: &'static str,
    decode: impl Fn(&PlutusData<'_>) -> Result<T, DataError>,
) -> Result<Vec<T>, DataError> {
    list(data, of)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            decode(item).map_err(|error| DataError::Item {
                index,
                error: Box::new(error),
            })
        })
        .collect()
}
