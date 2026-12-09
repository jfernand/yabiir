//! SQL over a store whose values have attributes: a [`Schema`] names them
//! and gives each a [`Domain`], a codec turns them into the bytes of a value,
//! and `INSERT` writes them. The engine underneath is unchanged.
//!
//! ```text
//! statement := select | insert | delete | update
//! select    := SELECT [DISTINCT] fields [WHERE condition]
//! fields    := '*' | name { ',' name }
//! condition := name '=' literal
//!            | name BETWEEN literal AND literal
//! insert    := INSERT INTO store VALUES '(' literal { ',' literal } ')'
//! delete    := DELETE FROM store [WHERE condition]
//! update    := UPDATE store SET assign { ',' assign } [WHERE condition]
//! assign    := name '=' literal | name '=' name '+' integer
//! literal   := string | integer
//! ```
//!
//! The schema is given when the store is used, and isn't stored in it.

use std::collections::HashSet;
use std::fmt;
use std::ops::Bound;

use yabiir::{Bitcask, Cond, Engine, KeyOrder, Op};

use crate::ast::Literal;
use crate::key::{decode_key, encode_key, prefix_range};
use crate::parse::{ParseError, Parser, Token, tokenize};

/// The set of values an attribute can take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    Text,
    Integer,
}

impl fmt::Display for Domain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Domain::Text => "text",
            Domain::Integer => "an integer",
        })
    }
}

/// One attribute's value in one row.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Datum {
    Integer(i64),
    Text(String),
}

impl Datum {
    pub fn domain(&self) -> Domain {
        match self {
            Datum::Integer(_) => Domain::Integer,
            Datum::Text(_) => Domain::Text,
        }
    }
}

/// How a datum prints in a result.
impl fmt::Display for Datum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Datum::Integer(n) => write!(f, "{n}"),
            Datum::Text(s) => f.write_str(s),
        }
    }
}

/// A datum as SQL.
pub(crate) struct Sql<'a>(pub(crate) &'a Datum);

impl fmt::Display for Sql<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Datum::Integer(n) => write!(f, "{n}"),
            Datum::Text(s) => write!(f, "{}", Literal(s.as_bytes())),
        }
    }
}

const TAG_INTEGER: u8 = 1;
const TAG_TEXT: u8 = 2;

/// The attributes of the store's table. Column 0 is always `key`, in the
/// domain of text; the schema lists the ones stored in the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema {
    pub(crate) columns: Vec<(String, Domain)>,
    /// For a table `ALTER TABLE` has changed, how its rows are laid out;
    /// `None` for one never altered, whose rows hold its attributes in
    /// order, each attribute's id its position.
    pub(crate) history: Option<Box<History>>,
}

/// The layouts a table's rows can be in. Each attribute has an id that
/// stays with it through renames and other attributes' coming and going.
/// A row records the number of the layout it was written in, unless that's
/// layout 0, and is read through it: an attribute the layout lacks gets its
/// default, and one in another domain is converted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    /// The id of each attribute after the key, in the schema's order.
    pub(crate) ids: Vec<i64>,
    /// What an attribute is when a row's layout lacks it, by id.
    pub(crate) defaults: Vec<(i64, Datum)>,
    /// The layout rows are written in now: the schema's attributes.
    pub(crate) current: u32,
    /// Earlier layouts rows may still be in: each attribute's id and
    /// domain, in the order they're stored.
    pub(crate) earlier: Vec<(u32, Vec<(i64, Domain)>)>,
}

/// The tag a row written in a layout other than 0 starts with, before the
/// layout's number as 4 bytes, little-endian.
const TAG_LAYOUT: u8 = 0xfe;

/// `datum` in `domain`, if it has a value there: an integer as its digits,
/// and text that's an integer's digits as that integer.
pub(crate) fn convert(datum: &Datum, domain: Domain) -> Option<Datum> {
    match (datum, domain) {
        (Datum::Integer(_), Domain::Integer) | (Datum::Text(_), Domain::Text) => {
            Some(datum.clone())
        }
        (Datum::Integer(n), Domain::Text) => Some(Datum::Text(n.to_string())),
        (Datum::Text(s), Domain::Integer) => s
            .parse()
            .ok()
            .map(Datum::Integer),
    }
}

impl Schema {
    /// # Panics
    /// If two attributes share a name, ignoring case, or one is named `key`.
    pub fn new(attributes: &[(&str, Domain)]) -> Self {
        let mut columns = vec![("key".to_string(), Domain::Text)];
        for (name, domain) in attributes {
            assert!(
                !columns
                    .iter()
                    .any(|(c, _)| c.eq_ignore_ascii_case(name)),
                "two attributes named {name}"
            );
            columns.push((name.to_string(), *domain));
        }
        Schema {
            columns,
            history: None,
        }
    }

    /// The id of attribute `index`: its position, unless the table has
    /// been altered. Index entries name an attribute by its id.
    /// What attribute `i` is in a row that doesn't give it: its default,
    /// if it has one.
    pub fn default_of(&self, i: usize) -> Option<&Datum> {
        let h = self
            .history
            .as_ref()?;
        let id = *h
            .ids
            .get(i.checked_sub(1)?)?;
        h.defaults
            .iter()
            .find(|(d, _)| *d == id)
            .map(|(_, datum)| datum)
    }

    pub(crate) fn id_of(&self, index: usize) -> i64 {
        match &self.history {
            Some(h) if index > 0 => h.ids[index - 1],
            _ => index as i64,
        }
    }

    /// The names of the table's fields, `key` first.
    pub fn names(&self) -> Vec<&str> {
        self.columns
            .iter()
            .map(|(name, _)| name.as_str())
            .collect()
    }

    pub(crate) fn index_of(&self, name: &str) -> Result<usize, Error> {
        self.columns
            .iter()
            .position(|(c, _)| c.eq_ignore_ascii_case(name))
            .ok_or_else(|| Error::NoSuchField(name.to_ascii_lowercase()))
    }

    /// Fail unless `datum` is in the domain of column `index`.
    pub(crate) fn check(&self, index: usize, datum: &Datum) -> Result<(), Error> {
        let (name, domain) = &self.columns[index];
        if datum.domain() == *domain {
            Ok(())
        } else {
            Err(Error::Domain {
                field: name.clone(),
                domain: *domain,
                found: Sql(datum).to_string(),
            })
        }
    }

    /// The bytes of a value: each attribute in schema order, as a tag byte
    /// and its contents. An integer is 8 bytes, little-endian; text is a
    /// 4-byte little-endian length and its UTF-8.
    ///
    /// `attributes` are the row's fields after the key, already checked
    /// against their domains.
    pub fn encode(&self, attributes: &[Datum]) -> Vec<u8> {
        let mut out = Vec::new();
        if let Some(h) = &self.history
            && h.current != 0
        {
            out.push(TAG_LAYOUT);
            out.extend_from_slice(
                &h.current
                    .to_le_bytes(),
            );
        }
        for datum in attributes {
            match datum {
                Datum::Integer(n) => {
                    out.push(TAG_INTEGER);
                    out.extend_from_slice(&n.to_le_bytes());
                }
                Datum::Text(s) => {
                    out.push(TAG_TEXT);
                    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    out.extend_from_slice(s.as_bytes());
                }
            }
        }
        out
    }

    /// The attributes in the bytes of a value. Fails unless the bytes are
    /// exactly one datum per attribute, each in its domain. A row of an
    /// altered table is read through the layout it was written in.
    pub fn decode(&self, bytes: &[u8]) -> Result<Vec<Datum>, String> {
        let (layout, rest) = match bytes.split_first() {
            Some((&TAG_LAYOUT, rest)) => {
                let (n, rest) = rest
                    .split_first_chunk::<4>()
                    .ok_or("the layout number is cut short")?;
                (u32::from_le_bytes(*n), rest)
            }
            _ => (0, bytes),
        };
        let Some(h) = &self.history else {
            if layout != 0 {
                return Err(format!("layout {layout}, in a table never altered"));
            }
            return Self::decode_fields(&self.columns[1..], rest);
        };
        if layout == h.current {
            return Self::decode_fields(&self.columns[1..], rest);
        }
        let Some((_, stored)) = h
            .earlier
            .iter()
            .find(|(n, _)| *n == layout)
        else {
            return Err(format!("layout {layout} isn't one the table has"));
        };
        let named: Vec<(String, Domain)> = stored
            .iter()
            .map(|(id, domain)| (format!("attribute {id}"), *domain))
            .collect();
        let fields = Self::decode_fields(&named, rest)?;
        let mut out = Vec::with_capacity(
            h.ids
                .len(),
        );
        for (id, (name, domain)) in h
            .ids
            .iter()
            .zip(&self.columns[1..])
        {
            let found = stored
                .iter()
                .position(|(s, _)| s == id)
                .map(|at| &fields[at])
                .or_else(|| {
                    h.defaults
                        .iter()
                        .find(|(d, _)| d == id)
                        .map(|(_, v)| v)
                })
                .ok_or_else(|| format!("{name} has no value in layout {layout}, and no default"))?;
            out.push(
                convert(found, *domain)
                    .ok_or_else(|| format!("{name} can't be {domain}: it's {found}"))?,
            );
        }
        Ok(out)
    }

    /// The layout a stored value was written in.
    pub(crate) fn layout_of(value: &[u8]) -> u32 {
        match value.split_first() {
            Some((&TAG_LAYOUT, rest)) => rest
                .split_first_chunk::<4>()
                .map_or(0, |(n, _)| u32::from_le_bytes(*n)),
            _ => 0,
        }
    }

    /// One datum per attribute of `columns`, in `bytes`.
    fn decode_fields(columns: &[(String, Domain)], mut bytes: &[u8]) -> Result<Vec<Datum>, String> {
        let mut out = Vec::with_capacity(columns.len());
        for (name, domain) in columns {
            let (&tag, rest) = bytes
                .split_first()
                .ok_or_else(|| format!("the value ends before {name}"))?;
            bytes = rest;
            let datum = match (tag, domain) {
                (TAG_INTEGER, Domain::Integer) => {
                    let (n, rest) = bytes
                        .split_first_chunk::<8>()
                        .ok_or_else(|| format!("{name} is cut short"))?;
                    bytes = rest;
                    Datum::Integer(i64::from_le_bytes(*n))
                }
                (TAG_TEXT, Domain::Text) => {
                    let (len, rest) = bytes
                        .split_first_chunk::<4>()
                        .ok_or_else(|| format!("{name} is cut short"))?;
                    let len = u32::from_le_bytes(*len) as usize;
                    if rest.len() < len {
                        return Err(format!("{name} is cut short"));
                    }
                    let (text, rest) = rest.split_at(len);
                    bytes = rest;
                    Datum::Text(
                        String::from_utf8(text.to_vec())
                            .map_err(|_| format!("{name} isn't UTF-8"))?,
                    )
                }
                _ => return Err(format!("{name} should be {domain}; its tag is {tag}")),
            };
            out.push(datum);
        }
        if bytes.is_empty() {
            Ok(out)
        } else {
            Err(format!("{} bytes left after the last field", bytes.len()))
        }
    }

    /// A stored record as a row: the key, then its attributes.
    pub(crate) fn row(&self, key: &[u8], value: &[u8]) -> Result<Vec<Datum>, Error> {
        let show = || String::from_utf8_lossy(key).into_owned();
        let text = std::str::from_utf8(key).map_err(|_| Error::BadRecord {
            key: show(),
            why: "the key isn't UTF-8".into(),
        })?;
        let mut row = vec![Datum::Text(text.to_string())];
        row.extend(
            self.decode(value)
                .map_err(|why| Error::BadRecord { key: show(), why })?,
        );
        Ok(row)
    }
}

/// Why a statement failed.
#[derive(Debug)]
pub enum Error {
    Parse(ParseError),
    /// The statement names a table that isn't the store.
    NoSuchTable(String),
    NoSuchField(String),
    /// `INSERT` gave the wrong number of values.
    WrongArity {
        expected: Vec<String>,
        found: usize,
    },
    /// A value outside its attribute's domain.
    Domain {
        field: String,
        domain: Domain,
        found: String,
    },
    /// The catalog has no table with this name.
    UnknownTable(String),
    /// `CREATE TABLE` of a name the catalog already holds.
    TableExists(String),
    /// A write to the catalog's own table.
    ReadOnlyTable(String),
    /// `CREATE TABLE` listed one attribute twice, or `key`.
    RepeatedAttribute(String),
    /// The two sides of a set operator have different attributes.
    NotUnionCompatible {
        left: String,
        right: String,
    },
    /// `INSERT … SELECT` whose query doesn't give the table's attributes.
    /// An unqualified name that more than one table of a product has.
    AmbiguousAttribute(String),
    /// A lookup join was asked for, and neither attribute of the equality
    /// is its table's key.
    NoLookup,
    /// The same table twice in a `FROM` list, under the same name.
    RepeatedSource(String),
    /// A comparison of two attributes in different domains.
    DifferentDomains {
        left: String,
        right: String,
    },
    NotInsertCompatible {
        table: String,
        expected: String,
        found: String,
    },
    /// `DIVIDE BY` whose right side's attributes aren't the last ones of its
    /// left side.
    NotDivisible {
        left: String,
        right: String,
    },
    /// `INSERT INTO t (attributes) query` whose list leaves out one of the
    /// table's attributes, which has no NULL to take.
    MissingAttribute(String),
    /// `IN (subquery)` whose subquery doesn't give exactly one attribute.
    NotOneAttribute(usize),
    /// A foreign key in a domain other than text, which every key is in.
    ReferenceDomain {
        attribute: String,
        table: String,
    },
    /// A row whose foreign key names no row of the table it references.
    UnknownReference {
        attribute: String,
        table: String,
        key: String,
    },
    /// The table's row in the catalog changed after the statement read it:
    /// an index, say, that its writes now have to keep. The statement is
    /// planned again.
    CatalogChanged(String),
    /// An insert into a table an `ALTER TABLE` has marked, still marked
    /// after every attempt.
    BeingAltered(String),
    /// `CREATE INDEX` on the key, which the keydir indexes already.
    KeyIndexed(String),
    /// `CREATE INDEX` on an attribute that has one.
    IndexExists(String),
    /// `DROP INDEX` on an attribute that has none.
    NoIndex(String),
    /// `DROP INDEX` on a foreign key, whose checks read its entries.
    ForeignKeyIndex(String),
    /// `ALTER TABLE` of the key, which identifies the rows.
    KeyAltered(String),
    /// A `DEFAULT` on the key: every row would have the same one.
    KeyDefault(String),
    /// An expression whose domains don't fit: text added to an integer,
    /// say.
    Expression(String),
    /// Arithmetic with no answer: a division by zero, or a value that
    /// doesn't fit in 64 bits.
    Arithmetic(String),
    /// `ALTER TABLE … DROP` of a table's only attribute after its key.
    LastAttribute(String),
    /// A change of domain of a foreign key, whose domain is the key's of
    /// the table it references.
    ForeignKeyType(String),
    /// `DROP TABLE` of a table another table's foreign key references.
    TableReferenced {
        table: String,
        by: String,
    },
    /// A delete, or a change of key, of a row another row still names.
    StillReferenced {
        table: String,
        key: String,
        by: String,
    },
    /// `INSERT` of a key the store already holds.
    DuplicateKey(String),
    /// A stored value that doesn't decode with this schema.
    BadRecord {
        key: String,
        why: String,
    },
    /// A write kept finding its rows changed, and gave up.
    TooManyConflicts(usize),
    /// `UPDATE` assigned one field twice.
    RepeatedField(String),
    /// `field + n` left the 64-bit integers.
    Overflow(String),
    /// An index was asked for on a field that doesn't have one.
    NotIndexed(String),
    Store(yabiir::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Parse(e) => write!(f, "syntax error {e}"),
            Error::NoSuchTable(t) => write!(f, "no table named {t}; the only table is store"),
            Error::UnknownTable(t) => write!(f, "no table named {t}"),
            Error::TableExists(t) => write!(f, "table {t} already exists"),
            Error::RepeatedAttribute(name) => write!(f, "there is already an attribute {name}"),
            Error::ReadOnlyTable(t) => {
                write!(
                    f,
                    "{t} is written only by CREATE, ALTER and DROP statements"
                )
            }
            Error::NotUnionCompatible { left, right } => {
                write!(
                    f,
                    "the sides have different attributes: ({left}) and ({right})"
                )
            }
            Error::AmbiguousAttribute(name) => write!(
                f,
                "more than one table has an attribute {name}: name it as table.{name}"
            ),
            Error::NoLookup => write!(
                f,
                "a lookup join needs the key of one table: neither attribute is a key"
            ),
            Error::RepeatedSource(name) => write!(
                f,
                "{name} is named twice in FROM: give one of them another name"
            ),
            Error::DifferentDomains { left, right } => {
                write!(f, "{left} and {right} are in different domains")
            }
            Error::NotInsertCompatible {
                table,
                expected,
                found,
            } => write!(
                f,
                "{table} has the attributes ({expected}), and the query gives ({found})"
            ),
            Error::NotDivisible { left, right } => write!(
                f,
                "the right side of DIVIDE BY has the attributes ({right}), which have to be the last \
                 of the left side's, and the left side has ({left})"
            ),
            Error::MissingAttribute(name) => write!(
                f,
                "the list of attributes leaves out {name}, which has no default, and there's no NULL \
                 to put in it"
            ),
            Error::NotOneAttribute(found) => write!(
                f,
                "the subquery of IN has to give one attribute, and it gives {found}"
            ),
            Error::ReferenceDomain { attribute, table } => write!(
                f,
                "{attribute} references {table}, whose key is text, so it has to be text"
            ),
            Error::UnknownReference {
                attribute,
                table,
                key,
            } => write!(
                f,
                "{attribute} references {table}, which has no key {}",
                Literal(key.as_bytes())
            ),
            Error::CatalogChanged(t) => write!(f, "table {t} changed while the statement ran"),
            Error::BeingAltered(t) => write!(
                f,
                "table {t} is being altered; if an ALTER TABLE of it stopped partway, \
                 ALTER TABLE {t} again takes the mark off"
            ),
            Error::KeyIndexed(t) => write!(f, "the key of {t} is indexed by the keydir already"),
            Error::IndexExists(a) => write!(f, "{a} has an index already"),
            Error::NoIndex(a) => write!(f, "{a} has no index"),
            Error::KeyAltered(t) => write!(f, "the key of {t} can't be altered"),
            Error::KeyDefault(t) => write!(f, "the key of {t} can't have a default"),
            Error::Expression(why) => f.write_str(why),
            Error::Arithmetic(why) => f.write_str(why),
            Error::LastAttribute(t) => write!(f, "{t} needs an attribute besides its key"),
            Error::ForeignKeyType(a) => {
                write!(
                    f,
                    "{a} is a foreign key, whose domain is the key's of the table it references"
                )
            }
            Error::ForeignKeyIndex(a) => {
                write!(f, "{a} is a foreign key, whose checks read its index")
            }
            Error::TableReferenced { table, by } => {
                write!(f, "table {table} is still referenced by {by}")
            }
            Error::StillReferenced { table, key, by } => write!(
                f,
                "{} in {table} is still referenced by {by}",
                Literal(key.as_bytes())
            ),
            Error::NoSuchField(name) => write!(f, "no field named {name}"),
            Error::WrongArity { expected, found } => write!(
                f,
                "store has {} fields ({}); got {found} values",
                expected.len(),
                expected.join(", ")
            ),
            Error::Domain {
                field,
                domain,
                found,
            } => write!(f, "{field} must be {domain}; {found} isn't"),
            Error::DuplicateKey(key) => write!(f, "key {} already exists", Literal(key.as_bytes())),
            Error::BadRecord { key, why } => {
                write!(
                    f,
                    "record {} doesn't fit the schema: {why}",
                    Literal(key.as_bytes())
                )
            }
            Error::TooManyConflicts(attempts) => {
                write!(
                    f,
                    "the rows kept changing; gave up after {attempts} attempts"
                )
            }
            Error::RepeatedField(field) => write!(f, "{field} is assigned twice"),
            Error::Overflow(field) => write!(f, "{field} would overflow 64 bits"),
            Error::NotIndexed(field) => write!(f, "{field} has no index"),
            Error::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ParseError> for Error {
    fn from(e: ParseError) -> Self {
        Error::Parse(e)
    }
}

impl From<yabiir::Error> for Error {
    fn from(e: yabiir::Error) -> Self {
        Error::Store(e)
    }
}

/// A statement, with the spelling gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    Select(Select),
    Insert(Insert),
    Delete(Delete),
    Update(Update),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Select {
    pub distinct: bool,
    pub fields: Fields,
    pub condition: Option<Condition>,
    /// The rest of the `WHERE`, as in [`Delete`].
    pub test: Option<Box<crate::expr::Cond>>,
}

/// The projection. Names are as written, upper-cased by the tokenizer, and
/// are matched against the schema by the planner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fields {
    All,
    Named(Vec<String>),
    /// A list with an expression in it, or a name given with `AS`.
    Computed(Vec<Item>),
}

/// An expression of the select list, and the name of its attribute in the
/// answer: the one after `AS`, or the expression as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub expr: crate::expr::Expr,
    pub name: String,
}

impl Item {
    /// The item as the plan shows it.
    pub(crate) fn label(&self) -> String {
        let written = self
            .expr
            .to_string();
        if written == self.name {
            written
        } else {
            format!("{written} AS {}", self.name)
        }
    }
}

/// The selection: a test on one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    pub field: String,
    pub test: Test,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test {
    Equals(Datum),
    /// `<>`, `<`, `<=`, `>` or `>=` a literal.
    Compare(Cmp, Datum),
    /// Both ends included, as in SQL.
    Between(Datum, Datum),
    NotBetween(Datum, Datum),
}

/// A comparison other than `=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    NotEquals,
    Less,
    LessEq,
    Greater,
    GreaterEq,
}

impl Cmp {
    /// Whether `a` and `b`, compared, pass.
    pub(crate) fn holds(self, a: &Datum, b: &Datum) -> bool {
        match self {
            Cmp::NotEquals => a != b,
            Cmp::Less => a < b,
            Cmp::LessEq => a <= b,
            Cmp::Greater => a > b,
            Cmp::GreaterEq => a >= b,
        }
    }

    pub(crate) fn sql(self) -> &'static str {
        match self {
            Cmp::NotEquals => "<>",
            Cmp::Less => "<",
            Cmp::LessEq => "<=",
            Cmp::Greater => ">",
            Cmp::GreaterEq => ">=",
        }
    }

    /// The comparison that passes exactly when this one doesn't, `None` for
    /// `<>`, whose opposite is `=`.
    pub(crate) fn negated(self) -> Option<Cmp> {
        match self {
            Cmp::NotEquals => None,
            Cmp::Less => Some(Cmp::GreaterEq),
            Cmp::LessEq => Some(Cmp::Greater),
            Cmp::Greater => Some(Cmp::LessEq),
            Cmp::GreaterEq => Some(Cmp::Less),
        }
    }
}

impl Test {
    pub(crate) fn holds_for(&self, datum: &Datum) -> bool {
        match self {
            Test::Equals(v) => datum == v,
            Test::Compare(cmp, v) => cmp.holds(datum, v),
            Test::Between(low, high) => low <= datum && datum <= high,
            Test::NotBetween(low, high) => !(low <= datum && datum <= high),
        }
    }

    /// The literals it compares with.
    pub(crate) fn literals(&self) -> Vec<&Datum> {
        match self {
            Test::Equals(v) | Test::Compare(_, v) => vec![v],
            Test::Between(low, high) | Test::NotBetween(low, high) => vec![low, high],
        }
    }

    /// The test that passes exactly when this one doesn't: `NOT`.
    pub(crate) fn negated(self) -> Test {
        match self {
            Test::Equals(v) => Test::Compare(Cmp::NotEquals, v),
            Test::Compare(cmp, v) => match cmp.negated() {
                Some(cmp) => Test::Compare(cmp, v),
                None => Test::Equals(v),
            },
            Test::Between(low, high) => Test::NotBetween(low, high),
            Test::NotBetween(low, high) => Test::Between(low, high),
        }
    }

    /// As SQL, after the attribute: `= 'c64'`, `BETWEEN 1 AND 2`.
    pub(crate) fn sql(&self) -> String {
        match self {
            Test::Equals(v) => format!("= {}", Sql(v)),
            Test::Compare(cmp, v) => format!("{} {}", cmp.sql(), Sql(v)),
            Test::Between(low, high) => format!("BETWEEN {} AND {}", Sql(low), Sql(high)),
            Test::NotBetween(low, high) => {
                format!("NOT BETWEEN {} AND {}", Sql(low), Sql(high))
            }
        }
    }
}

/// `INSERT INTO table VALUES (…)`: the key first, then the attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insert {
    pub table: String,
    pub values: Vec<Datum>,
}

/// `DELETE FROM table [WHERE condition]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delete {
    pub table: String,
    pub condition: Option<Condition>,
    /// The rest of the `WHERE`, when it's more than an attribute against a
    /// literal: tests of expressions, run on the rows `condition` finds.
    pub test: Option<Box<crate::expr::Cond>>,
}

/// `UPDATE table SET assignments [WHERE condition]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub table: String,
    pub assignments: Vec<Assignment>,
    pub condition: Option<Condition>,
    /// As in [`Delete`].
    pub test: Option<Box<crate::expr::Cond>>,
}

/// `field = value`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub field: String,
    pub value: Value,
}

/// What an assignment stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Literal(Datum),
    /// A field of the row as it was, plus an integer.
    Plus(String, i64),
    /// Any other expression of the row as it was.
    Expr(crate::expr::Expr),
}

const RESERVED: [&str; 16] = [
    "SELECT", "DISTINCT", "WHERE", "BETWEEN", "AND", "OR", "NOT", "EXISTS", "IN", "INSERT", "INTO",
    "VALUES", "DELETE", "FROM", "UPDATE", "SET",
];

/// Parse one statement.
pub fn parse(text: &str) -> Result<Statement, ParseError> {
    let mut p = Parser {
        tokens: tokenize(text)?,
        next: 0,
    };
    let statement = if p.is_word("SELECT") {
        Statement::Select(select(&mut p)?)
    } else if p.is_word("INSERT") {
        Statement::Insert(insert(&mut p)?)
    } else if p.is_word("DELETE") {
        Statement::Delete(delete(&mut p)?)
    } else if p.is_word("UPDATE") {
        Statement::Update(update(&mut p)?)
    } else {
        return Err(p.error("SELECT, INSERT, DELETE or UPDATE"));
    };
    if *p.peek() != Token::End {
        return Err(p.error("the end"));
    }
    Ok(statement)
}

fn select(p: &mut Parser) -> Result<Select, ParseError> {
    let (distinct, fields) = projection(p)?;
    let (condition, test) = split_where(p)?;
    let test = test.map(Box::new);
    Ok(Select {
        distinct,
        fields,
        condition,
        test,
    })
}

/// `SELECT [DISTINCT] fields`.
pub(crate) fn projection(p: &mut Parser) -> Result<(bool, Fields), ParseError> {
    p.expect_word("SELECT")?;
    let distinct = p.is_word("DISTINCT");
    if distinct {
        p.advance();
    }
    if *p.peek() == Token::Star {
        p.advance();
        return Ok((distinct, Fields::All));
    }
    let mut items = vec![item(p)?];
    while *p.peek() == Token::Comma {
        p.advance();
        items.push(item(p)?);
    }
    // Attributes alone keep the plain form.
    let named: Option<Vec<String>> = items
        .iter()
        .map(|(e, alias)| match (e, alias) {
            (crate::expr::Expr::Attribute(n), None) => Some(n.clone()),
            _ => None,
        })
        .collect();
    if let Some(names) = named {
        return Ok((distinct, Fields::Named(names)));
    }
    let items = items
        .into_iter()
        .map(|(expr, alias)| {
            let name = alias.map_or_else(|| expr.to_string(), |a| a.to_ascii_lowercase());
            Item { expr, name }
        })
        .collect();
    Ok((distinct, Fields::Computed(items)))
}

/// `expression [AS name]`.
fn item(p: &mut Parser) -> Result<(crate::expr::Expr, Option<String>), ParseError> {
    if !matches!(
        p.peek(),
        Token::Word(_) | Token::Integer(_) | Token::String(_) | Token::LeftParen | Token::Minus
    ) {
        return Err(p.error("'*' or a field"));
    }
    let e = crate::expr::expr(p)?;
    if !p.is_word("AS") {
        return Ok((e, None));
    }
    p.advance();
    Ok((e, Some(name(p, "a name")?)))
}

/// A `WHERE`: any test of expressions. Its
/// first part that tests an attribute against a literal, alone or joined
/// to the rest by `AND`, becomes the condition the plan finds rows by, as in
/// a `SELECT`; whatever is left is tested on each row found.
fn split_where(
    p: &mut Parser,
) -> Result<(Option<Condition>, Option<crate::expr::Cond>), ParseError> {
    use crate::expr::Cond;
    if !p.is_word("WHERE") {
        return Ok((None, None));
    }
    p.advance();
    let start = p.next;
    // The store's own form first: what it parses keeps its plan.
    if let Ok(simple) = condition(p)
        && *p.peek() == Token::End
    {
        return Ok((Some(simple), None));
    }
    p.next = start;
    let mut parts = match crate::expr::cond(p)? {
        Cond::And(all) => all,
        one => vec![one],
    };
    let simple = parts
        .iter()
        .position(|c| as_condition(c).is_some());
    let condition = simple.map(|i| as_condition(&parts.remove(i)).expect("found"));
    let test = match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(Cond::And(parts)),
    };
    Ok((condition, test))
}

/// A test of an attribute against literals, as a [`Condition`].
fn as_condition(c: &crate::expr::Cond) -> Option<Condition> {
    use crate::expr::{Cond, Expr};
    let literal = |e: &Expr| match e {
        Expr::Literal(d) => Some(d.clone()),
        _ => None,
    };
    match c {
        Cond::Compare(l, cmp, r) => Some(Condition {
            field: l
                .as_attribute()?
                .to_string(),
            test: match cmp {
                None => Test::Equals(literal(r)?),
                Some(cmp) => Test::Compare(*cmp, literal(r)?),
            },
        }),
        Cond::Between {
            value,
            low,
            high,
            negated,
        } => {
            let (low, high) = (literal(low)?, literal(high)?);
            Some(Condition {
                field: value
                    .as_attribute()?
                    .to_string(),
                test: if *negated {
                    Test::NotBetween(low, high)
                } else {
                    Test::Between(low, high)
                },
            })
        }
        _ => None,
    }
}

pub(crate) fn name(p: &mut Parser, expected: &str) -> Result<String, ParseError> {
    match p.peek() {
        Token::Word(w) if !RESERVED.contains(&w.as_str()) => {
            let w = w.clone();
            p.advance();
            Ok(w)
        }
        _ => Err(p.error(expected)),
    }
}

/// What follows an attribute in a condition: `= literal`, `<> literal`,
/// `< literal` and the like, or `[NOT] BETWEEN literal AND literal`.
pub(crate) fn test(p: &mut Parser) -> Result<Test, ParseError> {
    Ok(
        match p
            .peek()
            .clone()
        {
            Token::Equals => {
                p.advance();
                Test::Equals(literal(p)?)
            }
            Token::Order(cmp) => {
                p.advance();
                Test::Compare(cmp, literal(p)?)
            }
            Token::Word(w) if w == "BETWEEN" || w == "NOT" => {
                p.advance();
                if w == "NOT" {
                    p.expect_word("BETWEEN")?;
                }
                let low = literal(p)?;
                p.expect_word("AND")?;
                let high = literal(p)?;
                if w == "NOT" {
                    Test::NotBetween(low, high)
                } else {
                    Test::Between(low, high)
                }
            }
            _ => return Err(p.error("'=', '<>', '<', '<=', '>', '>=' or BETWEEN")),
        },
    )
}

fn condition(p: &mut Parser) -> Result<Condition, ParseError> {
    let field = name(p, "a field")?;
    let test = test(p)?;
    Ok(Condition { field, test })
}

pub(crate) fn literal(p: &mut Parser) -> Result<Datum, ParseError> {
    let datum = match p.peek() {
        Token::Integer(n) => Datum::Integer(*n),
        // The tokenizer cuts strings at ASCII quotes, so they stay UTF-8.
        Token::String(s) => Datum::Text(String::from_utf8_lossy(s).into_owned()),
        _ => return Err(p.error("a string or an integer")),
    };
    p.advance();
    Ok(datum)
}

pub(crate) fn insert(p: &mut Parser) -> Result<Insert, ParseError> {
    p.expect_word("INSERT")?;
    p.expect_word("INTO")?;
    let table = name(p, "a table")?;
    p.expect_word("VALUES")?;
    if *p.peek() != Token::LeftParen {
        return Err(p.error("'('"));
    }
    p.advance();
    let mut values = vec![constant(p)?];
    while *p.peek() == Token::Comma {
        p.advance();
        values.push(constant(p)?);
    }
    if *p.peek() != Token::RightParen {
        return Err(p.error("',' or ')'"));
    }
    p.advance();
    Ok(Insert { table, values })
}

/// An expression that names no attribute, computed: a value of `VALUES`.
pub(crate) fn constant(p: &mut Parser) -> Result<Datum, ParseError> {
    let at = p.next;
    let e = crate::expr::expr(p)?;
    let fail = |e: Error| ParseError {
        at: p.tokens[at].0,
        message: e.to_string(),
    };
    let (bound, _) = e
        .bind(&|name| {
            Err(Error::Expression(format!(
                "a value of VALUES can't name an attribute, and {} is one",
                name.to_ascii_lowercase()
            )))
        })
        .map_err(fail)?;
    bound
        .constant()
        .map_err(fail)
}

pub(crate) fn delete(p: &mut Parser) -> Result<Delete, ParseError> {
    p.expect_word("DELETE")?;
    p.expect_word("FROM")?;
    let table = name(p, "a table")?;
    let (condition, test) = split_where(p)?;
    let test = test.map(Box::new);
    Ok(Delete {
        table,
        condition,
        test,
    })
}

pub(crate) fn update(p: &mut Parser) -> Result<Update, ParseError> {
    p.expect_word("UPDATE")?;
    let table = name(p, "a table")?;
    p.expect_word("SET")?;
    let mut assignments = vec![assignment(p)?];
    while *p.peek() == Token::Comma {
        p.advance();
        assignments.push(assignment(p)?);
    }
    let (condition, test) = split_where(p)?;
    let test = test.map(Box::new);
    Ok(Update {
        table,
        assignments,
        condition,
        test,
    })
}

fn assignment(p: &mut Parser) -> Result<Assignment, ParseError> {
    let field = name(p, "a field")?;
    if *p.peek() != Token::Equals {
        return Err(p.error("'='"));
    }
    p.advance();
    use crate::expr::{Expr, Op};
    // A literal and an attribute plus an integer keep their own forms.
    let value = match crate::expr::expr(p)? {
        Expr::Literal(d) => Value::Literal(d),
        Expr::Binary(Op::Add, l, r) => match (*l, *r) {
            (Expr::Attribute(source), Expr::Literal(Datum::Integer(n))) => Value::Plus(source, n),
            (l, r) => Value::Expr(Expr::Binary(Op::Add, Box::new(l), Box::new(r))),
        },
        e => Value::Expr(e),
    };
    Ok(Assignment { field, value })
}

/// How a full scan reads a store with one table.
const WHOLE_STORE: &str = "fold: every row";

/// A tree of operators over rows of [`Datum`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Every row: one `fold`.
    FullScan,
    /// At most one row: one keydir lookup.
    Get(String),
    /// The rows from `low` to `high`, both included, in key order.
    RangeScan(String, String),
    /// The input's rows whose field `index` passes `test`.
    Filter {
        index: usize,
        name: String,
        test: Test,
        input: Box<Plan>,
    },
    /// The fields at `indices` of each of the input's rows.
    Project {
        indices: Vec<usize>,
        names: Vec<String>,
        input: Box<Plan>,
    },
    /// The input's rows, each once.
    Distinct(Box<Plan>),
    /// The values of expressions of each of the input's rows: bound, and
    /// as written.
    Compute {
        items: Vec<(crate::expr::Bound, Item)>,
        input: Box<Plan>,
    },
    /// The input's rows that pass a test of expressions: bound, and as
    /// written.
    Test {
        test: crate::expr::BoundCond,
        written: crate::expr::Cond,
        input: Box<Plan>,
    },
    /// The rows whose field `attribute` passes `test`, found in the index
    /// on it: a range of entries, then a `get` for each. Only in a sorted
    /// store, and only for a table of a catalog.
    IndexScan {
        attribute: usize,
        name: String,
        test: Test,
    },
}

/// The prefix of the index entries of table `id`. Rows are under `id`,
/// which is never negative, so the two never share a key.
pub(crate) fn index_id(id: i64) -> i64 {
    -1 - id
}

/// The stored key of the index entry that says the row with key `key` of
/// table `table` has `value` in attribute `attribute`. The entry has no
/// value: its key is all it says.
pub(crate) fn index_entry(table: i64, attribute: i64, value: &Datum, key: &str) -> Vec<u8> {
    encode_key(&[
        Datum::Integer(index_id(table)),
        Datum::Integer(attribute),
        value.clone(),
        Datum::Text(key.into()),
    ])
}

/// The two ends of a range of stored keys.
pub(crate) type KeyBounds = (Bound<Vec<u8>>, Bound<Vec<u8>>);

/// The entries of the index on attribute `attribute` of table `table` whose
/// value passes `test`, as a range of the store, if it is one.
pub(crate) fn index_range(table: i64, attribute: i64, test: &Test) -> Option<KeyBounds> {
    let at = |value: Option<&Datum>| {
        let mut parts = vec![Datum::Integer(index_id(table)), Datum::Integer(attribute)];
        parts.extend(value.cloned());
        encode_key(&parts)
    };
    // Every entry with a value starts with the value's encoding, and goes
    // on with a text tag, below 0xff.
    let past = |value: &Datum| {
        let mut end = at(Some(value));
        end.push(0xff);
        end
    };
    let (_, all) = prefix_range(&at(None));
    Some(match test {
        Test::Equals(v) => prefix_range(&at(Some(v))),
        Test::Between(low, high) => (Bound::Included(at(Some(low))), Bound::Excluded(past(high))),
        Test::Compare(Cmp::Less, high) => {
            (Bound::Included(at(None)), Bound::Excluded(at(Some(high))))
        }
        Test::Compare(Cmp::LessEq, high) => {
            (Bound::Included(at(None)), Bound::Excluded(past(high)))
        }
        Test::Compare(Cmp::Greater, low) => (Bound::Included(past(low)), all),
        Test::Compare(Cmp::GreaterEq, low) => (Bound::Included(at(Some(low))), all),
        Test::Compare(Cmp::NotEquals, _) | Test::NotBetween(..) => return None,
    })
}

/// Decide how to answer `select`, checking its names and literals against
/// the schema.
pub fn plan(select: &Select, schema: &Schema, order: KeyOrder) -> Result<Plan, Error> {
    let projection = match &select.fields {
        Fields::All | Fields::Computed(_) => None,
        Fields::Named(names) => Some(
            names
                .iter()
                .map(|name| schema.index_of(name))
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    let condition = match &select.condition {
        None => None,
        Some(c) => {
            let index = schema.index_of(&c.field)?;
            for v in c
                .test
                .literals()
            {
                schema.check(index, v)?;
            }
            Some((
                index,
                c.test
                    .clone(),
            ))
        }
    };

    // The selection picks the leaf. Only the key has an index.
    let at_most_one_row = matches!(&condition, Some((0, Test::Equals(_))));
    let mut plan = match condition {
        None => Plan::FullScan,
        Some((0, Test::Equals(Datum::Text(key)))) => Plan::Get(key),
        Some((0, Test::Between(Datum::Text(low), Datum::Text(high))))
            if order == KeyOrder::Sorted =>
        {
            Plan::RangeScan(low, high)
        }
        Some((index, test)) => Plan::Filter {
            index,
            name: schema.columns[index]
                .0
                .clone(),
            test,
            input: Box::new(Plan::FullScan),
        },
    };
    plan = with_test(
        plan,
        select
            .test
            .as_deref(),
        schema,
    )?;
    let mut keeps_key = projection
        .as_ref()
        .is_none_or(|indices| indices.contains(&0));
    if let Fields::Computed(items) = &select.fields {
        let mut computed = Vec::new();
        for item in items {
            let (bound, _) = item
                .expr
                .bind(&|n| {
                    let i = schema.index_of(n)?;
                    Ok((i, schema.columns[i].1))
                })?;
            computed.push((bound, item.clone()));
        }
        keeps_key = computed
            .iter()
            .any(|(b, _)| *b == crate::expr::Bound::Attribute(0));
        plan = Plan::Compute {
            items: computed,
            input: Box::new(plan),
        };
    }
    if let Some(indices) = projection {
        let names = indices
            .iter()
            .map(|&i| {
                schema.columns[i]
                    .0
                    .clone()
            })
            .collect();
        plan = Plan::Project {
            indices,
            names,
            input: Box::new(plan),
        };
    }
    if select.distinct && !keeps_key && !at_most_one_row {
        plan = Plan::Distinct(Box::new(plan));
    }
    Ok(plan)
}

/// A query's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Datum>>,
    /// How many records the plan's leaf read from the store.
    pub visited: usize,
}

/// Where a table's rows are kept. A store with one table keeps each row
/// under its key. A store with several keeps each under the composite key
/// `(id, key)`, so a table's rows are one range of keys.
#[derive(Clone, Copy)]
pub struct Extent<'a> {
    pub store: &'a Engine,
    pub table: Option<i64>,
    /// Where to note each row read, by its stored key, with the value read,
    /// or `None` for a `get` that found nothing.
    pub reads: Option<&'a std::sync::Mutex<Vec<Read>>>,
}

/// A row a plan read: its stored key, and its value, or `None` if a `get`
/// found nothing there.
pub type Read = (Vec<u8>, Option<Vec<u8>>);

impl<'a> Extent<'a> {
    /// The whole store, one row per key.
    pub fn whole(store: &'a Engine) -> Self {
        Extent {
            store,
            table: None,
            reads: None,
        }
    }

    /// The rows of table `id`.
    pub fn table(store: &'a Engine, id: i64) -> Self {
        Extent {
            store,
            table: Some(id),
            reads: None,
        }
    }

    /// Note that the row stored at `key` was read, with `value`.
    fn note(&self, key: &[u8], value: Option<&[u8]>) {
        if let Some(reads) = self.reads {
            reads
                .lock()
                .expect("no reader panics holding it")
                .push((key.to_vec(), value.map(<[u8]>::to_vec)));
        }
    }

    /// The store's key for the row with key `key`.
    pub fn key(&self, key: &str) -> Vec<u8> {
        match self.table {
            None => key
                .as_bytes()
                .to_vec(),
            Some(id) => encode_key(&[Datum::Integer(id), Datum::Text(key.to_string())]),
        }
    }

    /// A stored record as a row of `schema`.
    pub(crate) fn row(
        &self,
        schema: &Schema,
        key: &[u8],
        value: &[u8],
    ) -> Result<Vec<Datum>, Error> {
        let Some(id) = self.table else {
            return schema.row(key, value);
        };
        match decode_key(key)
            .ok()
            .as_deref()
        {
            Some([Datum::Integer(t), Datum::Text(k)]) if *t == id => {
                schema.row(k.as_bytes(), value)
            }
            _ => Err(Error::BadRecord {
                key: String::from_utf8_lossy(key).into_owned(),
                why: format!("the key isn't a row of table {id}"),
            }),
        }
    }

    /// Every row, in key order if the keydir is sorted. `visited` counts the
    /// records read, which in a hashed store are all of them.
    fn each(
        &self,
        schema: &Schema,
        visited: &mut usize,
        emit: &mut dyn FnMut(Vec<Datum>),
    ) -> Result<(), Error> {
        let prefix = self
            .table
            .map(|id| encode_key(&[Datum::Integer(id)]));
        if let (Some(prefix), KeyOrder::Sorted) = (
            &prefix,
            self.store
                .key_order(),
        ) {
            let (start, end) = prefix_range(prefix);
            let range = self
                .store
                .scan(
                    start
                        .as_ref()
                        .map(Vec::as_slice),
                    end.as_ref()
                        .map(Vec::as_slice),
                )?;
            for (key, value) in range {
                *visited += 1;
                self.note(&key, Some(&value));
                emit(self.row(schema, &key, &value)?);
            }
            return Ok(());
        }
        let mut failed = None;
        self.store
            .fold(
                |key, value, ()| {
                    *visited += 1;
                    let ours = prefix
                        .as_ref()
                        .is_none_or(|p| key.starts_with(p));
                    if failed.is_none() && ours {
                        self.note(key, Some(value));
                        match self.row(schema, key, value) {
                            Ok(row) => emit(row),
                            Err(e) => failed = Some(e),
                        }
                    }
                },
                (),
            )?;
        failed.map_or(Ok(()), Err)
    }
}

/// Run `plan` against `store`.
pub fn execute(plan: &Plan, schema: &Schema, store: &Engine) -> Result<Rows, Error> {
    execute_in(plan, schema, Extent::whole(store))
}

/// Run `plan` against the rows in `extent`.
pub fn execute_in(plan: &Plan, schema: &Schema, extent: Extent) -> Result<Rows, Error> {
    let mut rows = Vec::new();
    let mut visited = 0;
    run(plan, schema, extent, &mut visited, &mut |row| {
        rows.push(row)
    })?;
    Ok(Rows {
        columns: plan.columns(schema),
        rows,
        visited,
    })
}

fn run(
    plan: &Plan,
    schema: &Schema,
    extent: Extent,
    visited: &mut usize,
    emit: &mut dyn FnMut(Vec<Datum>),
) -> Result<(), Error> {
    match plan {
        Plan::FullScan => extent.each(schema, visited, emit),
        Plan::Get(key) => {
            let key = extent.key(key);
            let found = extent
                .store
                .get(&key)?;
            extent.note(&key, found.as_deref());
            if let Some(value) = found {
                *visited += 1;
                emit(extent.row(schema, &key, &value)?);
            }
            Ok(())
        }
        Plan::RangeScan(low, high) => {
            let range = extent
                .store
                .scan(
                    Bound::Included(&extent.key(low)),
                    Bound::Included(&extent.key(high)),
                )?;
            for (key, value) in range {
                *visited += 1;
                extent.note(&key, Some(&value));
                emit(extent.row(schema, &key, &value)?);
            }
            Ok(())
        }
        Plan::Filter {
            index, test, input, ..
        } => run(input, schema, extent, visited, &mut |row| {
            if test.holds_for(&row[*index]) {
                emit(row);
            }
        }),
        Plan::Compute { items, input } => {
            let mut failed = None;
            run(input, schema, extent, visited, &mut |row| {
                if failed.is_some() {
                    return;
                }
                let values: Result<Vec<Datum>, Error> = items
                    .iter()
                    .map(|(b, _)| b.eval(&row))
                    .collect();
                match values {
                    Ok(values) => emit(values),
                    Err(e) => failed = Some(e),
                }
            })?;
            failed.map_or(Ok(()), Err)
        }
        Plan::Test { test, input, .. } => {
            let mut failed = None;
            run(input, schema, extent, visited, &mut |row| {
                if failed.is_some() {
                    return;
                }
                match test.holds(&row) {
                    Ok(true) => emit(row),
                    Ok(false) => {}
                    Err(e) => failed = Some(e),
                }
            })?;
            failed.map_or(Ok(()), Err)
        }
        Plan::Project { indices, input, .. } => run(input, schema, extent, visited, &mut |row| {
            emit(
                indices
                    .iter()
                    .map(|&i| row[i].clone())
                    .collect(),
            );
        }),
        Plan::Distinct(input) => {
            let mut seen = HashSet::new();
            run(input, schema, extent, visited, &mut |row| {
                if seen.insert(row.clone()) {
                    emit(row);
                }
            })
        }
        Plan::IndexScan {
            attribute, test, ..
        } => {
            let (Some(id), Some((low, high))) = (
                extent.table,
                extent
                    .table
                    .and_then(|id| index_range(id, schema.id_of(*attribute), test)),
            ) else {
                unreachable!("an index scan is planned for a table of a catalog, on a range");
            };
            let entries = extent
                .store
                .scan(
                    low.as_ref()
                        .map(Vec::as_slice),
                    high.as_ref()
                        .map(Vec::as_slice),
                )?;
            for (entry, _) in entries {
                *visited += 1;
                let parts = decode_key(&entry).map_err(|why| Error::BadRecord {
                    key: String::from_utf8_lossy(&entry).into_owned(),
                    why,
                })?;
                let Some(Datum::Text(key)) = parts.last() else {
                    return Err(Error::BadRecord {
                        key: String::from_utf8_lossy(&entry).into_owned(),
                        why: format!("not an index entry of table {id}"),
                    });
                };
                let stored = extent.key(key);
                if let Some(value) = extent
                    .store
                    .get(&stored)?
                {
                    *visited += 1;
                    extent.note(&stored, Some(&value));
                    // The row's value is tested again: an entry and its
                    // row change in one batch, but the row is read after.
                    let row = extent.row(schema, &stored, &value)?;
                    if test.holds_for(&row[*attribute]) {
                        emit(row);
                    }
                }
            }
            Ok(())
        }
    }
}

impl Plan {
    fn columns(&self, schema: &Schema) -> Vec<String> {
        match self {
            Plan::FullScan | Plan::Get(_) | Plan::RangeScan(..) | Plan::IndexScan { .. } => schema
                .names()
                .iter()
                .map(|n| n.to_string())
                .collect(),
            Plan::Filter { input, .. } | Plan::Test { input, .. } | Plan::Distinct(input) => {
                input.columns(schema)
            }
            Plan::Project { names, .. } => names.clone(),
            Plan::Compute { items, .. } => items
                .iter()
                .map(|(_, item)| {
                    item.name
                        .clone()
                })
                .collect(),
        }
    }

    /// Whether `row`, read again by its key, still passes this plan's
    /// conditions. A leaf's own condition is on the key, which a row keeps.
    fn still_selects(&self, row: &[Datum]) -> Result<bool, Error> {
        Ok(match self {
            Plan::FullScan | Plan::Get(_) | Plan::RangeScan(..) => true,
            Plan::IndexScan {
                attribute, test, ..
            } => test.holds_for(&row[*attribute]),
            Plan::Filter {
                index, test, input, ..
            } => test.holds_for(&row[*index]) && input.still_selects(row)?,
            Plan::Test { test, input, .. } => test.holds(row)? && input.still_selects(row)?,
            Plan::Project { input, .. } | Plan::Compute { input, .. } | Plan::Distinct(input) => {
                input.still_selects(row)?
            }
        })
    }

    /// `full_scan` says how the rows of a full scan are read.
    pub(crate) fn explain(
        &self,
        f: &mut fmt::Formatter<'_>,
        depth: usize,
        full_scan: &str,
    ) -> fmt::Result {
        let indent = "  ".repeat(depth);
        match self {
            Plan::FullScan => writeln!(f, "{indent}FullScan ({full_scan})"),
            Plan::Get(key) => {
                writeln!(
                    f,
                    "{indent}Get {} (get: one lookup)",
                    Literal(key.as_bytes())
                )
            }
            Plan::RangeScan(low, high) => writeln!(
                f,
                "{indent}RangeScan {} .. {} (scan: sorted keydir)",
                Literal(low.as_bytes()),
                Literal(high.as_bytes())
            ),
            Plan::Filter {
                name, test, input, ..
            } => {
                writeln!(f, "{indent}Filter {name} {}", test.sql())?;
                input.explain(f, depth + 1, full_scan)
            }
            Plan::Test { written, input, .. } => {
                writeln!(f, "{indent}Filter {written}")?;
                input.explain(f, depth + 1, full_scan)
            }
            Plan::Compute { items, input } => {
                let labels: Vec<String> = items
                    .iter()
                    .map(|(_, item)| item.label())
                    .collect();
                writeln!(f, "{indent}Project {}", labels.join(", "))?;
                input.explain(f, depth + 1, full_scan)
            }
            Plan::Project { names, input, .. } => {
                writeln!(f, "{indent}Project {}", names.join(", "))?;
                input.explain(f, depth + 1, full_scan)
            }
            Plan::IndexScan { name, test, .. } => writeln!(
                f,
                "{indent}IndexScan {name} {} (scan: the index on {name}, then a get per entry)",
                test.sql()
            ),
            Plan::Distinct(input) => {
                writeln!(f, "{indent}Distinct")?;
                input.explain(f, depth + 1, full_scan)
            }
        }
    }
}

/// The plan as an indented tree, root first.
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.explain(f, 0, WHOLE_STORE)
    }
}

/// Fail unless `table` is the store, the one table of a store without a
/// catalog.
fn the_store(table: &str) -> Result<(), Error> {
    if table.eq_ignore_ascii_case("store") {
        Ok(())
    } else {
        Err(Error::NoSuchTable(table.to_ascii_lowercase()))
    }
}

/// Check `insert` against the schema, and split it into the key and the
/// bytes of the value.
pub fn encode_insert(insert: &Insert, schema: &Schema) -> Result<(Vec<u8>, Vec<u8>), Error> {
    the_store(&insert.table)?;
    let (key, value) = encode_values(&insert.values, schema)?;
    Ok((key.into_bytes(), value))
}

/// Check a row's values against the schema, and split them into the key
/// and the bytes of the value.
pub fn encode_values(values: &[Datum], schema: &Schema) -> Result<(String, Vec<u8>), Error> {
    if values.len()
        != schema
            .columns
            .len()
    {
        return Err(Error::WrongArity {
            expected: schema
                .names()
                .iter()
                .map(|n| n.to_string())
                .collect(),
            found: values.len(),
        });
    }
    for (index, datum) in values
        .iter()
        .enumerate()
    {
        schema.check(index, datum)?;
    }
    let Datum::Text(key) = &values[0] else {
        unreachable!("the key's domain is text");
    };
    Ok((key.clone(), schema.encode(&values[1..])))
}

/// Run an `INSERT`: the row goes in only if its key isn't in the store. The
/// check and the put are one batch, so no other writer can get in between.
pub fn insert_row(insert: &Insert, schema: &Schema, store: &Engine) -> Result<(), Error> {
    the_store(&insert.table)?;
    insert_in(&insert.values, schema, Extent::whole(store), &Unguarded)
}

/// The constraints between tables, which a write to one table has to
/// check. For each row a statement changes, [`Guard::row`] either refuses
/// the change or names the rows of other tables it depends on, and
/// [`Held::ops`] adds checks on those rows to the statement's batch.
pub trait Guard {
    /// `old` is the row before the write, `None` for an insert, and `new`
    /// the row after it, `None` for a delete.
    fn row(
        &self,
        old: Option<&[Datum]>,
        new: Option<&[Datum]>,
        held: &mut Held,
    ) -> Result<(), Error>;

    /// An empty set of rows to hold, checked as this guard checks them.
    fn held(&self) -> Held {
        Held::default()
    }
}

/// No constraints: a table nothing references, and that references nothing.
pub struct Unguarded;

impl Guard for Unguarded {
    fn row(&self, _: Option<&[Datum]>, _: Option<&[Datum]>, _: &mut Held) -> Result<(), Error> {
        Ok(())
    }
}

/// How a batch checks a row it depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The row is there and unchanged since it was read, and the batch
    /// writes it again, unchanged, so a batch that read it earlier fails.
    Touch,
    /// The row is there. Nothing stops a delete from removing it as soon as
    /// the batch is in.
    Exists,
}

/// The rows of other tables that a write depends on: each has to exist
/// when its batch goes in.
#[derive(Debug)]
pub struct Held {
    hold: Hold,
    /// The stored key, and the attribute, table and key that name it.
    rows: std::collections::BTreeMap<Vec<u8>, (String, String, String)>,
    /// Other writes that go in the same batch: index entries, and the rows
    /// a cascade deletes.
    writes: Vec<Op>,
    /// The stored keys of the rows the batch deletes, so far: a cascade
    /// that comes back to one stops there.
    gone: std::collections::BTreeSet<Vec<u8>>,
    /// The stored keys of the rows a cascade deletes.
    cascaded: std::collections::BTreeSet<Vec<u8>>,
    /// The catalog row of each table the batch writes, and the version the
    /// statement planned with: the batch checks it's unchanged.
    catalogs: std::collections::BTreeMap<Vec<u8>, u64>,
}

impl Default for Held {
    fn default() -> Self {
        Held::new(Hold::Touch)
    }
}

impl Held {
    pub fn new(hold: Hold) -> Self {
        Held {
            hold,
            rows: Default::default(),
            writes: Vec::new(),
            gone: Default::default(),
            cascaded: Default::default(),
            catalogs: Default::default(),
        }
    }

    /// Whether the batch checks the catalog row stored at `stored` already.
    pub fn has_catalog(&self, stored: &[u8]) -> bool {
        self.catalogs
            .contains_key(stored)
    }

    /// Check that the catalog row stored at `stored` still has `version`.
    pub fn catalog(&mut self, stored: Vec<u8>, version: u64) {
        self.catalogs
            .insert(stored, version);
    }

    /// Record that the batch deletes the row stored at `stored`. False if
    /// it already did.
    pub fn going(&mut self, stored: &[u8]) -> bool {
        self.gone
            .insert(stored.to_vec())
    }

    /// Whether the batch deletes the row stored at `stored` already.
    pub fn is_going(&self, stored: &[u8]) -> bool {
        self.gone
            .contains(stored)
    }

    /// Delete the row stored at `stored`, whose version is `version`,
    /// because a row it names goes.
    pub fn cascade(&mut self, stored: Vec<u8>, version: u64) {
        self.writes
            .push(Op::Check {
                key: stored.clone(),
                cond: Cond::Version(version),
            });
        self.writes
            .push(Op::Delete {
                key: stored.clone(),
            });
        self.cascaded
            .insert(stored);
    }

    /// How many rows a cascade deletes that `batch` doesn't delete itself.
    pub fn cascaded(&self, batch: &[Op]) -> usize {
        self.cascaded
            .iter()
            .filter(|stored| !deletes(batch, stored))
            .count()
    }

    /// Write `op` in the same batch as the row.
    pub fn write(&mut self, op: Op) {
        self.writes
            .push(op);
    }

    /// The row stored at `stored`, which `attribute` names by `key` in
    /// `table`.
    pub fn hold(&mut self, stored: Vec<u8>, attribute: &str, table: &str, key: &str) {
        self.rows
            .entry(stored)
            .or_insert_with(|| (attribute.into(), table.into(), key.into()));
    }

    /// The checks, one per row however many rows name it: a check that sees
    /// the batch's own write of a row would fail. A row that `batch` writes
    /// is checked by it already, and a touch would put back its old value.
    pub fn ops(&self, store: &Engine, batch: &[Op]) -> Result<Vec<Op>, Error> {
        let mut ops: Vec<Op> = self
            .catalogs
            .iter()
            .map(|(key, version)| Op::Check {
                key: key.clone(),
                cond: Cond::Version(*version),
            })
            .collect();
        for (stored, (attribute, table, key)) in &self.rows {
            if batch
                .iter()
                .any(|op| matches!(op, Op::Put { key, .. } if key == stored))
            {
                continue;
            }
            let Some(current) = store.get_versioned(stored)? else {
                return Err(Error::UnknownReference {
                    attribute: attribute.clone(),
                    table: table.clone(),
                    key: key.clone(),
                });
            };
            match self.hold {
                Hold::Touch => {
                    ops.push(Op::Check {
                        key: stored.clone(),
                        cond: Cond::Version(current.version),
                    });
                    ops.push(Op::Put {
                        key: stored.clone(),
                        value: current.value,
                    });
                }
                Hold::Exists => ops.push(Op::Check {
                    key: stored.clone(),
                    cond: Cond::Exists,
                }),
            }
        }
        // A row the batch deletes already isn't checked or deleted again: a
        // check of it after its delete would fail.
        for op in &self.writes {
            let again = match op {
                Op::Check {
                    key,
                    cond: Cond::Version(_),
                } => deletes(batch, key),
                Op::Delete { key } => {
                    deletes(batch, key)
                        && self
                            .cascaded
                            .contains(key)
                }
                _ => false,
            };
            if !again {
                ops.push(op.clone());
            }
        }
        Ok(ops)
    }
}

/// Whether `batch` deletes the row stored at `stored`.
fn deletes(batch: &[Op], stored: &[u8]) -> bool {
    batch
        .iter()
        .any(|op| matches!(op, Op::Delete { key } if key == stored))
}

/// [`insert_row`], of `values`, into the rows in `extent`, with the checks
/// `guard` adds. A failed check of a held row means another writer changed
/// it, and the insert starts over.
pub fn insert_in(
    values: &[Datum],
    schema: &Schema,
    extent: Extent,
    guard: &dyn Guard,
) -> Result<(), Error> {
    let (key, value) = encode_values(values, schema)?;
    let stored = extent.key(&key);
    for attempt in 0..WRITE_ATTEMPTS {
        let mut held = guard.held();
        guard.row(None, Some(values), &mut held)?;
        let mut batch = vec![
            Op::Check {
                key: stored.clone(),
                cond: Cond::Absent,
            },
            Op::Put {
                key: stored.clone(),
                value: value.clone(),
            },
        ];
        let held = held.ops(extent.store, &batch)?;
        batch.extend(held);
        match extent
            .store
            .write_batch(batch)
            .wait()
        {
            Ok(_) => return Ok(()),
            Err(yabiir::Error::ConditionFailed { index: 0 }) => {
                return Err(Error::DuplicateKey(key));
            }
            Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
}

/// Decide which rows a `DELETE` removes: the plan of the `SELECT *` with the
/// same condition.
pub fn plan_delete(delete: &Delete, schema: &Schema, order: KeyOrder) -> Result<Plan, Error> {
    the_store(&delete.table)?;
    let plan = plan_where(
        delete
            .condition
            .as_ref(),
        schema,
        order,
    )?;
    with_test(
        plan,
        delete
            .test
            .as_deref(),
        schema,
    )
}

/// The plan of `SELECT *` with `condition`: the rows a write changes.
pub fn plan_where(
    condition: Option<&Condition>,
    schema: &Schema,
    order: KeyOrder,
) -> Result<Plan, Error> {
    let select = Select {
        distinct: false,
        fields: Fields::All,
        condition: condition.cloned(),
        test: None,
    };
    plan(&select, schema, order)
}

/// `plan` with a test of expressions on top, its domains checked against
/// `schema`.
pub fn with_test(
    plan: Plan,
    test: Option<&crate::expr::Cond>,
    schema: &Schema,
) -> Result<Plan, Error> {
    let Some(written) = test else {
        return Ok(plan);
    };
    let test = written.bind(&|n| {
        let i = schema.index_of(n)?;
        Ok((i, schema.columns[i].1))
    })?;
    Ok(Plan::Test {
        test,
        written: written.clone(),
        input: Box::new(plan),
    })
}

/// What a `DELETE` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deleted {
    pub rows: usize,
    /// The rows of other tables a cascade deleted with them.
    pub cascaded: usize,
    /// How many records the plan's leaf read, over every attempt.
    pub visited: usize,
}

/// How many times a write starts over before it reports a conflict.
pub(crate) const WRITE_ATTEMPTS: usize = 1000;

static RETRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times, in this process, a write has started over because a
/// check failed. For measurements.
#[doc(hidden)]
pub fn retries() -> u64 {
    RETRIES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Wait before attempt `attempt + 1` of a write whose check failed. Writers
/// that retry at once keep colliding, and one can lose every time, so each
/// waits a random time from a range that doubles up to about a millisecond.
pub(crate) fn back_off(attempt: usize) {
    use std::hash::{BuildHasher, RandomState};
    RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ceiling = 1u64 << attempt.min(10);
    let micros = RandomState::new().hash_one(attempt) % ceiling;
    if micros == 0 {
        std::thread::yield_now();
    } else {
        std::thread::sleep(std::time::Duration::from_micros(micros));
    }
}

/// Run a `DELETE`: find the rows, then remove them in one batch, each guarded
/// by the version it had when it was checked against the condition. Either
/// every row goes or none does, and a row that changed in between stops the
/// batch, which starts over. A row that starts to match after the scan stays.
pub fn delete_rows(plan: &Plan, schema: &Schema, store: &Engine) -> Result<Deleted, Error> {
    delete_in(plan, schema, Extent::whole(store), &Unguarded)
}

/// [`delete_rows`], from the rows in `extent`, with the checks `guard` adds.
pub fn delete_in(
    plan: &Plan,
    schema: &Schema,
    extent: Extent,
    guard: &dyn Guard,
) -> Result<Deleted, Error> {
    let store = extent.store;
    let mut visited = 0;
    for attempt in 0..WRITE_ATTEMPTS {
        let found = execute_in(plan, schema, extent)?;
        visited += found.visited;
        let mut batch = Vec::with_capacity(
            2 * found
                .rows
                .len(),
        );
        let mut held = guard.held();
        for row in &found.rows {
            let Datum::Text(key) = &row[0] else {
                unreachable!("the key's domain is text");
            };
            let key = extent.key(key);
            let Some(current) = store.get_versioned(&key)? else {
                continue;
            };
            let old = extent.row(schema, &key, &current.value)?;
            if plan.still_selects(&old)? {
                guard.row(Some(&old), None, &mut held)?;
                batch.push(Op::Check {
                    key: key.clone(),
                    cond: Cond::Version(current.version),
                });
                batch.push(Op::Delete { key });
            }
        }
        let rows = batch.len() / 2;
        if rows == 0 {
            return Ok(Deleted {
                rows,
                cascaded: 0,
                visited,
            });
        }
        let cascaded = held.cascaded(&batch);
        let held = held.ops(store, &batch)?;
        batch.extend(held);
        match store
            .write_batch(batch)
            .wait()
        {
            Ok(_) => {
                return Ok(Deleted {
                    rows,
                    cascaded,
                    visited,
                });
            }
            Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
}

/// How an `UPDATE` computes one field.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Compute {
    Set(Datum),
    Add(usize, i64),
    Expr(crate::expr::Bound),
}

/// Which rows an `UPDATE` changes, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePlan {
    selection: Plan,
    sets: Vec<(usize, Compute)>,
    label: String,
}

impl UpdatePlan {
    /// The same assignments, on the rows that also pass `test`.
    pub fn with_test(
        self,
        test: Option<&crate::expr::Cond>,
        schema: &Schema,
    ) -> Result<Self, Error> {
        Ok(UpdatePlan {
            selection: with_test(self.selection, test, schema)?,
            ..self
        })
    }

    /// The same assignments, with the rows they change chosen by
    /// `choose(selection)` instead.
    pub(crate) fn with_selection(self, choose: impl FnOnce(Plan) -> Plan) -> UpdatePlan {
        UpdatePlan {
            selection: choose(self.selection),
            ..self
        }
    }

    /// The row with the assignments applied, all computed from the old row.
    fn apply(&self, old: &[Datum], schema: &Schema) -> Result<Vec<Datum>, Error> {
        let mut new = old.to_vec();
        for (index, compute) in &self.sets {
            new[*index] = match compute {
                Compute::Set(datum) => datum.clone(),
                Compute::Add(source, n) => {
                    let Datum::Integer(v) = old[*source] else {
                        unreachable!("the planner checked the domain");
                    };
                    Datum::Integer(
                        v.checked_add(*n)
                            .ok_or_else(|| {
                                Error::Overflow(
                                    schema.columns[*index]
                                        .0
                                        .clone(),
                                )
                            })?,
                    )
                }
                Compute::Expr(bound) => bound.eval(old)?,
            };
        }
        Ok(new)
    }
}

/// The plan as an indented tree, root first.
impl fmt::Display for UpdatePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Update {} (one batch)", self.label)?;
        self.selection
            .explain(f, 1, WHOLE_STORE)
    }
}

/// Check an `UPDATE` against the schema, and plan it.
pub fn plan_update(update: &Update, schema: &Schema, order: KeyOrder) -> Result<UpdatePlan, Error> {
    the_store(&update.table)?;
    let plan = plan_assignments(
        &update.assignments,
        update
            .condition
            .as_ref(),
        schema,
        order,
    )?;
    plan.with_test(
        update
            .test
            .as_deref(),
        schema,
    )
}

/// Check `assignments` against the schema, and plan them on the rows that
/// pass `condition`.
pub fn plan_assignments(
    assignments: &[Assignment],
    condition: Option<&Condition>,
    schema: &Schema,
    order: KeyOrder,
) -> Result<UpdatePlan, Error> {
    let mut sets: Vec<(usize, Compute)> = Vec::new();
    let mut labels = Vec::new();
    for assignment in assignments {
        let index = schema.index_of(&assignment.field)?;
        let name = &schema.columns[index].0;
        if sets
            .iter()
            .any(|(i, _)| *i == index)
        {
            return Err(Error::RepeatedField(name.clone()));
        }
        let compute = match &assignment.value {
            Value::Literal(datum) => {
                schema.check(index, datum)?;
                labels.push(format!("{name} = {}", Sql(datum)));
                Compute::Set(datum.clone())
            }
            Value::Plus(source, n) => {
                let from = schema.index_of(source)?;
                let source = &schema.columns[from].0;
                for (field, other) in [(name, source), (source, name)] {
                    if schema.columns[schema.index_of(field)?].1 != Domain::Integer {
                        return Err(Error::Domain {
                            field: field.clone(),
                            domain: Domain::Integer,
                            found: format!("{other} + {n}"),
                        });
                    }
                }
                labels.push(format!("{name} = {source} + {n}"));
                Compute::Add(from, *n)
            }
            Value::Expr(e) => {
                let (bound, domain) = e.bind(&|n| {
                    let i = schema.index_of(n)?;
                    Ok((i, schema.columns[i].1))
                })?;
                let wanted = schema.columns[index].1;
                if domain != wanted {
                    return Err(Error::Domain {
                        field: name.clone(),
                        domain: wanted,
                        found: e.to_string(),
                    });
                }
                labels.push(format!("{name} = {e}"));
                Compute::Expr(bound)
            }
        };
        sets.push((index, compute));
    }
    Ok(UpdatePlan {
        selection: plan_where(condition, schema, order)?,
        sets,
        label: labels.join(", "),
    })
}

/// What an `UPDATE` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Updated {
    pub rows: usize,
    /// How many records the plan's leaf read, over every attempt.
    pub visited: usize,
    /// How many times the batch failed its checks and started over.
    pub retries: usize,
}

/// Run an `UPDATE`: read each row with its version, compute the new row from
/// it, and write them all in one batch guarded by those versions. If any row
/// changed in between, nothing is written and the statement starts over. A
/// new key is a delete and an insert, and it must not be taken.
pub fn update_rows(plan: &UpdatePlan, schema: &Schema, store: &Engine) -> Result<Updated, Error> {
    update_in(plan, schema, Extent::whole(store), &Unguarded)
}

/// [`update_rows`], on the rows in `extent`, with the checks `guard` adds.
pub fn update_in(
    plan: &UpdatePlan,
    schema: &Schema,
    extent: Extent,
    guard: &dyn Guard,
) -> Result<Updated, Error> {
    let store = extent.store;
    let mut visited = 0;
    for retries in 0..WRITE_ATTEMPTS {
        let found = execute_in(&plan.selection, schema, extent)?;
        visited += found.visited;
        let mut batch = Vec::new();
        let mut rows = 0;
        let mut moved_to = None;
        let mut held = guard.held();
        for row in &found.rows {
            let Datum::Text(key) = &row[0] else {
                unreachable!("the key's domain is text");
            };
            let key = extent.key(key);
            let Some(current) = store.get_versioned(&key)? else {
                continue;
            };
            let old = extent.row(schema, &key, &current.value)?;
            if !plan
                .selection
                .still_selects(&old)?
            {
                continue;
            }
            let new = plan.apply(&old, schema)?;
            guard.row(Some(&old), Some(&new), &mut held)?;
            let Datum::Text(new_key) = &new[0] else {
                unreachable!("the key's domain is text");
            };
            rows += 1;
            let new_stored = extent.key(new_key);
            batch.push(Op::Check {
                key: key.clone(),
                cond: Cond::Version(current.version),
            });
            if new_stored != key {
                moved_to = Some(new_key.clone());
                batch.push(Op::Check {
                    key: new_stored.clone(),
                    cond: Cond::Absent,
                });
                batch.push(Op::Delete { key });
            }
            batch.push(Op::Put {
                key: new_stored,
                value: schema.encode(&new[1..]),
            });
        }
        if rows == 0 {
            return Ok(Updated {
                rows,
                visited,
                retries,
            });
        }
        // Keys are assigned literals, so two rows would get the same one.
        if let (Some(key), true) = (&moved_to, rows > 1) {
            return Err(Error::DuplicateKey(key.clone()));
        }
        let held = held.ops(store, &batch)?;
        batch.extend(held);
        match store
            .write_batch(batch)
            .wait()
        {
            Ok(_) => {
                return Ok(Updated {
                    rows,
                    visited,
                    retries,
                });
            }
            Err(yabiir::Error::ConditionFailed { index: 1 }) if moved_to.is_some() => {
                return Err(Error::DuplicateKey(moved_to.unwrap_or_default()));
            }
            Err(yabiir::Error::ConditionFailed { .. }) => back_off(retries),
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yabiir::Options;
    use yabiir_testutil::TempDir;

    fn schema() -> Schema {
        Schema::new(&[("maker", Domain::Text), ("year", Domain::Integer)])
    }

    fn open(dir: &TempDir, key_order: KeyOrder) -> Engine {
        Engine::open(
            &**dir,
            Options {
                key_order,
                ..Options::default()
            },
        )
        .unwrap()
    }

    fn exec(store: &Engine, text: &str) -> Result<Option<Rows>, Error> {
        match parse(text)? {
            Statement::Insert(i) => insert_row(&i, &schema(), store).map(|()| None),
            Statement::Delete(d) => {
                let p = plan_delete(&d, &schema(), store.key_order())?;
                delete_rows(&p, &schema(), store).map(|_| None)
            }
            Statement::Update(u) => {
                let p = plan_update(&u, &schema(), store.key_order())?;
                update_rows(&p, &schema(), store).map(|_| None)
            }
            Statement::Select(s) => {
                let p = plan(&s, &schema(), store.key_order())?;
                execute(&p, &schema(), store).map(Some)
            }
        }
    }

    fn fill(store: &Engine) {
        for row in [
            "('apple-ii', 'apple', 1977)",
            "('ibm-pc', 'ibm', 1981)",
            "('bbc-micro', 'acorn', 1981)",
            "('zx-spectrum', 'sinclair', 1982)",
            "('c64', 'commodore', 1982)",
        ] {
            exec(store, &format!("INSERT INTO store VALUES {row}")).unwrap();
        }
    }

    fn sorted(rows: &Rows) -> Vec<String> {
        let mut out: Vec<String> = rows
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(Datum::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn a_row_round_trips_through_the_codec() {
        let s = schema();
        let row = [Datum::Text("o'neil ñ".into()), Datum::Integer(-1982)];
        assert_eq!(
            s.decode(&s.encode(&row))
                .unwrap(),
            row
        );
    }

    #[test]
    fn decode_rejects_bytes_that_do_not_fit_the_schema() {
        let s = schema();
        let good = s.encode(&[Datum::Text("acorn".into()), Datum::Integer(1981)]);
        for cut in 0..good.len() {
            assert!(
                s.decode(&good[..cut])
                    .is_err(),
                "cut at {cut}"
            );
        }
        let mut long = good.clone();
        long.push(0);
        assert!(
            s.decode(&long)
                .is_err()
        );
        let swapped = Schema::new(&[("year", Domain::Integer), ("maker", Domain::Text)]);
        assert!(
            swapped
                .decode(&good)
                .is_err()
        );
        assert!(
            s.decode(b"1982")
                .is_err()
        );
    }

    #[test]
    fn projection_and_selection_on_attributes() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let rows = exec(&store, "SELECT key, maker WHERE year = 1982")
            .unwrap()
            .unwrap();
        assert_eq!(rows.columns, ["key", "maker"]);
        assert_eq!(rows.visited, 5);
        assert_eq!(sorted(&rows), ["c64 commodore", "zx-spectrum sinclair"]);
        let rows = exec(&store, "SELECT key WHERE year BETWEEN 1978 AND 1981")
            .unwrap()
            .unwrap();
        assert_eq!(sorted(&rows), ["bbc-micro", "ibm-pc"]);
    }

    #[test]
    fn distinct_applies_only_where_it_can_remove_a_row() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let rows = exec(&store, "SELECT DISTINCT year")
            .unwrap()
            .unwrap();
        assert_eq!(sorted(&rows), ["1977", "1981", "1982"]);
        for (text, distinct) in [
            ("SELECT DISTINCT year", true),
            ("SELECT DISTINCT key, year", false),
            ("SELECT DISTINCT year WHERE key = 'c64'", false),
        ] {
            let Statement::Select(s) = parse(text).unwrap() else {
                unreachable!()
            };
            let p = plan(&s, &schema(), KeyOrder::Hashed).unwrap();
            assert_eq!(matches!(p, Plan::Distinct(_)), distinct, "{text}");
        }
    }

    #[test]
    fn the_key_picks_the_leaf_and_an_attribute_scans() {
        let leaf = |text: &str, order| {
            let Statement::Select(s) = parse(text).unwrap() else {
                unreachable!()
            };
            plan(&s, &schema(), order).unwrap()
        };
        assert_eq!(
            leaf("SELECT * WHERE key = 'c64'", KeyOrder::Hashed),
            Plan::Get("c64".into())
        );
        assert_eq!(
            leaf("SELECT * WHERE key BETWEEN 'a' AND 'c'", KeyOrder::Sorted),
            Plan::RangeScan("a".into(), "c".into())
        );
        assert!(matches!(
            leaf("SELECT * WHERE key BETWEEN 'a' AND 'c'", KeyOrder::Hashed),
            Plan::Filter { .. }
        ));
        assert!(matches!(
            leaf("SELECT * WHERE year = 1982", KeyOrder::Sorted),
            Plan::Filter { .. }
        ));
    }

    #[test]
    fn a_range_on_a_sorted_store_comes_back_in_key_order() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        fill(&store);
        let rows = exec(&store, "SELECT key WHERE key BETWEEN 'a' AND 'c'")
            .unwrap()
            .unwrap();
        assert_eq!(rows.visited, 2);
        assert_eq!(
            rows.rows,
            [
                [Datum::Text("apple-ii".into())],
                [Datum::Text("bbc-micro".into())]
            ]
        );
    }

    #[test]
    fn insert_refuses_a_key_the_store_holds_and_leaves_its_row() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let err = exec(&store, "INSERT INTO store VALUES ('c64', 'atari', 1999)").unwrap_err();
        assert!(matches!(err, Error::DuplicateKey(k) if k == "c64"));
        let rows = exec(&store, "SELECT * WHERE key = 'c64'")
            .unwrap()
            .unwrap();
        assert_eq!(sorted(&rows), ["c64 commodore 1982"]);
    }

    #[test]
    fn values_outside_their_domains_are_refused_and_nothing_is_written() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        for text in [
            "INSERT INTO store VALUES ('amiga', 'commodore', 'nineteen')",
            "INSERT INTO store VALUES ('amiga', 1985, 1985)",
            "INSERT INTO store VALUES (1, 'commodore', 1985)",
            "INSERT INTO store VALUES ('amiga', 'commodore')",
            "INSERT INTO store VALUES ('amiga', 'commodore', 1985, 1)",
            "INSERT INTO computers VALUES ('amiga', 'commodore', 1985)",
        ] {
            assert!(exec(&store, text).is_err(), "{text}");
        }
        assert_eq!(
            exec(&store, "SELECT *")
                .unwrap()
                .unwrap()
                .rows
                .len(),
            0
        );
    }

    #[test]
    fn conditions_are_checked_against_the_schema() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        assert!(matches!(
            exec(&store, "SELECT * WHERE year = '1982'"),
            Err(Error::Domain { .. })
        ));
        assert!(matches!(
            exec(&store, "SELECT price"),
            Err(Error::NoSuchField(f)) if f == "price"
        ));
    }

    #[test]
    fn a_record_that_does_not_fit_the_schema_is_an_error() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        store
            .put(b"apple-ii", b"1977", yabiir::now_unix())
            .unwrap();
        assert!(matches!(
            exec(&store, "SELECT *"),
            Err(Error::BadRecord { key, .. }) if key == "apple-ii"
        ));
    }

    fn delete(store: &Engine, text: &str) -> Result<Deleted, Error> {
        let Statement::Delete(d) = parse(text)? else {
            unreachable!()
        };
        let p = plan_delete(&d, &schema(), store.key_order())?;
        delete_rows(&p, &schema(), store)
    }

    fn keys(store: &Engine) -> Vec<String> {
        sorted(
            &exec(store, "SELECT key")
                .unwrap()
                .unwrap(),
        )
    }

    #[test]
    fn delete_by_key_removes_one_row_and_a_missing_key_removes_none() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let done = delete(&store, "DELETE FROM store WHERE key = 'c64'").unwrap();
        assert_eq!(
            done,
            Deleted {
                rows: 1,
                cascaded: 0,
                visited: 1
            }
        );
        let done = delete(&store, "DELETE FROM store WHERE key = 'c64'").unwrap();
        assert_eq!(
            done,
            Deleted {
                rows: 0,
                cascaded: 0,
                visited: 0
            }
        );
        assert_eq!(
            keys(&store),
            ["apple-ii", "bbc-micro", "ibm-pc", "zx-spectrum"]
        );
    }

    #[test]
    fn delete_by_condition_removes_every_match_and_nothing_else() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let done = delete(&store, "DELETE FROM store WHERE year = 1982").unwrap();
        assert_eq!(
            done,
            Deleted {
                rows: 2,
                cascaded: 0,
                visited: 5
            }
        );
        assert_eq!(keys(&store), ["apple-ii", "bbc-micro", "ibm-pc"]);
        let done = delete(&store, "DELETE FROM store").unwrap();
        assert_eq!(done.rows, 3);
        assert!(keys(&store).is_empty());
    }

    #[test]
    fn delete_checks_its_table_and_its_condition() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        assert!(matches!(
            delete(&store, "DELETE FROM computers"),
            Err(Error::NoSuchTable(t)) if t == "computers"
        ));
        assert!(matches!(
            delete(&store, "DELETE FROM store WHERE year = '1982'"),
            Err(Error::Domain { .. })
        ));
        assert_eq!(keys(&store).len(), 5);
    }

    #[test]
    fn delete_leaves_a_row_that_stopped_matching_after_the_scan() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let Statement::Delete(d) = parse("DELETE FROM store WHERE year = 1982").unwrap() else {
            unreachable!()
        };
        let p = plan_delete(&d, &schema(), store.key_order()).unwrap();
        // The row changes after a scan would have found it: re-reading it by
        // key is what keeps it.
        let moved = schema().encode(&[Datum::Text("commodore".into()), Datum::Integer(1990)]);
        store
            .put(b"c64", &moved, yabiir::now_unix())
            .unwrap();
        let row = schema()
            .row(b"c64", &moved)
            .unwrap();
        assert!(
            !p.still_selects(&row)
                .unwrap()
        );
        assert_eq!(
            delete_rows(&p, &schema(), &store)
                .unwrap()
                .rows,
            1
        );
        assert_eq!(keys(&store), ["apple-ii", "bbc-micro", "c64", "ibm-pc"]);
    }

    fn update(store: &Engine, text: &str) -> Result<Updated, Error> {
        let Statement::Update(u) = parse(text)? else {
            unreachable!()
        };
        let p = plan_update(&u, &schema(), store.key_order())?;
        update_rows(&p, &schema(), store)
    }

    fn all(store: &Engine) -> Vec<String> {
        sorted(
            &exec(store, "SELECT *")
                .unwrap()
                .unwrap(),
        )
    }

    #[test]
    fn a_where_of_expressions_finds_rows_by_its_simple_part_and_tests_the_rest() {
        for order in [KeyOrder::Hashed, KeyOrder::Sorted] {
            let dir = TempDir::new();
            let store = open(&dir, order);
            fill(&store);
            let select = |text: &str| {
                sorted(
                    &exec(&store, text)
                        .unwrap()
                        .unwrap(),
                )
            };
            assert_eq!(
                select("SELECT key WHERE year % 2 = 1"),
                ["apple-ii", "bbc-micro", "ibm-pc"]
            );
            assert_eq!(
                select("SELECT key WHERE length(maker) > 5 OR key = 'ibm-pc'"),
                ["c64", "ibm-pc", "zx-spectrum"]
            );
            let Statement::Select(s) =
                parse("SELECT maker WHERE key = 'c64' AND upper(maker) = 'COMMODORE'").unwrap()
            else {
                unreachable!()
            };
            let p = plan(&s, &schema(), order)
                .unwrap()
                .to_string();
            assert_eq!(
                p,
                "Project maker\n  Filter upper(maker) = 'COMMODORE'\n    Get 'c64' (get: one lookup)\n"
            );
            let done = update(
                &store,
                "UPDATE store SET year = year * 2 WHERE key = 'c64' AND year > 1980",
            )
            .unwrap();
            assert_eq!((done.rows, done.visited), (1, 1));
            delete(
                &store,
                "DELETE FROM store WHERE year BETWEEN 1980 AND 1990 AND maker <> 'ibm'",
            )
            .unwrap();
            assert_eq!(
                all(&store),
                [
                    "apple-ii apple 1977",
                    "c64 commodore 3964",
                    "ibm-pc ibm 1981"
                ]
            );
            assert!(matches!(
                exec(&store, "SELECT * WHERE 1 / (year - 1977) = 0"),
                Err(Error::Arithmetic(_))
            ));
        }
    }

    #[test]
    fn a_select_list_can_compute_in_the_store_layer() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        fill(&store);
        let found = exec(&store, "SELECT key, 2026 - year AS age WHERE key = 'c64'")
            .unwrap()
            .unwrap();
        assert_eq!(found.columns, ["key", "age"]);
        assert_eq!(sorted(&found), ["c64 44"]);
        assert_eq!(
            sorted(
                &exec(&store, "SELECT DISTINCT year / 10 * 10 AS decade")
                    .unwrap()
                    .unwrap()
            ),
            ["1970", "1980"]
        );
        let Statement::Select(s) = parse("SELECT upper(maker) WHERE year = 1981").unwrap() else {
            unreachable!()
        };
        assert_eq!(
            plan(&s, &schema(), KeyOrder::Sorted)
                .unwrap()
                .to_string(),
            "Project upper(maker)\n  Filter year = 1981\n    FullScan (fold: every row)\n"
        );
    }

    #[test]
    fn update_changes_the_matching_rows_and_only_those() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let done = update(&store, "UPDATE store SET maker = 'cbm' WHERE key = 'c64'").unwrap();
        assert_eq!((done.rows, done.visited), (1, 1));
        let done = update(
            &store,
            "UPDATE store SET year = year + 10 WHERE year = 1981",
        )
        .unwrap();
        assert_eq!(done.rows, 2);
        assert_eq!(
            all(&store),
            [
                "apple-ii apple 1977",
                "bbc-micro acorn 1991",
                "c64 cbm 1982",
                "ibm-pc ibm 1991",
                "zx-spectrum sinclair 1982"
            ]
        );
        assert_eq!(
            update(&store, "UPDATE store SET year = 1 WHERE key = 'nope'")
                .unwrap()
                .rows,
            0
        );
    }

    #[test]
    fn every_assignment_reads_the_old_row() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        update(
            &store,
            "UPDATE store SET year = year + 1, maker = 'x' WHERE key = 'c64'",
        )
        .unwrap();
        assert!(all(&store).contains(&"c64 x 1983".to_string()));
    }

    #[test]
    fn updating_the_key_moves_the_row_unless_the_new_key_is_taken() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        update(&store, "UPDATE store SET key = 'c128' WHERE key = 'c64'").unwrap();
        let rows = all(&store);
        assert!(rows.contains(&"c128 commodore 1982".to_string()));
        assert!(
            !rows
                .iter()
                .any(|r| r.starts_with("c64 "))
        );
        assert!(matches!(
            update(&store, "UPDATE store SET key = 'ibm-pc' WHERE key = 'c128'"),
            Err(Error::DuplicateKey(k)) if k == "ibm-pc"
        ));
        assert!(matches!(
            update(&store, "UPDATE store SET key = 'same' WHERE year = 1981"),
            Err(Error::DuplicateKey(k)) if k == "same"
        ));
        assert_eq!(all(&store), rows);
        assert_eq!(
            update(&store, "UPDATE store SET key = 'c128' WHERE key = 'c128'")
                .unwrap()
                .rows,
            1
        );
        assert_eq!(all(&store), rows);
    }

    #[test]
    fn update_checks_domains_and_names() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        let before = all(&store);
        for text in [
            "UPDATE store SET year = 'x'",
            "UPDATE store SET maker = 1",
            "UPDATE store SET maker = maker + 1",
            "UPDATE store SET year = maker + 1",
            "UPDATE store SET key = year + 1",
            "UPDATE store SET price = 1",
            "UPDATE computers SET year = 1",
            "UPDATE store SET year = 1, year = 2",
            "UPDATE store SET year = year + 9223372036854775807",
        ] {
            assert!(update(&store, text).is_err(), "{text}");
        }
        assert_eq!(all(&store), before);
    }

    #[test]
    fn concurrent_increments_all_count() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        fill(&store);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..50 {
                        update(&store, "UPDATE store SET year = year + 1 WHERE key = 'c64'")
                            .unwrap();
                    }
                });
            }
        });
        assert!(all(&store).contains(&"c64 commodore 2182".to_string()));
    }

    #[test]
    fn syntax_errors_say_where() {
        for (text, at) in [
            ("DROP TABLE store", 0),
            ("SELECT maker,", 13),
            ("SELECT * WHERE", 14),
            ("INSERT store", 7),
            ("DELETE store", 7),
            ("UPDATE store year = 1", 13),
            ("UPDATE store SET year", 21),
            ("UPDATE store SET year = year +", 30),
            ("UPDATE store SET year = (year", 29),
            ("INSERT INTO store VALUES ('a', maker)", 31),
            ("INSERT INTO store VALUES ('a', 1 / 0)", 31),
            ("DELETE FROM", 11),
            ("DELETE FROM store WHERE", 23),
            ("INSERT INTO store VALUES 'a'", 25),
            ("INSERT INTO store VALUES ('a' 'b')", 30),
            ("SELECT * WHERE year = 99999999999999999999", 22),
        ] {
            assert_eq!(
                parse(text)
                    .unwrap_err()
                    .at,
                at,
                "{text}"
            );
        }
    }
}
