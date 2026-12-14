//! The `Db` and `Table` API over a real store: table isolation, range and
//! prefix queries, bulk deletes, batches, and the schema check.

use std::ops::Bound;

use yabiir_tables::{
    Codec, Compress, Cond, Db, Error, Mismatch, Options, Raw, Schema, TableDef, TableInfo, prefix,
};
use yabiir_testutil::TempDir;

type Bytes = Vec<u8>;

const fn raw<K>(id: u16, name: &'static str) -> TableDef<K, Bytes, Raw> {
    TableDef::new(id, name, 1, Codec::new(Compress::None))
}

const LOW: TableDef<Bytes, Bytes, Raw> = raw(0x00ff, "low");
const HIGH: TableDef<Bytes, Bytes, Raw> = raw(0x0100, "high");
const FIRST: TableDef<Bytes, Bytes, Raw> = raw(0x0001, "first");
const LAST: TableDef<Bytes, Bytes, Raw> = raw(0xffff, "last");
const BYTES_SCHEMA: Schema = Schema::new(&[LOW.info(), HIGH.info(), FIRST.info(), LAST.info()]);

/// Messages by (account, mailbox, uidvalidity, uid).
type MsgKey = (String, String, u32, u32);
const MSGS: TableDef<MsgKey, Bytes, Raw> = raw(1, "msgs");
const FLAGS: TableDef<MsgKey, Bytes, Raw> = raw(2, "flags");
const CHECKPOINT: TableDef<String, Bytes, Raw> = raw(3, "checkpoint");
const MSG_SCHEMA: Schema = Schema::new(&[MSGS.info(), FLAGS.info(), CHECKPOINT.info()]);

fn open(dir: &TempDir, schema: &Schema) -> Db {
    Db::open(dir, Options::default(), schema).unwrap()
}

fn msg(account: &str, mailbox: &str, validity: u32, uid: u32) -> MsgKey {
    (account.into(), mailbox.into(), validity, uid)
}

fn mismatches(result: Result<Db, Error>) -> Vec<Mismatch> {
    match result {
        Err(Error::SchemaMismatch(found)) => found,
        Err(e) => panic!("expected a schema mismatch, got {e}"),
        Ok(_) => panic!("expected a schema mismatch, the open succeeded"),
    }
}

#[test]
fn tables_with_adjacent_ids_never_see_each_others_keys() {
    let dir = TempDir::new();
    let db = open(&dir, &BYTES_SCHEMA);
    let (low, high, first, last) = (
        db.table(&LOW)
            .unwrap(),
        db.table(&HIGH)
            .unwrap(),
        db.table(&FIRST)
            .unwrap(),
        db.table(&LAST)
            .unwrap(),
    );
    // Keys that, after the id, push against the neighbouring ranges.
    let edge_keys: Vec<Bytes> = vec![vec![], vec![0], vec![0xff], vec![0xff; 5], vec![1, 0, 0xff]];
    for t in [&low, &high, &first, &last] {
        for k in &edge_keys {
            t.put(
                k,
                &t.def()
                    .name()
                    .as_bytes()
                    .to_vec(),
            )
            .unwrap();
        }
    }
    for t in [&low, &high, &first, &last] {
        let name = t
            .def()
            .name()
            .as_bytes()
            .to_vec();
        let all = t
            .all()
            .entries()
            .unwrap();
        assert_eq!(
            all.len(),
            edge_keys.len(),
            "{}",
            t.def()
                .name()
        );
        assert!(
            all.iter()
                .all(|(_, v)| *v == name)
        );
        let mut sorted = edge_keys.clone();
        sorted.sort();
        assert_eq!(
            t.all()
                .keys()
                .unwrap(),
            sorted
        );
        assert_eq!(
            t.range(..)
                .reverse()
                .count()
                .unwrap(),
            edge_keys.len()
        );
        // A prefix of all FF bytes reaches the end of the table, not beyond.
        assert_eq!(
            t.prefix(&prefix!(vec![0xffu8]))
                .keys()
                .unwrap(),
            [vec![0xffu8]]
        );
        assert_eq!(
            t.range(vec![0xffu8]..)
                .keys()
                .unwrap(),
            [vec![0xffu8], vec![0xff; 5]]
        );
    }
    assert_eq!(
        low.clear()
            .unwrap(),
        edge_keys.len()
    );
    assert_eq!(
        high.all()
            .count()
            .unwrap(),
        edge_keys.len()
    );
    assert_eq!(
        last.clear()
            .unwrap(),
        edge_keys.len()
    );
    assert_eq!(
        first
            .all()
            .count()
            .unwrap(),
        edge_keys.len()
    );
    // The schema record survived every clear.
    assert!(
        db.stored_schema()
            .unwrap()
            .is_some()
    );
}

#[test]
fn prefix_queries_over_tuple_keys_select_exactly_the_extensions() {
    let dir = TempDir::new();
    let db = open(&dir, &MSG_SCHEMA);
    let msgs = db
        .table(&MSGS)
        .unwrap();
    for account in ["a", "a\0", "ab", "b"] {
        for mailbox in ["INBOX", "INBOX.sub", "Sent"] {
            for validity in [1, 2] {
                for uid in [1, 2, 255, 256, u32::MAX] {
                    msgs.put(&msg(account, mailbox, validity, uid), &vec![uid as u8])
                        .unwrap();
                }
            }
        }
    }
    let keys = |q: yabiir_tables::Query<'_, MsgKey, Bytes, Raw>| {
        q.keys()
            .unwrap()
    };
    let inbox = keys(msgs.prefix(&prefix!("a", "INBOX")));
    assert_eq!(inbox.len(), 10);
    assert!(
        inbox
            .iter()
            .all(|k| k.0 == "a" && k.1 == "INBOX")
    );
    assert!(inbox.is_sorted());
    assert_eq!(keys(msgs.prefix(&prefix!("a"))).len(), 30);
    assert_eq!(keys(msgs.prefix(&prefix!("a", "INBOX", 2u32))).len(), 5);
    assert_eq!(
        keys(msgs.prefix(&prefix!("a", "INBOX", 2u32, 256u32))),
        [msg("a", "INBOX", 2, 256)]
    );
    assert_eq!(keys(msgs.prefix(&prefix!("a", "INB"))).len(), 0);
    assert_eq!(keys(msgs.prefix(&prefix!())).len(), 120);

    // Newest first, a page at a time, and the next page from where it ended.
    let page = keys(
        msgs.prefix(&prefix!("ab", "Sent", 1u32))
            .reverse()
            .limit(2),
    );
    assert_eq!(
        page,
        [msg("ab", "Sent", 1, u32::MAX), msg("ab", "Sent", 1, 256)]
    );
    let next = keys(
        msgs.range(msg("ab", "Sent", 1, 0)..page[1].clone())
            .reverse()
            .limit(2),
    );
    assert_eq!(next, [msg("ab", "Sent", 1, 255), msg("ab", "Sent", 1, 2)]);

    // delete_prefix removes exactly the prefix's keys: not "a\0" or "ab".
    assert_eq!(
        msgs.delete_prefix(&prefix!("a", "INBOX"))
            .unwrap(),
        10
    );
    assert_eq!(
        msgs.delete_prefix(&prefix!("a"))
            .unwrap(),
        20
    );
    assert_eq!(keys(msgs.all()).len(), 90);
    assert!(
        keys(msgs.all())
            .iter()
            .all(|k| k.0 != "a")
    );
}

#[test]
fn ranges_honour_every_bound_and_reverse_with_limit_takes_the_end() {
    let dir = TempDir::new();
    let db = open(&dir, &MSG_SCHEMA);
    let cp = db
        .table(&CHECKPOINT)
        .unwrap();
    for k in ["a", "b", "c", "d", "e"] {
        cp.put(
            &k.to_string(),
            &k.as_bytes()
                .to_vec(),
        )
        .unwrap();
    }
    let s = |x: &str| x.to_string();
    let keys = |q: yabiir_tables::Query<'_, String, Bytes, Raw>| {
        q.keys()
            .unwrap()
    };
    assert_eq!(keys(cp.range(s("b")..s("d"))), ["b", "c"]);
    assert_eq!(keys(cp.range(s("b")..=s("d"))), ["b", "c", "d"]);
    assert_eq!(
        keys(cp.range((Bound::Excluded(s("b")), Bound::Unbounded))),
        ["c", "d", "e"]
    );
    assert_eq!(
        keys(
            cp.range(..s("c"))
                .reverse()
        ),
        ["b", "a"]
    );
    assert_eq!(
        keys(
            cp.range(..)
                .reverse()
                .limit(2)
        ),
        ["e", "d"]
    );
    assert_eq!(
        keys(
            cp.range(..)
                .limit(2)
        ),
        ["a", "b"]
    );
    assert_eq!(
        keys(
            cp.range(..)
                .limit(0)
        ),
        Vec::<String>::new()
    );
    // Bounds that select nothing are empty, not a panic.
    assert_eq!(keys(cp.range(s("d")..s("b"))), Vec::<String>::new());
    assert_eq!(
        keys(cp.range((Bound::Excluded(s("c")), Bound::Excluded(s("c"))))),
        Vec::<String>::new()
    );
    let entries = cp
        .range(s("bb")..)
        .reverse()
        .limit(2)
        .entries()
        .unwrap();
    assert_eq!(entries, [(s("e"), b"e".to_vec()), (s("d"), b"d".to_vec())]);
    assert_eq!(
        cp.range(s("c")..)
            .values()
            .unwrap(),
        [b"c".to_vec(), b"d".to_vec(), b"e".to_vec()]
    );
    assert_eq!(
        cp.range(s("b")..)
            .limit(3)
            .count()
            .unwrap(),
        3
    );
}

#[test]
fn iter_pages_through_large_ranges_in_either_direction() {
    let dir = TempDir::new();
    let db = open(&dir, &MSG_SCHEMA);
    let msgs = db
        .table(&MSGS)
        .unwrap();
    let mut batch = db.batch();
    for uid in 0..1000u32 {
        batch
            .put(
                &MSGS,
                &msg("a", "INBOX", 1, uid),
                &uid.to_be_bytes()
                    .to_vec(),
            )
            .unwrap();
    }
    batch
        .commit()
        .unwrap();
    let uids = |q: yabiir_tables::Query<'_, MsgKey, Bytes, Raw>| -> Vec<u32> {
        q.iter()
            .map(|e| {
                e.unwrap()
                    .0
                    .3
            })
            .collect()
    };
    assert_eq!(uids(msgs.all()), (0..1000).collect::<Vec<_>>());
    assert_eq!(
        uids(
            msgs.all()
                .reverse()
        ),
        (0..1000)
            .rev()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        uids(
            msgs.all()
                .limit(300)
        ),
        (0..300).collect::<Vec<_>>()
    );
    assert_eq!(
        uids(
            msgs.all()
                .reverse()
                .limit(513)
        ),
        (487..1000)
            .rev()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        uids(msgs.range(msg("a", "INBOX", 1, 10)..msg("a", "INBOX", 1, 600))),
        (10..600).collect::<Vec<_>>()
    );
    let mut n = 0;
    for entry in msgs.prefix(&prefix!("a")) {
        let (k, v) = entry.unwrap();
        assert_eq!(v, k.3.to_be_bytes());
        n += 1;
    }
    assert_eq!(n, 1000);
    // Bulk deletes go in chunks, and get every key.
    assert_eq!(
        msgs.clear()
            .unwrap(),
        1000
    );
    assert_eq!(uids(msgs.all()), Vec::<u32>::new());
}

#[test]
fn a_batch_writes_across_tables_all_or_nothing() {
    let dir = TempDir::new();
    let db = open(&dir, &MSG_SCHEMA);
    let (msgs, flags, cp) = (
        db.table(&MSGS)
            .unwrap(),
        db.table(&FLAGS)
            .unwrap(),
        db.table(&CHECKPOINT)
            .unwrap(),
    );
    for uid in 1..=4 {
        msgs.put(&msg("a", "INBOX", 1, uid), &b"body".to_vec())
            .unwrap();
        flags
            .put(&msg("a", "INBOX", 1, uid), &b"\\Seen".to_vec())
            .unwrap();
    }
    let s = |x: &str| x.to_string();

    // A failed check writes nothing.
    let mut batch = db.batch();
    batch
        .delete(&MSGS, &msg("a", "INBOX", 1, 1))
        .unwrap()
        .put(&CHECKPOINT, &s("a/INBOX"), &b"modseq 9".to_vec())
        .unwrap()
        .check(&CHECKPOINT, &s("a/INBOX"), Cond::Exists)
        .unwrap();
    assert_eq!(batch.len(), 3);
    assert!(matches!(
        batch.commit(),
        Err(Error::Store(
            yabiir_tables::yabiir::Error::ConditionFailed { index: 2 }
        ))
    ));
    assert_eq!(
        msgs.all()
            .count()
            .unwrap(),
        4
    );
    assert_eq!(
        cp.get(&s("a/INBOX"))
            .unwrap(),
        None
    );

    // Expunge UIDs 1 and 2 from both tables, and write the checkpoint, at
    // once; a prefix delete inside a batch too.
    let mut batch = db.batch();
    for uid in [1, 2] {
        batch
            .delete(&MSGS, &msg("a", "INBOX", 1, uid))
            .unwrap()
            .delete(&FLAGS, &msg("a", "INBOX", 1, uid))
            .unwrap();
    }
    batch
        .check(&CHECKPOINT, &s("a/INBOX"), Cond::Absent)
        .unwrap()
        .put(&CHECKPOINT, &s("a/INBOX"), &b"modseq 9".to_vec())
        .unwrap();
    batch
        .commit()
        .unwrap();
    assert_eq!(
        msgs.all()
            .keys()
            .unwrap(),
        [msg("a", "INBOX", 1, 3), msg("a", "INBOX", 1, 4)]
    );
    assert_eq!(
        flags
            .all()
            .count()
            .unwrap(),
        2
    );
    assert_eq!(
        cp.get(&s("a/INBOX"))
            .unwrap(),
        Some(b"modseq 9".to_vec())
    );

    let mut batch = db.batch();
    assert_eq!(
        batch
            .delete_prefix(&FLAGS, &prefix!("a", "INBOX"))
            .unwrap(),
        2
    );
    batch
        .put(&FLAGS, &msg("a", "INBOX", 1, 4), &b"\\Flagged".to_vec())
        .unwrap();
    batch
        .commit()
        .unwrap();
    assert_eq!(
        flags
            .all()
            .entries()
            .unwrap(),
        [(msg("a", "INBOX", 1, 4), b"\\Flagged".to_vec())]
    );
    assert!(
        db.batch()
            .is_empty()
    );
    db.batch()
        .commit()
        .unwrap();
    db.sync()
        .unwrap();
    db.merge()
        .unwrap();
    assert_eq!(
        flags
            .all()
            .count()
            .unwrap(),
        1
    );
}

#[test]
fn a_second_read_write_open_is_already_locked() {
    let dir = TempDir::new();
    let db = open(&dir, &MSG_SCHEMA);
    assert!(matches!(
        Db::open(&dir, Options::default(), &MSG_SCHEMA),
        Err(Error::AlreadyLocked)
    ));
    assert!(matches!(
        Db::open_unchecked(&dir, Options::default()),
        Err(Error::AlreadyLocked)
    ));
    // A read-only handle takes no lock.
    let reader = Db::open(&dir, Options::default().read_only(), &MSG_SCHEMA).unwrap();
    drop(reader);
    db.close()
        .unwrap();
    open(&dir, &MSG_SCHEMA);
}

#[test]
fn tables_outside_the_schema_are_refused() {
    let dir = TempDir::new();
    let db = open(&dir, &MSG_SCHEMA);
    assert!(matches!(
        db.table(&LOW),
        Err(Error::UndeclaredTable {
            id: 0xff,
            name: "low"
        })
    ));
    const OTHER_MSGS: TableDef<MsgKey, Bytes, Raw> =
        TableDef::new(1, "msgs", 2, Codec::new(Compress::None));
    assert!(matches!(
        db.table(&OTHER_MSGS),
        Err(Error::UndeclaredTable { id: 1, .. })
    ));
    assert!(matches!(
        db.batch()
            .delete(&LOW, &vec![1]),
        Err(Error::UndeclaredTable { .. })
    ));
}

#[test]
fn invalid_schemas_are_refused_before_the_store_is_opened() {
    let dir = TempDir::new();
    let dup_id = [MSGS.info(), raw::<u32>(1, "other").info()];
    let dup_name = [MSGS.info(), raw::<u32>(9, "msgs").info()];
    let infos = [MSGS.info()];
    for schema in [
        Schema::new(&dup_id),
        Schema::new(&dup_name),
        Schema::new(&infos).retired(&[1]),
    ] {
        assert!(matches!(
            Db::open(&dir, Options::default(), &schema),
            Err(Error::InvalidSchema(_))
        ));
    }
}

#[test]
fn reopening_with_the_same_schema_keeps_the_data() {
    let dir = TempDir::new();
    {
        let db = open(&dir, &MSG_SCHEMA);
        db.table(&MSGS)
            .unwrap()
            .put(&msg("a", "b", 1, 2), &b"x".to_vec())
            .unwrap();
        let stored = db
            .stored_schema()
            .unwrap()
            .unwrap();
        assert_eq!(
            stored
                .tables
                .iter()
                .map(|t| (
                    t.id,
                    t.name
                        .as_str()
                ))
                .collect::<Vec<_>>(),
            [(1, "msgs"), (2, "flags"), (3, "checkpoint")]
        );
        assert!(
            stored
                .retired
                .is_empty()
        );
    }
    let db = open(&dir, &MSG_SCHEMA);
    assert_eq!(
        db.table(&MSGS)
            .unwrap()
            .get(&msg("a", "b", 1, 2))
            .unwrap(),
        Some(b"x".to_vec())
    );
}

#[test]
fn a_changed_version_name_or_format_is_a_mismatch_and_nothing_is_written() {
    let dir = TempDir::new();
    {
        let db = open(&dir, &MSG_SCHEMA);
        db.table(&FLAGS)
            .unwrap()
            .put(&msg("a", "b", 1, 2), &b"x".to_vec())
            .unwrap();
    }
    let changed = |info: TableInfo| {
        let tables = [MSGS.info(), info, CHECKPOINT.info()];
        mismatches(Db::open(&dir, Options::default(), &Schema::new(&tables)))
    };
    let v2 = TableInfo {
        version: 2,
        ..FLAGS.info()
    };
    assert_eq!(
        changed(v2),
        [Mismatch::Changed {
            stored: (&FLAGS.info()).into(),
            declared: v2
        }]
    );
    let renamed = TableInfo {
        name: "flag",
        ..FLAGS.info()
    };
    assert_eq!(changed(renamed)[0].id(), Some(2));
    #[cfg(feature = "json")]
    {
        const JSON_FLAGS: TableDef<MsgKey, Bytes, yabiir_tables::Json> =
            TableDef::new(2, "flags", 1, Codec::new(Compress::None));
        let found = changed(JSON_FLAGS.info());
        assert!(
            matches!(&found[..], [Mismatch::Changed { .. }]),
            "{found:?}"
        );
        let message = Error::SchemaMismatch(found).to_string();
        assert!(message.contains("flags"), "{message}");
    }
    // Nothing was written: the old schema still opens.
    open(&dir, &MSG_SCHEMA);
}

#[cfg(feature = "lz4")]
#[test]
fn a_change_of_compression_alone_is_not_a_mismatch() {
    let dir = TempDir::new();
    let key = msg("a", "b", 1, 2);
    open(&dir, &MSG_SCHEMA)
        .table(&MSGS)
        .unwrap()
        .put(&key, &vec![b'x'; 4000])
        .unwrap();
    const LZ4_MSGS: TableDef<MsgKey, Bytes, Raw> =
        TableDef::new(1, "msgs", 1, Codec::new(Compress::Lz4 { min_size: 64 }));
    let tables = [LZ4_MSGS.info(), FLAGS.info(), CHECKPOINT.info()];
    let db = Db::open(&dir, Options::default(), &Schema::new(&tables)).unwrap();
    let msgs = db
        .table(&LZ4_MSGS)
        .unwrap();
    assert_eq!(
        msgs.get(&key)
            .unwrap(),
        Some(vec![b'x'; 4000])
    );
    msgs.put(&key, &vec![b'y'; 4000])
        .unwrap();
    assert_eq!(
        db.stored_schema()
            .unwrap()
            .unwrap()
            .table(1)
            .unwrap()
            .codec,
        LZ4_MSGS
            .info()
            .codec
    );
    drop(db);
    // And back: each value says whether it is compressed.
    let db = open(&dir, &MSG_SCHEMA);
    assert_eq!(
        db.table(&MSGS)
            .unwrap()
            .get(&key)
            .unwrap(),
        Some(vec![b'y'; 4000])
    );
}

#[test]
fn a_dropped_table_must_be_retired_and_its_id_is_never_reused() {
    let dir = TempDir::new();
    {
        let db = open(&dir, &MSG_SCHEMA);
        db.table(&FLAGS)
            .unwrap()
            .put(&msg("a", "b", 1, 2), &b"x".to_vec())
            .unwrap();
    }
    let without_flags = [MSGS.info(), CHECKPOINT.info()];
    assert_eq!(
        mismatches(Db::open(
            &dir,
            Options::default(),
            &Schema::new(&without_flags)
        )),
        [Mismatch::Undeclared((&FLAGS.info()).into())]
    );
    // Retired: the open succeeds, deletes the table's data, and records the
    // id as retired.
    let retired = Schema::new(&without_flags).retired(&[2]);
    {
        let db = Db::open(&dir, Options::default(), &retired).unwrap();
        assert_eq!(
            db.engine()
                .count(Bound::Unbounded, Bound::Unbounded),
            1,
            "only the schema record is left"
        );
        let stored = db
            .stored_schema()
            .unwrap()
            .unwrap();
        assert_eq!(stored.retired, [2]);
        assert!(
            stored
                .table(2)
                .is_none()
        );
    }
    // Once retired, the id stays retired even if the schema forgets it...
    open(&dir, &Schema::new(&without_flags));
    // ...and can't be declared again, under any name.
    const NEW_FLAGS: TableDef<MsgKey, Bytes, Raw> =
        TableDef::new(2, "flags2", 1, Codec::new(Compress::None));
    let reuse = [MSGS.info(), NEW_FLAGS.info(), CHECKPOINT.info()];
    assert_eq!(
        mismatches(Db::open(&dir, Options::default(), &Schema::new(&reuse))),
        [Mismatch::Reused(NEW_FLAGS.info())]
    );
}

#[test]
fn data_the_record_does_not_describe_is_a_mismatch() {
    let dir = TempDir::new();
    {
        // Written without a schema: no record at all.
        let db = Db::open_unchecked(&dir, Options::default()).unwrap();
        db.table(&MSGS)
            .unwrap()
            .put(&msg("a", "b", 1, 2), &b"x".to_vec())
            .unwrap();
        db.table(&LOW)
            .unwrap()
            .put(&vec![1], &vec![2])
            .unwrap();
    }
    let found = mismatches(Db::open(&dir, Options::default(), &MSG_SCHEMA));
    assert_eq!(
        found,
        [
            Mismatch::Unrecorded(MSGS.info()),
            Mismatch::Unknown { id: 0xff }
        ]
    );
}

#[test]
fn keys_not_written_by_tables_are_reported() {
    let dir = TempDir::new();
    {
        use yabiir_tables::yabiir::Bitcask;
        let db = Db::open_unchecked(&dir, Options::default()).unwrap();
        db.engine()
            .put(b"x", b"y", 0)
            .unwrap();
    }
    assert_eq!(
        mismatches(Db::open(&dir, Options::default(), &MSG_SCHEMA)),
        [Mismatch::Foreign]
    );
}

#[test]
fn wipe_and_write_schema_rebuild_a_store() {
    let dir = TempDir::new();
    {
        let db = open(&dir, &MSG_SCHEMA);
        db.table(&MSGS)
            .unwrap()
            .put(&msg("a", "b", 1, 2), &b"x".to_vec())
            .unwrap();
    }
    const MSGS_V2: TableDef<MsgKey, Bytes, Raw> =
        TableDef::new(1, "msgs", 2, Codec::new(Compress::None));
    let v2 = [MSGS_V2.info(), FLAGS.info(), CHECKPOINT.info()];
    let schema = Schema::new(&v2);
    assert!(matches!(
        Db::open(&dir, Options::default(), &schema),
        Err(Error::SchemaMismatch(_))
    ));
    // The cache's way out: wipe and start again.
    let mut db = Db::open_unchecked(&dir, Options::default()).unwrap();
    assert_eq!(
        db.wipe()
            .unwrap(),
        2
    );
    assert_eq!(
        db.stored_schema()
            .unwrap(),
        None
    );
    db.write_schema(&schema)
        .unwrap();
    assert!(matches!(
        db.table(&MSGS),
        Err(Error::UndeclaredTable { .. })
    ));
    db.table(&MSGS_V2)
        .unwrap()
        .put(&msg("a", "b", 1, 3), &b"y".to_vec())
        .unwrap();
    drop(db);
    open(&dir, &schema);
}

#[test]
fn a_migration_rewrites_a_table_then_writes_the_schema() {
    let dir = TempDir::new();
    {
        let db = open(&dir, &MSG_SCHEMA);
        let flags = db
            .table(&FLAGS)
            .unwrap();
        for uid in 0..3 {
            flags
                .put(&msg("a", "b", 1, uid), &b"seen".to_vec())
                .unwrap();
        }
    }
    // v2 of flags: values upper-cased, and the checkpoint table dropped.
    const FLAGS_V2: TableDef<MsgKey, Bytes, Raw> =
        TableDef::new(2, "flags", 2, Codec::new(Compress::None));
    let v2 = [MSGS.info(), FLAGS_V2.info()];
    let schema = Schema::new(&v2);
    let found = mismatches(Db::open(&dir, Options::default(), &schema));
    assert_eq!(found.len(), 2, "{found:?}");

    let mut db = Db::open_unchecked(&dir, Options::default()).unwrap();
    let old = db
        .table(&FLAGS)
        .unwrap();
    let new = db
        .table(&FLAGS_V2)
        .unwrap();
    for (k, v) in old
        .all()
        .entries()
        .unwrap()
    {
        new.put(&k, &v.to_ascii_uppercase())
            .unwrap();
    }
    db.write_schema(&schema)
        .unwrap();
    assert_eq!(
        db.stored_schema()
            .unwrap()
            .unwrap()
            .retired,
        [3],
        "the dropped table's id is retired"
    );
    drop(db);
    let db = open(&dir, &schema);
    assert_eq!(
        db.table(&FLAGS_V2)
            .unwrap()
            .all()
            .values()
            .unwrap(),
        vec![b"SEEN".to_vec(); 3]
    );
}

#[test]
fn a_read_only_open_writes_nothing() {
    let dir = TempDir::new();
    // An empty store opened read-only doesn't get a record...
    std::fs::create_dir_all(&*dir).unwrap();
    let db = Db::open(&dir, Options::default().read_only(), &MSG_SCHEMA).unwrap();
    assert_eq!(
        db.stored_schema()
            .unwrap(),
        None
    );
    assert!(matches!(
        db.table(&MSGS)
            .unwrap()
            .put(&msg("a", "b", 1, 2), &vec![]),
        Err(Error::Store(yabiir_tables::yabiir::Error::ReadOnly))
    ));
    drop(db);
    // ...and a mismatch is still reported.
    open(&dir, &MSG_SCHEMA);
    assert!(matches!(
        Db::open(&dir, Options::default().read_only(), &BYTES_SCHEMA),
        Err(Error::SchemaMismatch(_))
    ));
}

#[test]
fn a_db_can_be_shared_between_threads() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Db>();
    let dir = TempDir::new();
    let db = std::sync::Arc::new(open(&dir, &MSG_SCHEMA));
    let threads: Vec<_> = (0..4u32)
        .map(|t| {
            let db = db.clone();
            std::thread::spawn(move || {
                let msgs = db
                    .table(&MSGS)
                    .unwrap();
                for uid in 0..50 {
                    msgs.put(&msg("a", "INBOX", t, uid), &vec![])
                        .unwrap();
                }
            })
        })
        .collect();
    for t in threads {
        t.join()
            .unwrap();
    }
    assert_eq!(
        db.table(&MSGS)
            .unwrap()
            .all()
            .count()
            .unwrap(),
        200
    );
}
