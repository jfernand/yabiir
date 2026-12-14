//! Order-preserving keys: values encoded so that comparing the bytes gives
//! the same answer as comparing the values, and a tuple's leading components
//! select one contiguous range of keys.
//!
//! ```text
//! u8, u16,
//! u32, u64     fixed width, big-endian
//! i64          8 bytes big-endian, with the sign bit flipped
//! String       the bytes, each 00 written 00 FF, then 00 01
//! Vec<u8>      as String
//! ()           nothing
//! (A, B, ..)   the components' encodings, one after another (up to 5)
//! ```
//!
//! The string layout is FoundationDB's tuple layer's, with a two-byte
//! terminator. The encoding carries no type tags: a table's key type is
//! fixed, so the decoder knows what comes next. Without tags a component
//! after a string can start with any byte, `FF` included, and a lone `00`
//! terminator would read as the start of an escape; after `00` the decoder
//! here sees either `FF` (an escaped `00`, the string goes on) or `01` (the
//! end), nothing else. It also keeps the order: a string that ends sorts
//! before every longer one with the same start, whose next byte is either
//! above `00`, or `00 FF`, above `00 01`.
//!
//! Every value has exactly one encoding, and decoding accepts only that one,
//! so `encode(decode(b)) == b` for any bytes `b` that decode at all.

use std::ops::Bound;

use crate::error::{Error, Result};

/// A value that can be written as (part of) an order-preserving key. Borrowed
/// forms (`str`, `[u8]`, references) are parts too, so a lookup or a prefix
/// needs no owned copy; only a [`Key`] can be read back.
pub trait KeyPart {
    /// Append this value's encoding to `out`.
    fn encode(&self, out: &mut Vec<u8>);
}

/// A key type: a [`KeyPart`] that can be decoded back. For two keys `a` and
/// `b` of the same type, `a.cmp(&b)` equals the comparison of their
/// encodings.
pub trait Key: KeyPart + Sized {
    /// Read one value from the front of `input`, and advance `input` past
    /// it.
    fn decode(input: &mut &[u8]) -> Result<Self>;

    /// This key's encoding.
    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode(&mut out);
        out
    }

    /// The key encoded in all of `bytes`; bytes left over are an error.
    fn from_bytes(mut bytes: &[u8]) -> Result<Self> {
        let key = Self::decode(&mut bytes)?;
        if bytes.is_empty() {
            Ok(key)
        } else {
            Err(Error::KeyDecode("bytes left over after the key"))
        }
    }
}

impl<T: KeyPart + ?Sized> KeyPart for &T {
    fn encode(&self, out: &mut Vec<u8>) {
        (**self).encode(out);
    }
}

/// The first `N` bytes of `input`, consumed.
fn take<const N: usize>(input: &mut &[u8], what: &'static str) -> Result<[u8; N]> {
    let (head, rest) = input
        .split_first_chunk::<N>()
        .ok_or(Error::KeyDecode(what))?;
    *input = rest;
    Ok(*head)
}

impl KeyPart for u8 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
}

impl Key for u8 {
    fn decode(input: &mut &[u8]) -> Result<Self> {
        take(input, "a u8 is cut short").map(u8::from_be_bytes)
    }
}

impl KeyPart for u16 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_be_bytes());
    }
}

impl Key for u16 {
    fn decode(input: &mut &[u8]) -> Result<Self> {
        take(input, "a u16 is cut short").map(u16::from_be_bytes)
    }
}

impl KeyPart for u32 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_be_bytes());
    }
}

impl Key for u32 {
    fn decode(input: &mut &[u8]) -> Result<Self> {
        take(input, "a u32 is cut short").map(u32::from_be_bytes)
    }
}

impl KeyPart for u64 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_be_bytes());
    }
}

impl Key for u64 {
    fn decode(input: &mut &[u8]) -> Result<Self> {
        take(input, "a u64 is cut short").map(u64::from_be_bytes)
    }
}

const SIGN: u64 = 1 << 63;

impl KeyPart for i64 {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&((*self as u64) ^ SIGN).to_be_bytes());
    }
}

impl Key for i64 {
    fn decode(input: &mut &[u8]) -> Result<Self> {
        take(input, "an i64 is cut short").map(|b| (u64::from_be_bytes(b) ^ SIGN) as i64)
    }
}

/// Append `bytes`, escaped and terminated.
fn encode_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    out.reserve(bytes.len() + 2);
    for &b in bytes {
        out.push(b);
        if b == 0 {
            out.push(0xff);
        }
    }
    out.extend_from_slice(&[0x00, 0x01]);
}

/// Read one escaped, terminated byte string from the front of `input`.
fn decode_bytes(input: &mut &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        match input.get(at) {
            None => return Err(Error::KeyDecode("a string has no terminator")),
            Some(0) => match input.get(at + 1) {
                Some(0xff) => {
                    out.push(0);
                    at += 2;
                }
                Some(0x01) => {
                    *input = &input[at + 2..];
                    return Ok(out);
                }
                Some(_) => return Err(Error::KeyDecode("a string has a bad escape")),
                None => return Err(Error::KeyDecode("a string has no terminator")),
            },
            Some(&b) => {
                out.push(b);
                at += 1;
            }
        }
    }
}

impl KeyPart for [u8] {
    fn encode(&self, out: &mut Vec<u8>) {
        encode_bytes(self, out);
    }
}

impl KeyPart for Vec<u8> {
    fn encode(&self, out: &mut Vec<u8>) {
        encode_bytes(self, out);
    }
}

impl Key for Vec<u8> {
    fn decode(input: &mut &[u8]) -> Result<Self> {
        decode_bytes(input)
    }
}

impl KeyPart for str {
    fn encode(&self, out: &mut Vec<u8>) {
        encode_bytes(self.as_bytes(), out);
    }
}

impl KeyPart for String {
    fn encode(&self, out: &mut Vec<u8>) {
        encode_bytes(self.as_bytes(), out);
    }
}

impl Key for String {
    fn decode(input: &mut &[u8]) -> Result<Self> {
        String::from_utf8(decode_bytes(input)?)
            .map_err(|_| Error::KeyDecode("a string isn't UTF-8"))
    }
}

/// The key of a table with one row.
impl KeyPart for () {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl Key for () {
    fn decode(_input: &mut &[u8]) -> Result<Self> {
        Ok(())
    }
}

macro_rules! tuple_key {
    ($($t:ident $i:tt),+) => {
        impl<$($t: KeyPart),+> KeyPart for ($($t,)+) {
            fn encode(&self, out: &mut Vec<u8>) {
                $(self.$i.encode(out);)+
            }
        }

        impl<$($t: Key),+> Key for ($($t,)+) {
            fn decode(input: &mut &[u8]) -> Result<Self> {
                Ok(($($t::decode(input)?,)+))
            }
        }
    };
}

tuple_key!(A 0);
tuple_key!(A 0, B 1);
tuple_key!(A 0, B 1, C 2);
tuple_key!(A 0, B 1, C 2, D 3);
tuple_key!(A 0, B 1, C 2, D 3, E 4);

/// The encoding of a key's leading components: it selects every key that
/// starts with them. Build one with [`prefix!`](crate::prefix!), or with
/// [`push`](Self::push).
///
/// Because a component's encoding never depends on what follows it, the
/// encoding of `(a, b)` is a prefix of the encoding of every `(a, b, ..)`,
/// and of nothing else of the same type: so the keys a prefix selects are
/// one range, from the prefix itself to just before
/// [its successor](Self::range).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct KeyPrefix(Vec<u8>);

impl KeyPrefix {
    /// The empty prefix, which selects every key.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Append one more component.
    pub fn push(&mut self, part: &(impl KeyPart + ?Sized)) -> &mut Self {
        part.encode(&mut self.0);
        self
    }

    /// The encoded components.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Whether the key encoded in `key` starts with this prefix.
    pub fn matches(&self, key: &[u8]) -> bool {
        key.starts_with(&self.0)
    }

    /// The range of encoded keys this prefix selects: from the prefix itself
    /// (included) to the least byte string above every extension of it
    /// (excluded), or unbounded if there is none (an empty prefix, or one of
    /// all `FF` bytes).
    pub fn range(&self) -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
        let end = match successor(&self.0) {
            Some(end) => Bound::Excluded(end),
            None => Bound::Unbounded,
        };
        (
            Bound::Included(
                self.0
                    .clone(),
            ),
            end,
        )
    }
}

impl AsRef<[u8]> for KeyPrefix {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// The least byte string greater than every string that starts with
/// `prefix`: drop its trailing `FF`s and add one to the last byte left.
/// `None` if nothing is left, as nothing is above every string then.
pub fn successor(prefix: &[u8]) -> Option<Vec<u8>> {
    let last = prefix
        .iter()
        .rposition(|&b| b != 0xff)?;
    let mut end = prefix[..=last].to_vec();
    end[last] += 1;
    Some(end)
}

/// A [`KeyPrefix`] of the given leading key components, in order:
/// `prefix!(account, mailbox)` selects every `(account, mailbox, ..)` key.
/// Each argument is any [`KeyPart`], borrowed: `prefix!("inbox", 7u32)`.
///
/// The components must have the types of the key's leading components, as
/// the encoding carries no types: `prefix!(7u64)` and `prefix!(7u32)` select
/// different keys.
#[macro_export]
macro_rules! prefix {
    ($($part:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut prefix = $crate::KeyPrefix::empty();
        $(prefix.push(&$part);)*
        prefix
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_fixed_width_big_endian() {
        assert_eq!(0x0102_0304u32.to_bytes(), [1, 2, 3, 4]);
        assert_eq!(1u64.to_bytes(), [0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(0i64.to_bytes(), [0x80, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            (-1i64).to_bytes(),
            [0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]
        );
    }

    #[test]
    fn strings_escape_nul_and_end_with_00_01() {
        assert_eq!(
            "".to_string()
                .to_bytes(),
            [0, 1]
        );
        assert_eq!(
            "a\0b"
                .to_string()
                .to_bytes(),
            [b'a', 0, 0xff, b'b', 0, 1]
        );
        assert_eq!(vec![0xffu8].to_bytes(), [0xff, 0, 1]);
    }

    #[test]
    fn a_string_followed_by_ff_is_not_read_as_an_escape() {
        let key = ("a".to_string(), u32::MAX);
        assert_eq!(key.to_bytes(), [b'a', 0, 1, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(<(String, u32)>::from_bytes(&key.to_bytes()).unwrap(), key);
    }

    #[test]
    fn damaged_keys_are_errors() {
        assert!(u32::from_bytes(&[1, 2, 3]).is_err());
        assert!(u64::from_bytes(&[1; 7]).is_err());
        assert!(i64::from_bytes(&[]).is_err());
        assert!(String::from_bytes(b"abc").is_err());
        assert!(String::from_bytes(&[b'a', 0]).is_err());
        assert!(String::from_bytes(&[b'a', 0, 2]).is_err());
        assert!(String::from_bytes(&[0xc3, 0, 1]).is_err());
        assert!(u32::from_bytes(&[0, 0, 0, 0, 0]).is_err());
        assert!(<()>::from_bytes(&[0]).is_err());
    }

    #[test]
    fn the_successor_skips_trailing_ff() {
        assert_eq!(successor(b""), None);
        assert_eq!(successor(&[0xff, 0xff]), None);
        assert_eq!(successor(&[1, 2]), Some(vec![1, 3]));
        assert_eq!(successor(&[1, 0xff]), Some(vec![2]));
    }

    #[test]
    fn prefix_builds_the_leading_components() {
        let account = "me".to_string();
        let p = prefix!(account, "inbox", 7u32);
        assert_eq!(p.as_bytes(), ("me", "inbox", 7u32).to_bytes_part());
        assert_eq!(prefix!(), KeyPrefix::empty());
        assert_eq!(
            KeyPrefix::empty().range(),
            (Bound::Included(vec![]), Bound::Unbounded)
        );
    }

    trait ToBytesPart {
        fn to_bytes_part(&self) -> Vec<u8>;
    }

    impl<T: KeyPart> ToBytesPart for T {
        fn to_bytes_part(&self) -> Vec<u8> {
            let mut out = Vec::new();
            self.encode(&mut out);
            out
        }
    }
}
