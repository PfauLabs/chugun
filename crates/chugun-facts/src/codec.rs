//! Canonical binary encoding. Integers are little endian and fixed width. A sequence and a
//! string carry a `u32` length. A value has one encoding, so `decode(encode(v)) == v` and
//! `encode(decode(b)) == b` whenever the decode succeeds.

use std::fmt;
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    Trailing,
    BadBool,
    BadUtf8,
    BadTag,
    BadMagic,
    BadVersion,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Truncated => "input ends inside a value",
            Self::Trailing => "bytes follow the last value",
            Self::BadBool => "a flag byte is neither 0 nor 1",
            Self::BadUtf8 => "a string is not UTF-8",
            Self::BadTag => "an enum tag is out of range",
            Self::BadMagic => "not a chugun-rx fact file",
            Self::BadVersion => "unknown format version",
        })
    }
}

impl std::error::Error for DecodeError {}

/// A sequence, a string or a table has more entries than a `u32` counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong;

impl fmt::Display for TooLong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a table holds 2^32 entries or more")
    }
}

impl std::error::Error for TooLong {}

impl From<TooLong> for io::Error {
    fn from(e: TooLong) -> Self {
        Self::other(e)
    }
}

/// # Errors
/// Returns an error when `n` does not fit.
pub(crate) fn count32(n: usize) -> Result<u32, TooLong> {
    u32::try_from(n).map_err(|_| TooLong)
}

pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    #[must_use]
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    #[must_use]
    pub fn remaining(&self) -> usize {
        self.bytes.len()
    }

    /// # Errors
    /// Returns `Truncated` when fewer than `n` bytes remain.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let cut = self.bytes.split_at_checked(n);
        let (head, tail) = cut.ok_or(DecodeError::Truncated)?;
        self.bytes = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let cut = self.bytes.split_first_chunk::<N>();
        let (head, tail) = cut.ok_or(DecodeError::Truncated)?;
        self.bytes = tail;
        Ok(*head)
    }
}

pub trait Codec: Sized {
    /// # Errors
    /// Returns an error when a length does not fit its field.
    fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong>;

    /// # Errors
    /// Returns an error when the input is not an encoding of `Self`.
    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError>;
}

/// # Errors
/// Returns an error when a length does not fit its field.
pub fn encode<T: Codec>(value: &T) -> Result<Vec<u8>, TooLong> {
    let mut out = Vec::new();
    value.put(&mut out)?;
    Ok(out)
}

/// # Errors
/// Returns an error when the bytes are not exactly one encoding of `T`.
pub fn decode<T: Codec>(bytes: &[u8]) -> Result<T, DecodeError> {
    let mut reader = Reader::new(bytes);
    let value = T::get(&mut reader)?;
    if reader.remaining() == 0 {
        Ok(value)
    } else {
        Err(DecodeError::Trailing)
    }
}

macro_rules! int_codec {
    ($($t:ty),*) => {$(
        impl Codec for $t {
            fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
                out.extend_from_slice(&self.to_le_bytes());
                Ok(())
            }
            fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok(Self::from_le_bytes(r.array()?))
            }
        }
    )*};
}

int_codec!(u8, u16, u32, u64);

impl Codec for bool {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
        out.push(u8::from(*self));
        Ok(())
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match u8::get(r)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::BadBool),
        }
    }
}

impl Codec for [u8; 32] {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
        out.extend_from_slice(self);
        Ok(())
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.array()
    }
}

impl Codec for String {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
        count32(self.len())?.put(out)?;
        out.extend_from_slice(self.as_bytes());
        Ok(())
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let len = u32::get(r)? as usize;
        let bytes = r.take(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| DecodeError::BadUtf8)
    }
}

impl<T: Codec> Codec for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
        count32(self.len())?.put(out)?;
        self.iter().try_for_each(|item| item.put(out))
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let len = u32::get(r)? as usize;
        // Every element takes at least one byte, so a length above the rest is truncated input.
        if len > r.remaining() {
            return Err(DecodeError::Truncated);
        }
        (0..len).map(|_| T::get(r)).collect()
    }
}

impl<T: Codec> Codec for Option<T> {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), TooLong> {
        match self {
            None => {
                out.push(0);
                Ok(())
            }
            Some(v) => {
                out.push(1);
                v.put(out)
            }
        }
    }

    fn get(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match u8::get(r)? {
            0 => Ok(None),
            1 => Ok(Some(T::get(r)?)),
            _ => Err(DecodeError::BadTag),
        }
    }
}

/// Defines `Codec` for a struct as the encodings of its fields in order.
macro_rules! struct_codec {
    ($name:ident { $($field:ident),* $(,)? }) => {
        impl $crate::codec::Codec for $name {
            fn put(&self, out: &mut Vec<u8>) -> Result<(), $crate::codec::TooLong> {
                $($crate::codec::Codec::put(&self.$field, out)?;)*
                Ok(())
            }
            fn get(r: &mut $crate::codec::Reader<'_>) -> Result<Self, $crate::codec::DecodeError> {
                Ok(Self { $($field: $crate::codec::Codec::get(r)?,)* })
            }
        }
    };
}

pub(crate) use struct_codec;
