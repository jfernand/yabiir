//! Property tests of the key encoding: byte order is logical order, for every
//! key type and tuples of them; a prefix selects exactly its extensions;
//! decoding round-trips; and decoding arbitrary bytes fails cleanly, never
//! panics, and accepts only canonical encodings.
//!
//! The strategies draw from small alphabets heavy in the bytes the encoding
//! treats specially (`00`, `01`, `FF`), so equal components, strings that
//! are prefixes of each other, and escapes next to terminators come up
//! constantly.

use std::fmt::Debug;
use std::ops::RangeBounds;

use proptest::prelude::*;
use yabiir_tables::{Key, KeyPart, KeyPrefix, prefix};

fn bytes() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(
        prop_oneof![
            Just(0x00u8),
            Just(0x01),
            Just(0x02),
            Just(0xfe),
            Just(0xff),
            any::<u8>(),
        ],
        0..6,
    )
}

fn string() -> impl Strategy<Value = String> {
    "[\\x00\\x01ab\u{7f}\u{ff}é]{0,5}"
}

fn u32s() -> impl Strategy<Value = u32> {
    prop_oneof![Just(0), Just(1), Just(0xff), Just(u32::MAX), any::<u32>()]
}

fn u64s() -> impl Strategy<Value = u64> {
    prop_oneof![Just(0), Just(1), Just(0xff), Just(u64::MAX), any::<u64>()]
}

fn i64s() -> impl Strategy<Value = i64> {
    prop_oneof![
        Just(0),
        Just(-1),
        Just(1),
        Just(i64::MIN),
        Just(i64::MAX),
        -3..3i64,
        any::<i64>()
    ]
}

fn assert_order<K: Key + Ord + Debug>(a: &K, b: &K) {
    assert_eq!(
        a.to_bytes()
            .cmp(&b.to_bytes()),
        a.cmp(b),
        "{a:?} vs {b:?}"
    );
}

fn assert_round_trip<K: Key + PartialEq + Debug>(k: &K) {
    assert_eq!(K::from_bytes(&k.to_bytes()).as_ref(), Ok(k));
}

/// Decoding arbitrary bytes as `K` returns, and when it accepts them they
/// are exactly the encoding of what it returned.
fn assert_decodes_cleanly<K: Key + Debug>(input: &[u8]) {
    if let Ok(k) = K::from_bytes(input) {
        assert_eq!(k.to_bytes(), input, "{k:?} has another encoding");
    }
}

fn in_range(p: &KeyPrefix, key: &[u8]) -> bool {
    let (start, end) = p.range();
    (
        start
            .as_ref()
            .map(Vec::as_slice),
        end.as_ref()
            .map(Vec::as_slice),
    )
        .contains(key)
}

type Wide = (u64, String, Vec<u8>, i64, u32);

fn wide() -> impl Strategy<Value = Wide> {
    (u64s(), string(), bytes(), i64s(), u32s())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn byte_order_is_logical_order_for_scalars(
        (a, b) in (u32s(), u32s()),
        (c, d) in (u64s(), u64s()),
        (e, f) in (i64s(), i64s()),
        (g, h) in (string(), string()),
        (i, j) in (bytes(), bytes()),
    ) {
        assert_order(&a, &b);
        assert_order(&c, &d);
        assert_order(&e, &f);
        assert_order(&g, &h);
        assert_order(&i, &j);
    }

    #[test]
    fn byte_order_is_logical_order_for_tuples(
        (a, b) in ((string(), u32s()), (string(), u32s())),
        (c, d) in ((bytes(), string(), i64s()), (bytes(), string(), i64s())),
        (e, f) in (wide(), wide()),
    ) {
        assert_order(&a, &b);
        assert_order(&c, &d);
        assert_order(&e, &f);
    }

    #[test]
    fn byte_order_is_logical_order_for_tuples_sharing_a_start(
        k in wide(),
        tail in (bytes(), i64s(), u32s()),
    ) {
        // The same first two components, so the comparison is decided
        // after a string's terminator.
        let other = (k.0, k.1.clone(), tail.0, tail.1, tail.2);
        assert_order(&k, &other);
    }

    #[test]
    fn decoding_round_trips(k in wide(), s in string(), b in bytes(), n in i64s()) {
        assert_round_trip(&k);
        assert_round_trip(&(s.clone(), b.clone()));
        assert_round_trip(&((s, n), b));
        assert_round_trip(&n);
        assert_round_trip(&());
    }

    #[test]
    fn a_prefix_selects_exactly_its_extensions(k in wide(), t in wide(), same in 0..=5usize) {
        // Make `t` share the first `same` components of `k`, so matches are
        // common rather than a coincidence.
        let t = (
            if same > 0 { k.0 } else { t.0 },
            if same > 1 { k.1.clone() } else { t.1 },
            if same > 2 { k.2.clone() } else { t.2 },
            if same > 3 { k.3 } else { t.3 },
            if same > 4 { k.4 } else { t.4 },
        );
        let prefixes = [
            (prefix!(), true),
            (prefix!(k.0), t.0 == k.0),
            (prefix!(k.0, k.1), (t.0, &t.1) == (k.0, &k.1)),
            (prefix!(k.0, k.1, k.2), (t.0, &t.1, &t.2) == (k.0, &k.1, &k.2)),
            (prefix!(k.0, k.1, k.2, k.3), (t.0, &t.1, &t.2, t.3) == (k.0, &k.1, &k.2, k.3)),
            (prefix!(k.0, k.1, k.2, k.3, k.4), t == k),
        ];
        let key = k.to_bytes();
        let probe = t.to_bytes();
        for (p, extends) in &prefixes {
            // A key's own prefix contains it and sorts before it.
            prop_assert!(p.as_bytes() <= key.as_slice());
            prop_assert!(p.matches(&key));
            prop_assert!(in_range(p, &key));
            prop_assert_eq!(p.matches(&probe), *extends, "{:?} {:?}", p, t);
            prop_assert_eq!(in_range(p, &probe), *extends, "{:?} {:?}", p, t);
        }
    }

    #[test]
    fn a_prefix_of_borrowed_parts_equals_one_of_owned_parts(s in string(), b in bytes(), n in u32s()) {
        let mut built = KeyPrefix::empty();
        built.push(s.as_str()).push(b.as_slice()).push(&n);
        prop_assert_eq!(&built, &prefix!(s, b, n));
        let mut whole = Vec::new();
        (s, b, n).encode(&mut whole);
        prop_assert_eq!(built.as_bytes(), whole.as_slice());
    }

    #[test]
    fn decoding_garbage_fails_without_panicking(input in prop::collection::vec(
        prop_oneof![Just(0x00u8), Just(0x01), Just(0xff), Just(b'a'), Just(0xc3), any::<u8>()],
        0..24,
    )) {
        assert_decodes_cleanly::<u32>(&input);
        assert_decodes_cleanly::<u64>(&input);
        assert_decodes_cleanly::<i64>(&input);
        assert_decodes_cleanly::<String>(&input);
        assert_decodes_cleanly::<Vec<u8>>(&input);
        assert_decodes_cleanly::<()>(&input);
        assert_decodes_cleanly::<(String, u32)>(&input);
        assert_decodes_cleanly::<(Vec<u8>, String, i64)>(&input);
        assert_decodes_cleanly::<Wide>(&input);
    }
}
