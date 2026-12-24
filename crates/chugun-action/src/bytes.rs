//! Cuts of byte text that have no index, so no cut can miss the text.

/// The bytes before and after the first `mark`. `None` when the text does not hold it.
#[must_use]
pub fn split_once<'a>(text: &'a [u8], mark: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let (before, rest) = text.split_at_checked(memchr::memmem::find(text, mark)?)?;
    Some((before, rest.strip_prefix(mark)?))
}

/// The text with each `mark` replaced. An empty mark names nothing.
#[must_use]
pub fn replace_all(text: &[u8], mark: &[u8], with: &[u8]) -> Vec<u8> {
    if mark.is_empty() {
        return text.to_vec();
    }
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = split_once(rest, mark) {
        out.extend_from_slice(before);
        out.extend_from_slice(with);
        rest = after;
    }
    out.extend_from_slice(rest);
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// The standard library does the same for text.
        #[test]
        fn cuts_agree_with_the_standard_library(text in "[ab;]{0,12}", mark in "[ab;]{1,3}") {
            let cut = split_once(text.as_bytes(), mark.as_bytes());
            let expected = text.split_once(&mark);
            prop_assert_eq!(cut, expected.map(|(a, b)| (a.as_bytes(), b.as_bytes())));
            let replaced = replace_all(text.as_bytes(), mark.as_bytes(), b"xy");
            prop_assert_eq!(replaced, text.replace(&mark, "xy").into_bytes());
        }
    }
}
