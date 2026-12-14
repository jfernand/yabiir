//! Property tests of the value codecs: every format round-trips with and
//! without compression; compression happens exactly when it is asked for,
//! the value is big enough, and it pays, so incompressible values are stored
//! plain; and decoding arbitrary or damaged bytes returns an error, never a
//! panic.

use proptest::prelude::*;
use yabiir_tables::{Codec, Compress, Error, Format, Raw};

/// Every compression setting worth trying: none, always, and above a size.
fn compressions() -> Vec<Compress> {
    #[allow(unused_mut)]
    let mut all = vec![Compress::None];
    #[cfg(feature = "lz4")]
    all.extend([
        Compress::Lz4 { min_size: 0 },
        Compress::Lz4 { min_size: 64 },
    ]);
    all
}

/// Values that compress well (long runs of few bytes) or not at all
/// (random bytes), of every size around the thresholds.
fn bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..300),
        prop::collection::vec(prop_oneof![Just(b'a'), Just(b'b')], 0..2000),
        (any::<u8>(), 0..5000usize).prop_map(|(b, n)| vec![b; n]),
    ]
}

/// What a decoder must do with arbitrary bytes: return, never panic.
fn decode_garbage<F: Format<V>, V>(stored: &[u8]) {
    for compress in compressions() {
        let _ = Codec::<F>::new(compress).decode::<V>(stored);
    }
}

/// Encode with every setting, check the round-trip and the header's choice,
/// and that damaging the stored bytes never panics the decoder.
fn check<F: Format<V>, V: PartialEq + std::fmt::Debug>(
    value: &V,
    damage: &[(usize, u8)],
    cut: usize,
) {
    for compress in compressions() {
        let codec = Codec::<F>::new(compress);
        let stored = codec
            .encode(value)
            .unwrap();
        assert_eq!(
            &codec
                .decode::<V>(&stored)
                .unwrap(),
            value
        );
        let plain = Codec::<F>::new(Compress::None)
            .encode(value)
            .unwrap();
        assert_eq!(plain[0], 0);
        match stored[0] {
            0 => assert_eq!(stored, plain),
            1 => {
                // Compressed only when asked, past the minimum, and smaller.
                #[cfg(feature = "lz4")]
                let Compress::Lz4 { min_size } = compress else {
                    panic!("compressed without being asked")
                };
                #[cfg(feature = "lz4")]
                assert!(plain.len() > min_size);
                assert!(stored.len() < plain.len());
            }
            h => panic!("header {h:#04x}"),
        }
        let mut damaged = stored.clone();
        for &(at, xor) in damage {
            let len = damaged.len();
            damaged[at % len] ^= xor;
        }
        let _ = codec.decode::<V>(&damaged);
        let _ = codec.decode::<V>(&stored[..cut % (stored.len() + 1)]);
    }
}

fn damage() -> impl Strategy<Value = Vec<(usize, u8)>> {
    prop::collection::vec((any::<usize>(), 1..=255u8), 1..4)
}

#[cfg(any(feature = "json", feature = "postcard"))]
mod record {
    use serde::{Deserialize, Serialize};

    use super::*;

    /// A record shaped like a cached message's envelope.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    pub struct Envelope {
        pub uid: u32,
        pub subject: String,
        pub from: Vec<String>,
        pub date: i64,
        pub flags: Vec<u8>,
        pub size: Option<u64>,
    }

    pub fn envelope() -> impl Strategy<Value = Envelope> {
        (
            any::<u32>(),
            prop_oneof![".{0,40}", "(Re: ){0,30}[a-z ]{0,200}"],
            prop::collection::vec("[a-z@.\0]{0,20}", 0..4),
            any::<i64>(),
            prop::collection::vec(any::<u8>(), 0..6),
            any::<Option<u64>>(),
        )
            .prop_map(|(uid, subject, from, date, flags, size)| Envelope {
                uid,
                subject,
                from,
                date,
                flags,
                size,
            })
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn raw_values_round_trip(value in bytes(), damage in damage(), cut in any::<usize>()) {
        check::<Raw, _>(&value, &damage, cut);
    }

    #[test]
    fn decoding_garbage_fails_without_panicking(stored in prop_oneof![
        prop::collection::vec(any::<u8>(), 0..64),
        // A compressed header, and some length, then anything.
        (any::<u32>(), prop::collection::vec(any::<u8>(), 0..64)).prop_map(|(len, rest)| {
            let mut v = vec![1];
            v.extend_from_slice(&len.to_le_bytes());
            v.extend(rest);
            v
        }),
    ]) {
        decode_garbage::<Raw, Vec<u8>>(&stored);
        #[cfg(feature = "json")]
        decode_garbage::<yabiir_tables::Json, record::Envelope>(&stored);
        #[cfg(feature = "postcard")]
        decode_garbage::<yabiir_tables::Postcard, record::Envelope>(&stored);
        #[cfg(feature = "postcard")]
        decode_garbage::<yabiir_tables::Postcard, Vec<String>>(&stored);
    }
}

#[cfg(feature = "json")]
proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn json_values_round_trip(value in record::envelope(), damage in damage(), cut in any::<usize>()) {
        check::<yabiir_tables::Json, _>(&value, &damage, cut);
    }
}

#[cfg(feature = "postcard")]
proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn postcard_values_round_trip(value in record::envelope(), damage in damage(), cut in any::<usize>()) {
        check::<yabiir_tables::Postcard, _>(&value, &damage, cut);
    }
}

#[cfg(feature = "lz4")]
#[test]
fn an_incompressible_value_is_stored_plain() {
    // A deterministic pseudo-random sequence: lz4 finds no matches in it.
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let value: Vec<u8> = (0..4096)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let codec = Codec::<Raw>::new(Compress::Lz4 { min_size: 0 });
    let stored = codec
        .encode(&value)
        .unwrap();
    assert_eq!(stored[0], 0);
    assert_eq!(stored.len(), value.len() + 1);
    assert_eq!(
        codec
            .decode(&stored)
            .unwrap(),
        value
    );
}

#[cfg(feature = "postcard")]
#[test]
fn postcard_refuses_bytes_left_over() {
    let codec = Codec::<yabiir_tables::Postcard>::new(Compress::None);
    let mut stored = codec
        .encode(&7u32)
        .unwrap();
    stored.push(0);
    assert!(matches!(
        codec.decode::<u32>(&stored),
        Err(Error::ValueDecode(_))
    ));
}

#[cfg(feature = "json")]
#[test]
fn json_payloads_are_readable_and_the_format_is_described() {
    let codec = Codec::<yabiir_tables::Json>::new(Compress::None);
    assert_eq!(
        codec
            .encode(&vec!["a".to_string(), "b".to_string()])
            .unwrap(),
        b"\0[\"a\",\"b\"]"
    );
    assert_eq!(
        codec
            .describe()
            .serde,
        yabiir_tables::Serde::Json
    );
    assert_eq!(
        <yabiir_tables::Json as yabiir_tables::FormatId>::SERDE,
        yabiir_tables::Serde::Json
    );
}

#[test]
fn a_reserved_header_bit_is_an_error() {
    for header in 2..=255u8 {
        assert!(matches!(
            Codec::<Raw>::new(Compress::None).decode::<Vec<u8>>(&[header, 1, 2, 3]),
            Err(Error::ValueDecode(_))
        ));
    }
}
