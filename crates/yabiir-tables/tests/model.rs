//! A model test: random sequences of table operations, on two tables with
//! adjacent ids (`0x00ff` and `0x0100`), against a `BTreeMap` per table.
//! After every step both tables hold exactly what their models do, and
//! every query returns what the model's range does.

use std::collections::BTreeMap;
use std::ops::Bound;

use proptest::prelude::*;
use yabiir_tables::{
    Codec, Compress, Db, KeyPrefix, Options, Raw, Schema, Table, TableDef, prefix,
};
use yabiir_testutil::TempDir;

type K = (String, u32);
type V = Vec<u8>;

const A: TableDef<K, V, Raw> = TableDef::new(0x00ff, "a", 1, Codec::new(Compress::None));
const B: TableDef<K, V, Raw> = TableDef::new(0x0100, "b", 1, Codec::new(Compress::None));
const SCHEMA: Schema = Schema::new(&[A.info(), B.info()]);

type Model = BTreeMap<K, V>;

#[derive(Clone, Debug)]
enum Op {
    Put(bool, K, V),
    Delete(bool, K),
    DeletePrefix(bool, String),
    Clear(bool),
    /// (table, key, Some(value) to put, None to delete), atomically.
    Batch(Vec<(bool, K, Option<V>)>),
    Range {
        table: bool,
        start: Bound<K>,
        end: Bound<K>,
        reverse: bool,
        limit: Option<usize>,
    },
    Prefix {
        table: bool,
        prefix: String,
        reverse: bool,
        limit: Option<usize>,
    },
}

fn string() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![Just('\0'), Just('a'), Just('b'), Just('\u{ff}')],
        0..3,
    )
    .prop_map(|cs| {
        cs.into_iter()
            .collect()
    })
}

fn key() -> impl Strategy<Value = K> {
    (
        string(),
        prop_oneof![
            Just(0u32),
            Just(1),
            Just(0xff),
            Just(u32::MAX),
            any::<u32>()
        ],
    )
}

fn bound() -> impl Strategy<Value = Bound<K>> {
    prop_oneof![
        key().prop_map(Bound::Included),
        key().prop_map(Bound::Excluded),
        Just(Bound::Unbounded),
    ]
}

fn op() -> impl Strategy<Value = Op> {
    let value = prop::collection::vec(any::<u8>(), 0..4);
    let limit = prop::option::of(0usize..5);
    prop_oneof![
        6 => (any::<bool>(), key(), value.clone()).prop_map(|(t, k, v)| Op::Put(t, k, v)),
        2 => (any::<bool>(), key()).prop_map(|(t, k)| Op::Delete(t, k)),
        1 => (any::<bool>(), string()).prop_map(|(t, p)| Op::DeletePrefix(t, p)),
        1 => any::<bool>().prop_map(Op::Clear),
        2 => prop::collection::vec((any::<bool>(), key(), prop::option::of(value)), 0..5).prop_map(Op::Batch),
        3 => (any::<bool>(), bound(), bound(), any::<bool>(), limit.clone()).prop_map(
            |(table, start, end, reverse, limit)| Op::Range { table, start, end, reverse, limit }
        ),
        2 => (any::<bool>(), string(), any::<bool>(), limit).prop_map(
            |(table, prefix, reverse, limit)| Op::Prefix { table, prefix, reverse, limit }
        ),
    ]
}

/// The model's entries in a range, ordered and limited like a query.
fn expect<'a>(
    entries: impl DoubleEndedIterator<Item = (&'a K, &'a V)>,
    reverse: bool,
    limit: Option<usize>,
) -> Vec<(K, V)> {
    let entries: Vec<_> = if reverse {
        entries
            .rev()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    } else {
        entries
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    entries
        .into_iter()
        .take(limit.unwrap_or(usize::MAX))
        .collect()
}

/// Whether a range's bounds select nothing (`BTreeMap::range` panics on
/// some of these).
fn is_empty_range(start: &Bound<K>, end: &Bound<K>) -> bool {
    match (start, end) {
        (Bound::Included(s), Bound::Included(e)) => s > e,
        (Bound::Included(s) | Bound::Excluded(s), Bound::Excluded(e))
        | (Bound::Excluded(s), Bound::Included(e)) => s >= e,
        _ => false,
    }
}

fn run(ops: Vec<Op>) {
    let dir = TempDir::new();
    let db = Db::open(&dir, Options::default(), &SCHEMA).unwrap();
    let tables = [
        db.table(&A)
            .unwrap(),
        db.table(&B)
            .unwrap(),
    ];
    let def = |t: bool| if t { &B } else { &A };
    let mut models = [Model::new(), Model::new()];
    for op in ops {
        match op {
            Op::Put(t, k, v) => {
                tables[t as usize]
                    .put(&k, &v)
                    .unwrap();
                models[t as usize].insert(k, v);
            }
            Op::Delete(t, k) => {
                tables[t as usize]
                    .delete(&k)
                    .unwrap();
                models[t as usize].remove(&k);
            }
            Op::DeletePrefix(t, p) => {
                let n = tables[t as usize]
                    .delete_prefix(&prefix!(p))
                    .unwrap();
                let before = models[t as usize].len();
                models[t as usize].retain(|k, _| k.0 != p);
                assert_eq!(n, before - models[t as usize].len());
            }
            Op::Clear(t) => {
                let n = tables[t as usize]
                    .clear()
                    .unwrap();
                assert_eq!(n, models[t as usize].len());
                models[t as usize].clear();
            }
            Op::Batch(writes) => {
                let mut batch = db.batch();
                for (t, k, v) in writes {
                    match v {
                        Some(v) => {
                            batch
                                .put(def(t), &k, &v)
                                .unwrap();
                            models[t as usize].insert(k, v);
                        }
                        None => {
                            batch
                                .delete(def(t), &k)
                                .unwrap();
                            models[t as usize].remove(&k);
                        }
                    }
                }
                batch
                    .commit()
                    .unwrap();
            }
            Op::Range {
                table,
                start,
                end,
                reverse,
                limit,
            } => {
                let model = &models[table as usize];
                let want = if is_empty_range(&start, &end) {
                    vec![]
                } else {
                    expect(model.range((start.clone(), end.clone())), reverse, limit)
                };
                let query = || {
                    let q = tables[table as usize].range((start.clone(), end.clone()));
                    let q = if reverse { q.reverse() } else { q };
                    match limit {
                        Some(n) => q.limit(n),
                        None => q,
                    }
                };
                assert_eq!(
                    query()
                        .entries()
                        .unwrap(),
                    want
                );
                assert_eq!(
                    query()
                        .keys()
                        .unwrap(),
                    want.iter()
                        .map(|e| e
                            .0
                            .clone())
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    query()
                        .count()
                        .unwrap(),
                    want.len()
                );
                // Paged, by pages of one, two and three entries.
                for page_size in 1..=3 {
                    assert_eq!(
                        query()
                            .iter_by(page_size)
                            .collect::<Result<Vec<_>, _>>()
                            .unwrap(),
                        want
                    );
                }
            }
            Op::Prefix {
                table,
                prefix,
                reverse,
                limit,
            } => {
                let model = &models[table as usize];
                let want = expect(
                    model
                        .iter()
                        .filter(|(k, _)| k.0 == prefix)
                        .collect::<Vec<_>>()
                        .into_iter(),
                    reverse,
                    limit,
                );
                let mut p = KeyPrefix::empty();
                p.push(&prefix);
                let q = tables[table as usize].prefix(&p);
                let q = if reverse { q.reverse() } else { q };
                let q = match limit {
                    Some(n) => q.limit(n),
                    None => q,
                };
                assert_eq!(
                    q.entries()
                        .unwrap(),
                    want
                );
            }
        }
        for (table, model) in tables
            .iter()
            .zip(&models)
        {
            check_all(table, model);
        }
    }
}

fn check_all(table: &Table<'_, K, V, Raw>, model: &Model) {
    let want: Vec<_> = model
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        table
            .all()
            .entries()
            .unwrap(),
        want
    );
    for (k, v) in model {
        assert_eq!(
            table
                .get(k)
                .unwrap()
                .as_ref(),
            Some(v)
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn tables_behave_like_btreemaps(ops in prop::collection::vec(op(), 1..40)) {
        run(ops);
    }
}
