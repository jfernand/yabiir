//! Value codecs: how a table's values become the bytes yabiir stores.
//!
//! A stored value is one header byte, then the payload:
//!
//! ```text
//! header   bit 0: the payload is lz4-compressed; bits 1-7: reserved, zero
//! payload  the value in the table's format (JSON, postcard or raw bytes),
//!          or, with bit 0 set, the format's bytes' length as a u32
//!          little-endian, then their lz4 block
//! ```
//!
//! A value is compressed when its codec asks for lz4, its payload is at
//! least the codec's `min_size`, and the compressed form is smaller; the
//! header records the choice per value, so a codec's `min_size` can change
//! without rewriting anything, and an incompressible value is stored as it
//! is, one byte longer. A reserved bit set is an error, so a later stage
//! (encryption is the obvious one) can't be misread by this version.
//!
//! Decoding never panics, whatever the bytes: a damaged header, a cut-short
//! or corrupt lz4 block, a length that doesn't match, or a payload the format
//! rejects all return [`Error::ValueDecode`].

use std::borrow::Cow;
use std::marker::PhantomData;

use crate::error::{Error, Result};

/// Header bit 0: the payload is lz4-compressed.
const LZ4: u8 = 0b0000_0001;

/// Which format a codec writes values in: what a catalog records to notice a
/// table reopened with a different one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Serde {
    /// [`Json`].
    Json,
    /// `Postcard` (the `postcard` feature).
    Postcard,
    /// [`Raw`].
    Raw,
}

/// Whether a codec compresses values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Compress {
    /// Never.
    #[default]
    None,
    /// With lz4, a value whose payload is at least `min_size` bytes, if that
    /// makes it smaller.
    #[cfg(feature = "lz4")]
    Lz4 { min_size: usize },
}

/// A codec described as data: what a [`Codec`] writes, for a catalog to
/// record and compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueCodec {
    pub serde: Serde,
    pub compress: Compress,
}

/// A format: a marker type naming how values are serialized.
pub trait FormatId {
    /// The format, as data.
    const SERDE: Serde;
}

/// A format that can write values of type `V` and read them back.
pub trait Format<V>: FormatId {
    /// Append `value`'s serialization to `out`.
    fn serialize(value: &V, out: &mut Vec<u8>) -> Result<()>;
    /// The value serialized in all of `payload`.
    fn deserialize(payload: &[u8]) -> Result<V>;
}

/// Bytes stored as they are: for values that are already bytes, such as a
/// message body.
#[derive(Clone, Copy, Debug)]
pub struct Raw;

impl FormatId for Raw {
    const SERDE: Serde = Serde::Raw;
}

impl Format<Vec<u8>> for Raw {
    fn serialize(value: &Vec<u8>, out: &mut Vec<u8>) -> Result<()> {
        out.extend_from_slice(value);
        Ok(())
    }

    fn deserialize(payload: &[u8]) -> Result<Vec<u8>> {
        Ok(payload.to_vec())
    }
}

/// JSON, through `serde_json`: readable in a dump, and tolerant of fields
/// added later (with `#[serde(default)]`).
#[cfg(feature = "json")]
#[derive(Clone, Copy, Debug)]
pub struct Json;

#[cfg(feature = "json")]
impl FormatId for Json {
    const SERDE: Serde = Serde::Json;
}

#[cfg(feature = "json")]
impl<V: serde::Serialize + serde::de::DeserializeOwned> Format<V> for Json {
    fn serialize(value: &V, out: &mut Vec<u8>) -> Result<()> {
        serde_json::to_writer(out, value).map_err(|e| Error::ValueEncode(e.to_string()))
    }

    fn deserialize(payload: &[u8]) -> Result<V> {
        serde_json::from_slice(payload).map_err(|e| Error::ValueDecode(format!("json: {e}")))
    }
}

/// Postcard: compact binary, for small records whose shape is fixed (it has
/// no field names, so a changed struct needs a new table version).
#[cfg(feature = "postcard")]
#[derive(Clone, Copy, Debug)]
pub struct Postcard;

#[cfg(feature = "postcard")]
impl FormatId for Postcard {
    const SERDE: Serde = Serde::Postcard;
}

#[cfg(feature = "postcard")]
impl<V: serde::Serialize + serde::de::DeserializeOwned> Format<V> for Postcard {
    fn serialize(value: &V, out: &mut Vec<u8>) -> Result<()> {
        // `to_extend` appends to `out` in place, after the header.
        postcard::to_extend(value, std::mem::take(out))
            .map(|written| *out = written)
            .map_err(|e| Error::ValueEncode(e.to_string()))
    }

    fn deserialize(payload: &[u8]) -> Result<V> {
        match postcard::take_from_bytes(payload) {
            Ok((value, [])) => Ok(value),
            Ok(_) => Err(Error::ValueDecode(
                "postcard: bytes left over after the value".into(),
            )),
            Err(e) => Err(Error::ValueDecode(format!("postcard: {e}"))),
        }
    }
}

/// A codec: a [`Format`] `F`, chosen by type, and a [`Compress`] setting.
pub struct Codec<F> {
    compress: Compress,
    format: PhantomData<fn() -> F>,
}

// Not derived: those would require `F: Clone` and so on of a marker type.
impl<F> Clone for Codec<F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<F> Copy for Codec<F> {}

impl<F> std::fmt::Debug for Codec<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Codec")
            .field("format", &std::any::type_name::<F>())
            .field("compress", &self.compress)
            .finish()
    }
}

impl<F: FormatId> Codec<F> {
    /// A codec writing format `F`, compressing as `compress` says.
    pub const fn new(compress: Compress) -> Self {
        Self {
            compress,
            format: PhantomData,
        }
    }

    /// This codec as data.
    pub const fn describe(&self) -> ValueCodec {
        ValueCodec {
            serde: F::SERDE,
            compress: self.compress,
        }
    }

    /// The bytes to store for `value`: a header and the payload.
    pub fn encode<V>(&self, value: &V) -> Result<Vec<u8>>
    where
        F: Format<V>,
    {
        let mut stored = vec![0];
        F::serialize(value, &mut stored)?;
        Ok(compress(self.compress, stored))
    }

    /// The value stored in `stored`, as [`encode`](Self::encode) wrote it.
    pub fn decode<V>(&self, stored: &[u8]) -> Result<V>
    where
        F: Format<V>,
    {
        F::deserialize(&payload(stored)?)
    }
}

/// `stored`, a plain header and payload, compressed if `how` asks for it and
/// it pays.
fn compress(how: Compress, stored: Vec<u8>) -> Vec<u8> {
    match how {
        Compress::None => stored,
        #[cfg(feature = "lz4")]
        Compress::Lz4 { min_size } => {
            let plain = &stored[1..];
            let Ok(len) = u32::try_from(plain.len()) else {
                return stored;
            };
            if plain.len() < min_size {
                return stored;
            }
            let block = lz4_flex::block::compress(plain);
            if 1 + 4 + block.len() >= stored.len() {
                return stored;
            }
            let mut out = Vec::with_capacity(1 + 4 + block.len());
            out.push(LZ4);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&block);
            out
        }
    }
}

/// The payload of a stored value, decompressed if its header says so.
/// Independent of the format: an inspection tool can read any table's
/// payloads with it.
pub fn payload(stored: &[u8]) -> Result<Cow<'_, [u8]>> {
    let (&header, rest) = stored
        .split_first()
        .ok_or_else(|| Error::ValueDecode("an empty value has no header".into()))?;
    if header & !LZ4 != 0 {
        return Err(Error::ValueDecode(format!(
            "header {header:#04x} has reserved bits set"
        )));
    }
    if header & LZ4 == 0 {
        return Ok(Cow::Borrowed(rest));
    }
    decompress(rest).map(Cow::Owned)
}

/// lz4 can't shrink data by more than about 255 to 1 (a match's length
/// costs one byte per 255); a length claiming more is corrupt, and is
/// refused before anything that size is allocated.
#[cfg(feature = "lz4")]
const MAX_RATIO: usize = 255;

#[cfg(feature = "lz4")]
fn decompress(rest: &[u8]) -> Result<Vec<u8>> {
    let corrupt = |why: &str| Error::ValueDecode(format!("lz4: {why}"));
    let (len, block) = rest
        .split_first_chunk::<4>()
        .ok_or_else(|| corrupt("the length is cut short"))?;
    let len = u32::from_le_bytes(*len) as usize;
    if len
        > block
            .len()
            .saturating_mul(MAX_RATIO)
            .saturating_add(16)
    {
        return Err(corrupt("the length is larger than the block can hold"));
    }
    let plain = lz4_flex::block::decompress(block, len).map_err(|e| corrupt(&e.to_string()))?;
    if plain.len() != len {
        return Err(corrupt("the block's length doesn't match the header's"));
    }
    Ok(plain)
}

#[cfg(not(feature = "lz4"))]
fn decompress(_rest: &[u8]) -> Result<Vec<u8>> {
    Err(Error::ValueDecode(
        "the value is lz4-compressed, and the lz4 feature is off".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_value_is_a_zero_header_and_the_payload() {
        let codec = Codec::<Raw>::new(Compress::None);
        assert_eq!(
            codec
                .encode(&b"abc".to_vec())
                .unwrap(),
            [0, b'a', b'b', b'c']
        );
        assert_eq!(
            codec
                .decode::<Vec<u8>>(&[0, b'a'])
                .unwrap(),
            b"a"
        );
        assert!(
            codec
                .decode::<Vec<u8>>(&[0])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn damaged_headers_are_errors() {
        let codec = Codec::<Raw>::new(Compress::None);
        assert!(
            codec
                .decode(&[])
                .is_err()
        );
        assert!(
            codec
                .decode(&[0b10, b'a'])
                .is_err()
        );
        assert!(
            codec
                .decode(&[0x80])
                .is_err()
        );
    }

    #[test]
    fn describe_names_the_format_and_compression() {
        assert_eq!(
            Codec::<Raw>::new(Compress::None).describe(),
            ValueCodec {
                serde: Serde::Raw,
                compress: Compress::None
            }
        );
    }

    #[cfg(feature = "lz4")]
    #[test]
    fn a_compressible_value_above_min_size_is_compressed() {
        let codec = Codec::<Raw>::new(Compress::Lz4 { min_size: 64 });
        let value = vec![b'x'; 1000];
        let stored = codec
            .encode(&value)
            .unwrap();
        assert_eq!(stored[0], LZ4);
        assert_eq!(stored[1..5], 1000u32.to_le_bytes());
        assert!(stored.len() < 100, "{}", stored.len());
        assert_eq!(
            codec
                .decode::<Vec<u8>>(&stored)
                .unwrap(),
            value
        );
        // Below the minimum it stays plain, however compressible.
        let small = vec![b'x'; 63];
        assert_eq!(
            codec
                .encode(&small)
                .unwrap()[0],
            0
        );
    }

    #[cfg(feature = "lz4")]
    #[test]
    fn a_length_lz4_could_not_reach_is_refused_without_allocating_it() {
        let codec = Codec::<Raw>::new(Compress::None);
        let mut stored = vec![LZ4];
        stored.extend_from_slice(&u32::MAX.to_le_bytes());
        stored.extend_from_slice(&[0x1f, b'x', 1, 0]);
        assert!(matches!(codec.decode(&stored), Err(Error::ValueDecode(_))));
    }

    #[cfg(feature = "lz4")]
    #[test]
    fn a_length_that_disagrees_with_the_block_is_an_error() {
        let codec = Codec::<Raw>::new(Compress::Lz4 { min_size: 0 });
        let mut stored = codec
            .encode(&vec![b'y'; 500])
            .unwrap();
        assert_eq!(stored[0], LZ4);
        stored[1..5].copy_from_slice(&400u32.to_le_bytes());
        assert!(
            codec
                .decode(&stored)
                .is_err()
        );
        stored[1..5].copy_from_slice(&600u32.to_le_bytes());
        assert!(
            codec
                .decode(&stored)
                .is_err()
        );
    }

    #[cfg(not(feature = "lz4"))]
    #[test]
    fn a_compressed_value_without_the_lz4_feature_is_an_error() {
        let codec = Codec::<Raw>::new(Compress::None);
        assert!(
            codec
                .decode(&[LZ4, 1, 0, 0, 0, 0x10, b'a'])
                .is_err()
        );
    }
}
