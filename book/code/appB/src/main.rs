//! `mail DIR STEP`: a mail store of two tables declared in code, through
//! yabiir-tables. Each step is one thing the appendix shows.

use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use yabiir_tables::yabiir::Bitcask;
use yabiir_tables::{Codec, Compress, Db, Json, Key, Raw, Schema, TableDef, prefix};

#[derive(Serialize, Deserialize, Debug)]
struct Envelope {
    from: String,
    subject: String,
}

type MessageKey = (String, String, u32); // (account, mailbox, uid)

const ENVELOPES: TableDef<MessageKey, Envelope, Json> =
    TableDef::new(1, "envelopes", 1, Codec::new(Compress::None));
const BODIES: TableDef<MessageKey, Vec<u8>, Raw> =
    TableDef::new(2, "bodies", 1, Codec::new(Compress::Lz4 { min_size: 256 }));
const SCHEMA: Schema = Schema::new(&[ENVELOPES.info(), BODIES.info()]);

// The same tables, changed or dropped, for the schema check.
const ENVELOPES_V2: TableDef<MessageKey, Envelope, Json> =
    TableDef::new(1, "envelopes", 2, Codec::new(Compress::None));
const SCHEMA_V2: Schema = Schema::new(&[ENVELOPES_V2.info(), BODIES.info()]);
const WITHOUT_BODIES: Schema = Schema::new(&[ENVELOPES.info()]);
const BODIES_RETIRED: Schema = Schema::new(&[ENVELOPES.info()]).retired(&[2]);
const NOTES: TableDef<u32, Vec<u8>, Raw> = TableDef::new(2, "notes", 1, Codec::new(Compress::None));
const NOTES_ON_2: Schema = Schema::new(&[ENVELOPES.info(), NOTES.info()]);

fn key(mailbox: &str, uid: u32) -> MessageKey {
    ("alice".to_string(), mailbox.to_string(), uid)
}

fn hexdump(bytes: &[u8]) {
    for row in bytes.chunks(16) {
        let hex: Vec<String> = row.iter().map(|b| format!("{b:02x}")).collect();
        let text: String = row
            .iter()
            .map(|&b| if b.is_ascii_graphic() { b as char } else { '.' })
            .collect();
        println!("{:<47}  {text}", hex.join(" "));
    }
    println!("({} bytes)", bytes.len());
}

fn run(dir: &str, step: &str) -> yabiir_tables::Result<()> {
    match step {
        "fill" => {
            let db = Db::open(dir, Default::default(), &SCHEMA)?;
            let envelopes = db.table(&ENVELOPES)?;
            let bodies = db.table(&BODIES)?;
            let mail = [
                ("INBOX", 41, "bob", "lunch?"),
                ("INBOX", 42, "carol", "the report"),
                ("INBOX", 100, "dave", "re: the report"),
                ("Sent", 7, "alice", "hello"),
            ];
            for (mailbox, uid, from, subject) in mail {
                let k = key(mailbox, uid);
                let envelope = Envelope { from: from.into(), subject: subject.into() };
                let body = format!("{subject}\n\n{}", "All work and no play. ".repeat(uid as usize / 4));
                let mut batch = db.batch();
                batch.put(&ENVELOPES, &k, &envelope)?.put(&BODIES, &k, &body.into_bytes())?;
                batch.commit()?;
            }
            let other = ("al".to_string(), "INBOX".to_string(), 1);
            envelopes.put(&other, &Envelope { from: "eve".into(), subject: "hi al".into() })?;
            println!("4 messages for alice, 1 for al");
            let _ = bodies;
            db.close()
        }
        "key" => {
            println!("(\"alice\", \"INBOX\", 42) in envelopes");
            let mut physical = ENVELOPES.id().to_be_bytes().to_vec();
            physical.extend(key("INBOX", 42).to_bytes());
            hexdump(&physical);
            Ok(())
        }
        "values" => {
            let db = Db::open(dir, Default::default(), &SCHEMA)?;
            for (name, id, uid) in [("envelopes", 1u16, 42), ("bodies", 2, 42), ("bodies", 2, 100)] {
                let mut physical = id.to_be_bytes().to_vec();
                physical.extend(key("INBOX", uid).to_bytes());
                let stored = db.engine().get(&physical)?.unwrap();
                println!("(\"alice\", \"INBOX\", {uid}) in {name}");
                hexdump(&stored[..stored.len().min(48)]);
                if stored.len() > 48 {
                    println!("(first 48 of {} bytes)", stored.len());
                }
            }
            Ok(())
        }
        "record" => {
            let db = Db::open(dir, Default::default(), &SCHEMA)?;
            hexdump(&db.engine().get(&[0, 0])?.unwrap());
            Ok(())
        }
        "newest" => {
            let db = Db::open(dir, Default::default(), &SCHEMA)?;
            let newest = db
                .table(&ENVELOPES)?
                .prefix(&prefix!("alice", "INBOX"))
                .reverse()
                .limit(2)
                .entries()?;
            for ((account, mailbox, uid), e) in newest {
                println!("{account} {mailbox} {uid:>3}  {:<6} {}", e.from, e.subject);
            }
            Ok(())
        }
        "all" => {
            let db = Db::open(dir, Default::default(), &SCHEMA)?;
            for ((account, mailbox, uid), e) in db.table(&ENVELOPES)?.prefix(&prefix!("alice")).entries()? {
                println!("{account} {mailbox:<5} {uid:>3}  {:<6} {}", e.from, e.subject);
            }
            Ok(())
        }
        "delete" => {
            let db = Db::open(dir, Default::default(), &SCHEMA)?;
            let k = key("INBOX", 41);
            let mut batch = db.batch();
            batch.delete(&ENVELOPES, &k)?.delete(&BODIES, &k)?;
            batch.commit()?;
            println!("deleted (\"alice\", \"INBOX\", 41) from envelopes and bodies");
            db.close()
        }
        "open-v2" => Db::open(dir, Default::default(), &SCHEMA_V2).map(drop),
        "open-without-bodies" => Db::open(dir, Default::default(), &WITHOUT_BODIES).map(drop),
        "open-retired" => {
            let db = Db::open(dir, Default::default(), &BODIES_RETIRED)?;
            println!("opened; tables: envelopes; retired: 2");
            db.close()
        }
        "open-notes" => Db::open(dir, Default::default(), &NOTES_ON_2).map(drop),
        "open-twice" => {
            let _first = Db::open(dir, Default::default(), &BODIES_RETIRED)?;
            Db::open(dir, Default::default(), &BODIES_RETIRED).map(drop)
        }
        _ => {
            eprintln!("unknown step {step}");
            std::process::exit(2);
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let [_, dir, step] = &args[..] else {
        eprintln!("usage: mail DIR STEP");
        return ExitCode::from(2);
    };
    match run(dir, step) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
