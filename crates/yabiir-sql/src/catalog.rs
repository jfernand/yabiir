//! Several tables in one store, and the catalog that describes them: one more
//! table, `tables`, with id 0.
//!
//! ```text
//! statement := create | query | insert | insert-select | delete | update
//! create    := CREATE TABLE name '(' attribute { ',' attribute } ')'
//! insert-select := INSERT INTO name [( name {, name} )] query
//! attribute := name TEXT [REFERENCES name [ON DELETE CASCADE]] | name INTEGER
//! query     := intersection { (UNION [ALL] | EXCEPT) intersection }
//! intersection := division { INTERSECT division }
//! division  := select [ DIVIDE BY select ]
//! select    := SELECT [DISTINCT] fields FROM source { ',' source } [WHERE condition]
//! source    := name [ [AS] name ]
//! condition := conjunction { OR conjunction }
//! conjunction := predicate { AND predicate }
//! predicate := [NOT] ( comparison | EXISTS '(' select ')' | '(' condition ')' )
//! comparison := field op (literal | field) | field [NOT] BETWEEN literal AND literal
//! op        := '=' | '<>' | '<' | '<=' | '>' | '>='
//! field     := name | name '.' name
//! ```
//!
//! A `FROM` list of more than one table is their Cartesian product, and its
//! attributes are named `table.attribute`, or by the name `AS` gives the
//! table. An attribute only one of the tables has can go unqualified.
//!
//! A subquery in `EXISTS` can name the attributes of the queries around it:
//! it's run once for each of their rows. `DIVIDE BY` isn't SQL. It's Codd's
//! division, ÷: the rows of the left side's first attributes that appear
//! with every row of the right side in its last ones.
//!
//! The other statements are those of [`table`](crate::table), naming a table
//! of the catalog. Every table has the attribute `key` first, in the domain
//! of text, and `CREATE TABLE` lists the others.
//!
//! A row is stored at `(table id, key)`. The next unused id is stored at
//! `(-1, 'next_id')`, outside every table.
//!
//! An attribute that `REFERENCES` a table is a foreign key: every row's
//! value has to be a key of that table. A write that would break that is
//! refused, in the batch that would have broken it. A foreign key declared
//! `ON DELETE CASCADE` doesn't keep the row it names: a delete of that row
//! deletes the rows that name it, in the same batch.

use std::cmp::Ordering;
use std::fmt;

use yabiir::{Bitcask, Cond, Engine, KeyOrder, Op};

use crate::key::{encode_key, prefix_range};
use crate::parse::{ParseError, Parser, Token, tokenize};
use crate::table::{
    self, Cmp, Condition, Datum, Delete, Deleted, Domain, Error, Extent, Fields, Guard, Held, Hold,
    Insert, Plan, Rows, Schema, Select, Sql, Test, Update, UpdatePlan, Updated, WRITE_ATTEMPTS,
    back_off, index_entry, index_id, index_range,
};

/// The catalog's own table.
pub const CATALOG: &str = "tables";
const CATALOG_ID: i64 = 0;
const COUNTER_ID: i64 = -1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    Create(Create),
    Query(Query),
    Insert(Insert),
    /// `INSERT INTO table (attributes) VALUES (values)`: the attributes
    /// left out take their defaults.
    InsertValues {
        table: String,
        attributes: Vec<String>,
        values: Vec<Datum>,
    },
    InsertSelect(InsertSelect),
    Delete(Delete),
    Update(Update),
    /// `DROP TABLE name`.
    Drop(String),
    /// `CREATE INDEX ON table (attribute)`.
    CreateIndex {
        table: String,
        attribute: String,
    },
    /// `DROP INDEX ON table (attribute)`.
    DropIndex {
        table: String,
        attribute: String,
    },
    /// `ALTER TABLE name change [REWRITE]`.
    Alter {
        table: String,
        change: Alteration,
        /// Whether every row is written again in the new layout now, and
        /// not read through its old one.
        rewrite: bool,
    },
}

/// What `ALTER TABLE` changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Alteration {
    /// `ADD [COLUMN] name domain DEFAULT literal [INDEXED] [REFERENCES
    /// table [ON DELETE CASCADE]]`.
    Add {
        name: String,
        domain: Domain,
        default: Datum,
        indexed: bool,
        /// The table it references, and whether deletes there cascade.
        references: Option<(String, bool)>,
    },
    /// `DROP [COLUMN] name`.
    Drop(String),
    /// `RENAME [COLUMN] name TO new`.
    Rename { from: String, to: String },
    /// `ALTER [COLUMN] name TYPE domain`.
    Type { name: String, domain: Domain },
    /// `RENAME TO new`: the table's own name.
    RenameTable(String),
}

/// `CREATE TABLE name (attributes)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Create {
    pub table: String,
    pub attributes: Vec<(String, Domain)>,
    /// Each foreign key, and the table it references.
    pub references: Vec<(String, String)>,
    /// The foreign keys declared `ON DELETE CASCADE`.
    pub cascade: Vec<String>,
    /// The attributes declared `INDEXED`.
    pub indexed: Vec<String>,
    /// Each attribute's `DEFAULT`, if it has one: what an `INSERT` that
    /// leaves it out puts in it.
    pub defaults: Vec<(String, Datum)>,
}

/// `INSERT INTO table [(attributes)] query`: relational assignment, all of
/// the query's answer inserted at once. The attributes, if given, say which
/// of the table's each of the query's fills, and name every one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertSelect {
    pub table: String,
    pub attributes: Option<Vec<String>>,
    pub query: Query,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct From {
    pub table: String,
    pub select: Select,
}

/// One table of a `FROM` list, and the name the query gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The table's name, or for a subquery the name it's given.
    pub table: String,
    pub alias: Option<String>,
    /// `(query) [AS] name`: a table computed by a query.
    pub query: Option<Box<Query>>,
}

/// A test in the `WHERE` of a product: against a literal, or against
/// another attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub field: String,
    pub against: Against,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Against {
    Literal(Test),
    /// `=` another attribute.
    Attribute(String),
    /// `<>`, `<`, `<=`, `>` or `>=` another attribute.
    Order(Cmp, String),
}

impl Comparison {
    /// The comparison that passes exactly when this one doesn't.
    fn negated(self) -> Comparison {
        let against = match self.against {
            Against::Literal(test) => Against::Literal(test.negated()),
            Against::Attribute(other) => Against::Order(Cmp::NotEquals, other),
            Against::Order(cmp, other) => match cmp.negated() {
                Some(cmp) => Against::Order(cmp, other),
                None => Against::Attribute(other),
            },
        };
        Comparison {
            field: self.field,
            against,
        }
    }
}

/// `SELECT … FROM a, b, …`: σ and π over the Cartesian product of the
/// tables. A query of one table under its own name, with a literal test,
/// is a [`From`] instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Product {
    pub distinct: bool,
    pub fields: Fields,
    pub sources: Vec<Source>,
    /// The tests of the `WHERE`, all of which a row has to pass.
    pub conditions: Vec<Predicate>,
}

/// One test of a `WHERE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Predicate {
    Compare(Comparison),
    /// `[NOT] EXISTS (subquery)`: whether the subquery has any rows.
    Exists {
        negated: bool,
        query: Box<Product>,
    },
    /// `field [NOT] IN (subquery)`: whether the subquery's one attribute
    /// has the row's value of `field`. It's `[NOT] EXISTS` of the subquery
    /// with an equality to `field` added.
    In {
        field: String,
        negated: bool,
        query: Box<Product>,
    },
    /// Alternatives, any of which a row can pass: each is tests joined by
    /// `AND`.
    Or(Vec<Vec<Predicate>>),
    Not(Box<Predicate>),
    /// A comparison of expressions that aren't an attribute and a literal,
    /// or two attributes.
    Expr(crate::expr::Cond),
}

impl Predicate {
    /// `NOT` this. A comparison turns into its opposite, so `NOT year = 1982`
    /// is `year <> 1982`.
    fn negated(self) -> Predicate {
        match self {
            Predicate::Compare(c) => Predicate::Compare(c.negated()),
            Predicate::Exists { negated, query } => Predicate::Exists {
                negated: !negated,
                query,
            },
            Predicate::In {
                field,
                negated,
                query,
            } => Predicate::In {
                field,
                negated: !negated,
                query,
            },
            Predicate::Not(p) => *p,
            Predicate::Expr(c) => Predicate::Expr(crate::expr::Cond::Not(Box::new(c))),
            or => Predicate::Not(Box::new(or)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    One(From),
    Product(Product),
}

/// One `SELECT`, or set operators between them. `INTERSECT` binds tighter
/// than `UNION` and `EXCEPT`, and `DIVIDE BY` tighter still; operators of
/// one level go left to right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
    Term(Term),
    Set {
        op: SetOp,
        left: Box<Query>,
        right: Box<Query>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOp {
    /// Not a set operator, but written as one: `left DIVIDE BY right`.
    Divide,
    Union,
    /// `UNION ALL`: both sides' rows, one after the other, repeats kept.
    UnionAll,
    Intersect,
    Except,
}

/// Parse one statement.
pub fn parse(text: &str) -> Result<Statement, ParseError> {
    let mut p = Parser {
        tokens: tokenize(text)?,
        next: 0,
    };
    let statement = if p.is_word("CREATE") {
        let start = p.next;
        p.advance();
        let index = p.is_word("INDEX");
        p.next = start;
        if index {
            let (table, attribute) = index_target(&mut p, "CREATE")?;
            Statement::CreateIndex { table, attribute }
        } else {
            Statement::Create(create(&mut p)?)
        }
    } else if p.is_word("SELECT") {
        Statement::Query(query(&mut p)?)
    } else if p.is_word("INSERT") {
        insert(&mut p)?
    } else if p.is_word("DELETE") {
        Statement::Delete(table::delete(&mut p)?)
    } else if p.is_word("UPDATE") {
        Statement::Update(table::update(&mut p)?)
    } else if p.is_word("ALTER") {
        alter(&mut p)?
    } else if p.is_word("DROP") {
        let start = p.next;
        p.advance();
        let index = p.is_word("INDEX");
        p.next = start;
        if index {
            let (table, attribute) = index_target(&mut p, "DROP")?;
            Statement::DropIndex { table, attribute }
        } else {
            p.advance();
            p.expect_word("TABLE")?;
            Statement::Drop(table::name(&mut p, "a table")?.to_ascii_lowercase())
        }
    } else {
        return Err(p.error("CREATE, SELECT, INSERT, DELETE, UPDATE, ALTER or DROP"));
    };
    end(&p)?;
    Ok(statement)
}

/// `INSERT INTO name VALUES (…)`, or `INSERT INTO name query`.
fn insert(p: &mut Parser) -> Result<Statement, ParseError> {
    let start = p.next;
    p.expect_word("INSERT")?;
    p.expect_word("INTO")?;
    let table = table::name(p, "a table")?;
    let mut attributes = None;
    if *p.peek() == Token::LeftParen {
        p.advance();
        let mut names = vec![table::name(p, "an attribute")?];
        while *p.peek() == Token::Comma {
            p.advance();
            names.push(table::name(p, "an attribute")?);
        }
        if *p.peek() != Token::RightParen {
            return Err(p.error("',' or ')'"));
        }
        p.advance();
        if p.is_word("VALUES") {
            p.advance();
            if *p.peek() != Token::LeftParen {
                return Err(p.error("'('"));
            }
            p.advance();
            let mut values = vec![table::constant(p)?];
            while *p.peek() == Token::Comma {
                p.advance();
                values.push(table::constant(p)?);
            }
            if *p.peek() != Token::RightParen {
                return Err(p.error("',' or ')'"));
            }
            p.advance();
            return Ok(Statement::InsertValues {
                table,
                attributes: names,
                values,
            });
        }
        if !p.is_word("SELECT") {
            return Err(p.error("VALUES or SELECT"));
        }
        attributes = Some(names);
    }
    if p.is_word("SELECT") {
        return Ok(Statement::InsertSelect(InsertSelect {
            table,
            attributes,
            query: query(p)?,
        }));
    }
    p.next = start;
    Ok(Statement::Insert(table::insert(p)?))
}

fn end(p: &Parser) -> Result<(), ParseError> {
    if *p.peek() == Token::End {
        Ok(())
    } else {
        Err(p.error("the end"))
    }
}

fn create(p: &mut Parser) -> Result<Create, ParseError> {
    p.expect_word("CREATE")?;
    p.expect_word("TABLE")?;
    let table = table::name(p, "a table")?.to_ascii_lowercase();
    if *p.peek() != Token::LeftParen {
        return Err(p.error("'('"));
    }
    p.advance();
    let Attributes {
        attributes,
        references,
        cascade,
        indexed,
        defaults,
        ..
    } = attributes(p)?;
    if *p.peek() != Token::RightParen {
        return Err(p.error("',' or ')'"));
    }
    p.advance();
    // A new table is empty: an index being built is built.
    let indexed = indexed
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    Ok(Create {
        table,
        attributes,
        references,
        cascade,
        indexed,
        defaults,
    })
}

/// `ALTER TABLE name change [REWRITE]`.
fn alter(p: &mut Parser) -> Result<Statement, ParseError> {
    p.expect_word("ALTER")?;
    p.expect_word("TABLE")?;
    let table = table::name(p, "a table")?.to_ascii_lowercase();
    let column = |p: &mut Parser| -> Result<String, ParseError> {
        if p.is_word("COLUMN") {
            p.advance();
        }
        Ok(table::name(p, "an attribute")?.to_ascii_lowercase())
    };
    let change = if p.is_word("ADD") {
        p.advance();
        let name = column(p)?;
        let domain = domain_word(p)?;
        p.expect_word("DEFAULT")?;
        let default = table::literal(p)?;
        let indexed = p.is_word("INDEXED");
        if indexed {
            p.advance();
        }
        let references = if p.is_word("REFERENCES") {
            p.advance();
            let target = table::name(p, "a table")?.to_ascii_lowercase();
            let cascade = p.is_word("ON");
            if cascade {
                p.advance();
                p.expect_word("DELETE")?;
                p.expect_word("CASCADE")?;
            }
            Some((target, cascade))
        } else {
            None
        };
        Alteration::Add {
            name,
            domain,
            default,
            indexed,
            references,
        }
    } else if p.is_word("DROP") {
        p.advance();
        Alteration::Drop(column(p)?)
    } else if p.is_word("RENAME") {
        p.advance();
        if p.is_word("TO") {
            p.advance();
            let to = table::name(p, "a table")?.to_ascii_lowercase();
            return Ok(Statement::Alter {
                table,
                change: Alteration::RenameTable(to),
                rewrite: false,
            });
        }
        let from = column(p)?;
        p.expect_word("TO")?;
        let to = table::name(p, "an attribute")?.to_ascii_lowercase();
        return Ok(Statement::Alter {
            table,
            change: Alteration::Rename { from, to },
            rewrite: false,
        });
    } else if p.is_word("ALTER") {
        p.advance();
        let name = column(p)?;
        p.expect_word("TYPE")?;
        Alteration::Type {
            name,
            domain: domain_word(p)?,
        }
    } else {
        return Err(p.error("ADD, DROP, RENAME or ALTER"));
    };
    let rewrite = p.is_word("REWRITE");
    if rewrite {
        p.advance();
    }
    Ok(Statement::Alter {
        table,
        change,
        rewrite,
    })
}

/// `CREATE INDEX ON table (attribute)` or `DROP INDEX ON table (attribute)`,
/// where `verb` is the first word: the table and the attribute.
fn index_target(p: &mut Parser, verb: &str) -> Result<(String, String), ParseError> {
    p.expect_word(verb)?;
    p.expect_word("INDEX")?;
    p.expect_word("ON")?;
    let table = table::name(p, "a table")?.to_ascii_lowercase();
    if *p.peek() != Token::LeftParen {
        return Err(p.error("'('"));
    }
    p.advance();
    let attribute = table::name(p, "an attribute")?.to_ascii_lowercase();
    if *p.peek() != Token::RightParen {
        return Err(p.error("')'"));
    }
    p.advance();
    Ok((table, attribute))
}

/// The attributes, the foreign keys among them, those of the foreign keys
/// declared `ON DELETE CASCADE`, and the indexed ones, each with whether
/// its index is complete (`INDEXED`) or being built (`INDEXING`).
struct Attributes {
    attributes: Vec<(String, Domain)>,
    references: Vec<(String, String)>,
    cascade: Vec<String>,
    indexed: Vec<(String, bool)>,
    /// Each attribute's `DEFAULT`.
    defaults: Vec<(String, Datum)>,
    /// What only the catalog's text has, for an altered table.
    history: Option<Recorded>,
    /// Whether the catalog's text ends `ALTERING`: see [`Table::altering`].
    altering: bool,
}

/// The layouts of an altered table, as its catalog text records them: each
/// attribute's id and default, the layout rows are written in now, and the
/// earlier ones rows may still be in.
#[derive(Default)]
struct Recorded {
    ids: Vec<(String, i64)>,
    defaults: Vec<(String, Datum)>,
    current: u32,
    earlier: Vec<(u32, Vec<(i64, Domain)>)>,
}

/// The attributes of `CREATE TABLE`, or of a row of the catalog when
/// `catalog`, which can also give each attribute's id and default and the
/// table's layouts: `ID n`, `DEFAULT literal`, and after the last attribute
/// `LAYOUT n`, then `WAS m (id domain, …)` for each earlier layout.
fn attributes_in(p: &mut Parser, catalog: bool) -> Result<Attributes, ParseError> {
    let mut out = Vec::new();
    let mut references = Vec::new();
    let mut cascade = Vec::new();
    let mut indexed = Vec::new();
    let mut recorded = Recorded::default();
    loop {
        let (name, domain) = attribute(p)?;
        if catalog && p.is_word("ID") {
            p.advance();
            let Token::Integer(n) = *p.peek() else {
                return Err(p.error("an attribute's id"));
            };
            p.advance();
            recorded
                .ids
                .push((name.clone(), n));
        }
        if p.is_word("DEFAULT") {
            p.advance();
            recorded
                .defaults
                .push((name.clone(), table::literal(p)?));
        }
        for (word, complete) in [("INDEXED", true), ("INDEXING", false)] {
            if p.is_word(word) {
                p.advance();
                indexed.push((name.clone(), complete));
                break;
            }
        }
        if p.is_word("REFERENCES") {
            p.advance();
            references.push((
                name.clone(),
                table::name(p, "a table")?.to_ascii_lowercase(),
            ));
            if p.is_word("ON") {
                p.advance();
                p.expect_word("DELETE")?;
                p.expect_word("CASCADE")?;
                cascade.push(name.clone());
            }
        }
        out.push((name, domain));
        if *p.peek() != Token::Comma {
            let defaults = recorded
                .defaults
                .clone();
            let history = if catalog && p.is_word("LAYOUT") {
                p.advance();
                recorded.current = layout_number(p)?;
                while p.is_word("WAS") {
                    p.advance();
                    let n = layout_number(p)?;
                    if *p.peek() != Token::LeftParen {
                        return Err(p.error("'('"));
                    }
                    p.advance();
                    let mut stored = Vec::new();
                    while *p.peek() != Token::RightParen {
                        if !stored.is_empty() {
                            if *p.peek() != Token::Comma {
                                return Err(p.error("',' or ')'"));
                            }
                            p.advance();
                        }
                        let Token::Integer(id) = *p.peek() else {
                            return Err(p.error("an attribute's id"));
                        };
                        p.advance();
                        stored.push((id, domain_word(p)?));
                    }
                    p.advance();
                    recorded
                        .earlier
                        .push((n, stored));
                }
                Some(recorded)
            } else {
                None
            };
            let altering = catalog && p.is_word("ALTERING");
            if altering {
                p.advance();
            }
            return Ok(Attributes {
                attributes: out,
                references,
                cascade,
                indexed,
                defaults,
                history,
                altering,
            });
        }
        p.advance();
    }
}

fn attributes(p: &mut Parser) -> Result<Attributes, ParseError> {
    attributes_in(p, false)
}

fn layout_number(p: &mut Parser) -> Result<u32, ParseError> {
    match *p.peek() {
        Token::Integer(n) if (0..=i64::from(u32::MAX)).contains(&n) => {
            p.advance();
            Ok(n as u32)
        }
        _ => Err(p.error("a layout's number")),
    }
}

fn attribute(p: &mut Parser) -> Result<(String, Domain), ParseError> {
    let name = table::name(p, "an attribute")?.to_ascii_lowercase();
    Ok((name, domain_word(p)?))
}

fn domain_word(p: &mut Parser) -> Result<Domain, ParseError> {
    let domain = if p.is_word("TEXT") {
        Domain::Text
    } else if p.is_word("INTEGER") {
        Domain::Integer
    } else {
        return Err(p.error("TEXT or INTEGER"));
    };
    p.advance();
    Ok(domain)
}

/// `intersection {(UNION [ALL] | EXCEPT) intersection}`.
fn query(p: &mut Parser) -> Result<Query, ParseError> {
    let mut left = intersection(p)?;
    loop {
        let op = if p.is_word("UNION") {
            p.advance();
            if p.is_word("ALL") {
                p.advance();
                SetOp::UnionAll
            } else {
                SetOp::Union
            }
        } else if p.is_word("EXCEPT") {
            p.advance();
            SetOp::Except
        } else {
            return Ok(left);
        };
        let right = intersection(p)?;
        left = set(op, left, right);
    }
}

fn set(op: SetOp, left: Query, right: Query) -> Query {
    Query::Set {
        op,
        left: Box::new(left),
        right: Box::new(right),
    }
}

/// `division {INTERSECT division}`.
fn intersection(p: &mut Parser) -> Result<Query, ParseError> {
    let mut left = division(p)?;
    while p.is_word("INTERSECT") {
        p.advance();
        let right = division(p)?;
        left = set(SetOp::Intersect, left, right);
    }
    Ok(left)
}

/// `term [DIVIDE BY term]`.
fn division(p: &mut Parser) -> Result<Query, ParseError> {
    let left = Query::Term(term(p)?);
    if !p.is_word("DIVIDE") {
        return Ok(left);
    }
    p.advance();
    p.expect_word("BY")?;
    let right = Query::Term(term(p)?);
    Ok(set(SetOp::Divide, left, right))
}

/// `SELECT [DISTINCT] fields FROM source {, source} [WHERE predicate {AND predicate}]`.
fn select(p: &mut Parser) -> Result<Product, ParseError> {
    let (distinct, fields) = table::projection(p)?;
    p.expect_word("FROM")?;
    let mut sources = vec![source(p)?];
    while *p.peek() == Token::Comma {
        p.advance();
        sources.push(source(p)?);
    }
    let mut conditions = Vec::new();
    if p.is_word("WHERE") {
        p.advance();
        let mut alternatives = disjunction(p)?;
        conditions = if alternatives.len() == 1 {
            alternatives
                .pop()
                .unwrap_or_default()
        } else {
            vec![Predicate::Or(alternatives)]
        };
    }
    Ok(Product {
        distinct,
        fields,
        sources,
        conditions,
    })
}

/// `conjunction {OR conjunction}`: the alternatives.
fn disjunction(p: &mut Parser) -> Result<Vec<Vec<Predicate>>, ParseError> {
    let mut alternatives = vec![conjunction(p)?];
    while p.is_word("OR") {
        p.advance();
        alternatives.push(conjunction(p)?);
    }
    Ok(alternatives)
}

/// `predicate {AND predicate}`.
fn conjunction(p: &mut Parser) -> Result<Vec<Predicate>, ParseError> {
    let mut predicates = vec![predicate(p)?];
    while p.is_word("AND") {
        p.advance();
        predicates.push(predicate(p)?);
    }
    Ok(predicates)
}

/// `[NOT] (comparison | EXISTS (select) | (condition))`.
fn predicate(p: &mut Parser) -> Result<Predicate, ParseError> {
    if p.is_word("NOT") {
        p.advance();
        return Ok(predicate(p)?.negated());
    }
    if *p.peek() == Token::LeftParen {
        // A condition in parentheses, unless the parenthesis is an
        // expression's: `(year + 1) * 2 = 3966`.
        let start = p.next;
        p.advance();
        let inside = disjunction(p);
        if let Ok(mut alternatives) = inside
            && *p.peek() == Token::RightParen
        {
            p.advance();
            if !crate::expr::continues_expression(p) {
                return Ok(match alternatives.as_mut_slice() {
                    [one] if one.len() == 1 => one
                        .pop()
                        .expect("one"),
                    _ => Predicate::Or(alternatives),
                });
            }
        }
        p.next = start;
        return Ok(simplified(crate::expr::comparison(p)?));
    }
    if let Some(predicate) = membership(p)? {
        return Ok(predicate);
    }
    if !p.is_word("EXISTS") {
        return Ok(simplified(crate::expr::comparison(p)?));
    }
    p.advance();
    let query = subquery(p)?;
    Ok(Predicate::Exists {
        negated: false,
        query,
    })
}

/// A comparison as a test of an attribute, when it is one: against a
/// literal, or `=` or an order against another attribute. Otherwise a
/// comparison of expressions.
fn simplified(cond: crate::expr::Cond) -> Predicate {
    use crate::expr::{Cond, Expr};
    let attribute = |e: &Expr| {
        e.as_attribute()
            .map(str::to_string)
    };
    let literal = |e: &Expr| match e {
        Expr::Literal(d) => Some(d.clone()),
        _ => None,
    };
    let against = match &cond {
        Cond::Compare(l, cmp, r) => match (attribute(l), attribute(r), literal(r)) {
            (Some(field), Some(other), _) => Some((
                field,
                match cmp {
                    None => Against::Attribute(other),
                    Some(cmp) => Against::Order(*cmp, other),
                },
            )),
            (Some(field), None, Some(d)) => Some((
                field,
                Against::Literal(match cmp {
                    None => Test::Equals(d),
                    Some(cmp) => Test::Compare(*cmp, d),
                }),
            )),
            _ => None,
        },
        Cond::Between {
            value,
            low,
            high,
            negated,
        } => match (attribute(value), literal(low), literal(high)) {
            (Some(field), Some(low), Some(high)) => Some((
                field,
                Against::Literal(if *negated {
                    Test::NotBetween(low, high)
                } else {
                    Test::Between(low, high)
                }),
            )),
            _ => None,
        },
        _ => None,
    };
    match against {
        Some((field, against)) => Predicate::Compare(Comparison { field, against }),
        None => Predicate::Expr(cond),
    }
}

/// `(select)`.
fn subquery(p: &mut Parser) -> Result<Box<Product>, ParseError> {
    if *p.peek() != Token::LeftParen {
        return Err(p.error("'('"));
    }
    p.advance();
    let query = Box::new(select(p)?);
    if *p.peek() != Token::RightParen {
        return Err(p.error("')'"));
    }
    p.advance();
    Ok(query)
}

/// `field [NOT] IN (select)`, or `field [NOT] IN (literal {, literal})`,
/// which is the equalities joined by `OR`. `None` if the next tokens aren't
/// a field and `IN`.
fn membership(p: &mut Parser) -> Result<Option<Predicate>, ParseError> {
    let word = |at: usize, w: &str| matches!(p.tokens.get(at), Some((_, Token::Word(x))) if x == w);
    let not = word(p.next + 1, "NOT");
    if !matches!(p.peek(), Token::Word(_)) || !word(p.next + 1 + usize::from(not), "IN") {
        return Ok(None);
    }
    let field = table::name(p, "a field")?;
    p.next += 1 + usize::from(not);
    let predicate = if matches!(p.tokens.get(p.next + 1), Some((_, Token::Word(w))) if w == "SELECT")
    {
        Predicate::In {
            field,
            negated: false,
            query: subquery(p)?,
        }
    } else {
        if *p.peek() != Token::LeftParen {
            return Err(p.error("'('"));
        }
        p.advance();
        let mut alternatives = vec![vec![equals(&field, table::literal(p)?)]];
        while *p.peek() == Token::Comma {
            p.advance();
            alternatives.push(vec![equals(&field, table::literal(p)?)]);
        }
        if *p.peek() != Token::RightParen {
            return Err(p.error("',' or ')'"));
        }
        p.advance();
        match alternatives.as_mut_slice() {
            [one] => one
                .pop()
                .expect("one"),
            _ => Predicate::Or(alternatives),
        }
    };
    Ok(Some(if not { predicate.negated() } else { predicate }))
}

fn equals(field: &str, value: Datum) -> Predicate {
    Predicate::Compare(Comparison {
        field: field.to_string(),
        against: Against::Literal(Test::Equals(value)),
    })
}

/// A `SELECT`: of one table, when it reads one under its own name and tests
/// at most one attribute against a literal, and a product otherwise.
fn term(p: &mut Parser) -> Result<Term, ParseError> {
    let Product {
        distinct,
        fields,
        sources,
        mut conditions,
    } = select(p)?;
    let condition = match conditions.len() {
        0 => None,
        1 => match conditions.pop() {
            Some(Predicate::Compare(c)) => Some(c),
            other => {
                conditions.extend(other);
                None
            }
        },
        _ => None,
    };
    let qualified = |name: &str| name.contains('.');
    let one_table = sources.len() == 1
        && sources[0]
            .alias
            .is_none()
        && sources[0]
            .query
            .is_none()
        && match &fields {
            Fields::All => true,
            Fields::Named(names) => !names
                .iter()
                .any(|n| qualified(n)),
            Fields::Computed(_) => false,
        };
    match condition {
        None if one_table && conditions.is_empty() => {
            Ok(Term::One(one(sources, distinct, fields, None)))
        }
        Some(Comparison {
            field,
            against: Against::Literal(test),
        }) if one_table && !qualified(&field) => Ok(Term::One(one(
            sources,
            distinct,
            fields,
            Some(Condition { field, test }),
        ))),
        condition => {
            conditions.extend(condition.map(Predicate::Compare));
            Ok(Term::Product(Product {
                distinct,
                fields,
                sources,
                conditions,
            }))
        }
    }
}

fn one(sources: Vec<Source>, distinct: bool, fields: Fields, condition: Option<Condition>) -> From {
    let table = sources
        .into_iter()
        .next()
        .expect("one source")
        .table;
    From {
        table,
        select: Select {
            distinct,
            fields,
            condition,
            test: None,
        },
    }
}

/// `name [[AS] alias]`, or `(query) [AS] name`.
fn source(p: &mut Parser) -> Result<Source, ParseError> {
    if *p.peek() == Token::LeftParen {
        p.advance();
        if !p.is_word("SELECT") {
            return Err(p.error("SELECT"));
        }
        let inner = query(p)?;
        if *p.peek() != Token::RightParen {
            return Err(p.error("')'"));
        }
        p.advance();
        if p.is_word("AS") {
            p.advance();
        }
        let name = table::name(p, "a name for the subquery")?.to_ascii_lowercase();
        return Ok(Source {
            table: name,
            alias: None,
            query: Some(Box::new(inner)),
        });
    }
    let table = table::name(p, "a table")?;
    let alias = if p.is_word("AS") {
        p.advance();
        Some(table::name(p, "a name for the table")?)
    } else if ["UNION", "INTERSECT", "EXCEPT", "DIVIDE"]
        .iter()
        .any(|w| p.is_word(w))
    {
        None
    } else {
        table::name(p, "").ok()
    };
    Ok(Source {
        table,
        alias,
        query: None,
    })
}

/// A table the catalog describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub name: String,
    pub id: i64,
    pub schema: Schema,
    /// Each foreign key, by its index in the schema, and the table it
    /// references.
    pub references: Vec<(usize, String)>,
    /// The foreign keys, by index, whose rows go when the row they name
    /// goes, instead of keeping it.
    pub cascade: Vec<usize>,
    /// The attributes, by index, with a complete index the planner can use.
    pub indexed: Vec<usize>,
    /// The attributes whose index `CREATE INDEX` is building: writes keep
    /// it, and the planner doesn't use it yet.
    pub building: Vec<usize>,
    /// Whether an `ALTER TABLE … ADD … REFERENCES` has found the table
    /// empty and is between its two batches: inserts wait until it's done,
    /// so the table stays empty and no row takes the new default.
    pub altering: bool,
    /// The version of the table's row in the catalog when it was read.
    pub version: u64,
}

impl Table {
    /// Whether the planner can read the entries of attribute `i`: a
    /// complete index, or a foreign key, whose entries are kept from the
    /// table's start.
    fn readable(&self, i: usize) -> bool {
        !self
            .building
            .contains(&i)
            && (self
                .indexed
                .contains(&i)
                || self
                    .references
                    .iter()
                    .any(|(j, _)| *j == i))
    }

    /// The attributes whose index entries a write keeps: the foreign keys,
    /// and the indexed ones.
    fn kept(&self) -> Vec<usize> {
        let mut kept: Vec<usize> = self
            .references
            .iter()
            .map(|(i, _)| *i)
            .chain(
                self.indexed
                    .iter()
                    .copied(),
            )
            .chain(
                self.building
                    .iter()
                    .copied(),
            )
            .collect();
        kept.sort_unstable();
        kept.dedup();
        kept
    }
}

/// A store that holds tables.
pub struct Database<'a> {
    store: &'a Engine,
    /// A join method every join must use, instead of the planner's choice.
    join: Option<JoinMethod>,
    /// How a write checks the rows its foreign keys name.
    hold: Hold,
    /// Whether a row that goes is checked against the index of each
    /// foreign key that could name it, or against every row.
    use_index: bool,
    /// Where the rows read are noted, while an `INSERT … SELECT` runs its
    /// query.
    reads: Option<std::sync::Arc<std::sync::Mutex<Vec<table::Read>>>>,
}

/// How a product with an equality between its two tables is computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinMethod {
    /// The plan as the query is written: every pair, by nested folds, then
    /// the tests, with each subquery run once per row.
    Product,
    /// For each row of one table, a `get` on the other, whose key the
    /// equality names.
    Lookup,
    /// Both tables in the order of the attributes the equality names,
    /// walked together. A side not already in that order is sorted.
    Merge,
    /// One table into a hash table on its attribute of the equality, and
    /// the other read once, each row looking its value up.
    Hash,
}

/// What a statement did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Created(Table),
    /// How many rows went in.
    Inserted(usize),
    Deleted(Deleted),
    Updated(Updated),
    /// The table dropped, and how many of its rows went with it.
    Dropped {
        table: String,
        rows: usize,
    },
    /// The index created, and how many rows it has entries for.
    Indexed {
        table: String,
        attribute: String,
        rows: usize,
    },
    /// The table altered, and how many rows were written again in its new
    /// layout, if the statement said `REWRITE`.
    Altered {
        table: String,
        rewritten: Option<usize>,
    },
    /// The index dropped, and how many entries went with it.
    IndexDropped {
        table: String,
        attribute: String,
        entries: usize,
    },
    Rows(Rows),
}

/// The schema of the catalog, which can't be read from the catalog.
fn catalog_table() -> Table {
    Table {
        name: CATALOG.into(),
        id: CATALOG_ID,
        schema: Schema::new(&[("id", Domain::Integer), ("attributes", Domain::Text)]),
        references: Vec::new(),
        cascade: Vec::new(),
        indexed: Vec::new(),
        building: Vec::new(),
        altering: false,
        version: 0,
    }
}

/// The catalog's description of a table's attributes, foreign keys
/// included.
fn describe_table(table: &Table) -> String {
    let mut parts = Vec::new();
    for (i, column) in table
        .schema
        .columns
        .iter()
        .enumerate()
        .skip(1)
    {
        let mut part = describe(std::slice::from_ref(column));
        if let Some(h) = &table
            .schema
            .history
        {
            let id = h.ids[i - 1];
            part.push_str(&format!(" id {id}"));
            if let Some((_, datum)) = h
                .defaults
                .iter()
                .find(|(d, _)| *d == id)
            {
                part.push_str(&format!(" default {}", table::Sql(datum)));
            }
        }
        if table
            .indexed
            .contains(&i)
        {
            part.push_str(" indexed");
        } else if table
            .building
            .contains(&i)
        {
            part.push_str(" indexing");
        }
        if let Some((_, target)) = table
            .references
            .iter()
            .find(|(j, _)| *j == i)
        {
            part.push_str(&format!(" references {target}"));
            if table
                .cascade
                .contains(&i)
            {
                part.push_str(" on delete cascade");
            }
        }
        parts.push(part);
    }
    let mut text = parts.join(", ");
    if let Some(h) = &table
        .schema
        .history
    {
        text.push_str(&format!(" layout {}", h.current));
        for (n, stored) in &h.earlier {
            let fields: Vec<String> = stored
                .iter()
                .map(|(id, domain)| format!("{id} {}", domain_name(*domain)))
                .collect();
            text.push_str(&format!(" was {n} ({})", fields.join(", ")));
        }
    }
    if table.altering {
        text.push_str(" altering");
    }
    text
}

fn domain_name(domain: Domain) -> &'static str {
    match domain {
        Domain::Text => "text",
        Domain::Integer => "integer",
    }
}

/// `table` with `change` made, and the id of an attribute that went with
/// index entries to delete. A change to the layout of rows makes the layout
/// they're in now an earlier one, which they're still read through.
fn altered(table: &Table, change: &Alteration) -> Result<(Table, Option<i64>), Error> {
    let mut out = table.clone();
    out.altering = false;
    let mut columns = table
        .schema
        .columns
        .clone();
    let attribute = |name: &str| -> Result<usize, Error> {
        let i = table
            .schema
            .index_of(name)?;
        if i == 0 {
            return Err(Error::KeyAltered(
                table
                    .name
                    .clone(),
            ));
        }
        Ok(i)
    };
    let free = |name: &str| -> Result<(), Error> {
        if name == "key"
            || table
                .schema
                .index_of(name)
                .is_ok()
        {
            return Err(Error::RepeatedAttribute(name.into()));
        }
        Ok(())
    };
    if let Alteration::Rename { from, to } = change {
        let i = attribute(from)?;
        free(to)?;
        columns[i].0 = to.clone();
        out.schema
            .columns = columns;
        return Ok((out, None));
    }
    let mut h = table
        .schema
        .history
        .as_deref()
        .cloned()
        .unwrap_or_else(|| table::History {
            ids: (1..columns.len() as i64).collect(),
            defaults: Vec::new(),
            current: 0,
            earlier: Vec::new(),
        });
    // The layout rows are in now becomes an earlier one.
    let stored: Vec<(i64, Domain)> = h
        .ids
        .iter()
        .copied()
        .zip(
            columns[1..]
                .iter()
                .map(|(_, d)| *d),
        )
        .collect();
    let next = h
        .earlier
        .iter()
        .map(|(n, _)| *n)
        .chain([h.current])
        .max()
        .unwrap_or(0)
        + 1;
    h.earlier
        .push((h.current, stored));
    h.current = next;
    let mut gone = None;
    match change {
        Alteration::Rename { .. } | Alteration::RenameTable(_) => unreachable!("handled above"),
        Alteration::Add {
            name,
            domain,
            default,
            indexed,
            references,
        } => {
            free(name)?;
            if references.is_some() && *domain != Domain::Text {
                return Err(Error::ReferenceDomain {
                    attribute: name.clone(),
                    table: references
                        .as_ref()
                        .map(|(t, _)| t.clone())
                        .unwrap_or_default(),
                });
            }
            if default.domain() != *domain {
                return Err(Error::Domain {
                    field: name.clone(),
                    domain: *domain,
                    found: table::Sql(default).to_string(),
                });
            }
            let id = h
                .earlier
                .iter()
                .flat_map(|(_, stored)| {
                    stored
                        .iter()
                        .map(|(id, _)| *id)
                })
                .chain(
                    h.ids
                        .iter()
                        .copied(),
                )
                .max()
                .unwrap_or(0)
                + 1;
            columns.push((name.clone(), *domain));
            h.ids
                .push(id);
            h.defaults
                .push((id, default.clone()));
            // Its entries are built after the catalog changes; until then
            // writes keep them, and reads don't use them.
            let i = columns.len() - 1;
            if *indexed || references.is_some() {
                out.building
                    .push(i);
            }
            if let Some((target, cascade)) = references {
                out.references
                    .push((i, target.clone()));
                if *cascade {
                    out.cascade
                        .push(i);
                }
            }
        }
        Alteration::Drop(name) => {
            let i = attribute(name)?;
            if columns.len() == 2 {
                return Err(Error::LastAttribute(
                    table
                        .name
                        .clone(),
                ));
            }
            let id = h.ids[i - 1];
            if table
                .kept()
                .contains(&i)
            {
                gone = Some(id);
            }
            columns.remove(i);
            h.ids
                .remove(i - 1);
            h.defaults
                .retain(|(d, _)| *d != id);
            // Positions after the one that went move down one.
            let shift = |j: usize| if j > i { j - 1 } else { j };
            out.references = table
                .references
                .iter()
                .filter(|(j, _)| *j != i)
                .map(|(j, t)| (shift(*j), t.clone()))
                .collect();
            for (list, from) in [
                (&mut out.cascade, &table.cascade),
                (&mut out.indexed, &table.indexed),
                (&mut out.building, &table.building),
            ] {
                *list = from
                    .iter()
                    .filter(|j| **j != i)
                    .map(|j| shift(*j))
                    .collect();
            }
        }
        Alteration::Type { name, domain } => {
            let i = attribute(name)?;
            if table
                .references
                .iter()
                .any(|(j, _)| *j == i)
            {
                return Err(Error::ForeignKeyType(format!("{}.{name}", table.name)));
            }
            if columns[i].1 == *domain {
                let mut same = table.clone();
                same.altering = false;
                return Ok((same, None));
            }
            columns[i].1 = *domain;
            let id = h.ids[i - 1];
            // An index holds the values in their domain: it goes in this
            // write, its entries after it, and `alter_table` builds it again.
            if table
                .kept()
                .contains(&i)
            {
                out.indexed
                    .retain(|&j| j != i);
                out.building
                    .retain(|&j| j != i);
                gone = Some(id);
            }
            for (d, datum) in &mut h.defaults {
                if *d == id {
                    *datum = table::convert(datum, *domain).ok_or_else(|| Error::Domain {
                        field: name.clone(),
                        domain: *domain,
                        found: table::Sql(datum).to_string(),
                    })?;
                }
            }
        }
    }
    out.schema = Schema {
        columns,
        history: Some(Box::new(h)),
    };
    Ok((out, gone))
}

/// Where each attribute of a table's row comes from, in an `INSERT` that
/// names its attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fill {
    /// The answer's attribute at this position.
    Attribute(usize),
    /// The attribute's default: the list leaves it out.
    Default(Datum),
}

/// The values of `INSERT INTO table (attributes) VALUES (values)`, in the
/// table's order, with a default for each attribute the list leaves out.
fn in_table_order(
    table: &Table,
    attributes: &[String],
    values: &[Datum],
) -> Result<Vec<Datum>, Error> {
    let columns = &table
        .schema
        .columns;
    if attributes.len() != values.len() {
        return Err(Error::NotInsertCompatible {
            table: table
                .name
                .clone(),
            expected: attributes
                .iter()
                .map(|a| a.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join(", "),
            found: values
                .iter()
                .map(|v| table::Sql(v).to_string())
                .collect::<Vec<_>>()
                .join(", "),
        });
    }
    let mut row: Vec<Option<Datum>> = vec![None; columns.len()];
    for (name, value) in attributes
        .iter()
        .zip(values)
    {
        let i = table
            .schema
            .index_of(name)?;
        if row[i]
            .replace(value.clone())
            .is_some()
        {
            return Err(Error::RepeatedAttribute(name.to_ascii_lowercase()));
        }
    }
    row.into_iter()
        .enumerate()
        .map(|(i, v)| {
            v.or_else(|| {
                table
                    .schema
                    .default_of(i)
                    .cloned()
            })
            .ok_or_else(|| {
                Error::MissingAttribute(
                    columns[i]
                        .0
                        .clone(),
                )
            })
        })
        .collect()
}

/// A table, from its row in the catalog.
fn table_from_row(name: String, id: i64, text: &str, version: u64) -> Result<Table, Error> {
    let mut p = Parser {
        tokens: tokenize(text)?,
        next: 0,
    };
    let Attributes {
        attributes,
        references,
        cascade,
        indexed,
        history,
        altering,
        ..
    } = attributes_in(&mut p, true)?;
    end(&p)?;
    let mut schema = schema_of(&attributes)?;
    if let Some(recorded) = history {
        let mut ids = Vec::new();
        for (name, _) in &attributes {
            let Some((_, id)) = recorded
                .ids
                .iter()
                .find(|(n, _)| n == name)
            else {
                return Err(Error::BadRecord {
                    key: name.clone(),
                    why: "an altered table's attribute without an id".into(),
                });
            };
            ids.push(*id);
        }
        let defaults = recorded
            .defaults
            .into_iter()
            .map(|(name, datum)| Ok((ids[schema.index_of(&name)? - 1], datum)))
            .collect::<Result<_, Error>>()?;
        schema.history = Some(Box::new(table::History {
            ids,
            defaults,
            current: recorded.current,
            earlier: recorded.earlier,
        }));
    }
    let references = references
        .into_iter()
        .map(|(attribute, target)| Ok((schema.index_of(&attribute)?, target)))
        .collect::<Result<_, Error>>()?;
    let cascade = cascade
        .iter()
        .map(|attribute| schema.index_of(attribute))
        .collect::<Result<_, Error>>()?;
    let (mut complete, mut building) = (Vec::new(), Vec::new());
    for (attribute, done) in indexed {
        let i = schema.index_of(&attribute)?;
        if done {
            complete.push(i);
        } else {
            building.push(i);
        }
    }
    Ok(Table {
        name,
        id,
        schema,
        references,
        cascade,
        indexed: complete,
        building,
        altering,
        version,
    })
}

fn describe(attributes: &[(String, Domain)]) -> String {
    let parts: Vec<String> = attributes
        .iter()
        .map(|(name, domain)| match domain {
            Domain::Text => format!("{name} text"),
            Domain::Integer => format!("{name} integer"),
        })
        .collect();
    parts.join(", ")
}

/// The schema with these attributes after `key`.
fn schema_of(attributes: &[(String, Domain)]) -> Result<Schema, Error> {
    for (i, (name, _)) in attributes
        .iter()
        .enumerate()
    {
        let before = &attributes[..i];
        if name == "key"
            || before
                .iter()
                .any(|(b, _)| b == name)
        {
            return Err(Error::RepeatedAttribute(name.clone()));
        }
    }
    let list: Vec<(&str, Domain)> = attributes
        .iter()
        .map(|(name, domain)| (name.as_str(), *domain))
        .collect();
    Ok(Schema::new(&list))
}

impl<'a> Database<'a> {
    /// The tables in `store`. An empty store gets a catalog with one row,
    /// its own.
    pub fn open(store: &'a Engine) -> Result<Self, Error> {
        let db = Database {
            store,
            join: None,
            hold: Hold::Touch,
            use_index: true,
            reads: None,
        };
        let tables = catalog_table();
        let counter = db.counter_key();
        if store
            .get(&counter)?
            .is_some()
        {
            return Ok(db);
        }
        let batch = vec![
            Op::Check {
                key: counter.clone(),
                cond: Cond::Absent,
            },
            db.catalog_row(&tables)?,
            Op::Put {
                key: counter,
                value: 1i64
                    .to_le_bytes()
                    .to_vec(),
            },
        ];
        match store
            .write_batch(batch)
            .wait()
        {
            // Another opener wrote it first.
            Ok(_) | Err(yabiir::Error::ConditionFailed { .. }) => Ok(db),
            Err(e) => Err(e.into()),
        }
    }

    fn counter_key(&self) -> Vec<u8> {
        Extent::table(self.store, COUNTER_ID).key("next_id")
    }

    fn catalog_key(&self, name: &str) -> Vec<u8> {
        Extent::table(self.store, CATALOG_ID).key(name)
    }

    /// The put that records `table`.
    fn catalog_row(&self, table: &Table) -> Result<Op, Error> {
        let values = [
            Datum::Text(
                table
                    .name
                    .clone(),
            ),
            Datum::Integer(table.id),
            Datum::Text(describe_table(table)),
        ];
        let (key, value) = table::encode_values(&values, &catalog_table().schema)?;
        Ok(Op::Put {
            key: self.catalog_key(&key),
            value,
        })
    }

    /// Look a table up in the catalog: one `get`.
    pub fn table(&self, name: &str) -> Result<Table, Error> {
        let name = name.to_ascii_lowercase();
        if name == CATALOG {
            return Ok(catalog_table());
        }
        let Some(yabiir::Versioned { value, version }) = self
            .store
            .get_versioned(&self.catalog_key(&name))?
        else {
            return Err(Error::UnknownTable(name));
        };
        let bad = |why: String| Error::BadRecord {
            key: name.clone(),
            why,
        };
        let row = catalog_table()
            .schema
            .decode(&value)
            .map_err(bad)?;
        let [Datum::Integer(id), Datum::Text(text)] = row.as_slice() else {
            unreachable!("decode checks the domains");
        };
        table_from_row(name, *id, text, version)
    }

    /// Every table with a foreign key that references `name`, and the
    /// index of that key: a scan of the catalog.
    fn referencing(&self, name: &str) -> Result<Vec<(Table, usize)>, Error> {
        let catalog = catalog_table();
        let plan = table::plan_where(
            None,
            &catalog.schema,
            self.store
                .key_order(),
        )?;
        let found = table::execute_in(&plan, &catalog.schema, self.extent(&catalog))?;
        let mut out = Vec::new();
        for row in found.rows {
            let [Datum::Text(table), Datum::Integer(id), Datum::Text(text)] = row.as_slice() else {
                unreachable!("decode checks the domains");
            };
            let table = table_from_row(table.clone(), *id, text, 0)?;
            for (i, target) in table
                .references
                .clone()
            {
                if target == name {
                    // Read again on its own, for the version a write of it
                    // checks.
                    out.push((self.table(&table.name)?, i));
                }
            }
        }
        Ok(out)
    }

    /// The constraints a write to `table` has to check.
    fn guard<'d>(&'d self, table: &'d Table) -> Result<Constraints<'d, 'a>, Error> {
        let targets = table
            .references
            .iter()
            .map(|(i, target)| Ok((*i, self.table(target)?)))
            .collect::<Result<_, Error>>()?;
        Ok(Constraints {
            db: self,
            table,
            targets,
        })
    }

    /// The same tables, with foreign keys checked by `hold`.
    #[doc(hidden)]
    pub fn with_hold(self, hold: Hold) -> Self {
        Database { hold, ..self }
    }

    /// The same tables, with a row that goes checked against every row of
    /// each table that could name it, and not against the index.
    #[doc(hidden)]
    pub fn without_reference_index(self) -> Self {
        Database {
            use_index: false,
            ..self
        }
    }

    /// Record a new table. One batch checks that the name is free and that
    /// the counter is the one the id came from, then writes the catalog's row
    /// and the next id.
    pub fn create(&self, create: &Create) -> Result<Table, Error> {
        let schema = schema_of(&create.attributes)?;
        if create.table == CATALOG {
            return Err(Error::TableExists(CATALOG.into()));
        }
        let mut references = Vec::new();
        for (attribute, target) in &create.references {
            let i = schema.index_of(attribute)?;
            if schema.columns[i].1 != Domain::Text {
                return Err(Error::ReferenceDomain {
                    attribute: attribute.clone(),
                    table: target.clone(),
                });
            }
            // A table can reference itself. Another has to be there when
            // the batch goes in: see `touches` below.
            if *target != create.table {
                self.writable(target)?;
            }
            references.push((i, target.clone()));
        }
        let cascade = create
            .cascade
            .iter()
            .map(|attribute| schema.index_of(attribute))
            .collect::<Result<Vec<usize>, Error>>()?;
        let mut indexed = Vec::new();
        for attribute in &create.indexed {
            let i = schema.index_of(attribute)?;
            if i == 0 {
                return Err(Error::KeyIndexed(
                    create
                        .table
                        .clone(),
                ));
            }
            indexed.push(i);
        }
        let mut schema = schema;
        if !create
            .defaults
            .is_empty()
        {
            let mut defaults = Vec::new();
            for (attribute, datum) in &create.defaults {
                let i = schema.index_of(attribute)?;
                if i == 0 {
                    return Err(Error::KeyDefault(
                        create
                            .table
                            .clone(),
                    ));
                }
                schema.check(i, datum)?;
                defaults.push((i as i64, datum.clone()));
            }
            schema.history = Some(Box::new(table::History {
                ids: (1..schema
                    .columns
                    .len() as i64)
                    .collect(),
                defaults,
                current: 0,
                earlier: Vec::new(),
            }));
        }
        let counter = self.counter_key();
        let mut targets: Vec<&String> = create
            .references
            .iter()
            .map(|(_, target)| target)
            .filter(|target| **target != create.table)
            .collect();
        targets.sort();
        targets.dedup();
        for attempt in 0..WRITE_ATTEMPTS {
            // Each table it references is rewritten as it is, with a check
            // of the version read: a DROP TABLE of it that comes first fails
            // this batch, and one that comes after fails its own check of
            // that version, and reads the catalog again.
            let mut touches = Vec::new();
            for target in &targets {
                let key = self.catalog_key(target);
                let Some(current) = self
                    .store
                    .get_versioned(&key)?
                else {
                    return Err(Error::UnknownTable((*target).clone()));
                };
                touches.push(Op::Check {
                    key: key.clone(),
                    cond: Cond::Version(current.version),
                });
                touches.push(Op::Put {
                    key,
                    value: current.value,
                });
            }
            let bad = || Error::BadRecord {
                key: "next_id".into(),
                why: "it isn't an 8-byte integer".into(),
            };
            let current = self
                .store
                .get_versioned(&counter)?
                .ok_or_else(bad)?;
            let id = i64::from_le_bytes(
                current
                    .value
                    .as_slice()
                    .try_into()
                    .map_err(|_| bad())?,
            );
            let table = Table {
                name: create
                    .table
                    .clone(),
                id,
                schema: schema.clone(),
                references: references.clone(),
                cascade: cascade.clone(),
                indexed: indexed.clone(),
                building: Vec::new(),
                altering: false,
                version: 0,
            };
            let mut batch = vec![
                Op::Check {
                    key: self.catalog_key(&create.table),
                    cond: Cond::Absent,
                },
                Op::Check {
                    key: counter.clone(),
                    cond: Cond::Version(current.version),
                },
                self.catalog_row(&table)?,
                Op::Put {
                    key: counter.clone(),
                    value: (id + 1)
                        .to_le_bytes()
                        .to_vec(),
                },
            ];
            batch.extend(touches);
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => return Ok(table),
                Err(yabiir::Error::ConditionFailed { index: 0 }) => {
                    return Err(Error::TableExists(table.name));
                }
                Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
    }

    /// Drop a table. One batch takes its row out of the catalog, with a
    /// check of the version the scan for foreign keys that reference it
    /// read; a `CREATE TABLE` that references it rewrites that row. Then
    /// its rows and its index entries go, a page at a time, with no checks:
    /// no table has the id any more, and none will, since the counter only
    /// grows. A write that read the table before the drop and goes in after
    /// leaves rows under that id, which nothing reads.
    pub fn drop_table(&self, name: &str) -> Result<usize, Error> {
        let table = self.writable(name)?;
        let key = self.catalog_key(&table.name);
        let mut gone = false;
        for attempt in 0..WRITE_ATTEMPTS {
            let Some(current) = self
                .store
                .get_versioned(&key)?
            else {
                return Err(Error::UnknownTable(table.name));
            };
            if let Some((other, i)) = self
                .referencing(&table.name)?
                .into_iter()
                .find(|(other, _)| other.id != table.id)
            {
                return Err(Error::TableReferenced {
                    table: table.name,
                    by: format!(
                        "{}.{}",
                        other.name,
                        other
                            .schema
                            .columns[i]
                            .0
                    ),
                });
            }
            let batch = vec![
                Op::Check {
                    key: key.clone(),
                    cond: Cond::Version(current.version),
                },
                Op::Delete { key: key.clone() },
            ];
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => {
                    gone = true;
                    break;
                }
                Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                Err(e) => return Err(e.into()),
            }
        }
        if !gone {
            return Err(Error::TooManyConflicts(WRITE_ATTEMPTS));
        }
        let rows = self.stored_keys(table.id)?;
        let count = rows.len();
        let entries = self.stored_keys(index_id(table.id))?;
        for page in rows
            .into_iter()
            .chain(entries)
            .collect::<Vec<_>>()
            .chunks(DROP_PAGE)
        {
            let batch = page
                .iter()
                .map(|key| Op::Delete { key: key.clone() })
                .collect();
            self.store
                .write_batch(batch)
                .wait()?;
        }
        Ok(count)
    }

    /// Build an index on `attribute` of `table`, while other statements
    /// write the table, in three steps. First the catalog says the index is
    /// being built: from then on every write keeps its entries, and a write
    /// planned before fails its check of the catalog row and is planned
    /// again. Then each row already there gets its entry, a page at a time,
    /// each with a check of the version the row was read at, so a row that
    /// changed is read again. Last, the catalog says the index is complete,
    /// and the planner can use it. A foreign key's attribute has its index
    /// already.
    /// Stopped halfway, the index stays unused, and `CREATE INDEX` again
    /// finishes it.
    pub fn create_index(&self, name: &str, attribute: &str) -> Result<usize, Error> {
        let key = self.catalog_key(&name.to_ascii_lowercase());
        // Write the catalog row of `table` with `change` made, if the row is
        // unchanged since it was read.
        let change = |what: &dyn Fn(&mut Table, usize) -> Result<bool, Error>| -> Result<(Table, usize), Error> {
            for attempt in 0..WRITE_ATTEMPTS {
                let mut table = self.writable(name)?;
                let i = table
                    .schema
                    .index_of(attribute)?;
                if i == 0 {
                    return Err(Error::KeyIndexed(table.name));
                }
                let version = table.version;
                if !what(&mut table, i)? {
                    return Ok((table, i));
                }
                let batch = vec![
                    Op::Check {
                        key: key.clone(),
                        cond: Cond::Version(version),
                    },
                    self.catalog_row(&table)?,
                ];
                match self
                    .store
                    .write_batch(batch)
                    .wait()
                {
                    Ok(_) => return Ok((table, i)),
                    Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                    Err(e) => return Err(e.into()),
                }
            }
            Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
        };
        let (table, i) = change(&|table, i| {
            if table.readable(i) {
                return Err(Error::IndexExists(format!("{}.{attribute}", table.name)));
            }
            if table
                .building
                .contains(&i)
            {
                return Ok(false);
            }
            table
                .building
                .push(i);
            Ok(true)
        })?;
        let rows = self.stored_keys(table.id)?;
        let count = rows.len();
        if table
            .indexed
            .contains(&i)
        {
            return Ok(count);
        }
        let extent = self.extent(&table);
        for page in rows.chunks(DROP_PAGE) {
            let mut done = false;
            for attempt in 0..WRITE_ATTEMPTS {
                let mut batch = Vec::new();
                for stored in page {
                    let Some(current) = self
                        .store
                        .get_versioned(stored)?
                    else {
                        continue;
                    };
                    let row = extent.row(&table.schema, stored, &current.value)?;
                    let Datum::Text(k) = &row[0] else {
                        unreachable!("a key is text");
                    };
                    batch.push(Op::Check {
                        key: stored.clone(),
                        cond: Cond::Version(current.version),
                    });
                    batch.push(Op::Put {
                        key: index_entry(
                            table.id,
                            table
                                .schema
                                .id_of(i),
                            &row[i],
                            k,
                        ),
                        value: Vec::new(),
                    });
                }
                if batch.is_empty() {
                    done = true;
                    break;
                }
                match self
                    .store
                    .write_batch(batch)
                    .wait()
                {
                    Ok(_) => {
                        done = true;
                        break;
                    }
                    Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                    Err(e) => return Err(e.into()),
                }
            }
            if !done {
                return Err(Error::TooManyConflicts(WRITE_ATTEMPTS));
            }
        }
        change(&|table, i| {
            let Some(at) = table
                .building
                .iter()
                .position(|&j| j == i)
            else {
                return Ok(false);
            };
            table
                .building
                .remove(at);
            // A foreign key's entries are read as an index already.
            if !table
                .references
                .iter()
                .any(|(j, _)| *j == i)
            {
                table
                    .indexed
                    .push(i);
                table
                    .indexed
                    .sort_unstable();
            }
            Ok(true)
        })?;
        Ok(count)
    }

    /// The catalog's part of `alter_table`: the table's row, changed, in
    /// one batch, retried while that row changes under it. Sets `marked`
    /// if it marked the table [`Table::altering`] on the way.
    fn alter_catalog(
        &self,
        name: &str,
        change: &Alteration,
        key: &[u8],
        marked: &mut bool,
    ) -> Result<(Table, Option<i64>), Error> {
        for attempt in 0..WRITE_ATTEMPTS {
            let table = self.writable(name)?;
            let (altered, gone) = altered(&table, change)?;
            let mut batch = vec![Op::Check {
                key: key.to_vec(),
                cond: Cond::Version(table.version),
            }];
            if let Alteration::Type { name, domain } = change {
                let i = table
                    .schema
                    .index_of(name)?;
                let extent = self.extent(&table);
                for stored in self.stored_keys(table.id)? {
                    let Some(current) = self
                        .store
                        .get_versioned(&stored)?
                    else {
                        continue;
                    };
                    let row = extent.row(&table.schema, &stored, &current.value)?;
                    if table::convert(&row[i], *domain).is_none() {
                        return Err(Error::Domain {
                            field: name.clone(),
                            domain: *domain,
                            found: table::Sql(&row[i]).to_string(),
                        });
                    }
                    batch.push(Op::Check {
                        key: stored,
                        cond: Cond::Version(current.version),
                    });
                }
            }
            // A new foreign key: every row there is gets the default, so it
            // has to name a row of the table referenced, and that table is
            // rewritten as it is, as `CREATE TABLE` does, so a `DROP TABLE`
            // of it conflicts with this batch.
            let mut named = None;
            if let Alteration::Add {
                name: attribute,
                default: Datum::Text(default),
                references: Some((target, _)),
                ..
            } = change
            {
                let target = if *target == table.name {
                    table.clone()
                } else {
                    let other = self.writable(target)?;
                    let key = self.catalog_key(&other.name);
                    let Some(current) = self
                        .store
                        .get_versioned(&key)?
                    else {
                        return Err(Error::UnknownTable(target.clone()));
                    };
                    batch.push(Op::Check {
                        key: key.clone(),
                        cond: Cond::Version(current.version),
                    });
                    batch.push(Op::Put {
                        key,
                        value: current.value,
                    });
                    other
                };
                // An empty table: no row takes the default, so it needn't
                // name a row yet. But a row inserted before this batch
                // would, so the catalog first marks the table, and inserts
                // wait while it's marked. The next attempt reads the rows
                // again, and the batch checks the marked version.
                let empty = self
                    .stored_keys(table.id)?
                    .is_empty();
                if empty && !table.altering {
                    let mut mark = table.clone();
                    mark.altering = true;
                    match self
                        .store
                        .write_batch(vec![
                            Op::Check {
                                key: key.to_vec(),
                                cond: Cond::Version(table.version),
                            },
                            self.catalog_row(&mark)?,
                        ])
                        .wait()
                    {
                        Ok(_) => *marked = true,
                        Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                        Err(e) => return Err(e.into()),
                    }
                    continue;
                }
                if !empty {
                    named = Some((
                        batch.len(),
                        Error::UnknownReference {
                            attribute: attribute.clone(),
                            table: target
                                .name
                                .clone(),
                            key: default.clone(),
                        },
                    ));
                    batch.push(Op::Check {
                        key: self
                            .extent(&target)
                            .key(default),
                        cond: Cond::Exists,
                    });
                }
            }
            batch.push(self.catalog_row(&altered)?);
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => return Ok((altered, gone)),
                Err(yabiir::Error::ConditionFailed { index }) => {
                    if let Some((at, missing)) = named
                        && index == at
                    {
                        return Err(missing);
                    }
                    back_off(attempt);
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
    }

    /// Take the mark of an `ALTER TABLE` that stopped off `name`.
    fn unmark(&self, name: &str, key: &[u8]) -> Result<(), Error> {
        for attempt in 0..WRITE_ATTEMPTS {
            let mut table = self.writable(name)?;
            if !table.altering {
                return Ok(());
            }
            table.altering = false;
            match self
                .store
                .write_batch(vec![
                    Op::Check {
                        key: key.to_vec(),
                        cond: Cond::Version(table.version),
                    },
                    self.catalog_row(&table)?,
                ])
                .wait()
            {
                Ok(_) => return Ok(()),
                Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
    }

    /// Alter a table. The catalog row changes in one batch, with a check of
    /// the version read: from then on every write is in the new layout,
    /// and a write planned before fails its check of the catalog row. The
    /// rows stay as they are, each read through the layout it was written
    /// in, unless `rewrite`: then each row in an earlier layout is written
    /// again, a page at a time, each row with a check of the version it was
    /// read at, and last the catalog forgets the layouts no row is in. A
    /// change of domain first reads every row, to check its value converts,
    /// and the catalog's batch checks each of those rows too. Dropping an
    /// attribute takes its index entries, as `DROP INDEX` does.
    pub fn alter_table(
        &self,
        name: &str,
        change: &Alteration,
        rewrite: bool,
    ) -> Result<Option<usize>, Error> {
        if let Alteration::RenameTable(to) = change {
            self.rename_table(name, to)?;
            return Ok(None);
        }
        let key = self.catalog_key(&name.to_ascii_lowercase());
        let mut marked = false;
        let done = self.alter_catalog(name, change, &key, &mut marked);
        if done.is_err() && marked {
            // Inserts wait while the table is marked: take the mark off.
            // If that fails too, any `ALTER TABLE` of it takes it off.
            let _ = self.unmark(name, &key);
        }
        let (table, gone) = done?;
        if let Some(id) = gone {
            // The entries of the attribute that went, if it had any.
            self.delete_entries(&key, &table, id)?;
        }
        // An attribute added with an index or a foreign key: its entries,
        // built as `CREATE INDEX` builds them, from the rows there are.
        if let Alteration::Add {
            name: attribute,
            indexed,
            references,
            ..
        } = change
            && (*indexed || references.is_some())
        {
            self.create_index(&table.name, attribute)?;
        }
        // An indexed attribute of a new domain: its index again, its
        // entries now with the values in that domain.
        if let Alteration::Type {
            name: attribute, ..
        } = change
            && gone.is_some()
        {
            self.create_index(&table.name, attribute)?;
        }
        if !rewrite {
            return Ok(None);
        }
        let Some(current) = table
            .schema
            .history
            .as_ref()
            .map(|h| h.current)
        else {
            return Ok(Some(0));
        };
        let extent = self.extent(&table);
        let rows = self.stored_keys(table.id)?;
        let mut rewritten = 0;
        for page in rows.chunks(DROP_PAGE) {
            let mut written = false;
            for attempt in 0..WRITE_ATTEMPTS {
                let mut batch = Vec::new();
                for stored in page {
                    let Some(now) = self
                        .store
                        .get_versioned(stored)?
                    else {
                        continue;
                    };
                    if Schema::layout_of(&now.value) == current {
                        continue;
                    }
                    let row = extent.row(&table.schema, stored, &now.value)?;
                    batch.push(Op::Check {
                        key: stored.clone(),
                        cond: Cond::Version(now.version),
                    });
                    batch.push(Op::Put {
                        key: stored.clone(),
                        value: table
                            .schema
                            .encode(&row[1..]),
                    });
                }
                let n = batch.len() / 2;
                if n == 0 {
                    written = true;
                    break;
                }
                match self
                    .store
                    .write_batch(batch)
                    .wait()
                {
                    Ok(_) => {
                        rewritten += n;
                        written = true;
                        break;
                    }
                    Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                    Err(e) => return Err(e.into()),
                }
            }
            if !written {
                return Err(Error::TooManyConflicts(WRITE_ATTEMPTS));
            }
        }
        // No row is in a layout before this one now: every write since the
        // catalog changed is in this one or a later one.
        for attempt in 0..WRITE_ATTEMPTS {
            let mut table = self.writable(name)?;
            let Some(h) = table
                .schema
                .history
                .as_mut()
            else {
                return Ok(Some(rewritten));
            };
            let before = h
                .earlier
                .len();
            h.earlier
                .retain(|(n, _)| *n >= current);
            if h.earlier
                .len()
                == before
            {
                return Ok(Some(rewritten));
            }
            let batch = vec![
                Op::Check {
                    key: key.clone(),
                    cond: Cond::Version(table.version),
                },
                self.catalog_row(&table)?,
            ];
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => return Ok(Some(rewritten)),
                Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
    }

    /// Rename a table. Its rows and index entries are under its id, so only
    /// the catalog changes, in one batch: the row under the old name goes,
    /// with a check of its version; a row under the new name goes in, with
    /// a check that there was none; and each table with a foreign key to it
    /// is rewritten to name the new one, with a check of its version too. A
    /// write planned with the old name fails its check of the catalog row
    /// and is planned again, and finds no such table.
    pub fn rename_table(&self, name: &str, to: &str) -> Result<(), Error> {
        let to = to.to_ascii_lowercase();
        if to == CATALOG {
            return Err(Error::TableExists(to));
        }
        for attempt in 0..WRITE_ATTEMPTS {
            let table = self.writable(name)?;
            if table.name == to {
                return Ok(());
            }
            let from = table
                .name
                .clone();
            let rename = |t: &mut Table| {
                for (_, target) in &mut t.references {
                    if *target == from {
                        target.clone_from(&to);
                    }
                }
            };
            let mut renamed = table.clone();
            renamed.altering = false;
            renamed
                .name
                .clone_from(&to);
            rename(&mut renamed);
            let old = self.catalog_key(&from);
            let mut batch = vec![
                Op::Check {
                    key: old.clone(),
                    cond: Cond::Version(table.version),
                },
                Op::Check {
                    key: self.catalog_key(&to),
                    cond: Cond::Absent,
                },
                Op::Delete { key: old },
                self.catalog_row(&renamed)?,
            ];
            let mut seen = vec![table.id];
            for (other, _) in self.referencing(&from)? {
                if seen.contains(&other.id) {
                    continue;
                }
                seen.push(other.id);
                let mut other = other;
                batch.push(Op::Check {
                    key: self.catalog_key(&other.name),
                    cond: Cond::Version(other.version),
                });
                rename(&mut other);
                batch.push(self.catalog_row(&other)?);
            }
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => return Ok(()),
                Err(yabiir::Error::ConditionFailed { index: 1 }) => {
                    return Err(Error::TableExists(to));
                }
                Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
    }

    /// Delete the index entries of the attribute with id `attribute` of
    /// `table`, a page at a time, each page with a check that the catalog
    /// row, at `key`, is the one read after the attribute's index went: a
    /// statement that changes it in between stops the deletion, and an
    /// entry left over costs an index scan a read, never a wrong row. How
    /// many went.
    fn delete_entries(&self, key: &[u8], table: &Table, attribute: i64) -> Result<usize, Error> {
        let Some(version) = self
            .store
            .get_versioned(key)?
            .map(|v| v.version)
        else {
            return Err(Error::UnknownTable(
                table
                    .name
                    .clone(),
            ));
        };
        let entries = self.stored_keys_under(&encode_key(&[
            Datum::Integer(index_id(table.id)),
            Datum::Integer(attribute),
        ]))?;
        let mut gone = 0;
        for page in entries.chunks(DROP_PAGE) {
            let mut batch = vec![Op::Check {
                key: key.to_vec(),
                cond: Cond::Version(version),
            }];
            batch.extend(
                page.iter()
                    .map(|key| Op::Delete { key: key.clone() }),
            );
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => gone += page.len(),
                Err(yabiir::Error::ConditionFailed { .. }) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(gone)
    }

    /// Drop the index on `attribute` of `table`, complete or being built.
    /// One batch takes it out of the catalog row, with a check of the
    /// version read; from then on no write keeps its entries, and a write
    /// planned before fails its check of the catalog row. Then the entries
    /// go, a page at a time, each page with a check that the catalog row is
    /// still the one written: a `CREATE INDEX` of the same attribute in
    /// between rewrites it and builds its own entries, and the drop leaves
    /// the rest to it. An index scan tests every row it gets, so an entry
    /// left over costs a read and never a wrong row. A foreign key's index
    /// goes only with the key: its checks read the entries.
    pub fn drop_index(&self, name: &str, attribute: &str) -> Result<usize, Error> {
        let key = self.catalog_key(&name.to_ascii_lowercase());
        let mut written = None;
        for attempt in 0..WRITE_ATTEMPTS {
            let mut table = self.writable(name)?;
            let i = table
                .schema
                .index_of(attribute)?;
            if table
                .references
                .iter()
                .any(|(j, _)| *j == i)
            {
                return Err(Error::ForeignKeyIndex(format!(
                    "{}.{attribute}",
                    table.name
                )));
            }
            let before = (
                table
                    .indexed
                    .len(),
                table
                    .building
                    .len(),
            );
            table
                .indexed
                .retain(|&j| j != i);
            table
                .building
                .retain(|&j| j != i);
            if before
                == (
                    table
                        .indexed
                        .len(),
                    table
                        .building
                        .len(),
                )
            {
                return Err(Error::NoIndex(format!("{}.{attribute}", table.name)));
            }
            let batch = vec![
                Op::Check {
                    key: key.clone(),
                    cond: Cond::Version(table.version),
                },
                self.catalog_row(&table)?,
            ];
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => {
                    written = Some((table, i));
                    break;
                }
                Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                Err(e) => return Err(e.into()),
            }
        }
        let Some((table, i)) = written else {
            return Err(Error::TooManyConflicts(WRITE_ATTEMPTS));
        };
        self.delete_entries(
            &key,
            &table,
            table
                .schema
                .id_of(i),
        )
    }

    /// `plan`, a plan of `table`, reading the index of one of its tests
    /// instead of every row, when that reads fewer records: the entries
    /// that pass, counted in the keydir without reading one, and a `get`
    /// for each, against the table's rows. Only in a sorted store, where
    /// an index is a range, and only a complete index the catalog records,
    /// or a foreign key's.
    fn with_index(&self, table: &Table, plan: Plan) -> Plan {
        if (table
            .indexed
            .is_empty()
            && table
                .references
                .is_empty())
            || self
                .store
                .key_order()
                != KeyOrder::Sorted
        {
            return plan;
        }
        match plan {
            Plan::Project {
                indices,
                names,
                input,
            } => {
                return Plan::Project {
                    indices,
                    names,
                    input: Box::new(self.with_index(table, *input)),
                };
            }
            Plan::Distinct(input) => {
                return Plan::Distinct(Box::new(self.with_index(table, *input)));
            }
            _ => {}
        }
        // A chain of filters over a scan of every row.
        let mut tests = Vec::new();
        let mut at = plan;
        while let Plan::Filter {
            index,
            name,
            test,
            input,
        } = at
        {
            tests.push((index, name, test));
            at = *input;
        }
        let rebuild = |base: Plan, tests: Vec<(usize, String, Test)>| {
            tests
                .into_iter()
                .rev()
                .fold(base, |input, (index, name, test)| Plan::Filter {
                    index,
                    name,
                    test,
                    input: Box::new(input),
                })
        };
        if at != Plan::FullScan {
            return rebuild(at, tests);
        }
        let best = tests
            .iter()
            .enumerate()
            .filter(|(_, (i, _, _))| table.readable(*i))
            .filter_map(|(k, (i, _, test))| {
                let (low, high) = index_range(
                    table.id,
                    table
                        .schema
                        .id_of(*i),
                    test,
                )?;
                let n = self
                    .store
                    .count(
                        low.as_ref()
                            .map(Vec::as_slice),
                        high.as_ref()
                            .map(Vec::as_slice),
                    );
                Some((n, k))
            })
            .min();
        let rows = self.table_rows(table.id) as f64;
        match best {
            Some((n, k)) if n as f64 * (1.0 + GET_COST) < rows => {
                let (attribute, name, test) = tests.remove(k);
                rebuild(
                    Plan::IndexScan {
                        attribute,
                        name,
                        test,
                    },
                    tests,
                )
            }
            _ => rebuild(Plan::FullScan, tests),
        }
    }

    /// How many rows table `id` has, counted in the keydir.
    fn table_rows(&self, id: i64) -> usize {
        let prefix = encode_key(&[Datum::Integer(id)]);
        let (start, end) = prefix_range(&prefix);
        self.store
            .count(
                start
                    .as_ref()
                    .map(Vec::as_slice),
                end.as_ref()
                    .map(Vec::as_slice),
            )
    }

    /// Every stored key that starts with `prefix`: a range of a sorted
    /// store, and every key of a hashed one.
    fn stored_keys(&self, prefix: i64) -> Result<Vec<Vec<u8>>, Error> {
        self.stored_keys_under(&encode_key(&[Datum::Integer(prefix)]))
    }

    /// The stored keys that start with `prefix`, an encoded key.
    fn stored_keys_under(&self, prefix: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
        let prefix = prefix.to_vec();
        if self
            .store
            .key_order()
            == KeyOrder::Sorted
        {
            let (start, end) = prefix_range(&prefix);
            return Ok(self
                .store
                .scan(
                    start
                        .as_ref()
                        .map(Vec::as_slice),
                    end.as_ref()
                        .map(Vec::as_slice),
                )?
                .into_iter()
                .map(|(key, _)| key)
                .collect());
        }
        Ok(self
            .store
            .list_keys()?
            .into_iter()
            .filter(|key| key.starts_with(&prefix))
            .collect())
    }

    /// Look up a table that a statement writes.
    fn writable(&self, name: &str) -> Result<Table, Error> {
        if name.eq_ignore_ascii_case(CATALOG) {
            return Err(Error::ReadOnlyTable(CATALOG.into()));
        }
        self.table(name)
    }

    /// A table to insert into: not one an `ALTER TABLE` has marked, which
    /// `run` waits for.
    fn inserting(&self, name: &str) -> Result<Table, Error> {
        let table = self.writable(name)?;
        if table.altering {
            return Err(Error::BeingAltered(table.name));
        }
        Ok(table)
    }

    fn extent(&self, table: &Table) -> Extent<'_> {
        Extent {
            reads: self
                .reads
                .as_deref(),
            ..Extent::table(self.store, table.id)
        }
    }

    /// The same tables, with every join computed by `method`.
    pub fn with_join(self, method: JoinMethod) -> Self {
        Database {
            join: Some(method),
            ..self
        }
    }

    /// Pick how to compute a product of two tables with the test `i = j`,
    /// on attributes of the product.
    fn choose_join(&self, leaves: &[Leaf], i: usize, j: usize) -> Result<Join, Error> {
        let (i, j) = (&i, &j);
        let width = leaves[0]
            .table
            .schema
            .columns
            .len();
        if leaves.len() != 2 || (*i < width) == (*j < width) {
            return Ok(Join::Nested);
        }
        let (a, b) = (*i.min(j), *i.max(j));
        let (a_is_key, b_is_key) = (
            a == 0 && leaves[0].stored(),
            b == width && leaves[1].stored(),
        );
        let sorted = self
            .store
            .key_order()
            == KeyOrder::Sorted;
        let merge = Join::Merge {
            attributes: [a, b],
            sort: [!(sorted && a_is_key), !(sorted && b_is_key)],
        };
        let hash = |build: usize| Join::Hash {
            attributes: [a, b],
            build,
        };
        let lookup = if b_is_key {
            Some(Join::Lookup {
                inner: 1,
                outer_attribute: a,
            })
        } else if a_is_key {
            Some(Join::Lookup {
                inner: 0,
                outer_attribute: b,
            })
        } else {
            None
        };
        match self.join {
            Some(JoinMethod::Product) => Ok(Join::Nested),
            Some(JoinMethod::Merge) => Ok(merge),
            Some(JoinMethod::Lookup) => lookup.ok_or(Error::NoLookup),
            Some(JoinMethod::Hash) => {
                let n = [self.rows(&leaves[0]), self.rows(&leaves[1])];
                Ok(hash(usize::from(n[1] < n[0])))
            }
            // A merge sorts both sides here, and a hash join neither.
            None if !sorted => {
                let n = [self.rows(&leaves[0]), self.rows(&leaves[1])];
                Ok(lookup.unwrap_or(hash(usize::from(n[1] < n[0]))))
            }
            None => {
                // In a sorted store, the cheapest by records read: a lookup
                // reads its outer table and does a get per row; a merge reads
                // both tables, and sorting a side not in key order costs
                // about one more record per row. A tie goes to the lookup.
                let n = [self.rows(&leaves[0]), self.rows(&leaves[1])];
                let lookups = [b_is_key, a_is_key]
                    .iter()
                    .zip([1, 0])
                    .filter(|(is_key, _)| **is_key)
                    .map(|(_, inner)| {
                        let outer = n[1 - inner] as f64;
                        (outer + GET_COST * outer, inner)
                    })
                    .min_by(|x, y| {
                        x.0.total_cmp(&y.0)
                    });
                let merge_cost = n
                    .iter()
                    .zip([a_is_key, b_is_key])
                    .map(|(&rows, is_key)| {
                        let rows = rows as f64;
                        if is_key { rows } else { 2.0 * rows }
                    })
                    .sum::<f64>();
                // A hash join reads both tables, and putting the smaller in
                // the hash table costs about a record per row.
                let build = usize::from(n[1] < n[0]);
                let hash_cost = (n[0] + n[1] + n[build]) as f64;
                let mut best = (merge_cost, merge);
                if hash_cost < best.0 {
                    best = (hash_cost, hash(build));
                }
                Ok(match lookups {
                    Some((cost, inner)) if cost <= best.0 => Join::Lookup {
                        inner,
                        outer_attribute: if inner == 1 { a } else { b },
                    },
                    _ => best.1,
                })
            }
        }
    }

    /// How many rows `leaf` gives: one for a `get`, else every row of its
    /// table, counted in the keydir without reading a record.
    fn rows(&self, leaf: &Leaf) -> usize {
        if let Some(plan) = &leaf.derived {
            return self.estimate(plan);
        }
        if let Plan::Get(_) = leaf.plan {
            return 1;
        }
        let prefix = encode_key(&[Datum::Integer(
            leaf.table
                .id,
        )]);
        let (start, end) = prefix_range(&prefix);
        self.store
            .count(
                start
                    .as_ref()
                    .map(Vec::as_slice),
                end.as_ref()
                    .map(Vec::as_slice),
            )
    }

    /// The order in which to join three or more tables, and how each joins
    /// the rows before it: the cheapest left-deep order by estimated records
    /// read, found as System R found it @selinger1979, by building the best
    /// plan for every set of tables from the best plans for its subsets. A
    /// table joined without an equality to the tables before it is a
    /// product, and an order with fewer of them always wins. The equalities
    /// the steps compute are taken out of `filters`.
    fn choose_order(&self, leaves: &[Leaf], filters: &mut Vec<Filter>) -> Chain {
        let n = leaves.len();
        let mut offsets = Vec::new();
        let mut width = 0;
        for leaf in leaves {
            offsets.push(width);
            width += leaf
                .table
                .schema
                .columns
                .len();
        }
        let leaf_of = |i: usize| {
            offsets
                .iter()
                .rposition(|&o| o <= i)
                .expect("offsets start at 0")
        };
        // Rows in each table, and how many pass its tests against literals:
        // one for the key, a tenth for another `=`, a third for anything
        // else, the guesses of System R for an attribute without an index.
        let base: Vec<f64> = leaves
            .iter()
            .map(|leaf| self.rows(leaf) as f64)
            .collect();
        let mut est = base.clone();
        let mut keyed = vec![false; n];
        for filter in filters.iter() {
            let Filter::Compare(i, Check::Literal(test)) = filter else {
                continue;
            };
            if *i >= width {
                continue;
            }
            let l = leaf_of(*i);
            match test {
                Test::Equals(_) if *i == offsets[l] && leaves[l].stored() => keyed[l] = true,
                Test::Equals(_) => est[l] *= 0.1,
                _ => est[l] /= 3.0,
            }
        }
        let sorted = self
            .store
            .key_order()
            == KeyOrder::Sorted;
        let every =
            self.store
                .count(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded) as f64;
        // What reading a table once costs: a `get` for a key, the table's
        // range in a sorted store, and every record in a hashed one.
        let read: Vec<f64> = (0..n)
            .map(|l| {
                if keyed[l] {
                    GET_COST
                } else if sorted || !leaves[l].stored() {
                    base[l]
                } else {
                    every
                }
            })
            .collect();
        for l in 0..n {
            if keyed[l] {
                est[l] = est[l].min(1.0);
            }
        }
        // The equalities between two tables: the filter, and its attributes.
        let edges: Vec<(usize, usize, usize)> = filters
            .iter()
            .enumerate()
            .filter_map(|(f, filter)| match filter {
                Filter::Compare(i, Check::Attribute(j))
                    if *i < width && *j < width && leaf_of(*i) != leaf_of(*j) =>
                {
                    Some((f, *i, *j))
                }
                _ => None,
            })
            .collect();
        let mut best: Vec<Option<Partial>> = vec![None; 1 << n];
        for l in 0..n {
            best[1 << l] = Some(Partial {
                products: 0,
                cost: read[l],
                rows: est[l],
                first: l,
                steps: Vec::new(),
                used: Vec::new(),
            });
        }
        for mask in 1usize..(1 << n) {
            if mask.count_ones() < 2 {
                continue;
            }
            for t in (0..n).filter(|t| mask & (1 << t) != 0) {
                let before = mask & !(1 << t);
                let Some(p) = &best[before] else {
                    continue;
                };
                // Each equality between table t and the tables before it,
                // as (filter, attribute before, attribute of t).
                let here: Vec<(usize, usize, usize)> = edges
                    .iter()
                    .filter_map(|&(f, i, j)| {
                        let (li, lj) = (leaf_of(i), leaf_of(j));
                        if lj == t && before & (1 << li) != 0 {
                            Some((f, i, j))
                        } else if li == t && before & (1 << lj) != 0 {
                            Some((f, j, i))
                        } else {
                            None
                        }
                    })
                    .collect();
                let mut next = p.clone();
                if here.is_empty() {
                    // Each row so far with each row of t, read once.
                    next.products += 1;
                    next.cost += read[t];
                    next.rows *= est[t];
                    next.steps
                        .push(Step {
                            leaf: t,
                            how: How::Product,
                        });
                } else {
                    // The rows an equality keeps: each row on one side meets
                    // at most one when the other side's attribute is a key,
                    // and otherwise System R's guess, one over the larger
                    // table.
                    let key = |i: usize| {
                        let l = leaf_of(i);
                        i == offsets[l] && leaves[l].stored()
                    };
                    let rows = |(_, a, b): (usize, usize, usize)| {
                        let u = leaf_of(a);
                        if key(b) {
                            p.rows * est[t] / base[t].max(1.0)
                        } else if key(a) {
                            est[t] * p.rows / base[u].max(1.0)
                        } else {
                            p.rows * est[t]
                                / base[u]
                                    .max(base[t])
                                    .max(1.0)
                        }
                    };
                    let lookup = here
                        .iter()
                        .find(|(_, _, b)| key(*b))
                        .map(|&e| (p.rows * GET_COST, e));
                    let e = here[0];
                    // A hash join reads the table, puts the smaller side in
                    // the hash table and looks up each row of the larger.
                    let build_leaf = est[t] <= p.rows;
                    let hash = read[t] + est[t].min(p.rows) + est[t].max(p.rows);
                    let (cost, e, how) = match lookup {
                        Some((cost, e)) if cost <= hash => (cost, e, How::Lookup { outer: e.1 }),
                        _ => (
                            hash,
                            e,
                            How::Hash {
                                outer: e.1,
                                own: e.2,
                                build_leaf,
                            },
                        ),
                    };
                    next.cost += cost;
                    next.rows = rows(e);
                    next.used
                        .push(e.0);
                    next.steps
                        .push(Step { leaf: t, how });
                }
                // A tie goes to the order nearer the one in FROM.
                let better = match &best[mask] {
                    None => true,
                    Some(b) => {
                        let tie = (next.cost - b.cost).abs()
                            <= 1e-9
                                * b.cost
                                    .max(1.0);
                        next.products < b.products
                            || (next.products == b.products
                                && if tie {
                                    next.order() < b.order()
                                } else {
                                    next.cost < b.cost
                                })
                    }
                };
                if better {
                    best[mask] = Some(next);
                }
            }
        }
        let full = best[(1 << n) - 1]
            .take()
            .expect("every set of tables has a plan");
        let mut used = full.used;
        used.sort_unstable();
        for f in used
            .into_iter()
            .rev()
        {
            filters.remove(f);
        }
        Chain {
            first: full.first,
            steps: full.steps,
            cost: full
                .cost
                .round() as usize,
        }
    }

    /// A subquery in `FROM`, named `name`: planned on its own, with no
    /// attributes of the query around it. Its attributes are the
    /// subquery's, without the table in front, and have to differ.
    fn derived(&self, name: &str, query: &Query) -> Result<Leaf, Error> {
        let (plan, attributes) = self.plan_with_attributes(query)?;
        let mut columns: Vec<(String, Domain)> = Vec::new();
        for (attribute, domain) in attributes {
            let bare = attribute
                .rsplit('.')
                .next()
                .unwrap_or(&attribute)
                .to_string();
            if columns
                .iter()
                .any(|(c, _)| *c == bare)
            {
                return Err(Error::RepeatedAttribute(bare));
            }
            columns.push((bare, domain));
        }
        Ok(Leaf {
            table: Table {
                name: name.to_string(),
                id: -1,
                schema: Schema {
                    columns,
                    history: None,
                },
                references: Vec::new(),
                cascade: Vec::new(),
                indexed: Vec::new(),
                building: Vec::new(),
                altering: false,
                version: 0,
            },
            alias: None,
            plan: Plan::FullScan,
            full_scan: "",
            derived: Some(Box::new(plan)),
        })
    }

    /// A guess at how many rows a query gives, without running it: a
    /// table's count, a product of counts, both sides of a union, the left
    /// side of the others.
    fn estimate(&self, plan: &QueryPlan) -> usize {
        match plan {
            QueryPlan::One(Node::Leaf(leaf)) => self.rows(leaf),
            QueryPlan::One(Node::Product(product)) => product
                .leaves
                .iter()
                .map(|leaf| self.rows(leaf))
                .fold(1usize, usize::saturating_mul),
            QueryPlan::Set {
                op: SetOp::Union | SetOp::UnionAll,
                left,
                right,
            } => self
                .estimate(&left.plan)
                .saturating_add(self.estimate(&right.plan)),
            QueryPlan::Set { left, .. } | QueryPlan::Divide { left, .. } => {
                self.estimate(&left.plan)
            }
            QueryPlan::Reorder { input, .. } => self.estimate(input),
        }
    }

    fn full_scan(&self) -> &'static str {
        match self
            .store
            .key_order()
        {
            KeyOrder::Sorted => "scan: the table's keys",
            KeyOrder::Hashed => "fold: every row of every table",
        }
    }

    fn leaf(&self, from: &From) -> Result<Leaf, Error> {
        let table = self.table(&from.table)?;
        let plan = table::plan(
            &from.select,
            &table.schema,
            self.store
                .key_order(),
        )?;
        let plan = self.with_index(&table, plan);
        Ok(Leaf {
            table,
            alias: None,
            plan,
            full_scan: self.full_scan(),
            derived: None,
        })
    }

    /// Plan a product: every table read whole, the inner ones once per row
    /// of the ones before them, then σ and π over the pairs. `outer` are the
    /// attributes of the queries around it, when it's a subquery.
    fn product(&self, product: &Product, outer: &[(String, Domain)]) -> Result<ProductPlan, Error> {
        let mut leaves: Vec<Leaf> = Vec::new();
        let mut columns: Vec<(String, Domain)> = Vec::new();
        for source in &product.sources {
            if let Some(query) = &source.query {
                let leaf = self.derived(&source.table, query)?;
                if leaves
                    .iter()
                    .any(|l| l.name() == leaf.name())
                {
                    return Err(Error::RepeatedSource(
                        leaf.table
                            .name,
                    ));
                }
                for (attribute, domain) in &leaf
                    .table
                    .schema
                    .columns
                {
                    columns.push((format!("{}.{attribute}", leaf.name()), *domain));
                }
                leaves.push(leaf);
                continue;
            }
            let table = self.table(&source.table)?;
            let name = source
                .alias
                .as_deref()
                .unwrap_or(&table.name)
                .to_ascii_lowercase();
            if leaves
                .iter()
                .any(|l| l.name() == name)
            {
                return Err(Error::RepeatedSource(name));
            }
            for (attribute, domain) in &table
                .schema
                .columns
            {
                columns.push((format!("{name}.{attribute}"), *domain));
            }
            let all = Select {
                distinct: false,
                fields: Fields::All,
                condition: None,
                test: None,
            };
            let plan = table::plan(
                &all,
                &table.schema,
                self.store
                    .key_order(),
            )?;
            leaves.push(Leaf {
                alias: source
                    .alias
                    .as_ref()
                    .map(|_| name),
                table,
                plan,
                full_scan: self.full_scan(),
                derived: None,
            });
        }
        // Rows come out in key order: a merge semi-join can follow them.
        // With how many, so it can be weighed against a lookup.
        let ordered = (leaves.len() == 1
            && leaves[0].stored()
            && in_key_order(&leaves[0].plan)
            && self
                .store
                .key_order()
                == KeyOrder::Sorted)
            .then(|| self.rows(&leaves[0]));
        let mut filters = Vec::new();
        for predicate in &product.conditions {
            filters.push(self.filter(predicate, &columns, outer, ordered)?);
        }
        let compute = match &product.fields {
            Fields::Computed(items) => {
                let mut computed = Vec::new();
                for item in items {
                    let (bound, domain) = item
                        .expr
                        .bind(&|n| {
                            let i = resolve(&columns, n)?;
                            Ok((i, columns[i].1))
                        })?;
                    computed.push((bound, item.clone(), domain));
                }
                Some(computed)
            }
            _ => None,
        };
        let project = match &product.fields {
            Fields::All | Fields::Computed(_) => None,
            Fields::Named(names) => Some(
                names
                    .iter()
                    .map(|n| resolve(&columns, n))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        };
        // The first equality between the two tables, if there are two, can
        // be computed as a join, which then takes the place of its test.
        let width = columns.len();
        let equality = filters
            .iter()
            .position(|f| matches!(f, Filter::Compare(i, Check::Attribute(j)) if *i < width && *j < width));
        let join = match equality {
            Some(at) => {
                let Filter::Compare(i, Check::Attribute(j)) = &filters[at] else {
                    unreachable!("found above");
                };
                let join = self.choose_join(&leaves, *i, *j)?;
                if join != Join::Nested {
                    filters.remove(at);
                }
                join
            }
            None => Join::Nested,
        };
        // Three tables or more: an order, and how each one joins the rows
        // before it.
        let chain = (leaves.len() >= 3
            && self
                .join
                .is_none())
        .then(|| self.choose_order(&leaves, &mut filters));
        // A table read by key keeps its tests above the join.
        let skip: Vec<usize> = match (&chain, join) {
            (Some(chain), _) => chain
                .steps
                .iter()
                .filter(|step| matches!(step.how, How::Lookup { .. }))
                .map(|step| step.leaf)
                .collect(),
            (None, Join::Lookup { inner, .. }) => vec![inner],
            _ => Vec::new(),
        };
        self.push_down(&mut leaves, &mut filters, &skip)?;
        Ok(ProductPlan {
            leaves,
            columns,
            outer: outer.to_vec(),
            filters,
            join,
            chain,
            project,
            compute,
            distinct: product.distinct,
        })
    }

    /// The test `predicate` over a product with attributes `columns`, inside
    /// queries with attributes `outer`. A row is tested with the rows of the
    /// queries around it after it.
    fn filter(
        &self,
        predicate: &Predicate,
        columns: &[(String, Domain)],
        outer: &[(String, Domain)],
        ordered: Option<usize>,
    ) -> Result<Filter, Error> {
        let env: Vec<(String, Domain)> = columns
            .iter()
            .chain(outer)
            .cloned()
            .collect();
        let find = |name: &str| match resolve(columns, name) {
            Err(Error::NoSuchField(_)) => resolve(outer, name).map(|i| i + columns.len()),
            found => found,
        };
        let c = match predicate {
            Predicate::Compare(c) => c,
            Predicate::Exists { negated, query } => {
                let plan = self.product(query, &env)?;
                return Ok(self.exists(*negated, plan, ordered));
            }
            Predicate::In {
                field,
                negated,
                query,
            } => {
                let index = find(field)?;
                let mut plan = self.product(query, &env)?;
                let width = plan
                    .columns
                    .len();
                // A computed value: the test compares it with the attribute
                // around it.
                if let Some(items) = plan
                    .compute
                    .take()
                {
                    let [(bound, item, domain)] = &items[..] else {
                        return Err(Error::NotOneAttribute(items.len()));
                    };
                    if *domain != env[index].1 {
                        return Err(Error::DifferentDomains {
                            left: env[index]
                                .0
                                .clone(),
                            right: item
                                .name
                                .clone(),
                        });
                    }
                    let outer = crate::expr::Bound::Attribute(width + index);
                    let written = crate::expr::Cond::Compare(
                        item.expr
                            .clone(),
                        None,
                        crate::expr::Expr::Attribute(
                            env[index]
                                .0
                                .clone(),
                        ),
                    );
                    plan.filters
                        .push(Filter::Expr(
                            crate::expr::BoundCond::Compare(bound.clone(), None, outer),
                            written,
                        ));
                    plan.distinct = false;
                    return Ok(self.exists(*negated, plan, ordered));
                }
                let given = match &plan.project {
                    Some(project) => project.clone(),
                    None => (0..width).collect(),
                };
                let [one] = given[..] else {
                    return Err(Error::NotOneAttribute(given.len()));
                };
                if plan.columns[one].1 != env[index].1 {
                    return Err(Error::DifferentDomains {
                        left: env[index]
                            .0
                            .clone(),
                        right: plan.columns[one]
                            .0
                            .clone(),
                    });
                }
                plan.filters
                    .push(Filter::Compare(one, Check::Attribute(width + index)));
                return Ok(self.exists(*negated, plan, ordered));
            }
            Predicate::Or(alternatives) => {
                let mut out = Vec::new();
                for alternative in alternatives {
                    let mut all = Vec::new();
                    for p in alternative {
                        all.push(self.filter(p, columns, outer, None)?);
                    }
                    out.push(all);
                }
                return Ok(Filter::Or(out));
            }
            Predicate::Not(p) => {
                return Ok(Filter::Not(Box::new(self.filter(p, columns, outer, None)?)));
            }
            Predicate::Expr(cond) => {
                let bound = cond.bind(&|name| {
                    let i = find(name)?;
                    Ok((i, env[i].1))
                })?;
                return Ok(Filter::Expr(bound, cond.clone()));
            }
        };
        let index = find(&c.field)?;
        let other = |other: &str| -> Result<usize, Error> {
            let other = find(other)?;
            if env[index].1 != env[other].1 {
                return Err(Error::DifferentDomains {
                    left: env[index]
                        .0
                        .clone(),
                    right: env[other]
                        .0
                        .clone(),
                });
            }
            Ok(other)
        };
        let check = match &c.against {
            Against::Literal(test) => {
                for v in test.literals() {
                    if v.domain() != env[index].1 {
                        return Err(Error::Domain {
                            field: env[index]
                                .0
                                .clone(),
                            domain: env[index].1,
                            found: Sql(v).to_string(),
                        });
                    }
                }
                Check::Literal(test.clone())
            }
            Against::Attribute(name) => Check::Attribute(other(name)?),
            Against::Order(cmp, name) => Check::Order(*cmp, other(name)?),
        };
        Ok(Filter::Compare(index, check))
    }

    /// Move a test of one table's attribute against a literal into that
    /// table's leaf, below the product, so the tables after it are read only
    /// for the rows that pass. A test of the key goes first, as the leaf's
    /// condition, where it's a `get` or a range; the others filter what that
    /// reads. A table a lookup join reads by key, one of `skip`, keeps its
    /// tests above the join.
    fn push_down(
        &self,
        leaves: &mut [Leaf],
        filters: &mut Vec<Filter>,
        skip: &[usize],
    ) -> Result<(), Error> {
        if leaves.len() < 2 || self.join == Some(JoinMethod::Product) {
            return Ok(());
        }
        let mut offset = 0;
        for (l, leaf) in leaves
            .iter_mut()
            .enumerate()
        {
            let width = leaf
                .table
                .schema
                .columns
                .len();
            let range = offset..offset + width;
            offset += width;
            if skip.contains(&l) || !leaf.stored() {
                continue;
            }
            let mine = |f: &Filter| matches!(f, Filter::Compare(i, Check::Literal(_)) if range.contains(i));
            let Some(at) = filters
                .iter()
                .position(|f| mine(f) && matches!(f, Filter::Compare(i, _) if *i == range.start))
                .or_else(|| {
                    filters
                        .iter()
                        .position(mine)
                })
            else {
                continue;
            };
            let Filter::Compare(i, Check::Literal(test)) = filters.remove(at) else {
                unreachable!("found above");
            };
            let condition = Condition {
                field: leaf
                    .table
                    .schema
                    .columns[i - range.start]
                    .0
                    .clone(),
                test,
            };
            let select = Select {
                distinct: false,
                fields: Fields::All,
                condition: Some(condition),
                test: None,
            };
            leaf.plan = table::plan(
                &select,
                &leaf
                    .table
                    .schema,
                self.store
                    .key_order(),
            )?;
            while let Some(at) = filters
                .iter()
                .position(mine)
            {
                let Filter::Compare(i, Check::Literal(test)) = filters.remove(at) else {
                    unreachable!("found above");
                };
                let index = i - range.start;
                let input = std::mem::replace(&mut leaf.plan, Plan::FullScan);
                leaf.plan = Plan::Filter {
                    index,
                    name: leaf
                        .table
                        .schema
                        .columns[index]
                        .0
                        .clone(),
                    test,
                    input: Box::new(input),
                };
            }
            let plan = std::mem::replace(&mut leaf.plan, Plan::FullScan);
            leaf.plan = self.with_index(&leaf.table, plan);
        }
        Ok(())
    }

    /// The plan of one side of a query, and the attributes of its answer.
    fn node(&self, term: &Term) -> Result<(Node, Vec<(String, Domain)>), Error> {
        match term {
            Term::One(from) => {
                let leaf = self.leaf(from)?;
                let attributes = leaf.attributes(&from.select)?;
                Ok((Node::Leaf(Box::new(leaf)), attributes))
            }
            Term::Product(product) => {
                let plan = self.product(product, &[])?;
                let attributes = plan.attributes();
                Ok((Node::Product(Box::new(plan)), attributes))
            }
        }
    }

    /// Plan a query: resolve its tables, and check that the sides of a set
    /// operator have the same number of attributes, in the same domains.
    pub fn plan(&self, query: &Query) -> Result<QueryPlan, Error> {
        Ok(self
            .plan_with_attributes(query)?
            .0)
    }

    fn plan_with_attributes(
        &self,
        query: &Query,
    ) -> Result<(QueryPlan, Vec<(String, Domain)>), Error> {
        let (op, left, right) = match query {
            Query::Term(term) => {
                let (node, attributes) = self.node(term)?;
                return Ok((QueryPlan::One(node), attributes));
            }
            Query::Set { op, left, right } => (op, left, right),
        };
        if *op == SetOp::Divide {
            let (Query::Term(left), Query::Term(right)) = (&**left, &**right) else {
                unreachable!("DIVIDE BY is parsed between two terms");
            };
            let (left, l) = self.node(left)?;
            let (right, r) = self.node(right)?;
            return self.divide(left, l, right, r);
        }
        let (left, l) = self.plan_with_attributes(left)?;
        let (right, r) = self.plan_with_attributes(right)?;
        if !l
            .iter()
            .map(|(_, d)| d)
            .eq(r
                .iter()
                .map(|(_, d)| d))
        {
            return Err(Error::NotUnionCompatible {
                left: describe(&l),
                right: describe(&r),
            });
        }
        let sorted_store = self
            .store
            .key_order()
            == KeyOrder::Sorted;
        // A merge takes both sides in order; a concatenation, as they come.
        let side = |plan: QueryPlan| Side {
            sort: *op != SetOp::UnionAll && !(sorted_store && plan.in_key_order()),
            plan: Box::new(plan),
        };
        Ok((
            QueryPlan::Set {
                op: *op,
                left: side(left),
                right: side(right),
            },
            l,
        ))
    }

    /// Plan `[NOT] EXISTS (plan)`. A test in the subquery that names only
    /// the row around it moves out, to be checked before the subquery runs.
    /// A subquery whose other tests on that row are equalities with its own
    /// attributes doesn't need to run once per row. When the equality is on
    /// the key of its one table, each row does a `get`, or, when the rows
    /// around it come in key order too, the two are merged. Otherwise it runs
    /// once into a hash set. A subquery that needs the row around it any other
    /// way runs once for each value of the attributes it names.
    /// `ordered` is how many rows the query around the subquery has, when
    /// they come out in key order.
    fn exists(&self, negated: bool, mut plan: ProductPlan, ordered: Option<usize>) -> Filter {
        if self.join == Some(JoinMethod::Product) {
            return Filter::Exists {
                negated,
                plan: Box::new(plan),
                semi: Semi::Nested { names: None },
                guard: Vec::new(),
            };
        }
        let width = plan
            .columns
            .len();
        let mut own = Vec::new();
        let mut probe = Vec::new();
        let mut guard = Vec::new();
        let mut kept = Vec::new();
        let mut rest = Vec::new();
        let mut correlated = false;
        let mut nested = false;
        for filter in plan
            .filters
            .drain(..)
        {
            let uses = filter.uses();
            match &filter {
                f if !f.has_subquery()
                    && uses
                        .iter()
                        .all(|&u| u >= width) =>
                {
                    guard.push(f.shifted(width));
                    continue;
                }
                Filter::Compare(i, Check::Attribute(j)) if (*i < width) != (*j < width) => {
                    own.push(*i.min(j));
                    probe.push(*i.max(j) - width);
                }
                _ => {
                    correlated |= uses
                        .iter()
                        .any(|&u| u >= width);
                    nested |= filter.has_subquery();
                    rest.push(filter.clone());
                }
            }
            kept.push(filter);
        }
        if let Some((others, semi)) = self.division(width, &own, &rest) {
            plan.filters = others;
            plan.project = None;
            plan.compute = None;
            plan.distinct = false;
            return Filter::Exists {
                negated,
                plan: Box::new(plan),
                semi,
                guard,
            };
        }
        let semi = if correlated {
            plan.filters = kept;
            Semi::Nested {
                names: Some(plan.uses()),
            }
        } else if plan
            .leaves
            .len()
            == 1
            && own == [0]
            && plan.leaves[0].stored()
            && !nested
            && self.join != Some(JoinMethod::Hash)
        {
            plan.filters = rest;
            // A merge reads every row of the subquery's table once; a lookup
            // does a get for each row around it.
            let merge = probe[0] == 0
                && ordered.is_some_and(|outer| {
                    self.rows(&plan.leaves[0]) as f64 <= GET_COST * outer as f64
                });
            match self.join {
                Some(JoinMethod::Lookup) => Semi::Lookup { probe: probe[0] },
                _ if merge => Semi::Merge,
                Some(JoinMethod::Merge) | None => Semi::Lookup { probe: probe[0] },
                Some(JoinMethod::Product | JoinMethod::Hash) => unreachable!("handled above"),
            }
        } else {
            plan.filters = rest;
            plan.project = None;
            plan.compute = None;
            plan.distinct = false;
            Semi::Hash { own, probe }
        };
        Filter::Exists {
            negated,
            plan: Box::new(plan),
            semi,
            guard,
        }
    }

    /// Whether a subquery of `width` attributes, with no equalities `own`
    /// of its own with the row around it, and the tests `rest`, is a
    /// division: its tests are the subquery's own, and one `NOT EXISTS` run
    /// as a hash anti-join that names the row around it. Then its other
    /// tests, and how it runs.
    fn division(
        &self,
        width: usize,
        own: &[usize],
        rest: &[Filter],
    ) -> Option<(Vec<Filter>, Semi)> {
        if !own.is_empty() {
            return None;
        }
        let mut found = None;
        let mut others = Vec::new();
        for filter in rest {
            match filter {
                Filter::Exists {
                    negated: true,
                    plan: inner,
                    semi: Semi::Hash { own, probe },
                    guard,
                } if found.is_none()
                    && guard.is_empty()
                    && inner
                        .uses()
                        .is_empty()
                    && probe
                        .iter()
                        .any(|&i| i >= width) =>
                {
                    found = Some((inner, own, probe));
                }
                f if !f.has_subquery()
                    && f.uses()
                        .iter()
                        .all(|&u| u < width) =>
                {
                    others.push(f.clone());
                }
                _ => return None,
            }
        }
        let (inner, own, probe) = found?;
        let (mut a_own, mut a_probe, mut b_own, mut b_sub) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (&o, &p) in own
            .iter()
            .zip(probe)
        {
            if p >= width {
                a_own.push(o);
                a_probe.push(p - width);
            } else {
                b_own.push(o);
                b_sub.push(p);
            }
        }
        Some((
            others,
            Semi::Divide {
                inner: inner.clone(),
                a_own,
                a_probe,
                b_own,
                b_sub,
            },
        ))
    }

    fn side(&self, node: Node) -> Side {
        let sorted_store = self
            .store
            .key_order()
            == KeyOrder::Sorted;
        Side {
            sort: !(sorted_store && node.in_key_order()),
            plan: Box::new(QueryPlan::One(node)),
        }
    }

    /// Plan `left DIVIDE BY right`: the right side's attributes have to be
    /// the last of the left side's, in the same domains, and the answer has
    /// the left side's others.
    fn divide(
        &self,
        left: Node,
        l: Vec<(String, Domain)>,
        right: Node,
        r: Vec<(String, Domain)>,
    ) -> Result<(QueryPlan, Vec<(String, Domain)>), Error> {
        let Some(split) = l
            .len()
            .checked_sub(r.len())
            .filter(|&n| {
                n > 0
                    && l[n..]
                        .iter()
                        .map(|(_, d)| d)
                        .eq(r
                            .iter()
                            .map(|(_, d)| d))
            })
        else {
            return Err(Error::NotDivisible {
                left: describe(&l),
                right: describe(&r),
            });
        };
        Ok((
            QueryPlan::Divide {
                left: self.side(left),
                right: self.side(right),
                split,
            },
            l[..split].to_vec(),
        ))
    }

    fn run_leaf(&self, leaf: &Leaf) -> Result<Rows, Error> {
        if let Some(plan) = &leaf.derived {
            return self.execute(plan);
        }
        table::execute_in(
            &leaf.plan,
            &leaf
                .table
                .schema,
            self.extent(&leaf.table),
        )
    }

    /// The nested folds: the first table once, each next one once per row
    /// of the product so far.
    fn run_nested(&self, plan: &ProductPlan) -> Result<(Vec<Vec<Datum>>, usize), Error> {
        let mut rows: Vec<Vec<Datum>> = vec![Vec::new()];
        let mut visited = 0;
        for leaf in &plan.leaves {
            let mut next = Vec::new();
            for row in &rows {
                let inner = self.run_leaf(leaf)?;
                visited += inner.visited;
                for r in inner.rows {
                    let mut joined = row.clone();
                    joined.extend(r);
                    next.push(joined);
                }
            }
            rows = next;
        }
        Ok((rows, visited))
    }

    /// Three or more tables, joined in the chain's order: the first table,
    /// then each next one with the rows so far. The rows are put back with
    /// the tables in `FROM` order at the end.
    fn run_chain(&self, plan: &ProductPlan) -> Result<(Vec<Vec<Datum>>, usize), Error> {
        let chain = plan
            .chain
            .as_ref()
            .expect("a chain");
        let found = self.run_leaf(&plan.leaves[chain.first])?;
        let mut visited = found.visited;
        let mut rows = found.rows;
        let span = |l: usize| {
            let offset = plan.offset(l);
            offset
                ..offset
                    + plan.leaves[l]
                        .table
                        .schema
                        .columns
                        .len()
        };
        // Where each attribute of the rows so far is in the product.
        let mut layout: Vec<usize> = span(chain.first).collect();
        for step in &chain.steps {
            let leaf = &plan.leaves[step.leaf];
            let at = |layout: &[usize], i: usize| {
                layout
                    .iter()
                    .position(|&g| g == i)
                    .expect("joined before")
            };
            let mut next = Vec::new();
            match step.how {
                How::Product => {
                    let inner = self.run_leaf(leaf)?;
                    visited += inner.visited;
                    for row in &rows {
                        for r in &inner.rows {
                            next.push([row.clone(), r.clone()].concat());
                        }
                    }
                }
                How::Lookup { outer } => {
                    let pos = at(&layout, outer);
                    for row in &rows {
                        let Datum::Text(key) = &row[pos] else {
                            unreachable!("a key is text");
                        };
                        let matched = table::execute_in(
                            &Plan::Get(key.clone()),
                            &leaf
                                .table
                                .schema,
                            self.extent(&leaf.table),
                        )?;
                        visited += matched.visited;
                        for m in matched.rows {
                            next.push([row.clone(), m].concat());
                        }
                    }
                }
                How::Hash {
                    outer,
                    own,
                    build_leaf,
                } => {
                    let inner = self.run_leaf(leaf)?;
                    visited += inner.visited;
                    let pos = at(&layout, outer);
                    let mine = own - plan.offset(step.leaf);
                    let mut table: std::collections::HashMap<&Datum, Vec<&Vec<Datum>>> =
                        std::collections::HashMap::new();
                    if build_leaf {
                        for r in &inner.rows {
                            table
                                .entry(&r[mine])
                                .or_default()
                                .push(r);
                        }
                        for row in &rows {
                            for r in table
                                .get(&row[pos])
                                .into_iter()
                                .flatten()
                            {
                                next.push([row.clone(), (*r).clone()].concat());
                            }
                        }
                    } else {
                        for row in &rows {
                            table
                                .entry(&row[pos])
                                .or_default()
                                .push(row);
                        }
                        for r in &inner.rows {
                            for row in table
                                .get(&r[mine])
                                .into_iter()
                                .flatten()
                            {
                                next.push([(*row).clone(), r.clone()].concat());
                            }
                        }
                    }
                }
            }
            rows = next;
            layout.extend(span(step.leaf));
        }
        let mut from = vec![0; layout.len()];
        for (k, &g) in layout
            .iter()
            .enumerate()
        {
            from[g] = k;
        }
        let rows = rows
            .into_iter()
            .map(|row| {
                from.iter()
                    .map(|&k| row[k].clone())
                    .collect()
            })
            .collect();
        Ok((rows, visited))
    }

    /// For each row of the outer table, a `get` of the key it names in the
    /// inner one. Rows come out with the tables in `FROM` order.
    fn run_lookup(
        &self,
        plan: &ProductPlan,
        inner: usize,
        outer_attribute: usize,
    ) -> Result<(Vec<Vec<Datum>>, usize), Error> {
        let outer = 1 - inner;
        let offset = plan.offset(outer);
        let found = self.run_leaf(&plan.leaves[outer])?;
        let mut visited = found.visited;
        let mut rows = Vec::new();
        let leaf = &plan.leaves[inner];
        for row in found.rows {
            let Datum::Text(key) = &row[outer_attribute - offset] else {
                unreachable!("a key is text");
            };
            let matched = table::execute_in(
                &Plan::Get(key.clone()),
                &leaf
                    .table
                    .schema,
                self.extent(&leaf.table),
            )?;
            visited += matched.visited;
            for m in matched.rows {
                rows.push(if outer == 0 {
                    [row.clone(), m].concat()
                } else {
                    [m, row.clone()].concat()
                });
            }
        }
        Ok((rows, visited))
    }

    /// Both tables in order of their attribute in the equality, walked
    /// together: each group of equal values on one side meets the group of
    /// the same value on the other.
    fn run_merge(
        &self,
        plan: &ProductPlan,
        attributes: [usize; 2],
        sort: [bool; 2],
    ) -> Result<(Vec<Vec<Datum>>, usize), Error> {
        let mut sides = Vec::new();
        let mut visited = 0;
        for side in 0..2 {
            let found = self.run_leaf(&plan.leaves[side])?;
            visited += found.visited;
            let at = attributes[side] - plan.offset(side);
            let mut rows = found.rows;
            if sort[side] {
                rows.sort_by(|x, y| x[at].cmp(&y[at]));
            }
            sides.push((rows, at));
        }
        let ((left, a), (right, b)) = (&sides[0], &sides[1]);
        let (mut i, mut j) = (0, 0);
        let mut rows = Vec::new();
        while i < left.len() && j < right.len() {
            match left[i][*a].cmp(&right[j][*b]) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    let value = &left[i][*a];
                    let i_end = i + left[i..]
                        .iter()
                        .take_while(|r| r[*a] == *value)
                        .count();
                    let j_end = j + right[j..]
                        .iter()
                        .take_while(|r| r[*b] == *value)
                        .count();
                    for l in &left[i..i_end] {
                        for r in &right[j..j_end] {
                            rows.push([l.clone(), r.clone()].concat());
                        }
                    }
                    (i, j) = (i_end, j_end);
                }
            }
        }
        Ok((rows, visited))
    }

    /// A hash join: side `build` into a hash table on its attribute, then
    /// each row of the other side paired with the rows of its value. The
    /// rows come out in the order of the other side.
    fn run_hash(
        &self,
        plan: &ProductPlan,
        attributes: [usize; 2],
        build: usize,
    ) -> Result<(Vec<Vec<Datum>>, usize), Error> {
        let probe = 1 - build;
        let built = self.run_leaf(&plan.leaves[build])?;
        let at = attributes[build] - plan.offset(build);
        let mut table: std::collections::HashMap<Datum, Vec<Vec<Datum>>> =
            std::collections::HashMap::new();
        for row in built.rows {
            table
                .entry(row[at].clone())
                .or_default()
                .push(row);
        }
        let probed = self.run_leaf(&plan.leaves[probe])?;
        let at = attributes[probe] - plan.offset(probe);
        let mut rows = Vec::new();
        for row in &probed.rows {
            for other in table
                .get(&row[at])
                .into_iter()
                .flatten()
            {
                rows.push(if build == 1 {
                    [row.clone(), other.clone()].concat()
                } else {
                    [other.clone(), row.clone()].concat()
                });
            }
        }
        Ok((rows, built.visited + probed.visited))
    }

    /// The product's rows, with `outer` the row of the queries around it.
    fn run_product(&self, plan: &ProductPlan, outer: &[Datum]) -> Result<Rows, Error> {
        self.run_product_in(plan, outer, &Memo::default())
    }

    /// The hash set of a subquery's attributes `own`, built the first time
    /// it's asked for.
    fn hash_set(
        &self,
        plan: &ProductPlan,
        own: &[usize],
        memo: &Memo,
        visited: &mut usize,
    ) -> Result<std::rc::Rc<std::collections::HashSet<Vec<Datum>>>, Error> {
        let id = plan as *const ProductPlan as usize;
        if let Some(set) = memo
            .sets
            .borrow()
            .get(&id)
        {
            return Ok(set.clone());
        }
        let found = self.run_product_in(plan, &[], memo)?;
        *visited += found.visited;
        let set: std::collections::HashSet<Vec<Datum>> = found
            .rows
            .iter()
            .map(|row| {
                own.iter()
                    .map(|&i| row[i].clone())
                    .collect()
            })
            .collect();
        let set = std::rc::Rc::new(set);
        memo.sets
            .borrow_mut()
            .insert(id, set.clone());
        Ok(set)
    }

    /// Whether the row whose attributes, with those of the rows around it,
    /// are `env` passes `filter`. `merge` is the state of a merge semi-join:
    /// its subquery's keys, and how far the rows have come.
    fn holds(
        &self,
        filter: &Filter,
        env: &[Datum],
        memo: &Memo,
        visited: &mut usize,
        merge: Option<&mut (Vec<Datum>, usize)>,
    ) -> Result<bool, Error> {
        Ok(match filter {
            Filter::Compare(i, Check::Order(cmp, j)) => cmp.holds(&env[*i], &env[*j]),
            Filter::Or(alternatives) => {
                for all in alternatives {
                    let mut passed = true;
                    for f in all {
                        if !self.holds(f, env, memo, visited, None)? {
                            passed = false;
                            break;
                        }
                    }
                    if passed {
                        return Ok(true);
                    }
                }
                false
            }
            Filter::Not(f) => !self.holds(f, env, memo, visited, None)?,
            Filter::Expr(bound, _) => bound.holds(env)?,
            Filter::Compare(i, Check::Literal(test)) => test.holds_for(&env[*i]),
            Filter::Compare(i, Check::Attribute(j)) => env[*i] == env[*j],
            Filter::Exists { negated, guard, .. } if !passes(guard, env)? => *negated,
            Filter::Exists {
                negated,
                plan,
                semi,
                ..
            } => {
                let found = match semi {
                    Semi::Nested { names: None } => {
                        let found = self.run_product_in(plan, env, memo)?;
                        *visited += found.visited;
                        !found
                            .rows
                            .is_empty()
                    }
                    Semi::Nested { names: Some(names) } => {
                        let key = (
                            &**plan as *const ProductPlan as usize,
                            names
                                .iter()
                                .map(|&i| env[i].clone())
                                .collect::<Vec<_>>(),
                        );
                        let known = memo
                            .answers
                            .borrow()
                            .get(&key)
                            .copied();
                        match known {
                            Some(found) => found,
                            None => {
                                let found = self.run_product_in(plan, env, memo)?;
                                *visited += found.visited;
                                let found = !found
                                    .rows
                                    .is_empty();
                                memo.answers
                                    .borrow_mut()
                                    .insert(key, found);
                                found
                            }
                        }
                    }
                    Semi::Merge => {
                        let Some((keys, at)) = merge else {
                            unreachable!("read before the rows");
                        };
                        while *at < keys.len() && keys[*at] < env[0] {
                            *at += 1;
                        }
                        *at < keys.len() && keys[*at] == env[0]
                    }
                    Semi::Lookup { probe } => {
                        let Datum::Text(key) = &env[*probe] else {
                            unreachable!("a key is text");
                        };
                        let leaf = &plan.leaves[0];
                        let found = table::execute_in(
                            &Plan::Get(key.clone()),
                            &leaf
                                .table
                                .schema,
                            self.extent(&leaf.table),
                        )?;
                        *visited += found.visited;
                        let mut any = false;
                        for row in &found.rows {
                            if passes(&plan.filters, row)? {
                                any = true;
                                break;
                            }
                        }
                        any
                    }
                    Semi::Divide {
                        inner,
                        a_own,
                        a_probe,
                        b_own,
                        b_sub,
                    } => {
                        let id = &**plan as *const ProductPlan as usize;
                        let known = memo
                            .divisions
                            .borrow()
                            .get(&id)
                            .cloned();
                        let division = match known {
                            Some(division) => division,
                            None => {
                                let wanted = self.run_product_in(plan, &[], memo)?;
                                let had = self.run_product_in(inner, &[], memo)?;
                                *visited += wanted.visited + had.visited;
                                let pick = |row: &[Datum], at: &[usize]| -> Vec<Datum> {
                                    at.iter()
                                        .map(|&i| row[i].clone())
                                        .collect()
                                };
                                let wanted: std::collections::HashSet<Vec<Datum>> = wanted
                                    .rows
                                    .iter()
                                    .map(|row| pick(row, b_sub))
                                    .collect();
                                let mut groups: std::collections::HashMap<
                                    Vec<Datum>,
                                    std::collections::HashSet<Vec<Datum>>,
                                > = std::collections::HashMap::new();
                                for row in &had.rows {
                                    let b = pick(row, b_own);
                                    if wanted.contains(&b) {
                                        groups
                                            .entry(pick(row, a_own))
                                            .or_default()
                                            .insert(b);
                                    }
                                }
                                let every = groups
                                    .into_iter()
                                    .filter(|(_, bs)| bs.len() == wanted.len())
                                    .map(|(a, _)| a)
                                    .collect();
                                let division = std::rc::Rc::new((wanted.is_empty(), every));
                                memo.divisions
                                    .borrow_mut()
                                    .insert(id, division.clone());
                                division
                            }
                        };
                        let (none_wanted, every) = &*division;
                        let a: Vec<Datum> = a_probe
                            .iter()
                            .map(|&i| env[i].clone())
                            .collect();
                        // A match is a wanted value this row lacks.
                        !(*none_wanted || every.contains(&a))
                    }
                    Semi::Hash { own, probe } => {
                        let set = self.hash_set(plan, own, memo, visited)?;
                        let values: Vec<Datum> = probe
                            .iter()
                            .map(|&i| env[i].clone())
                            .collect();
                        set.contains(&values)
                    }
                };
                found != *negated
            }
        })
    }

    fn run_product_in(
        &self,
        plan: &ProductPlan,
        outer: &[Datum],
        memo: &Memo,
    ) -> Result<Rows, Error> {
        let (mut rows, mut visited) = match plan.join {
            _ if plan
                .chain
                .is_some() =>
            {
                self.run_chain(plan)?
            }
            Join::Nested => self.run_nested(plan)?,
            Join::Lookup {
                inner,
                outer_attribute,
            } => self.run_lookup(plan, inner, outer_attribute)?,
            Join::Merge { attributes, sort } => self.run_merge(plan, attributes, sort)?,
            Join::Hash { attributes, build } => self.run_hash(plan, attributes, build)?,
        };
        if !plan
            .filters
            .is_empty()
        {
            // A merge reads its subquery's table once, before the rows.
            let mut merges = Vec::new();
            for filter in &plan.filters {
                merges.push(match filter {
                    Filter::Exists {
                        plan,
                        semi: Semi::Merge,
                        ..
                    } if !rows.is_empty() => {
                        let found = self.run_leaf(&plan.leaves[0])?;
                        visited += found.visited;
                        let mut keys: Vec<Datum> = Vec::new();
                        for row in found.rows {
                            if passes(&plan.filters, &row)? {
                                keys.push(row[0].clone());
                            }
                        }
                        Some((keys, 0))
                    }
                    _ => None,
                });
            }
            let mut kept = Vec::new();
            'rows: for row in rows {
                // Only a subquery's tests need the rows around it.
                let env: std::borrow::Cow<[Datum]> = if outer.is_empty() {
                    std::borrow::Cow::Borrowed(&row)
                } else {
                    row.iter()
                        .chain(outer)
                        .cloned()
                        .collect()
                };
                for (f, filter) in plan
                    .filters
                    .iter()
                    .enumerate()
                {
                    let holds = self.holds(filter, &env, memo, &mut visited, merges[f].as_mut())?;
                    if !holds {
                        continue 'rows;
                    }
                }
                kept.push(row);
            }
            rows = kept;
        }
        if let Some(indices) = &plan.project {
            rows = rows
                .into_iter()
                .map(|row| {
                    indices
                        .iter()
                        .map(|&i| row[i].clone())
                        .collect()
                })
                .collect();
        }
        if let Some(items) = &plan.compute {
            rows = rows
                .into_iter()
                .map(|row| {
                    items
                        .iter()
                        .map(|(b, _, _)| b.eval(&row))
                        .collect::<Result<Vec<Datum>, Error>>()
                })
                .collect::<Result<_, _>>()?;
        }
        if plan.distinct {
            let mut seen = std::collections::HashSet::new();
            rows.retain(|row| seen.insert(row.clone()));
        }
        Ok(Rows {
            columns: plan
                .attributes()
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
            rows,
            visited,
        })
    }

    fn run_node(&self, node: &Node) -> Result<Rows, Error> {
        match node {
            Node::Leaf(leaf) => self.run_leaf(leaf),
            Node::Product(plan) => self.run_product(plan, &[]),
        }
    }

    /// A side's rows as a set: in order, each once.
    fn run_side(&self, side: &Side) -> Result<Rows, Error> {
        let mut found = self.execute(&side.plan)?;
        if side.sort {
            found
                .rows
                .sort();
        }
        found
            .rows
            .dedup();
        Ok(found)
    }

    pub fn execute(&self, plan: &QueryPlan) -> Result<Rows, Error> {
        match plan {
            QueryPlan::One(node) => self.run_node(node),
            QueryPlan::Reorder {
                input,
                order,
                names,
            } => {
                let found = self.execute(input)?;
                Ok(Rows {
                    columns: names.clone(),
                    visited: found.visited,
                    rows: found
                        .rows
                        .into_iter()
                        .map(|row| {
                            order
                                .iter()
                                .map(|fill| match fill {
                                    Fill::Attribute(i) => row[*i].clone(),
                                    Fill::Default(d) => d.clone(),
                                })
                                .collect()
                        })
                        .collect(),
                })
            }
            QueryPlan::Set {
                op: SetOp::UnionAll,
                left,
                right,
            } => {
                let left = self.execute(&left.plan)?;
                let right = self.execute(&right.plan)?;
                Ok(Rows {
                    columns: left.columns,
                    visited: left.visited + right.visited,
                    rows: [left.rows, right.rows].concat(),
                })
            }
            QueryPlan::Set { op, left, right } => {
                let left = self.run_side(left)?;
                let right = self.run_side(right)?;
                Ok(Rows {
                    columns: left.columns,
                    visited: left.visited + right.visited,
                    rows: merge(*op, left.rows, right.rows),
                })
            }
            QueryPlan::Divide { left, right, split } => {
                let left = self.run_side(left)?;
                let right = self.run_side(right)?;
                let divisor: std::collections::HashSet<&[Datum]> = right
                    .rows
                    .iter()
                    .map(Vec::as_slice)
                    .collect();
                // The left side is sorted, so the rows that share their
                // first attributes are together, each once.
                let rows = left
                    .rows
                    .chunk_by(|a, b| a[..*split] == b[..*split])
                    .filter(|group| {
                        group
                            .iter()
                            .filter(|row| divisor.contains(&row[*split..]))
                            .count()
                            == divisor.len()
                    })
                    .map(|group| group[0][..*split].to_vec())
                    .collect();
                Ok(Rows {
                    columns: left.columns[..*split].to_vec(),
                    visited: left.visited + right.visited,
                    rows,
                })
            }
        }
    }

    pub fn plan_delete(&self, delete: &Delete) -> Result<(Table, Plan), Error> {
        let table = self.writable(&delete.table)?;
        let plan = table::plan_where(
            delete
                .condition
                .as_ref(),
            &table.schema,
            self.store
                .key_order(),
        )?;
        let plan = self.with_index(&table, plan);
        let plan = table::with_test(
            plan,
            delete
                .test
                .as_deref(),
            &table.schema,
        )?;
        Ok((table, plan))
    }

    pub fn plan_update(&self, update: &Update) -> Result<(Table, UpdatePlan), Error> {
        let table = self.writable(&update.table)?;
        let plan = table::plan_assignments(
            &update.assignments,
            update
                .condition
                .as_ref(),
            &table.schema,
            self.store
                .key_order(),
        )?
        .with_selection(|plan| self.with_index(&table, plan))
        .with_test(
            update
                .test
                .as_deref(),
            &table.schema,
        )?;
        Ok((table, plan))
    }

    /// Plan an `INSERT … SELECT`: the query's answer has to have the
    /// table's domains, in the table's order. Names don't matter, as for
    /// the set operators. With a list of attributes, the answer's are put
    /// in the table's order first.
    pub fn plan_insert(&self, insert: &InsertSelect) -> Result<(Table, QueryPlan), Error> {
        let table = self.inserting(&insert.table)?;
        let (mut plan, mut found) = self.plan_with_attributes(&insert.query)?;
        let expected = &table
            .schema
            .columns;
        if let Some(names) = &insert.attributes {
            let mut order = vec![None; expected.len()];
            for (i, name) in names
                .iter()
                .enumerate()
            {
                let j = table
                    .schema
                    .index_of(name)?;
                if order[j]
                    .replace(i)
                    .is_some()
                {
                    return Err(Error::RepeatedAttribute(name.clone()));
                }
            }
            if found.len() != names.len() {
                return Err(Error::NotInsertCompatible {
                    table: table.name,
                    expected: names.join(", "),
                    found: describe(&found),
                });
            }
            let order = order
                .into_iter()
                .enumerate()
                .map(|(j, i)| match i {
                    Some(i) => Ok(Fill::Attribute(i)),
                    None => table
                        .schema
                        .default_of(j)
                        .map(|d| Fill::Default(d.clone()))
                        .ok_or_else(|| {
                            Error::MissingAttribute(
                                expected[j]
                                    .0
                                    .clone(),
                            )
                        }),
                })
                .collect::<Result<Vec<Fill>, Error>>()?;
            found = order
                .iter()
                .zip(expected)
                .map(|(fill, (name, domain))| {
                    (
                        name.clone(),
                        match fill {
                            Fill::Attribute(i) => found[*i].1,
                            Fill::Default(_) => *domain,
                        },
                    )
                })
                .collect();
            plan = QueryPlan::Reorder {
                input: Box::new(plan),
                order,
                names: found
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect(),
            };
        }
        if !expected
            .iter()
            .map(|(_, d)| d)
            .eq(found
                .iter()
                .map(|(_, d)| d))
        {
            return Err(Error::NotInsertCompatible {
                table: table.name,
                expected: describe(expected),
                found: describe(&found),
            });
        }
        Ok((table, plan))
    }

    /// Run the query, then write its whole answer as one batch: a check that
    /// each key is absent, and its row. Either every row goes in or none
    /// does. The answer is complete before the first write, so a query that
    /// reads the table it inserts into sees none of its own rows. The batch
    /// also checks every row the query read, changed or not, against the
    /// version it has, and that a `get` that found nothing still would: a
    /// writer that changes one before the batch goes in makes the statement
    /// run its query again. A row that wasn't there to read, but would have
    /// matched, isn't caught.
    pub fn insert_rows(&self, table: &Table, plan: &QueryPlan) -> Result<usize, Error> {
        self.insert_rows_with(table, plan, &|| {})
    }

    /// `insert_rows`, with `between` run just before the batch is written,
    /// where another writer could come in.
    fn insert_rows_with(
        &self,
        table: &Table,
        plan: &QueryPlan,
        between: &dyn Fn(),
    ) -> Result<usize, Error> {
        let noted = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let reading = Database {
            store: self.store,
            join: self.join,
            hold: self.hold,
            use_index: self.use_index,
            reads: Some(noted.clone()),
        };
        let extent = self.extent(table);
        let guard = self.guard(table)?;
        for attempt in 0..WRITE_ATTEMPTS {
            noted
                .lock()
                .expect("no reader panics holding it")
                .clear();
            let found = reading.execute(plan)?;
            let mut keys: Vec<String> = Vec::new();
            let mut rows = Vec::new();
            for row in &found.rows {
                let (key, value) = table::encode_values(row, &table.schema)?;
                let stored = extent.key(&key);
                rows.push(Op::Check {
                    key: stored.clone(),
                    cond: Cond::Absent,
                });
                rows.push(Op::Put { key: stored, value });
                keys.push(key);
            }
            let mut sorted: Vec<&String> = keys
                .iter()
                .collect();
            sorted.sort();
            if let Some(pair) = sorted
                .windows(2)
                .find(|w| w[0] == w[1])
            {
                return Err(Error::DuplicateKey(pair[0].clone()));
            }
            if rows.is_empty() {
                return Ok(0);
            }
            // The rows read, each once, as first read. One that has changed
            // since means the answer is stale already.
            let read: std::collections::BTreeMap<Vec<u8>, Option<Vec<u8>>> = noted
                .lock()
                .expect("no reader panics holding it")
                .drain(..)
                .rev()
                .collect();
            let mut checks = Vec::new();
            let mut stale = false;
            for (stored, value) in read {
                let now = self
                    .store
                    .get_versioned(&stored)?;
                match (value, now) {
                    (Some(value), Some(now)) if now.value == value => checks.push(Op::Check {
                        key: stored,
                        cond: Cond::Version(now.version),
                    }),
                    (None, None) => checks.push(Op::Check {
                        key: stored,
                        cond: Cond::Absent,
                    }),
                    _ => {
                        stale = true;
                        break;
                    }
                }
            }
            if stale {
                back_off(attempt);
                continue;
            }
            let mut held = guard.held();
            for row in &found.rows {
                guard.row(None, Some(row), &mut held)?;
            }
            let held = held.ops(self.store, &rows)?;
            // The checks of what was read go first, so none of them sees
            // the batch's own writes.
            let (read, written) = (checks.len(), rows.len());
            let mut batch = checks;
            batch.extend(rows);
            batch.extend(held);
            between();
            match self
                .store
                .write_batch(batch)
                .wait()
            {
                Ok(_) => return Ok(keys.len()),
                Err(yabiir::Error::ConditionFailed { index })
                    if (read..read + written).contains(&index) =>
                {
                    return Err(Error::DuplicateKey(keys[(index - read) / 2].clone()));
                }
                // A row read, or a row a foreign key names, changed: run
                // the query again.
                Err(yabiir::Error::ConditionFailed { .. }) => back_off(attempt),
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::TooManyConflicts(WRITE_ATTEMPTS))
    }

    /// Run one statement. A write that finds its table changed in the
    /// catalog since it was planned is planned again.
    pub fn run(&self, statement: &Statement) -> Result<Outcome, Error> {
        let mut marked = None;
        for attempt in 0..WRITE_ATTEMPTS {
            match self.run_once(statement) {
                Err(Error::CatalogChanged(_)) => back_off(attempt),
                Err(Error::BeingAltered(table)) => {
                    marked = Some(table);
                    back_off(attempt);
                }
                done => return done,
            }
        }
        Err(marked.map_or(Error::TooManyConflicts(WRITE_ATTEMPTS), Error::BeingAltered))
    }

    fn run_once(&self, statement: &Statement) -> Result<Outcome, Error> {
        Ok(match statement {
            Statement::Alter {
                table,
                change,
                rewrite,
            } => match change {
                Alteration::RenameTable(to) => {
                    self.rename_table(table, to)?;
                    Outcome::Altered {
                        table: to.clone(),
                        rewritten: None,
                    }
                }
                _ => Outcome::Altered {
                    rewritten: self.alter_table(table, change, *rewrite)?,
                    table: table.clone(),
                },
            },
            Statement::DropIndex { table, attribute } => Outcome::IndexDropped {
                entries: self.drop_index(table, attribute)?,
                table: table.clone(),
                attribute: attribute.clone(),
            },
            Statement::CreateIndex { table, attribute } => Outcome::Indexed {
                rows: self.create_index(table, attribute)?,
                table: table.clone(),
                attribute: attribute.clone(),
            },
            Statement::Create(c) => Outcome::Created(self.create(c)?),
            Statement::Query(q) => Outcome::Rows(self.execute(&self.plan(q)?)?),
            Statement::Insert(i) => {
                let table = self.inserting(&i.table)?;
                let guard = self.guard(&table)?;
                table::insert_in(&i.values, &table.schema, self.extent(&table), &guard)?;
                Outcome::Inserted(1)
            }
            Statement::InsertValues {
                table,
                attributes,
                values,
            } => {
                let table = self.inserting(table)?;
                let row = in_table_order(&table, attributes, values)?;
                let guard = self.guard(&table)?;
                table::insert_in(&row, &table.schema, self.extent(&table), &guard)?;
                Outcome::Inserted(1)
            }
            Statement::InsertSelect(i) => {
                let (table, plan) = self.plan_insert(i)?;
                Outcome::Inserted(self.insert_rows(&table, &plan)?)
            }
            Statement::Delete(d) => {
                let (table, plan) = self.plan_delete(d)?;
                let guard = self.guard(&table)?;
                Outcome::Deleted(table::delete_in(
                    &plan,
                    &table.schema,
                    self.extent(&table),
                    &guard,
                )?)
            }
            Statement::Drop(name) => {
                let rows = self.drop_table(name)?;
                Outcome::Dropped {
                    table: name.clone(),
                    rows,
                }
            }
            Statement::Update(u) => {
                let (table, plan) = self.plan_update(u)?;
                let guard = self.guard(&table)?;
                Outcome::Updated(table::update_in(
                    &plan,
                    &table.schema,
                    self.extent(&table),
                    &guard,
                )?)
            }
        })
    }
}

/// The foreign keys a write to one table has to keep: those of the table,
/// which have to name rows that exist, and those of other tables, which
/// may name the rows the write deletes.
struct Constraints<'d, 'a> {
    db: &'d Database<'a>,
    table: &'d Table,
    /// Each foreign key of the table, and the table it references.
    targets: Vec<(usize, Table)>,
}

/// What a `get` costs the planner, in records read by a scan: a probe of
/// the keydir and a read from anywhere in the log, against the next record
/// of a range.
const GET_COST: f64 = 2.0;

/// How many deletes `DROP TABLE` puts in one batch.
const DROP_PAGE: usize = 1000;

impl Constraints<'_, '_> {
    /// The keys of the rows of `other` whose foreign key `i` names `key`,
    /// leaving out a row of this table that names itself. With `any`, one
    /// is enough.
    fn naming(&self, other: &Table, i: usize, key: &str, any: bool) -> Result<Vec<String>, Error> {
        let itself = other.id
            == self
                .table
                .id;
        let order = self
            .db
            .store
            .key_order();
        let mut keys: Vec<String> = if self
            .db
            .use_index
            && order == KeyOrder::Sorted
            && other.readable(i)
        {
            // The entries of the index for this value: a range. Its own
            // entry, if the row names itself, is one of them.
            let prefix = encode_key(&[
                Datum::Integer(index_id(other.id)),
                Datum::Integer(
                    other
                        .schema
                        .id_of(i),
                ),
                Datum::Text(key.into()),
            ]);
            let (start, end) = prefix_range(&prefix);
            let (start, end) = (
                start
                    .as_ref()
                    .map(Vec::as_slice),
                end.as_ref()
                    .map(Vec::as_slice),
            );
            let entries = if any {
                self.db
                    .store
                    .scan_page(start, end, yabiir::Direction::Forward, 2)?
                    .into_iter()
                    .map(|(entry, _)| entry)
                    .collect()
            } else {
                self.db
                    .store
                    .scan(start, end)?
                    .into_iter()
                    .map(|(entry, _)| entry)
                    .collect::<Vec<_>>()
            };
            let mut keys = Vec::new();
            for entry in entries {
                let parts = crate::key::decode_key(&entry).map_err(|why| Error::BadRecord {
                    key: format!("{entry:?}"),
                    why,
                })?;
                if let Some(Datum::Text(k)) = parts.last() {
                    keys.push(k.clone());
                }
            }
            keys
        } else {
            let condition = Condition {
                field: other
                    .schema
                    .columns[i]
                    .0
                    .clone(),
                test: Test::Equals(Datum::Text(key.into())),
            };
            let plan = table::plan_where(Some(&condition), &other.schema, order)?;
            table::execute_in(
                &plan,
                &other.schema,
                self.db
                    .extent(other),
            )?
            .rows
            .into_iter()
            .filter_map(|row| match &row[0] {
                Datum::Text(k) => Some(k.clone()),
                Datum::Integer(_) => None,
            })
            .collect()
        };
        if itself {
            keys.retain(|k| k != key);
        }
        Ok(keys)
    }
}

impl Guard for Constraints<'_, '_> {
    fn held(&self) -> Held {
        Held::new(
            self.db
                .hold,
        )
    }

    fn row(
        &self,
        old: Option<&[Datum]>,
        new: Option<&[Datum]>,
        held: &mut Held,
    ) -> Result<(), Error> {
        let text = |row: &[Datum], i: usize| match &row[i] {
            Datum::Text(t) => t.clone(),
            Datum::Integer(_) => unreachable!("keys and foreign keys are text"),
        };
        // The batch checks that the table's row in the catalog is the one
        // the statement was planned with: an index created since has to be
        // kept, so the statement is planned again.
        let stored = self
            .db
            .catalog_key(
                &self
                    .table
                    .name,
            );
        if !held.has_catalog(&stored) {
            let now = self
                .db
                .store
                .get_versioned(&stored)?
                .map(|v| v.version);
            if now
                != Some(
                    self.table
                        .version,
                )
            {
                return Err(Error::CatalogChanged(
                    self.table
                        .name
                        .clone(),
                ));
            }
            held.catalog(
                stored,
                self.table
                    .version,
            );
        }
        // The index of each foreign key and of each indexed attribute: one
        // entry per row, removed and added with it.
        for i in self
            .table
            .kept()
        {
            let i = &i;
            let entry = |row: &[Datum]| {
                index_entry(
                    self.table
                        .id,
                    self.table
                        .schema
                        .id_of(*i),
                    &row[*i],
                    &text(row, 0),
                )
            };
            let (gone, added) = (old.map(entry), new.map(entry));
            if gone == added {
                continue;
            }
            if let Some(key) = gone {
                held.write(Op::Delete { key });
            }
            if let Some(key) = added {
                held.write(Op::Put {
                    key,
                    value: Vec::new(),
                });
            }
        }
        // Each foreign key the write sets has to name a row. One it leaves
        // as it was already does.
        if let Some(new) = new {
            for (i, target) in &self.targets {
                if old.is_some_and(|old| old[*i] == new[*i]) {
                    continue;
                }
                let key = text(new, *i);
                // A row that names itself names a row the batch writes.
                if target.id
                    == self
                        .table
                        .id
                    && key == text(new, 0)
                {
                    continue;
                }
                let attribute = &self
                    .table
                    .schema
                    .columns[*i]
                    .0;
                held.hold(
                    self.db
                        .extent(target)
                        .key(&key),
                    &format!(
                        "{}.{attribute}",
                        self.table
                            .name
                    ),
                    &target.name,
                    &key,
                );
            }
        }
        // A row that goes, or changes its key, must not be named by any
        // row, unless the foreign key that names it cascades: then a row
        // that goes takes the rows that name it, in the same batch. The
        // catalog is read here, after the caller read the row's version, so
        // a table created since is in it.
        let Some(old) = old else {
            return Ok(());
        };
        let key = text(old, 0);
        if new.is_some_and(|new| text(new, 0) == key) {
            return Ok(());
        }
        let deleting = new.is_none();
        // A row a cascade has reached already has had its own rows found.
        if deleting
            && !held.going(
                &self
                    .db
                    .extent(self.table)
                    .key(&key),
            )
        {
            return Ok(());
        }
        for (other, i) in self
            .db
            .referencing(
                &self
                    .table
                    .name,
            )?
        {
            let cascade = deleting
                && other
                    .cascade
                    .contains(&i);
            let naming = self.naming(&other, i, &key, !cascade)?;
            if naming.is_empty() {
                continue;
            }
            if !cascade {
                return Err(Error::StillReferenced {
                    table: self
                        .table
                        .name
                        .clone(),
                    key,
                    by: format!(
                        "{}.{}",
                        other.name,
                        other
                            .schema
                            .columns[i]
                            .0
                    ),
                });
            }
            let extent = self
                .db
                .extent(&other);
            let guard = self
                .db
                .guard(&other)?;
            for k in &naming {
                let stored = extent.key(k);
                if held.is_going(&stored) {
                    continue;
                }
                let Some(current) = self
                    .db
                    .store
                    .get_versioned(&stored)?
                else {
                    continue;
                };
                let row = extent.row(&other.schema, &stored, &current.value)?;
                held.cascade(stored, current.version);
                guard.row(Some(&row), None, held)?;
            }
        }
        Ok(())
    }
}

/// A plan over one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leaf {
    table: Table,
    /// The name a product gives the table, when it isn't the table's own.
    alias: Option<String>,
    plan: Plan,
    full_scan: &'static str,
    /// A subquery in `FROM`: the rows are its answer, and `table` is only
    /// its name and attributes. Its first attribute is no key, so no `get`
    /// reads it.
    derived: Option<Box<QueryPlan>>,
}

impl Leaf {
    /// Whether its rows are a table's, stored under their keys.
    fn stored(&self) -> bool {
        self.derived
            .is_none()
    }

    fn name(&self) -> &str {
        self.alias
            .as_deref()
            .unwrap_or(
                &self
                    .table
                    .name,
            )
    }

    /// The attributes of the answer to `select`, with their domains.
    fn attributes(&self, select: &Select) -> Result<Vec<(String, Domain)>, Error> {
        let columns = &self
            .table
            .schema
            .columns;
        match &select.fields {
            Fields::All => Ok(columns.clone()),
            Fields::Named(names) => names
                .iter()
                .map(|n| {
                    Ok(columns[self
                        .table
                        .schema
                        .index_of(n)?]
                    .clone())
                })
                .collect(),
            Fields::Computed(items) => items
                .iter()
                .map(|item| {
                    let (_, domain) = item
                        .expr
                        .bind(&|n| {
                            let i = self
                                .table
                                .schema
                                .index_of(n)?;
                            Ok((i, columns[i].1))
                        })?;
                    Ok((
                        item.name
                            .clone(),
                        domain,
                    ))
                })
                .collect(),
        }
    }
}

/// The test of a product's `WHERE`, on the attributes by position.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Check {
    Literal(Test),
    /// `=` another attribute.
    Attribute(usize),
    /// `<>`, `<` and the like, against another attribute.
    Order(Cmp, usize),
}

/// One test of a product's `WHERE`. Attributes are numbered across the
/// product's own and then those of the queries around it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Filter {
    Compare(usize, Check),
    /// Alternatives, each tests joined by `AND`: a row passes when it passes
    /// all the tests of any of them.
    Or(Vec<Vec<Filter>>),
    Not(Box<Filter>),
    /// A comparison of expressions, bound to the attributes, and as written.
    Expr(crate::expr::BoundCond, crate::expr::Cond),
    /// A subquery: whether it has a row, for each row the test sees.
    Exists {
        negated: bool,
        plan: Box<ProductPlan>,
        semi: Semi,
        /// Tests moved out of the subquery, which name only the row around
        /// it. A row that fails them doesn't run the subquery.
        guard: Vec<Filter>,
    },
}

impl Filter {
    /// Whether it has a subquery, at any depth.
    fn has_subquery(&self) -> bool {
        match self {
            Filter::Compare(..) | Filter::Expr(..) => false,
            Filter::Exists { .. } => true,
            Filter::Or(alternatives) => alternatives
                .iter()
                .flatten()
                .any(Filter::has_subquery),
            Filter::Not(f) => f.has_subquery(),
        }
    }

    /// The same test with every attribute numbered `by` lower: a test of
    /// the rows around a subquery, moved out to them.
    fn shifted(&self, by: usize) -> Filter {
        match self {
            Filter::Compare(i, check) => Filter::Compare(
                i - by,
                match check {
                    Check::Attribute(j) => Check::Attribute(j - by),
                    Check::Order(cmp, j) => Check::Order(*cmp, j - by),
                    literal => literal.clone(),
                },
            ),
            Filter::Or(alternatives) => Filter::Or(
                alternatives
                    .iter()
                    .map(|all| {
                        all.iter()
                            .map(|f| f.shifted(by))
                            .collect()
                    })
                    .collect(),
            ),
            Filter::Not(f) => Filter::Not(Box::new(f.shifted(by))),
            Filter::Expr(bound, written) => {
                Filter::Expr(bound.renumbered(&|i| i - by), written.clone())
            }
            Filter::Exists { .. } => unreachable!("a subquery isn't moved"),
        }
    }

    /// The attributes the test names, in the numbering of the product it's
    /// in: its own, then those of the rows around it.
    fn uses(&self) -> std::collections::BTreeSet<usize> {
        match self {
            Filter::Compare(i, Check::Attribute(j) | Check::Order(_, j)) => [*i, *j].into(),
            Filter::Compare(i, Check::Literal(_)) => [*i].into(),
            Filter::Expr(bound, _) => {
                let mut uses = std::collections::BTreeSet::new();
                bound.uses(&mut uses);
                uses
            }
            Filter::Or(alternatives) => alternatives
                .iter()
                .flatten()
                .flat_map(Filter::uses)
                .collect(),
            Filter::Not(f) => f.uses(),
            Filter::Exists {
                plan, semi, guard, ..
            } => {
                let mut uses = plan.uses();
                if let Semi::Lookup { probe } = semi {
                    uses.insert(*probe);
                }
                if let Semi::Hash { probe, .. } = semi {
                    uses.extend(probe);
                }
                if let Semi::Divide { a_probe, .. } = semi {
                    uses.extend(a_probe);
                }
                if let Semi::Merge = semi {
                    uses.insert(0);
                }
                for g in guard {
                    uses.extend(g.uses());
                }
                uses
            }
        }
    }
}

/// How an `EXISTS` is computed. With `NOT`, it's an anti-join: the rows
/// with no match.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Semi {
    /// The subquery runs to its end: once for each row, or, with `names`,
    /// once for each value of the attributes of the rows around it it names.
    Nested {
        names: Option<std::collections::BTreeSet<usize>>,
    },
    /// The subquery's one table, by its key, which attribute `probe` of
    /// the row around it names: one `get` per row. The plan's tests are
    /// the subquery's others.
    Lookup { probe: usize },
    /// The subquery runs once, without its equalities with the rows
    /// around it, and the values of its attributes `own` go in a hash set.
    /// Each row looks up its attributes `probe` there.
    Hash { own: Vec<usize>, probe: Vec<usize> },
    /// The subquery's one table, read once in key order, and walked with the
    /// rows around it, which come in order of their key too. The equality is
    /// key = key.
    Merge,
    /// The subquery's only test is a `NOT EXISTS` of `inner`, whose
    /// equalities tie it to the subquery's rows and to the row around: a
    /// division. A row has a match when some row of the subquery has none
    /// in `inner`. Both run once: for each value `a` of `inner`'s
    /// attributes `a_own`, the values of its attributes `b_own`; and the
    /// values of the subquery's attributes `b_sub`. A row, whose attributes
    /// `a_probe` are `a`, has no match when every subquery value is among
    /// those of `a`.
    Divide {
        inner: Box<ProductPlan>,
        a_own: Vec<usize>,
        a_probe: Vec<usize>,
        b_own: Vec<usize>,
        b_sub: Vec<usize>,
    },
}

/// What the `EXISTS` subqueries have computed so far, by plan, so each is
/// computed once per statement: the hash sets, and the answers for each
/// value of the attributes a subquery names.
#[derive(Default)]
struct Memo {
    sets: std::cell::RefCell<
        std::collections::HashMap<usize, std::rc::Rc<std::collections::HashSet<Vec<Datum>>>>,
    >,
    answers: std::cell::RefCell<std::collections::HashMap<(usize, Vec<Datum>), bool>>,
    divisions: std::cell::RefCell<std::collections::HashMap<usize, std::rc::Rc<Division>>>,
}

/// What a division computed: whether its subquery has no rows, and the
/// values that have every one of its rows.
type Division = (bool, std::collections::HashSet<Vec<Datum>>);

/// σ and π over the product of several tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductPlan {
    leaves: Vec<Leaf>,
    /// Every attribute of the product, as `table.attribute`.
    columns: Vec<(String, Domain)>,
    /// The attributes of the queries around a subquery, which its tests can
    /// name after its own.
    outer: Vec<(String, Domain)>,
    filters: Vec<Filter>,
    join: Join,
    /// Three tables or more, without a forced join: the order they're
    /// joined in. `join` is then `Nested` and unused.
    chain: Option<Chain>,
    project: Option<Vec<usize>>,
    /// The select list's expressions, in place of `project`: bound to the
    /// product's attributes, as written, and the domain of each value.
    compute: Option<Vec<(crate::expr::Bound, table::Item, Domain)>>,
    distinct: bool,
}

/// A join of three or more tables, in a left-deep order: the first table,
/// then each step joins one more to the rows before it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Chain {
    first: usize,
    steps: Vec<Step>,
    /// The estimated records read, rounded.
    cost: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Step {
    leaf: usize,
    how: How,
}

/// How one step of a chain joins its table to the rows before it.
/// Attributes are numbered as in the product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// No equality with the tables before: each row with each.
    Product,
    /// A `get` of the table's key, named by attribute `outer`.
    Lookup { outer: usize },
    /// `outer` = `own`, with the table into a hash table, or with the rows so
    /// far.
    Hash {
        outer: usize,
        own: usize,
        build_leaf: bool,
    },
}

/// The best plan found for a set of tables, while a chain is chosen.
#[derive(Debug, Clone)]
struct Partial {
    products: usize,
    cost: f64,
    rows: f64,
    first: usize,
    steps: Vec<Step>,
    /// The filters its steps compute.
    used: Vec<usize>,
}

impl Partial {
    fn order(&self) -> Vec<usize> {
        std::iter::once(self.first)
            .chain(
                self.steps
                    .iter()
                    .map(|s| s.leaf),
            )
            .collect()
    }
}

/// How a product computes its rows. `Lookup` and `Merge` compute only the
/// rows that pass the equality, so they take the place of its filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    Nested,
    /// `inner` is the table looked up, 0 or 1; `outer_attribute` is the
    /// attribute of the other table that names its key.
    Lookup {
        inner: usize,
        outer_attribute: usize,
    },
    /// The two attributes of the equality, and whether each side has to be
    /// sorted by its attribute.
    Merge {
        attributes: [usize; 2],
        sort: [bool; 2],
    },
    /// The two attributes of the equality, and the side, 0 or 1, put in the
    /// hash table. The other side is read in its own order.
    Hash {
        attributes: [usize; 2],
        build: usize,
    },
}

impl ProductPlan {
    /// The attributes of the rows around it that its tests name, numbered
    /// as in those rows.
    fn uses(&self) -> std::collections::BTreeSet<usize> {
        let width = self
            .columns
            .len();
        self.filters
            .iter()
            .flat_map(Filter::uses)
            .filter(|&u| u >= width)
            .map(|u| u - width)
            .collect()
    }

    /// The position of table `leaf`'s first attribute in the product.
    fn offset(&self, leaf: usize) -> usize {
        self.leaves[..leaf]
            .iter()
            .map(|l| {
                l.table
                    .schema
                    .columns
                    .len()
            })
            .sum()
    }

    fn attributes(&self) -> Vec<(String, Domain)> {
        if let Some(items) = &self.compute {
            return items
                .iter()
                .map(|(_, item, domain)| {
                    (
                        item.name
                            .clone(),
                        *domain,
                    )
                })
                .collect();
        }
        match &self.project {
            None => self
                .columns
                .clone(),
            Some(indices) => indices
                .iter()
                .map(|&i| self.columns[i].clone())
                .collect(),
        }
    }
}

/// A subquery of a plan, as its explanation needs it: `NOT`, its plan, how
/// it's run, and the tests moved out of it.
type Subquery<'p> = (bool, &'p ProductPlan, &'p Semi, &'p Vec<Filter>);

/// Whether `row` passes tests that name only its own attributes. An
/// expression's arithmetic can fail.
fn passes(filters: &[Filter], row: &[Datum]) -> Result<bool, Error> {
    for filter in filters {
        let pass = match filter {
            Filter::Compare(i, Check::Literal(test)) => test.holds_for(&row[*i]),
            Filter::Compare(i, Check::Attribute(j)) => row[*i] == row[*j],
            Filter::Compare(i, Check::Order(cmp, j)) => cmp.holds(&row[*i], &row[*j]),
            Filter::Expr(bound, _) => bound.holds(row)?,
            Filter::Or(alternatives) => {
                let mut any = false;
                for all in alternatives {
                    if passes(all, row)? {
                        any = true;
                        break;
                    }
                }
                any
            }
            Filter::Not(f) => !passes(std::slice::from_ref(&**f), row)?,
            Filter::Exists { .. } => unreachable!("only tests of attributes are checked here"),
        };
        if !pass {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The index of `name` among a product's attributes: `table.attribute`,
/// or an attribute only one of the tables has.
fn resolve(columns: &[(String, Domain)], name: &str) -> Result<usize, Error> {
    let name = name.to_ascii_lowercase();
    let found: Vec<usize> = columns
        .iter()
        .enumerate()
        .filter(|(_, (c, _))| {
            *c == name
                || (!name.contains('.')
                    && c.split_once('.')
                        .is_some_and(|(_, a)| a == name))
        })
        .map(|(i, _)| i)
        .collect();
    match found.as_slice() {
        [i] => Ok(*i),
        [] => Err(Error::NoSuchField(name)),
        _ => Err(Error::AmbiguousAttribute(name)),
    }
}

/// The plan of one side: a table, or a product of tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Leaf(Box<Leaf>),
    Product(Box<ProductPlan>),
}

impl Node {
    /// Whether its rows come out in order from a sorted store. A product's
    /// don't: the first table's key is in order, the rest repeat.
    fn in_key_order(&self) -> bool {
        match self {
            Node::Leaf(leaf) => in_key_order(&leaf.plan),
            Node::Product(_) => false,
        }
    }

    fn explain(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        match self {
            Node::Leaf(leaf) => leaf.explain(f, depth),
            Node::Product(plan) => plan.explain(f, depth),
        }
    }
}

/// One side of a set operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    plan: Box<QueryPlan>,
    /// Its rows don't arrive in order.
    sort: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryPlan {
    One(Node),
    Set {
        op: SetOp,
        left: Side,
        right: Side,
    },
    /// The left side's rows grouped by their first `split` attributes, and
    /// each group checked against the right side.
    Divide {
        left: Side,
        right: Side,
        split: usize,
    },
    /// The input's attributes in another order: attribute `i` of a row is
    /// the input's `order[i]`, under the name `names[i]`.
    Reorder {
        input: Box<QueryPlan>,
        order: Vec<Fill>,
        names: Vec<String>,
    },
}

/// Whether the rows of `plan`, over a sorted store, come out in order. The
/// leaves give key order, and a key appears once, so an answer that starts
/// with the key is in order as a whole.
fn in_key_order(plan: &Plan) -> bool {
    match plan {
        Plan::FullScan | Plan::Get(_) | Plan::RangeScan(..) => true,
        Plan::IndexScan { .. } => false,
        Plan::Filter { input, .. } | Plan::Test { input, .. } | Plan::Distinct(input) => {
            in_key_order(input)
        }
        Plan::Project { indices, input, .. } => indices.first() == Some(&0) && in_key_order(input),
        Plan::Compute { items, input } => {
            matches!(items.first(), Some((crate::expr::Bound::Attribute(0), _)))
                && in_key_order(input)
        }
    }
}

fn merge(op: SetOp, left: Vec<Vec<Datum>>, right: Vec<Vec<Datum>>) -> Vec<Vec<Datum>> {
    let (only_left, both, only_right) = match op {
        SetOp::Union => (true, true, true),
        SetOp::Intersect => (false, true, false),
        SetOp::Except => (true, false, false),
        SetOp::Divide | SetOp::UnionAll => unreachable!("not a merge"),
    };
    let mut out = Vec::new();
    let mut left = left
        .into_iter()
        .peekable();
    let mut right = right
        .into_iter()
        .peekable();
    loop {
        let order = match (left.peek(), right.peek()) {
            (Some(l), Some(r)) => l.cmp(r),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => return out,
        };
        let (row, keep) = match order {
            Ordering::Less => (left.next(), only_left),
            Ordering::Greater => (right.next(), only_right),
            Ordering::Equal => {
                right.next();
                (left.next(), both)
            }
        };
        if keep {
            out.extend(row);
        }
    }
}

/// The plan as an indented tree, root first.
impl fmt::Display for QueryPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.explain(f, 0)
    }
}

impl QueryPlan {
    fn explain(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        let indent = "  ".repeat(depth);
        match self {
            QueryPlan::One(node) => node.explain(f, depth),
            QueryPlan::Set {
                op: SetOp::UnionAll,
                left,
                right,
            } => {
                writeln!(f, "{indent}UnionAll (one side after the other)")?;
                sides(f, [left, right], depth)
            }
            QueryPlan::Set { op, left, right } => {
                writeln!(f, "{indent}{op:?} (merge)")?;
                sides(f, [left, right], depth)
            }
            QueryPlan::Divide { left, right, .. } => {
                writeln!(
                    f,
                    "{indent}Divide (each group of the left side against the right)"
                )?;
                sides(f, [left, right], depth)
            }
            QueryPlan::Reorder {
                input,
                names,
                order,
            } => {
                let defaults: Vec<String> = order
                    .iter()
                    .zip(names)
                    .filter_map(|(fill, name)| match fill {
                        Fill::Default(d) => Some(format!("{name} = {}", table::Sql(d))),
                        Fill::Attribute(_) => None,
                    })
                    .collect();
                let defaults = if defaults.is_empty() {
                    String::new()
                } else {
                    format!(", defaults {}", defaults.join(", "))
                };
                writeln!(
                    f,
                    "{indent}Reorder to {} (the table's order{defaults})",
                    names.join(", ")
                )?;
                input.explain(f, depth + 1)
            }
        }
    }

    /// Whether its rows come out in order from a sorted store. A merge's
    /// do, each once.
    fn in_key_order(&self) -> bool {
        match self {
            QueryPlan::One(node) => node.in_key_order(),
            QueryPlan::Set { op, .. } => *op != SetOp::UnionAll,
            QueryPlan::Divide { .. } | QueryPlan::Reorder { .. } => false,
        }
    }
}

fn sides(f: &mut fmt::Formatter<'_>, sides: [&Side; 2], depth: usize) -> fmt::Result {
    let indent = "  ".repeat(depth + 1);
    for side in sides {
        if side.sort {
            writeln!(f, "{indent}Sort")?;
        }
        side.plan
            .explain(f, depth + 1 + usize::from(side.sort))?;
    }
    Ok(())
}

impl Leaf {
    fn explain(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        let Table { name, id, .. } = &self.table;
        let indent = "  ".repeat(depth);
        if let Some(plan) = &self.derived {
            writeln!(f, "{indent}From (subquery) AS {name}")?;
            return plan.explain(f, depth + 1);
        }
        match &self.alias {
            None => writeln!(f, "{indent}From {name} (table {id})")?,
            Some(alias) => writeln!(f, "{indent}From {name} AS {alias} (table {id})")?,
        }
        self.plan
            .explain(f, depth + 1, self.full_scan)
    }
}

impl ProductPlan {
    fn explain(&self, f: &mut fmt::Formatter<'_>, mut depth: usize) -> fmt::Result {
        let line = |f: &mut fmt::Formatter<'_>, depth: usize, text: String| {
            writeln!(f, "{}{text}", "  ".repeat(depth))
        };
        if self.distinct {
            line(f, depth, "Distinct".into())?;
            depth += 1;
        }
        if let Some(indices) = &self.project {
            let names: Vec<&str> = indices
                .iter()
                .map(|&i| {
                    self.columns[i]
                        .0
                        .as_str()
                })
                .collect();
            line(f, depth, format!("Project {}", names.join(", ")))?;
            depth += 1;
        }
        if let Some(items) = &self.compute {
            let labels: Vec<String> = items
                .iter()
                .map(|(_, item, _)| item.label())
                .collect();
            line(f, depth, format!("Project {}", labels.join(", ")))?;
            depth += 1;
        }
        let mut subqueries = Vec::new();
        let tests = self.tests(&self.filters, &mut subqueries);
        if !tests.is_empty() {
            line(f, depth, format!("Filter {tests}"))?;
            depth += 1;
        }
        self.explain_rows(f, depth)?;
        for (n, (negated, plan, semi, guard)) in subqueries
            .into_iter()
            .enumerate()
        {
            let n = n + 1;
            let only = if guard.is_empty() {
                String::new()
            } else {
                format!(
                    ", only for rows with {}",
                    self.tests(guard, &mut Vec::new())
                )
            };
            let join = if negated { "anti-join" } else { "semi-join" };
            match semi {
                Semi::Nested { names } => {
                    let once = match names {
                        None => "per row".to_string(),
                        Some(names) => {
                            let names: Vec<usize> = names
                                .iter()
                                .copied()
                                .collect();
                            format!("for each value of {}", self.names(&names))
                        }
                    };
                    line(
                        f,
                        depth,
                        format!("Subquery {n} (run once {once}, to its end{only})"),
                    )?;
                    plan.explain(f, depth + 1)?;
                }
                Semi::Merge => {
                    line(
                        f,
                        depth,
                        format!(
                            "Subquery {n} ({join} by merge on {} = {}: both in key order{only})",
                            plan.name(0),
                            self.name(0)
                        ),
                    )?;
                    let mut depth = depth + 1;
                    let tests = plan.tests(&plan.filters, &mut Vec::new());
                    if !tests.is_empty() {
                        line(f, depth, format!("Filter {tests}"))?;
                        depth += 1;
                    }
                    plan.leaves[0].explain(f, depth)?;
                }
                Semi::Lookup { probe } => {
                    line(f, depth, format!("Subquery {n} ({join} by lookup{only})"))?;
                    let mut depth = depth + 1;
                    let tests = plan.tests(&plan.filters, &mut Vec::new());
                    if !tests.is_empty() {
                        line(f, depth, format!("Filter {tests}"))?;
                        depth += 1;
                    }
                    let leaf = &plan.leaves[0];
                    let alias = leaf
                        .alias
                        .as_ref()
                        .map(|a| format!(" AS {a}"))
                        .unwrap_or_default();
                    line(
                        f,
                        depth,
                        format!(
                            "From {}{alias} (table {})",
                            leaf.table
                                .name,
                            leaf.table
                                .id
                        ),
                    )?;
                    line(
                        f,
                        depth + 1,
                        format!("Get {} (get: one lookup per row)", self.name(*probe)),
                    )?;
                }
                Semi::Divide {
                    inner,
                    a_own,
                    a_probe,
                    b_own,
                    b_sub,
                } => {
                    line(
                        f,
                        depth,
                        format!(
                            "Subquery {n} (division: every {} among the {} of each {} = {}, run once{only})",
                            plan.names(b_sub),
                            inner.names(b_own),
                            inner.names(a_own),
                            self.names(a_probe)
                        ),
                    )?;
                    plan.explain(f, depth + 1)?;
                    inner.explain(f, depth + 1)?;
                }
                Semi::Hash { own, .. } if own.is_empty() => {
                    line(
                        f,
                        depth,
                        format!("Subquery {n} (names no row around it: run once{only})"),
                    )?;
                    plan.explain(f, depth + 1)?;
                }
                Semi::Hash { own, probe } => {
                    line(
                        f,
                        depth,
                        format!(
                            "Subquery {n} (hash {join} on {} = {}: run once{only})",
                            plan.names(own),
                            self.names(probe)
                        ),
                    )?;
                    plan.explain(f, depth + 1)?;
                }
            }
        }
        Ok(())
    }

    fn names(&self, indices: &[usize]) -> String {
        indices
            .iter()
            .map(|&i| self.name(i))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Attribute `i` of the product, or of the rows around it after its own.
    fn name(&self, i: usize) -> &str {
        self.columns
            .iter()
            .chain(&self.outer)
            .nth(i)
            .map_or("?", |(n, _)| n.as_str())
    }

    /// The tests, joined by `AND`, with each subquery numbered and added to
    /// `subqueries`.
    fn tests<'p>(&'p self, filters: &'p [Filter], subqueries: &mut Vec<Subquery<'p>>) -> String {
        let mut tests = Vec::new();
        for filter in filters {
            tests.push(match filter {
                Filter::Compare(i, Check::Literal(test)) => {
                    format!("{} {}", self.name(*i), test.sql())
                }
                Filter::Compare(i, Check::Attribute(j)) => {
                    format!("{} = {}", self.name(*i), self.name(*j))
                }
                Filter::Compare(i, Check::Order(cmp, j)) => {
                    format!("{} {} {}", self.name(*i), cmp.sql(), self.name(*j))
                }
                Filter::Expr(_, written) => written.to_string(),
                Filter::Or(alternatives) => {
                    let alternatives: Vec<String> = alternatives
                        .iter()
                        .map(|all| self.tests(all, subqueries))
                        .collect();
                    format!("({})", alternatives.join(" OR "))
                }
                Filter::Not(f) => {
                    format!(
                        "NOT ({})",
                        self.tests(std::slice::from_ref(&**f), subqueries)
                    )
                }
                Filter::Exists {
                    negated,
                    plan,
                    semi,
                    guard,
                } => {
                    subqueries.push((*negated, plan, semi, guard));
                    let not = if *negated { "NOT " } else { "" };
                    format!("{not}EXISTS (subquery {})", subqueries.len())
                }
            });
        }
        tests.join(" AND ")
    }

    /// The first `k` steps of a chain: the last of them on top, the steps
    /// before it and its table below.
    fn explain_chain(
        &self,
        f: &mut fmt::Formatter<'_>,
        depth: usize,
        chain: &Chain,
        k: usize,
    ) -> fmt::Result {
        let line = |f: &mut fmt::Formatter<'_>, depth: usize, text: String| {
            writeln!(f, "{}{text}", "  ".repeat(depth))
        };
        if k == 0 {
            return self.leaves[chain.first].explain(f, depth);
        }
        let step = chain.steps[k - 1];
        let leaf = &self.leaves[step.leaf];
        let name = |i: usize| {
            self.columns[i]
                .0
                .as_str()
        };
        match step.how {
            How::Product => line(
                f,
                depth,
                format!("Product (each row so far with each row of {})", leaf.name()),
            )?,
            How::Lookup { outer } => line(
                f,
                depth,
                format!(
                    "Join {} = {} (lookup)",
                    name(outer),
                    name(self.offset(step.leaf))
                ),
            )?,
            How::Hash {
                outer,
                own,
                build_leaf,
            } => line(
                f,
                depth,
                format!(
                    "Join {} = {} (hash: {} into a hash table)",
                    name(outer),
                    name(own),
                    if build_leaf {
                        leaf.name()
                    } else {
                        "the rows so far"
                    }
                ),
            )?,
        }
        self.explain_chain(f, depth + 1, chain, k - 1)?;
        if let How::Lookup { outer } = step.how {
            let Table {
                name: table, id, ..
            } = &leaf.table;
            let alias = leaf
                .alias
                .as_ref()
                .map(|a| format!(" AS {a}"))
                .unwrap_or_default();
            line(f, depth + 1, format!("From {table}{alias} (table {id})"))?;
            line(
                f,
                depth + 2,
                format!("Get {} (get: one lookup per row)", name(outer)),
            )
        } else {
            leaf.explain(f, depth + 1)
        }
    }

    /// The rows the tests see: the tables, and how they're combined.
    fn explain_rows(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        let line = |f: &mut fmt::Formatter<'_>, depth: usize, text: String| {
            writeln!(f, "{}{text}", "  ".repeat(depth))
        };
        if let Some(chain) = &self.chain {
            let order: Vec<&str> = std::iter::once(chain.first)
                .chain(
                    chain
                        .steps
                        .iter()
                        .map(|s| s.leaf),
                )
                .map(|l| self.leaves[l].name())
                .collect();
            line(
                f,
                depth,
                format!(
                    "Order {} (cheapest, at an estimated cost of {})",
                    order.join(", "),
                    chain.cost
                ),
            )?;
            return self.explain_chain(
                f,
                depth + 1,
                chain,
                chain
                    .steps
                    .len(),
            );
        }
        let name = |i: usize| {
            self.columns[i]
                .0
                .as_str()
        };
        match self.join {
            Join::Nested
                if self
                    .leaves
                    .len()
                    == 1 =>
            {
                self.leaves[0].explain(f, depth)?
            }
            Join::Nested => {
                line(
                    f,
                    depth,
                    "Product (nested folds: each table once per row before it)".into(),
                )?;
                for leaf in &self.leaves {
                    leaf.explain(f, depth + 1)?;
                }
            }
            Join::Lookup {
                inner,
                outer_attribute,
            } => {
                let key = self.offset(inner);
                line(
                    f,
                    depth,
                    format!("Join {} = {} (lookup)", name(outer_attribute), name(key)),
                )?;
                for (i, leaf) in self
                    .leaves
                    .iter()
                    .enumerate()
                {
                    if i == inner {
                        let Table {
                            name: table, id, ..
                        } = &leaf.table;
                        let alias = leaf
                            .alias
                            .as_ref()
                            .map(|a| format!(" AS {a}"))
                            .unwrap_or_default();
                        line(f, depth + 1, format!("From {table}{alias} (table {id})"))?;
                        line(
                            f,
                            depth + 2,
                            format!("Get {} (get: one lookup per row)", name(outer_attribute)),
                        )?;
                    } else {
                        leaf.explain(f, depth + 1)?;
                    }
                }
            }
            Join::Hash { attributes, build } => {
                line(
                    f,
                    depth,
                    format!(
                        "Join {} = {} (hash: {} into a hash table)",
                        name(attributes[0]),
                        name(attributes[1]),
                        self.leaves[build].name()
                    ),
                )?;
                for leaf in &self.leaves {
                    leaf.explain(f, depth + 1)?;
                }
            }
            Join::Merge { attributes, sort } => {
                line(
                    f,
                    depth,
                    format!(
                        "Join {} = {} (merge)",
                        name(attributes[0]),
                        name(attributes[1])
                    ),
                )?;
                for (i, leaf) in self
                    .leaves
                    .iter()
                    .enumerate()
                {
                    if sort[i] {
                        line(f, depth + 1, format!("Sort by {}", name(attributes[i])))?;
                        leaf.explain(f, depth + 2)?;
                    } else {
                        leaf.explain(f, depth + 1)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashSet};
    use yabiir::Options;
    use yabiir_testutil::TempDir;

    const ORDERS: [KeyOrder; 2] = [KeyOrder::Hashed, KeyOrder::Sorted];

    fn open(dir: &std::path::Path, key_order: KeyOrder) -> Engine {
        Engine::open(
            dir,
            Options {
                key_order,
                ..Options::default()
            },
        )
        .unwrap()
    }

    fn run(db: &Database, text: &str) -> Result<Outcome, Error> {
        db.run(&parse(text)?)
    }

    fn rows(db: &Database, text: &str) -> Vec<String> {
        let Outcome::Rows(found) = run(db, text).unwrap() else {
            panic!("{text} isn't a query");
        };
        let mut out: Vec<String> = found
            .rows
            .iter()
            .map(|row| {
                let cells: Vec<String> = row
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                cells.join("|")
            })
            .collect();
        out.sort();
        out
    }

    fn fill(db: &Database) {
        for text in [
            "CREATE TABLE computers (maker TEXT, year INTEGER)",
            "CREATE TABLE consoles (maker TEXT, year INTEGER)",
            "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
            "INSERT INTO computers VALUES ('msx', 'ascii', 1983)",
            "INSERT INTO consoles VALUES ('c64', 'commodore', 1990)",
            "INSERT INTO consoles VALUES ('nes', 'nintendo', 1983)",
        ] {
            run(db, text).unwrap();
        }
    }

    #[test]
    fn the_catalog_describes_itself_and_survives_a_reopen() {
        for order in ORDERS {
            let dir = TempDir::new();
            {
                let store = open(&dir, order);
                fill(&Database::open(&store).unwrap());
                store
                    .close()
                    .unwrap();
            }
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            assert_eq!(
                rows(&db, "SELECT * FROM tables"),
                [
                    "computers|1|maker text, year integer",
                    "consoles|2|maker text, year integer",
                    "tables|0|id integer, attributes text",
                ]
            );
            assert_eq!(rows(&db, "SELECT * FROM consoles").len(), 2);
            let t = db
                .table("TABLES")
                .unwrap();
            assert_eq!(t.schema, catalog_table().schema);
        }
    }

    #[test]
    fn statements_touch_only_their_own_table() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            run(&db, "UPDATE computers SET year = year + 1").unwrap();
            run(&db, "UPDATE computers SET key = 'cbm64' WHERE key = 'c64'").unwrap();
            assert_eq!(
                rows(&db, "SELECT key, year FROM computers"),
                ["cbm64|1983", "msx|1984"]
            );
            run(&db, "DELETE FROM computers").unwrap();
            assert!(rows(&db, "SELECT * FROM computers").is_empty());
            assert_eq!(
                rows(&db, "SELECT key, year FROM consoles"),
                ["c64|1990", "nes|1983"]
            );
            assert_eq!(
                rows(
                    &db,
                    "SELECT key FROM consoles WHERE key BETWEEN 'a' AND 'd'"
                ),
                ["c64"]
            );
        }
    }

    #[test]
    fn statements_the_catalog_rejects() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        let db = Database::open(&store).unwrap();
        fill(&db);
        for (text, message) in [
            ("SELECT * FROM games", "no table named games"),
            (
                "CREATE TABLE Computers (a TEXT)",
                "table computers already exists",
            ),
            (
                "CREATE TABLE tables (a TEXT)",
                "table tables already exists",
            ),
            (
                "CREATE TABLE t (a TEXT, A INTEGER)",
                "there is already an attribute a",
            ),
            (
                "CREATE TABLE t (key TEXT)",
                "there is already an attribute key",
            ),
            (
                "DELETE FROM tables",
                "tables is written only by CREATE, ALTER and DROP statements",
            ),
            (
                "SELECT key FROM computers UNION SELECT year FROM consoles",
                "the sides have different attributes: (key text) and (year integer)",
            ),
            (
                "INSERT INTO computers VALUES ('x', 1, 2)",
                "maker must be text; 1 isn't",
            ),
        ] {
            assert_eq!(
                run(&db, text)
                    .unwrap_err()
                    .to_string(),
                message,
                "{text}"
            );
        }
        for text in [
            "SELECT *",
            "CREATE TABLE t ()",
            "CREATE TABLE t (a FLOAT)",
            "SELECT * FROM computers UNION",
            "SELECT maker, year FROM computers DIVIDE BY SELECT year FROM consoles DIVIDE BY SELECT year FROM consoles",
            "SELECT * FROM computers UNION ALL",
        ] {
            assert!(matches!(run(&db, text), Err(Error::Parse(_))), "{text}");
        }
    }

    #[test]
    fn concurrent_creates_get_different_ids() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        let db = Database::open(&store).unwrap();
        std::thread::scope(|s| {
            for t in 0..4 {
                let db = &db;
                s.spawn(move || {
                    for n in 0..10 {
                        run(db, &format!("CREATE TABLE t{t}x{n} (a TEXT)")).unwrap();
                    }
                });
            }
        });
        let ids: HashSet<i64> = (0..4)
            .flat_map(|t| (0..10).map(move |n| format!("t{t}x{n}")))
            .map(|name| {
                db.table(&name)
                    .unwrap()
                    .id
            })
            .collect();
        assert_eq!(ids, (1..=40).collect());
    }

    #[test]
    fn one_of_two_creates_of_a_name_wins() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        let db = Database::open(&store).unwrap();
        let created: usize = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| s.spawn(|| usize::from(run(&db, "CREATE TABLE t (a TEXT)").is_ok())))
                .collect();
            threads
                .into_iter()
                .map(|t| {
                    t.join()
                        .unwrap()
                })
                .sum()
        });
        assert_eq!(created, 1);
        assert_eq!(
            db.table("t")
                .unwrap()
                .id,
            1
        );
    }

    #[test]
    fn set_operators_agree_with_sets() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for (t, step) in [("a", 2), ("b", 3)] {
                run(&db, &format!("CREATE TABLE {t} (n INTEGER)")).unwrap();
                for i in (0..60).step_by(step) {
                    let text = format!("INSERT INTO {t} VALUES ('k{i:02}', {})", i % 7);
                    run(&db, &text).unwrap();
                }
            }
            for fields in ["*", "key", "n", "n, key"] {
                let side = |t: &str| -> BTreeSet<Vec<Datum>> {
                    match run(&db, &format!("SELECT {fields} FROM {t}")).unwrap() {
                        Outcome::Rows(r) => r
                            .rows
                            .into_iter()
                            .collect(),
                        _ => unreachable!(),
                    }
                };
                let (a, b) = (side("a"), side("b"));
                for (op, expected) in [
                    (
                        "UNION",
                        a.union(&b)
                            .cloned()
                            .collect::<Vec<_>>(),
                    ),
                    (
                        "INTERSECT",
                        a.intersection(&b)
                            .cloned()
                            .collect(),
                    ),
                    (
                        "EXCEPT",
                        a.difference(&b)
                            .cloned()
                            .collect(),
                    ),
                ] {
                    let text = format!("SELECT {fields} FROM a {op} SELECT {fields} FROM b");
                    let Outcome::Rows(found) = run(&db, &text).unwrap() else {
                        unreachable!()
                    };
                    assert_eq!(found.rows, expected, "{text} {order:?}");
                }
            }
        }
    }

    #[test]
    fn only_a_sorted_store_skips_the_sort() {
        let text = "SELECT key FROM computers EXCEPT SELECT maker FROM consoles";
        for (order, expected) in [
            (
                KeyOrder::Sorted,
                "Except (merge)\n  From computers (table 1)\n    Project key\n      \
                 FullScan (scan: the table's keys)\n  Sort\n    From consoles (table 2)\n      \
                 Project maker\n        FullScan (scan: the table's keys)\n",
            ),
            (
                KeyOrder::Hashed,
                "Except (merge)\n  Sort\n    From computers (table 1)\n      Project key\n        \
                 FullScan (fold: every row of every table)\n  Sort\n    From consoles (table 2)\n      \
                 Project maker\n        FullScan (fold: every row of every table)\n",
            ),
        ] {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            let Statement::Query(q) = parse(text).unwrap() else {
                unreachable!()
            };
            assert_eq!(
                db.plan(&q)
                    .unwrap()
                    .to_string(),
                expected
            );
        }
    }

    #[test]
    fn a_crash_leaves_all_of_a_create_or_none() {
        let dir = TempDir::new();
        let before;
        let file = {
            let store = open(&dir, KeyOrder::Sorted);
            let db = Database::open(&store).unwrap();
            store
                .sync()
                .unwrap();
            let file = std::fs::read_dir(&*dir)
                .unwrap()
                .map(|e| {
                    e.unwrap()
                        .path()
                })
                .find(|p| {
                    p.to_string_lossy()
                        .ends_with(".bitcask.data")
                })
                .unwrap();
            before = std::fs::metadata(&file)
                .unwrap()
                .len();
            run(&db, "CREATE TABLE t (a TEXT)").unwrap();
            store
                .sync()
                .unwrap();
            file
        };
        let bytes = std::fs::read(&file).unwrap();
        for cut in before as usize..=bytes.len() {
            let copy = TempDir::new();
            std::fs::write(
                copy.join(
                    file.file_name()
                        .unwrap(),
                ),
                &bytes[..cut],
            )
            .unwrap();
            let store = open(&copy, KeyOrder::Sorted);
            let db = Database::open(&store).unwrap();
            let whole = cut == bytes.len();
            assert_eq!(
                db.table("t")
                    .is_ok(),
                whole,
                "cut at {cut}"
            );
            let Outcome::Created(next) = run(&db, "CREATE TABLE u (a TEXT)").unwrap() else {
                unreachable!()
            };
            assert_eq!(next.id, 1 + i64::from(whole));
        }
    }

    #[test]
    fn insert_select_writes_the_whole_answer_or_nothing() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            run(&db, "CREATE TABLE classics (maker TEXT, year INTEGER)").unwrap();
            let into = "INSERT INTO classics SELECT * FROM computers WHERE year = 1982 \
                        UNION SELECT * FROM consoles WHERE year = 1983";
            assert_eq!(run(&db, into).unwrap(), Outcome::Inserted(2));
            assert_eq!(
                rows(&db, "SELECT * FROM classics"),
                ["c64|commodore|1982", "nes|nintendo|1983"]
            );
            // msx is new, c64 is already there: neither goes in.
            assert!(
                matches!(run(&db, "INSERT INTO classics SELECT * FROM computers").unwrap_err(), Error::DuplicateKey(k) if k == "c64")
            );
            assert_eq!(rows(&db, "SELECT * FROM classics").len(), 2);
            // The answer itself repeats c64, with two years.
            run(&db, "CREATE TABLE both_c64 (maker TEXT, year INTEGER)").unwrap();
            assert!(matches!(run(
                    &db,
                    "INSERT INTO both_c64 SELECT * FROM computers WHERE key = 'c64' \
                     UNION SELECT * FROM consoles WHERE key = 'c64'"
                )
                .unwrap_err(), Error::DuplicateKey(k) if k == "c64"));
            assert!(rows(&db, "SELECT * FROM both_c64").is_empty());
            // An empty answer inserts nothing, and a table can read itself.
            assert_eq!(
                run(
                    &db,
                    "INSERT INTO classics SELECT * FROM computers WHERE year = 2000"
                )
                .unwrap(),
                Outcome::Inserted(0)
            );
            assert!(matches!(
                run(&db, "INSERT INTO classics SELECT * FROM classics").unwrap_err(),
                Error::DuplicateKey(_)
            ));
        }
    }

    #[test]
    fn insert_select_checks_domains_not_names() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        let db = Database::open(&store).unwrap();
        fill(&db);
        run(&db, "CREATE TABLE makers (founded INTEGER)").unwrap();
        assert_eq!(
            run(&db, "INSERT INTO makers SELECT maker, year FROM computers").unwrap(),
            Outcome::Inserted(2)
        );
        assert_eq!(
            rows(&db, "SELECT * FROM makers"),
            ["ascii|1983", "commodore|1982"]
        );
        let err = run(&db, "INSERT INTO makers SELECT year, maker FROM consoles").unwrap_err();
        assert!(matches!(err, Error::NotInsertCompatible { .. }), "{err}");
        assert!(
            matches!(run(&db, "INSERT INTO tables SELECT * FROM tables").unwrap_err(), Error::ReadOnlyTable(k) if k == "tables")
        );
        assert!(
            matches!(run(&db, "INSERT INTO nowhere SELECT * FROM computers").unwrap_err(), Error::UnknownTable(k) if k == "nowhere")
        );
    }

    #[test]
    fn a_product_pairs_every_row_with_every_row() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            let Outcome::Rows(found) = run(&db, "SELECT * FROM computers, consoles").unwrap()
            else {
                panic!("not a query");
            };
            assert_eq!(
                found.columns,
                [
                    "computers.key",
                    "computers.maker",
                    "computers.year",
                    "consoles.key",
                    "consoles.maker",
                    "consoles.year"
                ]
            );
            assert_eq!(
                found
                    .rows
                    .len(),
                4
            );
            // The inner table is read once per row of the outer one. A
            // hashed store reads all 8 records each time: 4 rows, 3 of the
            // catalog, and the counter.
            let expected = match order {
                KeyOrder::Sorted => 2 + 2 * 2,
                KeyOrder::Hashed => 8 + 2 * 8,
            };
            assert_eq!(found.visited, expected);
        }
    }

    #[test]
    fn a_product_filters_projects_and_renames() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        let db = Database::open(&store).unwrap();
        fill(&db);
        assert_eq!(
            rows(
                &db,
                "SELECT computers.key, consoles.year FROM computers, consoles \
                 WHERE computers.maker = consoles.maker"
            ),
            ["c64|1990"]
        );
        assert_eq!(
            rows(&db, "SELECT DISTINCT consoles.key FROM computers, consoles"),
            ["c64", "nes"]
        );
        assert_eq!(
            rows(
                &db,
                "SELECT a.key, b.key FROM computers a, computers AS b WHERE a.year = b.year"
            ),
            ["c64|c64", "msx|msx"]
        );
        assert_eq!(
            rows(&db, "SELECT c.key FROM computers c WHERE c.maker = 'ascii'"),
            ["msx"]
        );
        let cases = [
            ("SELECT key FROM computers, consoles", "AmbiguousAttribute"),
            ("SELECT * FROM computers, computers", "RepeatedSource"),
            ("SELECT * FROM computers a, consoles a", "RepeatedSource"),
            (
                "SELECT * FROM computers, consoles WHERE computers.key = consoles.year",
                "DifferentDomains",
            ),
            (
                "SELECT * FROM computers, consoles WHERE computers.year = 'x'",
                "Domain",
            ),
            (
                "SELECT * FROM computers, consoles WHERE computers.size = 1",
                "NoSuchField",
            ),
            ("SELECT * FROM computers, nowhere", "UnknownTable"),
        ];
        for (text, variant) in cases {
            let err = run(&db, text).unwrap_err();
            assert!(format!("{err:?}").starts_with(variant), "{text}: {err:?}");
        }
    }

    #[test]
    fn products_work_under_set_operators_and_insert() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        let db = Database::open(&store).unwrap();
        fill(&db);
        let plan = db
            .plan(
                match &parse(
                    "SELECT computers.key FROM computers, consoles \
                 EXCEPT SELECT key FROM consoles",
                )
                .unwrap()
                {
                    Statement::Query(q) => q,
                    _ => unreachable!(),
                },
            )
            .unwrap();
        assert!(
            plan.to_string()
                .starts_with("Except (merge)\n  Sort\n    Project"),
            "{plan}"
        );
        assert_eq!(
            rows(
                &db,
                "SELECT computers.key FROM computers, consoles \
                 EXCEPT SELECT key FROM consoles"
            ),
            ["msx"]
        );
        run(&db, "CREATE TABLE pairs (other TEXT)").unwrap();
        assert_eq!(
            run(
                &db,
                "INSERT INTO pairs SELECT computers.key, consoles.key FROM computers, consoles \
                 WHERE computers.year = 1983"
            )
            .unwrap_err()
            .to_string(),
            "key 'msx' already exists"
        );
        assert_eq!(
            run(
                &db,
                "INSERT INTO pairs SELECT computers.key, consoles.key FROM computers, consoles \
                 WHERE consoles.key = 'nes'"
            )
            .unwrap(),
            Outcome::Inserted(2)
        );
    }

    fn plan_of(db: &Database, text: &str) -> String {
        let Statement::Query(q) = parse(text).unwrap() else {
            panic!("{text} isn't a query");
        };
        db.plan(&q)
            .unwrap()
            .to_string()
    }

    #[test]
    fn every_join_method_gives_the_products_answer() {
        let queries = [
            (
                "SELECT computers.key, makers.since FROM computers, makers \
                 WHERE computers.maker = makers.key",
                vec!["c64|1954", "msx|1977", "vic-20|1954"],
            ),
            (
                "SELECT makers.key, computers.key FROM makers, computers \
                 WHERE makers.key = computers.maker",
                vec!["ascii|msx", "commodore|c64", "commodore|vic-20"],
            ),
            (
                "SELECT computers.key, consoles.year FROM computers, consoles \
                 WHERE computers.key = consoles.key",
                vec!["c64|1990"],
            ),
            (
                "SELECT computers.key, consoles.key FROM computers, consoles \
                 WHERE computers.year = consoles.year",
                vec!["msx|nes"],
            ),
            (
                "SELECT a.key, b.key FROM computers a, consoles b WHERE a.maker = b.maker",
                // Two of each by commodore: every pair of them.
                vec![
                    "c64|amiga-cd32",
                    "c64|c64",
                    "vic-20|amiga-cd32",
                    "vic-20|c64",
                ],
            ),
        ];
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            fill(&Database::open(&store).unwrap());
            let db = Database::open(&store).unwrap();
            run(
                &db,
                "INSERT INTO computers VALUES ('vic-20', 'commodore', 1980)",
            )
            .unwrap();
            run(
                &db,
                "INSERT INTO consoles VALUES ('amiga-cd32', 'commodore', 1993)",
            )
            .unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            for (maker, since) in [("commodore", 1954), ("nintendo", 1889), ("ascii", 1977)] {
                run(
                    &db,
                    &format!("INSERT INTO makers VALUES ('{maker}', {since})"),
                )
                .unwrap();
            }
            for method in [
                None,
                Some(JoinMethod::Product),
                Some(JoinMethod::Lookup),
                Some(JoinMethod::Merge),
                Some(JoinMethod::Hash),
            ] {
                let db = match method {
                    None => Database::open(&store).unwrap(),
                    Some(m) => Database::open(&store)
                        .unwrap()
                        .with_join(m),
                };
                for (text, expected) in &queries {
                    let found = run(&db, text);
                    let no_key = text.contains("year = consoles.year") || text.contains("a.maker");
                    if method == Some(JoinMethod::Lookup) && no_key {
                        assert!(matches!(found, Err(Error::NoLookup)), "{text}");
                    } else {
                        assert_eq!(&rows(&db, text), expected, "{order:?} {method:?} {text}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_planner_picks_a_join_by_keys_and_order() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            let key_to_key = plan_of(
                &db,
                "SELECT * FROM computers, consoles WHERE computers.key = consoles.key",
            );
            let to_key = plan_of(
                &db,
                "SELECT * FROM computers, consoles WHERE computers.maker = consoles.key",
            );
            let no_key = plan_of(
                &db,
                "SELECT * FROM computers, consoles WHERE computers.maker = consoles.maker",
            );
            let literal = plan_of(
                &db,
                "SELECT * FROM computers, consoles WHERE computers.maker = 'ascii'",
            );
            match order {
                KeyOrder::Sorted => {
                    assert!(
                        key_to_key.starts_with("Join computers.key = consoles.key (merge)\n  From"),
                        "{key_to_key}"
                    );
                }
                KeyOrder::Hashed => {
                    assert!(
                        key_to_key.starts_with("Join computers.key = consoles.key (lookup)"),
                        "{key_to_key}"
                    );
                }
            }
            // No key, and neither side in order: a hash join sorts nothing.
            assert!(
                no_key.starts_with(
                    "Join computers.maker = consoles.maker (hash: computers into a hash table)"
                ),
                "{no_key}"
            );
            if order == KeyOrder::Hashed {
                assert!(
                    to_key.starts_with("Join computers.maker = consoles.key (lookup)"),
                    "{to_key}"
                );
            }
            // With many more consoles than computers, a get per computer
            // reads less than all the consoles, in either order.
            for i in 0..20 {
                run(
                    &db,
                    &format!("INSERT INTO consoles VALUES ('k{i:02}', 'nobody', 1990)"),
                )
                .unwrap();
            }
            for text in [
                "SELECT * FROM computers, consoles WHERE computers.key = consoles.key",
                "SELECT * FROM computers, consoles WHERE computers.maker = consoles.key",
            ] {
                let plan = plan_of(&db, text);
                assert!(
                    plan.contains("(lookup)") && plan.contains("Get computers."),
                    "{order:?}: {plan}"
                );
            }
            // A test against a literal goes below the product, into its table.
            assert!(
                literal.starts_with("Product")
                    && literal.contains("From computers (table 1)\n    Filter maker = 'ascii'"),
                "{literal}"
            );
        }
    }

    #[test]
    fn a_lookup_reads_one_table_and_the_matches() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        let db = Database::open(&store)
            .unwrap()
            .with_join(JoinMethod::Lookup);
        fill(&db);
        let Outcome::Rows(found) = run(
            &db,
            "SELECT * FROM computers, consoles WHERE computers.maker = consoles.key",
        )
        .unwrap() else {
            panic!("not a query");
        };
        assert!(
            found
                .rows
                .is_empty()
        );
        assert_eq!(
            found.visited, 2,
            "two computers, and two gets that find nothing"
        );
    }

    fn makers(db: &Database) {
        for text in [
            "CREATE TABLE makers (since INTEGER)",
            "CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)",
            "INSERT INTO makers VALUES ('commodore', 1954)",
            "INSERT INTO makers VALUES ('apple', 1976)",
            "INSERT INTO makers VALUES ('acorn', 1978)",
            "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
        ] {
            run(db, text).unwrap();
        }
    }

    #[test]
    fn foreign_keys_refuse_rows_that_name_nothing() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            makers(&db);
            for text in [
                "CREATE TABLE others (maker TEXT, year INTEGER)",
                "INSERT INTO others VALUES ('pet', 'commodore', 1977)",
                "INSERT INTO others VALUES ('zx-spectrum', 'sinclair', 1982)",
            ] {
                run(&db, text).unwrap();
            }
            assert!(
                rows(&db, "SELECT * FROM tables")
                    .contains(&"computers|2|maker text references makers, year integer".into())
            );
            let refused = [
                "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)",
                "UPDATE computers SET maker = 'sinclair' WHERE key = 'c64'",
                "DELETE FROM makers WHERE key = 'commodore'",
                "UPDATE makers SET key = 'cbm' WHERE key = 'commodore'",
                "INSERT INTO computers SELECT * FROM others",
            ];
            for text in refused {
                let e = run(&db, text).unwrap_err();
                assert!(
                    matches!(
                        e,
                        Error::UnknownReference { .. } | Error::StillReferenced { .. }
                    ),
                    "{text}: {e}"
                );
            }
            assert_eq!(
                run(&db, "DELETE FROM makers WHERE key = 'commodore'")
                    .unwrap_err()
                    .to_string(),
                "'commodore' in makers is still referenced by computers.maker"
            );
            assert_eq!(
                run(
                    &db,
                    "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)"
                )
                .unwrap_err()
                .to_string(),
                "computers.maker references makers, which has no key 'sinclair'"
            );
            // Nothing refused was written.
            assert_eq!(rows(&db, "SELECT * FROM computers"), ["c64|commodore|1982"]);
            assert_eq!(rows(&db, "SELECT key FROM makers").len(), 3);
            // What keeps every reference is allowed.
            for text in [
                "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                "UPDATE computers SET maker = 'acorn' WHERE key = 'c64'",
                "DELETE FROM makers WHERE key = 'commodore'",
                "UPDATE makers SET since = since + 1 WHERE key = 'apple'",
                "UPDATE computers SET year = 1978 WHERE key = 'apple-ii'",
                "DELETE FROM computers WHERE key = 'apple-ii'",
                "DELETE FROM makers WHERE key = 'apple'",
            ] {
                run(&db, text).unwrap_or_else(|e| panic!("{text}: {e}"));
            }
            assert_eq!(rows(&db, "SELECT * FROM computers"), ["c64|acorn|1982"]);
            assert_eq!(rows(&db, "SELECT * FROM makers"), ["acorn|1978"]);
        }
    }

    #[test]
    fn a_foreign_key_is_text_and_names_a_table() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Hashed);
        let db = Database::open(&store).unwrap();
        run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
        for (text, check) in [
            (
                "CREATE TABLE a (m INTEGER REFERENCES makers)",
                (|e: &Error| matches!(e, Error::ReferenceDomain { .. })) as fn(&Error) -> bool,
            ),
            ("CREATE TABLE a (m TEXT REFERENCES nobody)", |e| {
                matches!(e, Error::UnknownTable(_))
            }),
            ("CREATE TABLE a (m TEXT REFERENCES tables)", |e| {
                matches!(e, Error::ReadOnlyTable(_))
            }),
            ("CREATE TABLE a (m TEXT REFERENCES b)", |e| {
                matches!(e, Error::UnknownTable(_))
            }),
        ] {
            let e = run(&db, text).unwrap_err();
            assert!(check(&e), "{text}: {e}");
        }
    }

    /// Writers insert rows that name makers while another deletes those
    /// makers. With the referenced row touched, no row is left naming a
    /// maker that's gone.
    #[test]
    fn concurrent_deletes_leave_no_row_naming_nothing() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            run(&db, "CREATE TABLE computers (maker TEXT REFERENCES makers)").unwrap();
            for m in 0..20 {
                run(&db, &format!("INSERT INTO makers VALUES ('m{m}', {m})")).unwrap();
            }
            std::thread::scope(|s| {
                for t in 0..3 {
                    let db = &db;
                    s.spawn(move || {
                        for n in 0..40 {
                            let text = format!(
                                "INSERT INTO computers VALUES ('t{t}n{n}', 'm{}')",
                                (n * 7 + t) % 20
                            );
                            match run(db, &text) {
                                Ok(_) | Err(Error::UnknownReference { .. }) => {}
                                Err(e) => panic!("{text}: {e}"),
                            }
                        }
                    });
                }
                let db = &db;
                s.spawn(move || {
                    for m in 0..20 {
                        let text = format!("DELETE FROM makers WHERE key = 'm{m}'");
                        match run(db, &text) {
                            Ok(_) | Err(Error::StillReferenced { .. }) => {}
                            Err(e) => panic!("{text}: {e}"),
                        }
                    }
                });
            });
            let makers: HashSet<String> = rows(&db, "SELECT key FROM makers")
                .into_iter()
                .collect();
            for row in rows(&db, "SELECT maker FROM computers") {
                assert!(
                    makers.contains(&row),
                    "a computer names {row}, which is gone"
                );
            }
        }
    }

    const NOT_EXISTS: &str = "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS \
        (SELECT * FROM wanted w WHERE NOT EXISTS \
        (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))";
    const DIVIDE: &str = "SELECT maker, year FROM computers DIVIDE BY SELECT year FROM wanted";
    /// The algebra's π(R) − π((π(R) × S) − R), with subqueries in `FROM`.
    const ALGEBRA: &str = "SELECT maker FROM computers EXCEPT SELECT missing.maker FROM \
        (SELECT m.maker, w.year FROM (SELECT DISTINCT maker FROM computers) m, wanted w \
        EXCEPT SELECT maker, year FROM computers) missing";

    /// Division, both ways, agrees with the makers whose years include
    /// every wanted year, over many small random tables.
    #[test]
    fn division_and_double_not_exists_agree() {
        use std::hash::{BuildHasher, RandomState};
        let random = RandomState::new();
        for order in ORDERS {
            for round in 0..20u64 {
                let r = |n: u64| random.hash_one((round, n));
                let dir = TempDir::new();
                let store = open(&dir, order);
                let db = Database::open(&store).unwrap();
                run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)").unwrap();
                run(&db, "CREATE TABLE wanted (year INTEGER)").unwrap();
                let mut sold: BTreeSet<(String, i64)> = BTreeSet::new();
                for n in 0..(r(0) % 12) {
                    let maker = format!("m{}", r(100 + n) % 4);
                    let year = 1980 + (r(200 + n) % 4) as i64;
                    run(
                        &db,
                        &format!("INSERT INTO computers VALUES ('k{n}', '{maker}', {year})"),
                    )
                    .unwrap();
                    sold.insert((maker, year));
                }
                let mut wanted = BTreeSet::new();
                for n in 0..(r(1) % 3) {
                    let year = 1980 + (r(300 + n) % 4) as i64;
                    if wanted.insert(year) {
                        run(
                            &db,
                            &format!("INSERT INTO wanted VALUES ('y{year}', {year})"),
                        )
                        .unwrap();
                    }
                }
                let expected: Vec<String> = sold
                    .iter()
                    .map(|(m, _)| m.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .filter(|m| {
                        wanted
                            .iter()
                            .all(|y| sold.contains(&(m.clone(), *y)))
                    })
                    .collect();
                assert_eq!(rows(&db, DIVIDE), expected, "{order:?} {sold:?} {wanted:?}");
                assert_eq!(
                    rows(&db, NOT_EXISTS),
                    expected,
                    "{order:?} {sold:?} {wanted:?}"
                );
                assert_eq!(
                    rows(&db, ALGEBRA),
                    expected,
                    "{order:?} {sold:?} {wanted:?}"
                );
                // Variants of the division, against each subquery run per row.
                let per_row = Database::open(&store)
                    .unwrap()
                    .with_join(JoinMethod::Product);
                for text in [
                    "SELECT DISTINCT c.maker FROM computers c WHERE EXISTS \
                     (SELECT * FROM wanted w WHERE NOT EXISTS \
                     (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))",
                    "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS \
                     (SELECT w.year FROM wanted w WHERE w.year > 1980 AND NOT EXISTS \
                     (SELECT * FROM computers d WHERE d.year = w.year AND d.key <> 'k0' AND d.maker = c.maker))",
                    "SELECT c.key FROM computers c WHERE c.year < 1983 AND NOT EXISTS \
                     (SELECT * FROM wanted w WHERE NOT EXISTS \
                     (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))",
                ] {
                    let Statement::Query(q) = parse(text).unwrap() else {
                        unreachable!()
                    };
                    assert!(
                        db.plan(&q)
                            .unwrap()
                            .to_string()
                            .contains("division:"),
                        "{text}"
                    );
                    assert_eq!(rows(&db, text), rows(&per_row, text), "{order:?} {text}");
                }
            }
        }
    }

    #[test]
    fn a_subquery_in_from_is_a_table_with_no_key() {
        let queries = [
            "SELECT * FROM (SELECT maker, year FROM computers WHERE year > 1979) recent",
            "SELECT b.maker FROM (SELECT * FROM (SELECT maker FROM computers UNION SELECT maker FROM consoles) a) b",
            // An equality on its first attribute is no key: a lookup can
            // read makers, but never the subquery.
            "SELECT m.key, x.maker FROM makers m, (SELECT maker FROM computers) x WHERE x.maker = m.key",
            "SELECT x.maker, m.since FROM (SELECT maker FROM computers) x, makers m WHERE x.maker = m.key AND m.since < 1975",
            "SELECT key FROM makers WHERE EXISTS (SELECT * FROM (SELECT maker FROM computers) c WHERE c.maker = makers.key)",
            "SELECT key FROM makers WHERE NOT EXISTS (SELECT * FROM (SELECT maker, year FROM consoles) c WHERE c.maker = makers.key AND c.year > 1980)",
            "SELECT c.key, x.maker, m.since FROM computers c, (SELECT maker, year FROM consoles) x, makers m WHERE c.maker = x.maker AND x.maker = m.key",
            "SELECT x.maker FROM (SELECT maker FROM computers) AS x, (SELECT maker FROM consoles) AS y WHERE x.maker = y.maker",
            // One row by the time the subquery joins: a lookup would look
            // cheapest, if a subquery could be read by its first attribute.
            "SELECT c.key, x.year FROM computers c, makers m, (SELECT maker, year FROM consoles) x WHERE c.key = 'c64' AND c.maker = m.key AND m.key = x.maker",
        ];
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for text in [
                "CREATE TABLE makers (since INTEGER)",
                "CREATE TABLE computers (maker TEXT, year INTEGER)",
                "CREATE TABLE consoles (maker TEXT, year INTEGER)",
                "INSERT INTO makers VALUES ('apple', 1976)",
                "INSERT INTO makers VALUES ('atari', 1972)",
                "INSERT INTO makers VALUES ('commodore', 1954)",
                "INSERT INTO makers VALUES ('nintendo', 1889)",
                "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                "INSERT INTO computers VALUES ('mac', 'apple', 1984)",
                "INSERT INTO computers VALUES ('atari-800', 'atari', 1979)",
                "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
                "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)",
                "INSERT INTO consoles VALUES ('atari-2600', 'atari', 1977)",
                "INSERT INTO consoles VALUES ('nes', 'nintendo', 1983)",
                "INSERT INTO consoles VALUES ('c64gs', 'commodore', 1990)",
            ] {
                run(&db, text).unwrap();
            }
            let nested = Database::open(&store)
                .unwrap()
                .with_join(JoinMethod::Product);
            for method in [None, Some(JoinMethod::Hash), Some(JoinMethod::Merge)] {
                let db = match method {
                    None => Database::open(&store).unwrap(),
                    Some(m) => Database::open(&store)
                        .unwrap()
                        .with_join(m),
                };
                for text in queries {
                    let found = rows(&db, text);
                    assert!(!found.is_empty(), "{text}: no rows to compare");
                    assert_eq!(found, rows(&nested, text), "{order:?} {method:?}: {text}");
                    let Statement::Query(q) = parse(text).unwrap() else {
                        unreachable!()
                    };
                    let plan = db
                        .plan(&q)
                        .unwrap()
                        .to_string();
                    assert!(plan.contains("From (subquery) AS "), "{plan}");
                }
            }
            assert_eq!(
                rows(
                    &db,
                    "SELECT * FROM (SELECT maker FROM computers WHERE year = 1984) x"
                ),
                ["apple"]
            );
            // A lookup isn't possible on a subquery, so forcing one fails.
            let lookup = Database::open(&store)
                .unwrap()
                .with_join(JoinMethod::Lookup);
            assert!(matches!(run(&lookup, queries[7]), Err(Error::NoLookup)));
            assert!(matches!(
                run(&db, "SELECT * FROM (SELECT c.key, d.key FROM computers c, consoles d) x"),
                Err(Error::RepeatedAttribute(a)) if a == "key"
            ));
            assert!(matches!(
                run(
                    &db,
                    "SELECT * FROM (SELECT maker FROM computers) x, (SELECT maker FROM consoles) x"
                ),
                Err(Error::RepeatedSource(_))
            ));
            for bad in [
                "SELECT * FROM (SELECT maker FROM computers)",
                "SELECT * FROM (computers) x",
                "SELECT * FROM (SELECT maker FROM computers x",
            ] {
                assert!(parse(bad).is_err(), "{bad}");
            }
        }
    }

    #[test]
    fn subqueries_name_the_rows_around_them() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        let db = Database::open(&store).unwrap();
        fill(&db);
        // Computers whose key is also a console's.
        let both = "SELECT c.key FROM computers c WHERE EXISTS \
            (SELECT * FROM consoles k WHERE k.key = c.key)";
        assert_eq!(rows(&db, both), ["c64"]);
        let only = "SELECT c.key FROM computers c WHERE NOT EXISTS \
            (SELECT * FROM consoles k WHERE k.key = c.key)";
        assert_eq!(rows(&db, only), ["msx"]);
        // An unqualified name is the subquery's own first.
        let own = "SELECT key FROM computers WHERE EXISTS \
            (SELECT * FROM consoles WHERE year = 1983)";
        assert_eq!(rows(&db, own), ["c64", "msx"]);
        assert_eq!(
            rows(
                &db,
                "SELECT key FROM computers WHERE maker = 'ascii' AND year = 1983"
            ),
            ["msx"]
        );
        assert!(
            rows(
                &db,
                "SELECT key FROM computers WHERE maker = 'ascii' AND year = 1982"
            )
            .is_empty()
        );
        for (text, check) in [
            (
                "SELECT maker FROM computers DIVIDE BY SELECT year FROM consoles",
                (|e: &Error| matches!(e, Error::NotDivisible { .. })) as fn(&Error) -> bool,
            ),
            (
                "SELECT year FROM computers DIVIDE BY SELECT year FROM consoles",
                |e| matches!(e, Error::NotDivisible { .. }),
            ),
            ("SELECT key FROM computers WHERE NOT", |e| {
                matches!(e, Error::Parse(_))
            }),
            (
                "SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles WHERE x = 1)",
                |e| matches!(e, Error::NoSuchField(_)),
            ),
        ] {
            let e = run(&db, text).unwrap_err();
            assert!(check(&e), "{text}: {e}");
        }
    }

    /// Semi-joins and anti-joins give what running the subquery once per
    /// row gives, and read less.
    #[test]
    fn semi_joins_agree_with_subqueries_run_per_row() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            run(&db, "CREATE TABLE wanted (year INTEGER)").unwrap();
            run(&db, "INSERT INTO wanted VALUES ('a', 1982)").unwrap();
            let per_row = Database::open(&store)
                .unwrap()
                .with_join(JoinMethod::Product);
            let (by_key, not_by_key) = match order {
                KeyOrder::Sorted => ("semi-join by merge", "anti-join by merge"),
                KeyOrder::Hashed => ("semi-join by lookup", "anti-join by lookup"),
            };
            let queries = [
                // key = key: a lookup, or a merge when both are in key order.
                (
                    "SELECT c.key FROM computers c WHERE EXISTS \
                     (SELECT * FROM consoles k WHERE k.key = c.key)",
                    by_key,
                ),
                (
                    "SELECT c.key FROM computers c WHERE NOT EXISTS \
                     (SELECT * FROM consoles k WHERE k.key = c.key AND k.year = 1990)",
                    not_by_key,
                ),
                // A hash: the equality names something else.
                (
                    "SELECT c.key FROM computers c WHERE EXISTS \
                     (SELECT * FROM consoles k WHERE k.maker = c.maker)",
                    "hash semi-join",
                ),
                // Division: the middle subquery's only test is a hash
                // anti-join that names c.maker and w.year.
                (
                    "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS \
                     (SELECT * FROM wanted w WHERE NOT EXISTS \
                     (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))",
                    "division: every w.year among the d.year of each d.maker = c.maker, run once",
                ),
                // Not a division: the inner test is no equality, so the
                // middle runs once for each maker.
                (
                    "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS \
                     (SELECT * FROM wanted w WHERE NOT EXISTS \
                     (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year > w.year))",
                    "run once for each value of c.maker",
                ),
                // Not correlated at all: one run, then the same answer.
                (
                    "SELECT key FROM computers WHERE EXISTS \
                     (SELECT * FROM consoles WHERE year = 1983)",
                    "names no row around it: run once)",
                ),
                // A test of the row around it alone moves out.
                (
                    "SELECT c.key FROM computers c WHERE EXISTS \
                     (SELECT * FROM consoles k WHERE k.maker = c.maker AND c.year = 1983)",
                    "run once, only for rows with c.year = 1983",
                ),
                (
                    "SELECT c.key FROM computers c WHERE NOT EXISTS \
                     (SELECT * FROM consoles k WHERE c.year = 1983)",
                    "only for rows with c.year = 1983",
                ),
            ];
            for (text, method) in queries {
                assert!(
                    plan_of(&db, text).contains(method),
                    "{text}\n{}",
                    plan_of(&db, text)
                );
                assert_eq!(rows(&db, text), rows(&per_row, text), "{text}");
                let visited = |db: &Database| {
                    let Outcome::Rows(r) = run(db, text).unwrap() else {
                        unreachable!()
                    };
                    r.visited
                };
                assert!(visited(&db) <= visited(&per_row), "{text}");
            }
        }
    }

    /// A test on one table runs below the product, and reads less.
    #[test]
    fn tests_on_one_table_go_below_the_product() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            let as_written = Database::open(&store)
                .unwrap()
                .with_join(JoinMethod::Product);
            for (text, below) in [
                (
                    "SELECT a.key, b.key FROM computers a, computers b WHERE a.maker = 'ascii'",
                    "Filter maker = 'ascii'",
                ),
                (
                    "SELECT a.key, b.key FROM computers a, consoles b WHERE b.key = 'nes'",
                    "Get 'nes'",
                ),
                (
                    "SELECT a.key, b.year FROM computers a, consoles b \
                     WHERE a.maker = b.maker AND b.year = 1990",
                    "Filter year = 1990",
                ),
            ] {
                let plan = plan_of(&db, text);
                assert!(plan.contains(below), "{text}\n{plan}");
                assert_eq!(rows(&db, text), rows(&as_written, text), "{text}");
                let visited = |db: &Database| {
                    let Outcome::Rows(r) = run(db, text).unwrap() else {
                        unreachable!()
                    };
                    r.visited
                };
                assert!(visited(&db) < visited(&as_written), "{text}");
            }
        }
    }

    /// Comparisons beyond `=`, `NOT` and `OR` give what the same test in
    /// Rust gives.
    #[test]
    fn comparisons_not_and_or_agree_with_rust() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)").unwrap();
            let rows_in: Vec<(String, String, i64)> = (0..30)
                .map(|i| {
                    (
                        format!("k{i:02}"),
                        format!("m{}", i % 4),
                        1975 + (i * 7) % 12,
                    )
                })
                .collect();
            for (k, m, y) in &rows_in {
                run(
                    &db,
                    &format!("INSERT INTO computers VALUES ('{k}', '{m}', {y})"),
                )
                .unwrap();
            }
            type Pred = fn(&str, &str, i64) -> bool;
            let cases: [(&str, Pred); 9] = [
                ("year < 1980", |_, _, y| y < 1980),
                ("year <= 1980", |_, _, y| y <= 1980),
                ("year > 1983", |_, _, y| y > 1983),
                ("year >= 1983 AND maker <> 'm1'", |_, m, y| {
                    y >= 1983 && m != "m1"
                }),
                ("NOT year = 1982", |_, _, y| y != 1982),
                ("year NOT BETWEEN 1978 AND 1984", |_, _, y| {
                    !(1978..=1984).contains(&y)
                }),
                ("maker = 'm0' OR year = 1977", |_, m, y| {
                    m == "m0" || y == 1977
                }),
                (
                    "key < 'k10' AND (maker = 'm2' OR NOT year < 1981)",
                    |k, m, y| k < "k10" && (m == "m2" || y >= 1981),
                ),
                ("NOT (maker = 'm3' OR year > 1979)", |_, m, y| {
                    !(m == "m3" || y > 1979)
                }),
            ];
            for (condition, expected) in cases {
                let text = format!("SELECT key FROM computers WHERE {condition}");
                let mut want: Vec<String> = rows_in
                    .iter()
                    .filter(|(k, m, y)| expected(k, m, *y))
                    .map(|(k, _, _)| k.clone())
                    .collect();
                want.sort();
                assert_eq!(rows(&db, &text), want, "{text}");
            }
            // The oldest computers, as the calculus says it: none is older.
            let oldest = "SELECT t.key FROM computers t WHERE NOT EXISTS \
                (SELECT * FROM computers u WHERE u.year < t.year)";
            let first = rows_in
                .iter()
                .map(|(_, _, y)| *y)
                .min()
                .unwrap();
            let mut want: Vec<String> = rows_in
                .iter()
                .filter(|(_, _, y)| *y == first)
                .map(|(k, _, _)| k.clone())
                .collect();
            want.sort();
            assert_eq!(rows(&db, oldest), want);
            // Deletes take the new comparisons too.
            run(&db, "DELETE FROM computers WHERE year < 1980").unwrap();
            assert!(rows(&db, "SELECT key FROM computers WHERE year < 1980").is_empty());
        }
    }

    /// The index of a foreign key has one entry per row, whatever writes
    /// the rows, and a delete of a referenced row is refused with the index
    /// exactly when it is without it.
    #[test]
    fn the_index_of_a_foreign_key_follows_its_rows() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            makers(&db);
            let computers = db
                .table("computers")
                .unwrap();
            let entries = || {
                let prefix = encode_key(&[Datum::Integer(index_id(computers.id))]);
                let mut out: Vec<String> = store
                    .list_keys()
                    .unwrap()
                    .into_iter()
                    .filter(|k| k.starts_with(&prefix))
                    .map(|k| {
                        let parts = crate::key::decode_key(&k).unwrap();
                        format!("{}|{}", parts[2], parts[3])
                    })
                    .collect();
                out.sort();
                out
            };
            let named = || {
                let mut out = rows(&db, "SELECT maker, key FROM computers");
                out.sort();
                out
            };
            for text in [
                "INSERT INTO computers VALUES ('pet', 'commodore', 1977)",
                "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                "UPDATE computers SET maker = 'acorn' WHERE key = 'pet'",
                "UPDATE computers SET year = 1978 WHERE key = 'pet'",
                "UPDATE computers SET key = 'bbc-micro' WHERE key = 'pet'",
                "INSERT INTO computers VALUES ('mac', 'apple', 1984)",
                "DELETE FROM computers WHERE key = 'apple-ii'",
                "UPDATE computers SET maker = 'commodore' WHERE maker = 'apple'",
            ] {
                run(&db, text).unwrap();
                assert_eq!(entries(), named(), "{order:?}, after {text}");
            }
            let indexed = Database::open(&store).unwrap();
            let scanned = Database::open(&store)
                .unwrap()
                .without_reference_index();
            run(&db, "INSERT INTO makers VALUES ('sinclair', 1961)").unwrap();
            for maker in ["commodore", "acorn", "apple", "sinclair"] {
                let text = format!("SELECT key FROM computers WHERE maker = '{maker}'");
                let referenced = !rows(&db, &text).is_empty();
                let delete = format!("DELETE FROM makers WHERE key = '{maker}'");
                for db in [&scanned, &indexed] {
                    let outcome = run(db, &delete);
                    assert_eq!(
                        matches!(outcome, Err(Error::StillReferenced { .. })),
                        referenced,
                        "{order:?}: {delete}"
                    );
                    if !referenced {
                        run(db, &format!("INSERT INTO makers VALUES ('{maker}', 1)")).unwrap();
                    }
                }
            }
        }
    }

    /// Three tables or more, filled for the joins tests.
    fn fill_chain(db: &Database) {
        for text in [
            "CREATE TABLE countries (region TEXT)",
            "CREATE TABLE makers (country TEXT, since INTEGER)",
            "CREATE TABLE computers (maker TEXT, year INTEGER)",
            "CREATE TABLE games (computer TEXT, maker TEXT, year INTEGER)",
        ] {
            run(db, text).unwrap();
        }
        for (k, r) in [
            ("us", "america"),
            ("uk", "europe"),
            ("jp", "asia"),
            ("de", "europe"),
        ] {
            run(db, &format!("INSERT INTO countries VALUES ('{k}', '{r}')")).unwrap();
        }
        let countries = ["us", "uk", "jp", "de", "us", "jp"];
        for (i, c) in countries
            .iter()
            .enumerate()
        {
            run(
                db,
                &format!(
                    "INSERT INTO makers VALUES ('m{i}', '{c}', {})",
                    1950 + 5 * i
                ),
            )
            .unwrap();
        }
        for i in 0..20 {
            run(
                db,
                &format!(
                    "INSERT INTO computers VALUES ('c{i:02}', 'm{}', {})",
                    i % 6,
                    1977 + (i * 7) % 10
                ),
            )
            .unwrap();
        }
        for i in 0..36 {
            run(
                db,
                &format!(
                    "INSERT INTO games VALUES ('g{i:02}', 'c{:02}', 'm{}', {})",
                    (i * 7) % 20,
                    i % 4,
                    1980 + (i * 3) % 8
                ),
            )
            .unwrap();
        }
    }

    #[test]
    fn three_or_more_tables_join_in_any_order_to_the_same_rows() {
        let queries = [
            "SELECT * FROM games, computers, makers WHERE games.computer = computers.key AND computers.maker = makers.key",
            "SELECT * FROM makers, computers, games WHERE games.computer = computers.key AND computers.maker = makers.key AND games.maker = makers.key",
            "SELECT games.key, makers.country FROM makers, games, computers WHERE computers.key = games.computer AND makers.key = games.maker",
            "SELECT games.key FROM games, computers, makers WHERE games.computer = computers.key AND computers.maker = makers.key AND makers.key = 'm1'",
            "SELECT games.key, computers.year FROM games, computers, makers WHERE games.computer = computers.key AND computers.maker = makers.key AND computers.year > 1980 AND games.year = 1985",
            "SELECT * FROM computers, makers, countries WHERE computers.maker = makers.key",
            "SELECT games.key, countries.region FROM countries, games, computers, makers WHERE games.computer = computers.key AND computers.maker = makers.key AND makers.country = countries.key",
            "SELECT a.key, b.key, c.key FROM computers a, computers b, computers c WHERE a.maker = b.maker AND b.year = c.year AND a.key = 'c01'",
            "SELECT games.key, computers.key FROM games, computers, makers WHERE games.year = computers.year AND computers.maker = makers.key AND makers.country = 'jp'",
            "SELECT games.key FROM games, computers, makers WHERE games.computer = computers.key AND computers.maker = makers.key AND (makers.country = 'us' OR games.year < 1982) AND NOT computers.year = 1979",
            "SELECT key FROM countries WHERE EXISTS (SELECT * FROM games, computers, makers WHERE games.computer = computers.key AND computers.maker = makers.key AND makers.country = countries.key AND games.year = 1985)",
            "SELECT DISTINCT makers.country FROM makers, computers, games, countries WHERE computers.maker = makers.key AND games.computer = computers.key AND countries.region = 'europe' AND makers.country = countries.key",
        ];
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill_chain(&db);
            let nested = Database::open(&store)
                .unwrap()
                .with_join(JoinMethod::Product);
            for text in queries {
                let found = rows(&db, text);
                assert!(!found.is_empty(), "{text}: no rows to compare");
                assert_eq!(found, rows(&nested, text), "{order:?}: {text}");
            }
            // In a sorted store, starting from games, the biggest table,
            // costs more than starting from either of the others. In a hashed
            // one every scan reads the whole store, so one scan, of games,
            // and then gets cost least.
            let Statement::Query(q) = parse(queries[0]).unwrap() else {
                unreachable!()
            };
            let plan = db
                .plan(&q)
                .unwrap()
                .to_string();
            let games_first = plan.contains("Order games, computers, makers");
            assert_eq!(games_first, order == KeyOrder::Hashed, "{order:?}: {plan}");
            // With no equality to the others, countries comes last.
            let Statement::Query(q) = parse(queries[5]).unwrap() else {
                unreachable!()
            };
            let plan = db
                .plan(&q)
                .unwrap()
                .to_string();
            assert!(plan.contains(", countries ("), "{order:?}: {plan}");
            assert!(plan.contains("Product (each row so far with each row of countries)"));
        }
    }

    #[test]
    fn in_and_not_in_agree_with_rust_under_every_join() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)").unwrap();
            run(&db, "CREATE TABLE wanted (year INTEGER)").unwrap();
            let computers: Vec<(String, String, i64)> = (0..24)
                .map(|i| {
                    (
                        format!("k{i:02}"),
                        format!("m{}", i % 5),
                        1977 + (i * 5) % 9,
                    )
                })
                .collect();
            for (k, m, y) in &computers {
                run(
                    &db,
                    &format!("INSERT INTO computers VALUES ('{k}', '{m}', {y})"),
                )
                .unwrap();
            }
            let wanted = [1977, 1980, 1980, 1984];
            for (i, y) in wanted
                .iter()
                .enumerate()
            {
                run(&db, &format!("INSERT INTO wanted VALUES ('w{i}', {y})")).unwrap();
            }
            type Pred = Box<dyn Fn(&(String, String, i64)) -> bool>;
            let years_of = |m: &str| -> Vec<i64> {
                computers
                    .iter()
                    .filter(|c| c.1 != m)
                    .map(|c| c.2)
                    .collect()
            };
            let others: Vec<(String, Vec<i64>)> = (0..5)
                .map(|m| (format!("m{m}"), years_of(&format!("m{m}"))))
                .collect();
            let shared = others.clone();
            let cases: Vec<(&str, Pred)> = vec![
                (
                    "SELECT key FROM computers WHERE year IN (SELECT year FROM wanted)",
                    Box::new(move |c| wanted.contains(&c.2)),
                ),
                (
                    "SELECT key FROM computers WHERE year NOT IN (SELECT year FROM wanted)",
                    Box::new(move |c| !wanted.contains(&c.2)),
                ),
                (
                    "SELECT key FROM computers WHERE NOT year IN (SELECT year FROM wanted WHERE year > 1977)",
                    Box::new(|c| ![1980, 1984].contains(&c.2)),
                ),
                (
                    "SELECT key FROM computers WHERE year IN (1977, 1985) OR maker IN ('m1')",
                    Box::new(|c| [1977, 1985].contains(&c.2) || c.1 == "m1"),
                ),
                (
                    "SELECT key FROM computers WHERE year NOT IN (1977, 1985) AND maker NOT IN ('m1', 'm2')",
                    Box::new(|c| {
                        ![1977, 1985].contains(&c.2) && !["m1", "m2"].contains(&c.1.as_str())
                    }),
                ),
                (
                    "SELECT c.key FROM computers c WHERE c.year IN \
                     (SELECT d.year FROM computers d WHERE d.maker <> c.maker)",
                    Box::new(move |c| {
                        others
                            .iter()
                            .any(|(m, ys)| *m == c.1 && ys.contains(&c.2))
                    }),
                ),
                (
                    "SELECT c.key FROM computers c WHERE c.year NOT IN \
                     (SELECT d.year FROM computers d WHERE d.maker <> c.maker)",
                    Box::new(move |c| {
                        shared
                            .iter()
                            .any(|(m, ys)| *m == c.1 && !ys.contains(&c.2))
                    }),
                ),
            ];
            let methods = [
                None,
                Some(JoinMethod::Product),
                Some(JoinMethod::Lookup),
                Some(JoinMethod::Merge),
                Some(JoinMethod::Hash),
            ];
            for method in methods {
                let db = match method {
                    Some(m) => Database::open(&store)
                        .unwrap()
                        .with_join(m),
                    None => Database::open(&store).unwrap(),
                };
                for (text, expected) in &cases {
                    let mut want: Vec<String> = computers
                        .iter()
                        .filter(|c| expected(c))
                        .map(|c| {
                            c.0.clone()
                        })
                        .collect();
                    want.sort();
                    assert_eq!(rows(&db, text), want, "{text} with {method:?}");
                }
            }
            assert!(matches!(
                run(
                    &db,
                    "SELECT key FROM computers WHERE year IN (SELECT * FROM wanted)"
                ),
                Err(Error::NotOneAttribute(2))
            ));
            assert!(matches!(
                run(
                    &db,
                    "SELECT key FROM computers WHERE maker IN (SELECT year FROM wanted)"
                ),
                Err(Error::DifferentDomains { .. })
            ));
            assert!(matches!(
                run(&db, "SELECT key FROM computers WHERE year IN ('m1')"),
                Err(Error::Domain { .. })
            ));
        }
    }

    #[test]
    fn a_table_can_reference_itself() {
        for order in ORDERS {
            for indexed in [true, false] {
                let dir = TempDir::new();
                let store = open(&dir, order);
                let db = if indexed {
                    Database::open(&store).unwrap()
                } else {
                    Database::open(&store)
                        .unwrap()
                        .without_reference_index()
                };
                run(
                    &db,
                    "CREATE TABLE computers (maker TEXT, before TEXT REFERENCES computers)",
                )
                .unwrap();
                let insert = |key: &str, before: &str| {
                    run(
                        &db,
                        &format!("INSERT INTO computers VALUES ('{key}', 'apple', '{before}')"),
                    )
                };
                let delete =
                    |key: &str| run(&db, &format!("DELETE FROM computers WHERE key = '{key}'"));
                // The first names itself: there's no NULL to name nothing.
                insert("apple-i", "apple-i").unwrap();
                insert("apple-ii", "apple-i").unwrap();
                insert("apple-iii", "apple-ii").unwrap();
                assert!(matches!(
                    insert("mac", "lisa"),
                    Err(Error::UnknownReference { .. })
                ));
                assert!(matches!(
                    delete("apple-i"),
                    Err(Error::StillReferenced { .. })
                ));
                assert!(matches!(
                    delete("apple-ii"),
                    Err(Error::StillReferenced { .. })
                ));
                delete("apple-iii").unwrap();
                delete("apple-ii").unwrap();
                delete("apple-i").unwrap();
                // Two rows that name each other can't go, one at a time.
                insert("a", "a").unwrap();
                insert("b", "a").unwrap();
                run(&db, "UPDATE computers SET before = 'b' WHERE key = 'a'").unwrap();
                assert!(matches!(delete("a"), Err(Error::StillReferenced { .. })));
                assert!(matches!(delete("b"), Err(Error::StillReferenced { .. })));
                assert_eq!(
                    rows(&db, "SELECT key, before FROM computers"),
                    ["a|b", "b|a"]
                );
                // One update of every row: `c` comes to name `a`, which the
                // same batch writes.
                insert("c", "c").unwrap();
                run(
                    &db,
                    "UPDATE computers SET before = 'a' WHERE maker = 'apple'",
                )
                .unwrap();
                assert_eq!(
                    rows(&db, "SELECT key, before FROM computers"),
                    ["a|a", "b|a", "c|a"]
                );
                // One insert of rows that name each other, and one row that
                // names a row of neither.
                run(&db, "CREATE TABLE old (maker TEXT, before TEXT)").unwrap();
                run(&db, "INSERT INTO old VALUES ('x', 'apple', 'y')").unwrap();
                run(&db, "INSERT INTO old VALUES ('y', 'apple', 'y')").unwrap();
                run(&db, "INSERT INTO computers SELECT * FROM old").unwrap();
                assert_eq!(
                    rows(&db, "SELECT key, before FROM computers WHERE before = 'y'"),
                    ["x|y", "y|y"]
                );
                run(&db, "INSERT INTO old VALUES ('z', 'apple', 'w')").unwrap();
                assert!(matches!(
                    run(
                        &db,
                        "INSERT INTO computers SELECT * FROM old WHERE key = 'z'"
                    ),
                    Err(Error::UnknownReference { .. })
                ));
            }
        }
    }

    #[test]
    fn insert_select_can_name_the_attributes_it_fills() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            fill(&db);
            run(&db, "CREATE TABLE classics (year INTEGER, maker TEXT)").unwrap();
            let into =
                "INSERT INTO classics (key, maker, year) SELECT * FROM computers WHERE year = 1982";
            let Statement::InsertSelect(insert) = parse(into).unwrap() else {
                unreachable!()
            };
            let (_, plan) = db
                .plan_insert(&insert)
                .unwrap();
            assert!(
                plan.to_string()
                    .starts_with("Reorder to key, year, maker (the table's order)\n  ")
            );
            assert_eq!(run(&db, into).unwrap(), Outcome::Inserted(1));
            assert_eq!(rows(&db, "SELECT * FROM classics"), ["c64|1982|commodore"]);
            // The query's attributes can come in any order the list says.
            run(
                &db,
                "INSERT INTO classics (maker, key, year) SELECT maker, key, year FROM consoles WHERE year = 1983",
            )
            .unwrap();
            assert_eq!(
                rows(&db, "SELECT * FROM classics"),
                ["c64|1982|commodore", "nes|1983|nintendo"]
            );
            for (text, check) in [
                (
                    "INSERT INTO classics (key, maker) SELECT key, maker FROM computers",
                    (|e| matches!(e, Error::MissingAttribute(a) if a == "year"))
                        as fn(&Error) -> bool,
                ),
                (
                    "INSERT INTO classics (key, maker, maker) SELECT * FROM computers",
                    |e| matches!(e, Error::RepeatedAttribute(_)),
                ),
                (
                    "INSERT INTO classics (key, maker, price) SELECT * FROM computers",
                    |e| matches!(e, Error::NoSuchField(_)),
                ),
                (
                    "INSERT INTO classics (key, maker, year) SELECT key, maker FROM computers",
                    |e| matches!(e, Error::NotInsertCompatible { .. }),
                ),
                (
                    "INSERT INTO classics (key, year, maker) SELECT * FROM computers",
                    |e| matches!(e, Error::NotInsertCompatible { .. }),
                ),
            ] {
                let e = run(&db, text).unwrap_err();
                assert!(check(&e), "{text}: {e}");
            }
        }
    }

    #[test]
    fn an_insert_that_leaves_out_an_attribute_gives_it_its_default() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for text in [
                "CREATE TABLE computers (maker TEXT, year INTEGER DEFAULT 1980, price INTEGER DEFAULT 0)",
                "CREATE TABLE wanted (maker TEXT)",
                "INSERT INTO computers (key, maker) VALUES ('c64', 'commodore')",
                "INSERT INTO computers (maker, key, year) VALUES ('apple', 'apple-ii', 1977)",
                "INSERT INTO computers VALUES ('pet', 'commodore', 1977, 795)",
                "INSERT INTO wanted VALUES ('amiga', 'commodore')",
                "INSERT INTO computers (key, maker) SELECT key, maker FROM wanted",
            ] {
                run(&db, text).unwrap();
            }
            assert_eq!(
                rows(&db, "SELECT * FROM computers"),
                [
                    "amiga|commodore|1980|0",
                    "apple-ii|apple|1977|0",
                    "c64|commodore|1980|0",
                    "pet|commodore|1977|795"
                ]
            );
            // The defaults outlive a reopen: they're in the catalog.
            drop(db);
            let db = Database::open(&store).unwrap();
            let Statement::InsertSelect(i) =
                parse("INSERT INTO computers (key, maker) SELECT key, maker FROM wanted").unwrap()
            else {
                unreachable!()
            };
            let plan = db
                .plan_insert(&i)
                .unwrap()
                .1
                .to_string();
            assert!(
                plan.starts_with(
                    "Reorder to key, maker, year, price (the table's order, defaults year = 1980, price = 0)"
                ),
                "{plan}"
            );
            for (text, check) in [
                (
                    "INSERT INTO computers (key, year) VALUES ('x', 1)",
                    (|e| matches!(e, Error::MissingAttribute(a) if a == "maker"))
                        as fn(&Error) -> bool,
                ),
                (
                    "INSERT INTO computers (maker) VALUES ('x')",
                    |e| matches!(e, Error::MissingAttribute(a) if a == "key"),
                ),
                ("INSERT INTO computers (key, maker) VALUES ('x')", |e| {
                    matches!(e, Error::NotInsertCompatible { .. })
                }),
                (
                    "INSERT INTO computers (key, key, maker) VALUES ('x', 'y', 'z')",
                    |e| matches!(e, Error::RepeatedAttribute(_)),
                ),
                (
                    "INSERT INTO computers (key, maker, year) VALUES ('x', 'y', 'z')",
                    |e| matches!(e, Error::Domain { .. }),
                ),
                ("CREATE TABLE bad (year INTEGER DEFAULT 'soon')", |e| {
                    matches!(e, Error::Domain { .. })
                }),
                (
                    "CREATE TABLE bad (key TEXT DEFAULT 'k', year INTEGER)",
                    |e| matches!(e, Error::KeyDefault(_) | Error::RepeatedAttribute(_)),
                ),
            ] {
                let e = run(&db, text).unwrap_err();
                assert!(check(&e), "{text}: {e}");
            }
        }
    }

    #[test]
    fn every_literal_test_of_a_table_moves_below_the_product() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)").unwrap();
            for (k, since) in [("apple", 1976), ("atari", 1972), ("commodore", 1954)] {
                run(&db, &format!("INSERT INTO makers VALUES ('{k}', {since})")).unwrap();
            }
            for i in 0..30 {
                let maker = ["apple", "atari", "commodore"][i % 3];
                let year = 1977 + i % 9;
                run(
                    &db,
                    &format!("INSERT INTO computers VALUES ('k{i:02}', '{maker}', {year})"),
                )
                .unwrap();
            }
            let text = "SELECT c.key, m.since FROM computers c, makers m WHERE c.maker = m.key \
                        AND c.year >= 1980 AND c.maker <> 'atari' AND c.year < 1984 AND m.since < 1975";
            let planned = db
                .plan(&match parse(text).unwrap() {
                    Statement::Query(q) => q,
                    _ => unreachable!(),
                })
                .unwrap()
                .to_string();
            // All three of computers' tests in its leaf. makers' goes in its
            // own, or stays above the join when makers is looked up by key.
            let leaf_tests = planned
                .lines()
                .filter(|l| {
                    let l = l.trim_start();
                    l.starts_with("Filter year") || l.starts_with("Filter maker")
                })
                .count();
            assert_eq!(leaf_tests, 3, "{planned}");
            assert!(planned.contains("since < 1975"), "{planned}");
            let as_written = Database::open(&store)
                .unwrap()
                .with_join(JoinMethod::Product);
            assert_eq!(rows(&db, text), rows(&as_written, text));
            assert!(!rows(&db, text).is_empty());
        }
    }

    /// The entries of the index on attribute `i` of `table`, and what the
    /// rows say they should be, as (value, key) pairs.
    fn index_and_rows(
        db: &Database,
        store: &Engine,
        table: &str,
        i: usize,
    ) -> (Vec<String>, Vec<String>) {
        let table = db
            .table(table)
            .unwrap();
        let prefix = encode_key(&[
            Datum::Integer(index_id(table.id)),
            Datum::Integer(
                table
                    .schema
                    .id_of(i),
            ),
        ]);
        let mut entries: Vec<String> = store
            .list_keys()
            .unwrap()
            .into_iter()
            .filter(|k| k.starts_with(&prefix))
            .map(|k| {
                let parts = crate::key::decode_key(&k).unwrap();
                format!("{}|{}", parts[2], parts[3])
            })
            .collect();
        entries.sort();
        let Outcome::Rows(found) = run(db, &format!("SELECT * FROM {}", table.name)).unwrap()
        else {
            unreachable!()
        };
        let mut rows: Vec<String> = found
            .rows
            .iter()
            .map(|row| format!("{}|{}", row[i], row[0]))
            .collect();
        rows.sort();
        (entries, rows)
    }

    #[test]
    fn insert_select_checks_the_rows_its_query_read() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for text in [
                "CREATE TABLE computers (maker TEXT, year INTEGER)",
                "CREATE TABLE classics (maker TEXT, year INTEGER)",
                "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
                "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)",
                "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
            ] {
                run(&db, text).unwrap();
            }
            // Insert with `write` run once, between the query and the batch;
            // then what classics has, and empty it.
            let copy = |insert: &str, write: &str| -> Vec<String> {
                let Statement::InsertSelect(i) = parse(insert).unwrap() else {
                    unreachable!()
                };
                let (table, plan) = db
                    .plan_insert(&i)
                    .unwrap();
                let once = std::cell::Cell::new(true);
                db.insert_rows_with(&table, &plan, &|| {
                    if once.replace(false) {
                        run(&db, write).unwrap();
                    }
                })
                .unwrap();
                let found = rows(&db, "SELECT key, year FROM classics");
                for row in &found {
                    let key = row
                        .split('|')
                        .next()
                        .unwrap();
                    run(&db, &format!("DELETE FROM classics WHERE key = '{key}'")).unwrap();
                }
                found
            };
            let all = "INSERT INTO classics SELECT * FROM computers WHERE year = 1982";
            // A row read changes: the query runs again.
            assert_eq!(
                copy(all, "UPDATE computers SET year = 1983 WHERE key = 'c64'"),
                ["zx-spectrum|1982"]
            );
            // A row read that didn't match comes to.
            assert_eq!(
                copy(
                    all,
                    "UPDATE computers SET year = 1982 WHERE key = 'apple-ii'"
                ),
                ["apple-ii|1982", "zx-spectrum|1982"]
            );
            // A row read goes.
            assert_eq!(
                copy(all, "DELETE FROM computers WHERE key = 'zx-spectrum'"),
                ["apple-ii|1982"]
            );
            // An answer with no rows writes nothing: it's done when the query
            // ran, whatever comes after.
            assert_eq!(
                copy(
                    "INSERT INTO classics SELECT * FROM computers WHERE year = 1990",
                    "UPDATE computers SET year = 1990 WHERE key = 'c64'"
                ),
                Vec::<String>::new()
            );
            // A get that found nothing would find something now.
            assert_eq!(
                copy(
                    "INSERT INTO classics SELECT * FROM computers WHERE key = 'bbc-micro' \
                     UNION SELECT * FROM computers WHERE key = 'apple-ii'",
                    "INSERT INTO computers VALUES ('bbc-micro', 'acorn', 1981)"
                ),
                ["apple-ii|1982", "bbc-micro|1981"]
            );
            // A row that wasn't there to read isn't caught.
            assert_eq!(
                copy(all, "INSERT INTO computers VALUES ('ti-99', 'ti', 1982)"),
                ["apple-ii|1982"]
            );
        }
    }

    #[test]
    fn drop_index_takes_its_entries_and_the_planner_stops_reading_them() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            run(
                &db,
                "CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)",
            )
            .unwrap();
            run(&db, "INSERT INTO makers VALUES ('m0', 1950)").unwrap();
            for n in 0..100i64 {
                run(
                    &db,
                    &format!(
                        "INSERT INTO computers VALUES ('k{n:03}', 'm0', {})",
                        1970 + n % 30
                    ),
                )
                .unwrap();
            }
            run(&db, "CREATE INDEX ON computers (year)").unwrap();
            let plan = plan_of(&db, "SELECT key FROM computers WHERE year = 1982");
            assert_eq!(
                plan.contains("IndexScan"),
                order == KeyOrder::Sorted,
                "{plan}"
            );
            let stale = db
                .table("computers")
                .unwrap();
            assert!(matches!(
                run(&db, "DROP INDEX ON computers (year)").unwrap(),
                Outcome::IndexDropped { entries: 100, .. }
            ));
            assert_eq!(
                index_and_rows(&db, &store, "computers", 2).0,
                Vec::<String>::new()
            );
            assert!(
                rows(&db, "SELECT * FROM tables")
                    .contains(&"computers|2|maker text references makers, year integer".into())
            );
            let plan = plan_of(&db, "SELECT key FROM computers WHERE year = 1982");
            assert!(!plan.contains("IndexScan"), "{plan}");
            // A write planned while the index was there is planned again,
            // and writes no entry.
            let Statement::Insert(late) =
                parse("INSERT INTO computers VALUES ('late', 'm0', 1999)").unwrap()
            else {
                unreachable!()
            };
            assert!(matches!(
                table::insert_in(
                    &late.values,
                    &stale.schema,
                    db.extent(&stale),
                    &db.guard(&stale)
                        .unwrap()
                ),
                Err(Error::CatalogChanged(_))
            ));
            run(&db, "INSERT INTO computers VALUES ('late', 'm0', 1999)").unwrap();
            assert_eq!(
                index_and_rows(&db, &store, "computers", 2).0,
                Vec::<String>::new()
            );
            assert!(matches!(
                run(&db, "DROP INDEX ON computers (year)"),
                Err(Error::NoIndex(_))
            ));
            // A foreign key's entries stay, for its own checks.
            assert!(matches!(
                run(&db, "DROP INDEX ON computers (maker)"),
                Err(Error::ForeignKeyIndex(_))
            ));
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 1);
            assert_eq!(entries, rows_now);
            assert!(matches!(
                run(&db, "DELETE FROM makers WHERE key = 'm0'"),
                Err(Error::StillReferenced { .. })
            ));
            // And it can be built again.
            assert!(matches!(
                run(&db, "CREATE INDEX ON computers (year)").unwrap(),
                Outcome::Indexed { rows: 101, .. }
            ));
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_now);
        }
    }

    #[test]
    fn delete_and_update_find_their_rows_through_an_index() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)").unwrap();
            for n in 0..300i64 {
                run(
                    &db,
                    &format!(
                        "INSERT INTO computers VALUES ('k{n:03}', 'm', {})",
                        1970 + n % 30
                    ),
                )
                .unwrap();
            }
            run(&db, "CREATE INDEX ON computers (year)").unwrap();
            let sorted = order == KeyOrder::Sorted;
            // Ten rows a year: twenty entries and twenty gets through the
            // index, against 300 rows by scan.
            let Outcome::Updated(u) = run(
                &db,
                "UPDATE computers SET year = year + 1 WHERE year = 1982",
            )
            .unwrap() else {
                unreachable!()
            };
            assert_eq!(u.rows, 10);
            if sorted {
                assert_eq!(u.visited, 20);
            }
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_now);
            assert_eq!(
                rows(&db, "SELECT key FROM computers WHERE year = 1982").len(),
                0
            );
            assert_eq!(
                rows(&db, "SELECT key FROM computers WHERE year = 1983").len(),
                20
            );
            let Outcome::Deleted(d) = run(&db, "DELETE FROM computers WHERE year = 1983").unwrap()
            else {
                unreachable!()
            };
            assert_eq!(d.rows, 20);
            if sorted {
                assert_eq!(d.visited, 40);
            }
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_now);
            assert_eq!(rows_now.len(), 280);
            // A wide range is cheaper by scan.
            let Outcome::Deleted(d) = run(&db, "DELETE FROM computers WHERE year > 1975").unwrap()
            else {
                unreachable!()
            };
            if sorted {
                assert_eq!(d.visited, 280);
            }
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_now);
            assert_eq!(rows_now.len(), 60);
        }
    }

    #[test]
    fn alter_table_reads_old_rows_through_their_layout_or_rewrites_them() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            run(
                &db,
                "CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)",
            )
            .unwrap();
            run(&db, "INSERT INTO makers VALUES ('apple', 1976)").unwrap();
            run(&db, "INSERT INTO makers VALUES ('acorn', 1978)").unwrap();
            for n in 0..30i64 {
                let maker = if n % 2 == 0 { "apple" } else { "acorn" };
                run(
                    &db,
                    &format!(
                        "INSERT INTO computers VALUES ('k{n:02}', '{maker}', {})",
                        1970 + n
                    ),
                )
                .unwrap();
            }
            run(&db, "CREATE INDEX ON computers (year)").unwrap();
            let computers = db
                .table("computers")
                .unwrap();
            let k00 = db
                .extent(&computers)
                .key("k00");
            let before = store
                .get(&k00)
                .unwrap()
                .unwrap();
            // Lazily: the rows stay as they are, and read with the default.
            assert!(matches!(
                run(&db, "ALTER TABLE computers ADD price INTEGER DEFAULT 0").unwrap(),
                Outcome::Altered {
                    rewritten: None,
                    ..
                }
            ));
            assert_eq!(
                store
                    .get(&k00)
                    .unwrap()
                    .unwrap(),
                before
            );
            assert_eq!(
                rows(&db, "SELECT attributes FROM tables WHERE key = 'computers'"),
                [
                    "maker text id 1 references makers, year integer id 2 indexed, \
                  price integer id 3 default 0 layout 1 was 0 (1 text, 2 integer)"
                ]
            );
            assert_eq!(
                rows(&db, "SELECT key, price FROM computers WHERE key = 'k00'"),
                ["k00|0"]
            );
            // A write planned before the change finds the catalog changed.
            let Statement::Insert(late) =
                parse("INSERT INTO computers VALUES ('late', 'apple', 1999)").unwrap()
            else {
                unreachable!()
            };
            assert!(matches!(
                table::insert_in(
                    &late.values,
                    &computers.schema,
                    db.extent(&computers),
                    &db.guard(&computers)
                        .unwrap()
                ),
                Err(Error::CatalogChanged(_))
            ));
            run(
                &db,
                "INSERT INTO computers VALUES ('k30', 'apple', 2000, 1299)",
            )
            .unwrap();
            run(&db, "UPDATE computers SET price = 499 WHERE key = 'k01'").unwrap();
            assert_eq!(
                rows(&db, "SELECT key, price FROM computers WHERE price > 0"),
                ["k01|499", "k30|1299"]
            );
            // A rename changes only the catalog; the index stays.
            run(&db, "ALTER TABLE computers RENAME COLUMN year TO released").unwrap();
            assert_eq!(
                rows(&db, "SELECT key FROM computers WHERE released = 1982"),
                ["k12"]
            );
            let plan = plan_of(&db, "SELECT key FROM computers WHERE released = 1982");
            assert_eq!(
                plan.contains("IndexScan"),
                order == KeyOrder::Sorted,
                "{plan}"
            );
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_now);
            // A change of domain converts every value, old rows' too.
            run(&db, "ALTER TABLE computers ALTER price TYPE TEXT").unwrap();
            assert_eq!(
                rows(&db, "SELECT key, price FROM computers WHERE price <> '0'"),
                ["k01|499", "k30|1299"]
            );
            run(&db, "UPDATE computers SET price = 'n/a' WHERE key = 'k02'").unwrap();
            assert!(matches!(
                run(&db, "ALTER TABLE computers ALTER price TYPE INTEGER"),
                Err(Error::Domain { .. })
            ));
            // An indexed attribute's index is built again, in the new domain.
            run(&db, "ALTER TABLE computers ALTER released TYPE TEXT").unwrap();
            assert_eq!(
                rows(&db, "SELECT key FROM computers WHERE released = '1982'"),
                ["k12"]
            );
            let plan = plan_of(&db, "SELECT key FROM computers WHERE released = '1982'");
            assert_eq!(
                plan.contains("IndexScan"),
                order == KeyOrder::Sorted,
                "{plan}"
            );
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_now);
            assert!(matches!(
                run(&db, "ALTER TABLE computers ALTER maker TYPE INTEGER"),
                Err(Error::ForeignKeyType(_))
            ));
            // And back, which builds it once more.
            run(&db, "ALTER TABLE computers ALTER released TYPE INTEGER").unwrap();
            assert_eq!(
                rows(&db, "SELECT key FROM computers WHERE released = 1982"),
                ["k12"]
            );
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_now);
            // Dropping a foreign key takes its entries, and the constraint.
            let maker = encode_key(&[Datum::Integer(index_id(computers.id)), Datum::Integer(1)]);
            run(&db, "ALTER TABLE computers DROP maker").unwrap();
            assert!(
                !store
                    .list_keys()
                    .unwrap()
                    .iter()
                    .any(|k| k.starts_with(&maker))
            );
            run(&db, "DELETE FROM makers WHERE key = 'apple'").unwrap();
            // The index on released is attribute 1 now, and its entries,
            // named by id, are all still there.
            let table = db
                .table("computers")
                .unwrap();
            assert_eq!(table.indexed, [1]);
            let (entries, rows_now) = index_and_rows(&db, &store, "computers", 1);
            assert_eq!(entries, rows_now);
            assert_eq!(rows_now.len(), 31);
            assert_eq!(
                rows(
                    &db,
                    "SELECT key FROM computers WHERE released BETWEEN 1981 AND 1982"
                ),
                ["k11", "k12"]
            );
            // Rewritten: every row in the layout of now, and the catalog
            // forgets the others.
            let Outcome::Altered { rewritten, .. } = run(
                &db,
                "ALTER TABLE computers ADD colour TEXT DEFAULT 'beige' REWRITE",
            )
            .unwrap() else {
                unreachable!()
            };
            assert_eq!(rewritten, Some(31));
            let text = rows(&db, "SELECT attributes FROM tables WHERE key = 'computers'");
            assert!(!text[0].contains(" was "), "{text:?}");
            assert_eq!(
                rows(
                    &db,
                    "SELECT key, released, price, colour FROM computers WHERE key = 'k01'"
                ),
                ["k01|1971|499|beige"]
            );
            let Outcome::Altered { rewritten, .. } =
                run(&db, "ALTER TABLE computers DROP colour REWRITE").unwrap()
            else {
                unreachable!()
            };
            assert_eq!(rewritten, Some(31));
            // It all reads the same from a new handle.
            let again = Database::open(&store).unwrap();
            assert_eq!(
                rows(&again, "SELECT * FROM computers WHERE key = 'k02'"),
                ["k02|1972|n/a"]
            );
            for (text, refused) in [
                ("ALTER TABLE computers DROP key", "key"),
                ("ALTER TABLE computers RENAME price TO released", "repeat"),
                (
                    "ALTER TABLE computers ADD price INTEGER DEFAULT 1",
                    "repeat",
                ),
                (
                    "ALTER TABLE computers ADD extra INTEGER DEFAULT 'x'",
                    "domain",
                ),
            ] {
                let e = run(&db, text).unwrap_err();
                let ok = match refused {
                    "key" => matches!(e, Error::KeyAltered(_)),
                    "repeat" => matches!(e, Error::RepeatedAttribute(_)),
                    _ => matches!(e, Error::Domain { .. }),
                };
                assert!(ok, "{text}: {e}");
            }
            run(&db, "ALTER TABLE computers DROP price").unwrap();
            assert!(matches!(
                run(&db, "ALTER TABLE computers DROP released"),
                Err(Error::LastAttribute(_))
            ));
        }
    }

    #[test]
    fn a_rewrite_while_rows_change_leaves_every_row_in_the_new_layout() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE computers (year INTEGER)").unwrap();
            const N: i64 = 3000;
            for n in 0..N {
                run(
                    &db,
                    &format!("INSERT INTO computers VALUES ('k{n:04}', {n})"),
                )
                .unwrap();
            }
            let stop = std::sync::atomic::AtomicBool::new(false);
            let changed = std::thread::scope(|s| {
                let updater = s.spawn(|| {
                    let mut changed = std::collections::BTreeMap::new();
                    let mut n = 0i64;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let k = (n * 7919) % N;
                        run(
                            &db,
                            &format!("UPDATE computers SET year = {} WHERE key = 'k{k:04}'", -n),
                        )
                        .unwrap();
                        changed.insert(k, -n);
                        n += 1;
                    }
                    changed
                });
                run(
                    &db,
                    "ALTER TABLE computers ADD colour TEXT DEFAULT 'beige' REWRITE",
                )
                .unwrap();
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                updater
                    .join()
                    .unwrap()
            });
            let table = db
                .table("computers")
                .unwrap();
            let current = table
                .schema
                .history
                .as_ref()
                .unwrap()
                .current;
            assert!(
                table
                    .schema
                    .history
                    .as_ref()
                    .unwrap()
                    .earlier
                    .is_empty()
            );
            for stored in db
                .stored_keys(table.id)
                .unwrap()
            {
                let value = store
                    .get(&stored)
                    .unwrap()
                    .unwrap();
                assert_eq!(Schema::layout_of(&value), current);
            }
            let found = rows(&db, "SELECT key, year, colour FROM computers");
            assert_eq!(found.len(), N as usize);
            for (n, row) in found
                .iter()
                .enumerate()
            {
                let year = changed
                    .get(&(n as i64))
                    .copied()
                    .unwrap_or(n as i64);
                assert_eq!(row, &format!("k{n:04}|{year}|beige"));
            }
        }
    }

    #[test]
    fn a_where_can_compare_expressions() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for text in [
                "CREATE TABLE computers (maker TEXT, year INTEGER)",
                "CREATE TABLE makers (since INTEGER)",
                "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
                "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)",
                "INSERT INTO computers VALUES ('amiga', 'commodore', 1985)",
                "INSERT INTO makers VALUES ('apple', 1976)",
                "INSERT INTO makers VALUES ('commodore', 1954)",
                "INSERT INTO makers VALUES ('sinclair', 1961)",
            ] {
                run(&db, text).unwrap();
            }
            for (query, expected) in [
                (
                    "SELECT key FROM computers WHERE year % 2 = 1",
                    vec!["amiga", "apple-ii"],
                ),
                (
                    "SELECT key FROM computers WHERE length(key) < 5",
                    vec!["c64"],
                ),
                (
                    "SELECT key FROM computers WHERE (year + 3) * 2 = 3970",
                    vec!["c64", "zx-spectrum"],
                ),
                (
                    "SELECT key FROM computers WHERE NOT year - 1980 > 2",
                    vec!["apple-ii", "c64", "zx-spectrum"],
                ),
                (
                    "SELECT key FROM computers WHERE upper(maker) = 'APPLE' OR year > 1984",
                    vec!["amiga", "apple-ii"],
                ),
                (
                    "SELECT key FROM computers WHERE year BETWEEN 1900 + 80 AND 1990 - 6",
                    vec!["c64", "zx-spectrum"],
                ),
                (
                    "SELECT key FROM computers WHERE 1982 = year",
                    vec!["c64", "zx-spectrum"],
                ),
                (
                    "SELECT c.key FROM computers c, makers m WHERE c.maker = m.key AND c.year - m.since > 25",
                    vec!["amiga", "c64"],
                ),
                (
                    "SELECT key FROM makers m WHERE EXISTS \
                     (SELECT * FROM computers c WHERE c.maker = m.key AND c.year < m.since + 2)",
                    vec!["apple"],
                ),
                (
                    "SELECT key FROM computers WHERE CASE WHEN maker = 'commodore' THEN year ELSE 0 END > 1983",
                    vec!["amiga"],
                ),
            ] {
                assert_eq!(rows(&db, query), expected, "{query}");
            }
            let plan = plan_of(&db, "SELECT key FROM computers WHERE year % 2 = 1");
            assert!(plan.contains("year % 2 = 1"), "{plan}");
            assert!(matches!(
                run(
                    &db,
                    "SELECT key FROM computers WHERE year / (year - 1977) > 0"
                ),
                Err(Error::Arithmetic(_))
            ));
            assert!(matches!(
                run(&db, "SELECT key FROM computers WHERE year + maker = 1"),
                Err(Error::Expression(_))
            ));
            // DELETE and UPDATE: an attribute against a literal still finds
            // the rows; the rest is tested on each.
            let Statement::Update(u) =
                parse("UPDATE computers SET year = year * 10 WHERE key = 'c64' AND year % 2 = 0")
                    .unwrap()
            else {
                unreachable!()
            };
            let plan = db
                .plan_update(&u)
                .unwrap()
                .1
                .to_string();
            assert!(plan.contains("Filter year % 2 = 0"), "{plan}");
            assert!(plan.contains("Get 'c64'"), "{plan}");
            run(
                &db,
                "UPDATE computers SET year = year * 10 WHERE key = 'c64' AND year % 2 = 0",
            )
            .unwrap();
            run(
                &db,
                "UPDATE computers SET year = year + 1 WHERE length(maker) = 8",
            )
            .unwrap();
            run(&db, "DELETE FROM computers WHERE year - 1980 = 5").unwrap();
            assert_eq!(
                rows(&db, "SELECT key, year FROM computers"),
                vec!["apple-ii|1977", "c64|19820", "zx-spectrum|1983"]
            );
            assert!(matches!(
                run(&db, "DELETE FROM computers WHERE year / (year - 1977) = 1"),
                Err(Error::Arithmetic(_))
            ));
            assert_eq!(rows(&db, "SELECT key FROM computers").len(), 3);
        }
    }

    #[test]
    fn a_select_list_can_compute() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for text in [
                "CREATE TABLE computers (maker TEXT, year INTEGER)",
                "CREATE TABLE makers (since INTEGER)",
                "CREATE TABLE ages (maker TEXT, age INTEGER)",
                "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
                "INSERT INTO makers VALUES ('apple', 1976)",
                "INSERT INTO makers VALUES ('commodore', 1954)",
            ] {
                run(&db, text).unwrap();
            }
            assert_eq!(
                rows(
                    &db,
                    "SELECT key, year + 1 AS next, upper(maker) FROM computers"
                ),
                vec!["apple-ii|1978|APPLE", "c64|1983|COMMODORE"]
            );
            let Outcome::Rows(found) =
                run(&db, "SELECT year * 2, maker AS who FROM computers").unwrap()
            else {
                unreachable!()
            };
            assert_eq!(found.columns, ["year * 2", "who"]);
            assert_eq!(
                rows(
                    &db,
                    "SELECT c.key, c.year - m.since AS after FROM computers c, makers m \
                     WHERE c.maker = m.key"
                ),
                vec!["apple-ii|1", "c64|28"]
            );
            assert_eq!(
                rows(&db, "SELECT DISTINCT year % 2 AS odd FROM computers"),
                vec!["0", "1"]
            );
            // An answer with computed attributes is a relation like any
            // other: it can be inserted, and read as a table.
            run(
                &db,
                "INSERT INTO ages SELECT c.key, c.maker, c.year - m.since FROM computers c, makers m \
                 WHERE c.maker = m.key",
            )
            .unwrap();
            assert_eq!(
                rows(&db, "SELECT key, age FROM ages WHERE age > 10"),
                vec!["c64|28"]
            );
            assert_eq!(
                rows(
                    &db,
                    "SELECT a.next FROM (SELECT year + 1 AS next FROM computers) AS a WHERE a.next > 1980"
                ),
                vec!["1983"]
            );
            // IN compares the computed value with the attribute around it.
            assert_eq!(
                rows(
                    &db,
                    "SELECT key FROM computers WHERE year IN (SELECT since + 6 FROM makers)"
                ),
                vec!["c64"]
            );
            assert_eq!(
                rows(
                    &db,
                    "SELECT key FROM computers WHERE year NOT IN (SELECT since + 6 FROM makers)"
                ),
                vec!["apple-ii"]
            );
            assert_eq!(
                rows(
                    &db,
                    "SELECT key FROM makers WHERE key IN (SELECT lower(maker) FROM computers)"
                ),
                vec!["apple", "commodore"]
            );
            assert!(matches!(
                run(
                    &db,
                    "SELECT key FROM computers WHERE year IN (SELECT upper(key) FROM makers)"
                ),
                Err(Error::DifferentDomains { .. })
            ));
            assert!(matches!(
                run(
                    &db,
                    "SELECT key FROM computers WHERE year IN (SELECT since, since + 1 FROM makers)"
                ),
                Err(Error::NotOneAttribute(2))
            ));
            let plan = plan_of(&db, "SELECT year + 1 AS next FROM computers");
            assert!(plan.starts_with("Project year + 1 AS next"), "{plan}");
            assert!(matches!(
                run(&db, "SELECT year / (year - 1977) FROM computers"),
                Err(Error::Arithmetic(_))
            ));
            assert!(matches!(
                run(&db, "SELECT year || maker FROM computers"),
                Err(Error::Expression(_))
            ));
        }
    }

    #[test]
    fn a_renamed_table_keeps_its_rows_indexes_and_the_foreign_keys_to_it() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for text in [
                "CREATE TABLE makers (since INTEGER INDEXED)",
                "CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)",
                "CREATE TABLE lines (parent TEXT REFERENCES lines)",
                "INSERT INTO makers VALUES ('apple', 1976)",
                "INSERT INTO makers VALUES ('commodore', 1954)",
                "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
                "INSERT INTO lines VALUES ('pet', 'pet')",
            ] {
                run(&db, text).unwrap();
            }
            let before = plan_of(&db, "SELECT key FROM makers WHERE since < 1960");
            assert!(matches!(
                run(&db, "ALTER TABLE makers RENAME TO companies").unwrap(),
                Outcome::Altered { table, rewritten: None } if table == "companies"
            ));
            run(&db, "ALTER TABLE lines RENAME TO families").unwrap();
            assert!(matches!(
                run(&db, "SELECT * FROM makers"),
                Err(Error::UnknownTable(_))
            ));
            assert_eq!(
                rows(&db, "SELECT key FROM companies WHERE since < 1960"),
                ["commodore"]
            );
            // The same plan: the index is under the table's id.
            assert_eq!(
                plan_of(&db, "SELECT key FROM companies WHERE since < 1960"),
                before.replace("makers", "companies")
            );
            assert_eq!(
                rows(&db, "SELECT key FROM companies WHERE since > 1960"),
                ["apple"]
            );
            assert_eq!(rows(&db, "SELECT key FROM families"), ["pet"]);
            // The foreign keys name the new table, the one to itself too.
            assert!(matches!(
                run(&db, "INSERT INTO computers VALUES ('vic-20', 'atari', 1980)"),
                Err(Error::UnknownReference { table, .. }) if table == "companies"
            ));
            assert!(matches!(
                run(&db, "DELETE FROM companies WHERE key = 'commodore'"),
                Err(Error::StillReferenced { .. })
            ));
            run(&db, "INSERT INTO families VALUES ('vic', 'pet')").unwrap();
            assert!(matches!(
                run(&db, "ALTER TABLE companies RENAME TO computers"),
                Err(Error::TableExists(_))
            ));
            assert!(run(&db, "ALTER TABLE tables RENAME TO c").is_err());
            assert!(matches!(
                run(&db, "ALTER TABLE companies RENAME TO tables"),
                Err(Error::TableExists(_))
            ));
            // It's all in the catalog.
            drop(db);
            let db = Database::open(&store).unwrap();
            assert_eq!(
                rows(
                    &db,
                    "SELECT c.key, m.since FROM computers c, companies m WHERE c.maker = m.key"
                ),
                ["c64|1954"]
            );
            assert_eq!(
                rows(
                    &db,
                    "SELECT key, attributes FROM tables WHERE key = 'computers'"
                ),
                ["computers|maker text references companies, year integer"]
            );
        }
    }

    #[test]
    fn an_empty_table_can_add_a_foreign_key_whose_default_names_no_row() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            run(&db, "INSERT INTO makers VALUES ('apple', 1976)").unwrap();
            run(&db, "CREATE TABLE consoles (since INTEGER)").unwrap();
            // No row takes the default, so it needn't name a maker.
            run(
                &db,
                "ALTER TABLE consoles ADD maker TEXT DEFAULT 'none' REFERENCES makers",
            )
            .unwrap();
            let catalog = rows(&db, "SELECT attributes FROM tables WHERE key = 'consoles'");
            assert!(
                catalog[0].contains("maker text id 2 default 'none' references makers")
                    && !catalog[0].contains("altering"),
                "{catalog:?}"
            );
            // A row that would take it is refused, as any row naming no maker.
            assert!(matches!(
                run(&db, "INSERT INTO consoles (key, since) VALUES ('vcs', 1977)"),
                Err(Error::UnknownReference { key, .. }) if key == "none"
            ));
            run(&db, "INSERT INTO consoles VALUES ('pippin', 1996, 'apple')").unwrap();
            assert_eq!(
                rows(&db, "SELECT key, maker FROM consoles"),
                ["pippin|apple"]
            );
            // A table with rows still needs a default that names a row.
            assert!(matches!(
                run(&db, "ALTER TABLE consoles ADD seller TEXT DEFAULT 'none' REFERENCES makers"),
                Err(Error::UnknownReference { key, .. }) if key == "none"
            ));
            // A mark an ALTER left: inserts wait, then fail; any ALTER of
            // the table takes it off.
            let mut marked = db
                .table("consoles")
                .unwrap();
            marked.altering = true;
            store
                .write_batch(vec![
                    db.catalog_row(&marked)
                        .unwrap(),
                ])
                .wait()
                .unwrap();
            assert!(matches!(
                run(&db, "INSERT INTO consoles VALUES ('jaguar', 1993, 'apple')"),
                Err(Error::BeingAltered(t)) if t == "consoles"
            ));
            run(&db, "ALTER TABLE consoles ALTER since TYPE INTEGER").unwrap();
            run(&db, "INSERT INTO consoles VALUES ('jaguar', 1993, 'apple')").unwrap();
            // An insert racing the ALTER: either it goes in first, and the
            // ALTER finds a row and refuses the default, or it comes after
            // and takes the default, and is refused. Never both in.
            for round in 0..20 {
                let table = format!("race{round}");
                run(&db, &format!("CREATE TABLE {table} (since INTEGER)")).unwrap();
                let (inserted, altered) = std::thread::scope(|s| {
                    let inserter = s.spawn(|| {
                        run(
                            &db,
                            &format!("INSERT INTO {table} (key, since) VALUES ('r', 1980)"),
                        )
                    });
                    let altered = run(
                        &db,
                        &format!(
                            "ALTER TABLE {table} ADD maker TEXT DEFAULT 'none' REFERENCES makers"
                        ),
                    );
                    (
                        inserter
                            .join()
                            .unwrap(),
                        altered,
                    )
                });
                assert!(
                    inserted.is_err() || altered.is_err(),
                    "{inserted:?} {altered:?}"
                );
                if altered.is_ok() {
                    assert!(rows(&db, &format!("SELECT key FROM {table}")).is_empty());
                }
            }
        }
    }

    #[test]
    fn an_added_attribute_can_be_indexed_or_a_foreign_key() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            run(&db, "CREATE TABLE computers (year INTEGER)").unwrap();
            run(&db, "INSERT INTO makers VALUES ('commodore', 1954)").unwrap();
            run(&db, "INSERT INTO makers VALUES ('apple', 1976)").unwrap();
            for n in 0..50 {
                run(
                    &db,
                    &format!(
                        "INSERT INTO computers VALUES ('m{n:02}', {})",
                        1970 + n % 20
                    ),
                )
                .unwrap();
            }
            // An index on a new attribute holds every row's default.
            run(
                &db,
                "ALTER TABLE computers ADD price INTEGER DEFAULT 0 INDEXED",
            )
            .unwrap();
            run(&db, "UPDATE computers SET price = 999 WHERE key = 'm07'").unwrap();
            assert_eq!(
                rows(&db, "SELECT key FROM computers WHERE price = 999"),
                ["m07"]
            );
            assert_eq!(
                rows(&db, "SELECT key FROM computers WHERE price = 0").len(),
                49
            );
            if order == KeyOrder::Sorted {
                let plan = plan_of(&db, "SELECT key FROM computers WHERE price = 999");
                assert!(plan.contains("IndexScan price"), "{plan}");
            }
            // A foreign key's default has to name a row: every row gets it.
            assert!(matches!(
                run(&db, "ALTER TABLE computers ADD maker TEXT DEFAULT 'atari' REFERENCES makers"),
                Err(Error::UnknownReference { key, .. }) if key == "atari"
            ));
            assert!(matches!(
                run(
                    &db,
                    "ALTER TABLE computers ADD maker INTEGER DEFAULT 1 REFERENCES makers"
                ),
                Err(Error::ReferenceDomain { .. })
            ));
            assert!(matches!(
                run(
                    &db,
                    "ALTER TABLE computers ADD maker TEXT DEFAULT 'apple' REFERENCES consoles"
                ),
                Err(Error::UnknownTable(_))
            ));
            run(
                &db,
                "ALTER TABLE computers ADD maker TEXT DEFAULT 'commodore' REFERENCES makers",
            )
            .unwrap();
            let catalog = rows(&db, "SELECT attributes FROM tables WHERE key = 'computers'");
            assert!(
                catalog[0].contains("price integer id 2 default 0 indexed")
                    && catalog[0].contains("maker text id 3 default 'commodore' references makers"),
                "{catalog:?}"
            );
            assert!(matches!(
                run(&db, "DELETE FROM makers WHERE key = 'commodore'"),
                Err(Error::StillReferenced { .. })
            ));
            assert!(matches!(
                run(
                    &db,
                    "INSERT INTO computers VALUES ('vic', 1980, 0, 'atari')"
                ),
                Err(Error::UnknownReference { .. })
            ));
            run(
                &db,
                "UPDATE computers SET maker = 'apple' WHERE year < 1990",
            )
            .unwrap();
            assert!(matches!(
                run(&db, "DELETE FROM makers WHERE key = 'apple'"),
                Err(Error::StillReferenced { .. })
            ));
            run(
                &db,
                "UPDATE computers SET maker = 'apple' WHERE year >= 1980",
            )
            .unwrap();
            // No row names commodore now: it can go.
            run(&db, "DELETE FROM makers WHERE key = 'commodore'").unwrap();
            // ON DELETE CASCADE, on a table that references itself.
            run(&db, "CREATE TABLE lines (since INTEGER)").unwrap();
            run(&db, "INSERT INTO lines VALUES ('pet', 1977)").unwrap();
            run(&db, "INSERT INTO lines VALUES ('cbm', 1980)").unwrap();
            run(
                &db,
                "ALTER TABLE lines ADD parent TEXT DEFAULT 'pet' REFERENCES lines ON DELETE CASCADE",
            )
            .unwrap();
            run(&db, "DELETE FROM lines WHERE key = 'pet'").unwrap();
            assert!(rows(&db, "SELECT key FROM lines").is_empty());
            drop(db);
            let db = Database::open(&store).unwrap();
            assert!(matches!(
                run(&db, "DELETE FROM makers WHERE key = 'apple'"),
                Err(Error::StillReferenced { .. })
            ));
        }
    }

    #[test]
    fn create_index_is_recorded_kept_and_used() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
            run(
                &db,
                "CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)",
            )
            .unwrap();
            for m in 0..5 {
                run(
                    &db,
                    &format!("INSERT INTO makers VALUES ('m{m}', {})", 1950 + m),
                )
                .unwrap();
            }
            let mut model: std::collections::BTreeMap<String, (String, i64)> = Default::default();
            for n in 0..300i64 {
                let (k, m, y) = (
                    format!("k{n:03}"),
                    format!("m{}", n % 5),
                    1970 + (n * 7) % 30,
                );
                run(
                    &db,
                    &format!("INSERT INTO computers VALUES ('{k}', '{m}', {y})"),
                )
                .unwrap();
                model.insert(k, (m, y));
            }
            // A write planned before the index, and written after it, finds
            // the catalog changed; run again, it keeps the index.
            let stale = db
                .table("computers")
                .unwrap();
            assert!(matches!(
                run(&db, "CREATE INDEX ON computers (year)").unwrap(),
                Outcome::Indexed { rows: 300, .. }
            ));
            let Statement::Insert(late) =
                parse("INSERT INTO computers VALUES ('late', 'm1', 1999)").unwrap()
            else {
                unreachable!()
            };
            assert!(matches!(
                table::insert_in(
                    &late.values,
                    &stale.schema,
                    db.extent(&stale),
                    &db.guard(&stale)
                        .unwrap()
                ),
                Err(Error::CatalogChanged(_))
            ));
            run(&db, "INSERT INTO computers VALUES ('late', 'm1', 1999)").unwrap();
            model.insert("late".into(), ("m1".into(), 1999));
            assert!(rows(&db, "SELECT * FROM tables").contains(
                &"computers|2|maker text references makers, year integer indexed".into()
            ));
            assert!(matches!(
                run(&db, "CREATE INDEX ON computers (year)"),
                Err(Error::IndexExists(_))
            ));
            assert!(matches!(
                run(&db, "CREATE INDEX ON computers (key)"),
                Err(Error::KeyIndexed(_))
            ));
            assert!(matches!(
                run(&db, "CREATE INDEX ON computers (colour)"),
                Err(Error::NoSuchField(_))
            ));
            // A foreign key's attribute has its index already, and the
            // planner reads it.
            assert!(matches!(
                run(&db, "CREATE INDEX ON computers (maker)"),
                Err(Error::IndexExists(_))
            ));
            let plan = plan_of(&db, "SELECT key FROM computers WHERE maker = 'm3'");
            assert_eq!(
                plan.contains("IndexScan maker"),
                order == KeyOrder::Sorted,
                "{plan}"
            );
            // Writes keep both indices.
            run(&db, "UPDATE computers SET year = 2001 WHERE key = 'k001'").unwrap();
            run(&db, "UPDATE computers SET maker = 'm4' WHERE key = 'k002'").unwrap();
            run(&db, "DELETE FROM computers WHERE key = 'k003'").unwrap();
            run(&db, "INSERT INTO computers VALUES ('k999', 'm0', 2001)").unwrap();
            model
                .get_mut("k001")
                .unwrap()
                .1 = 2001;
            model
                .get_mut("k002")
                .unwrap()
                .0 = "m4".into();
            model.remove("k003");
            model.insert("k999".into(), ("m0".into(), 2001));
            for i in [1, 2] {
                let (entries, rows) = index_and_rows(&db, &store, "computers", i);
                assert_eq!(entries, rows, "{order:?}: attribute {i}");
            }
            type Pred = fn(i64) -> bool;
            let cases: [(&str, Pred, bool); 8] = [
                ("year = 1982", |y| y == 1982, true),
                ("year = 2001", |y| y == 2001, true),
                ("year < 1972", |y| y < 1972, true),
                ("year <= 1972", |y| y <= 1972, true),
                ("year > 1997", |y| y > 1997, true),
                ("year >= 1997", |y| y >= 1997, true),
                (
                    "year BETWEEN 1980 AND 1981",
                    |y| (1980..=1981).contains(&y),
                    true,
                ),
                ("year <> 1982", |y| y != 1982, false),
            ];
            for (test, pass, indexable) in cases {
                let text = format!("SELECT key FROM computers WHERE {test}");
                let expected: Vec<String> = model
                    .iter()
                    .filter(|(_, (_, y))| pass(*y))
                    .map(|(k, _)| k.clone())
                    .collect();
                assert_eq!(rows(&db, &text), expected, "{order:?}: {text}");
                let Statement::Query(q) = parse(&text).unwrap() else {
                    unreachable!()
                };
                let plan = db
                    .plan(&q)
                    .unwrap()
                    .to_string();
                let used = plan.contains("IndexScan year");
                assert_eq!(
                    used,
                    indexable && order == KeyOrder::Sorted,
                    "{order:?}: {plan}"
                );
                if used {
                    let Outcome::Rows(found) = run(&db, &text).unwrap() else {
                        unreachable!()
                    };
                    assert_eq!(
                        found.visited,
                        2 * expected.len(),
                        "{text}: an entry and a row each"
                    );
                }
            }
            // Below a join too, and an index too wide to pay is left alone.
            let join = "SELECT c.key, m.since FROM computers c, makers m WHERE c.maker = m.key AND c.year = 1982";
            let Statement::Query(q) = parse(join).unwrap() else {
                unreachable!()
            };
            let plan = db
                .plan(&q)
                .unwrap()
                .to_string();
            assert_eq!(
                plan.contains("IndexScan year = 1982"),
                order == KeyOrder::Sorted,
                "{plan}"
            );
            let wide = "SELECT key FROM computers WHERE year > 1970";
            let Statement::Query(q) = parse(wide).unwrap() else {
                unreachable!()
            };
            assert!(
                !db.plan(&q)
                    .unwrap()
                    .to_string()
                    .contains("IndexScan")
            );
            // Declared with the table, an index starts complete.
            run(&db, "CREATE TABLE games (year INTEGER INDEXED)").unwrap();
            run(&db, "INSERT INTO games VALUES ('elite', 1984)").unwrap();
            assert_eq!(
                rows(&db, "SELECT attributes FROM tables WHERE key = 'games'"),
                ["year integer indexed"]
            );
            let (entries, rows_said) = index_and_rows(&db, &store, "games", 1);
            assert_eq!(entries, rows_said);
            // DROP TABLE takes the entries.
            let games = db
                .table("games")
                .unwrap();
            run(&db, "DROP TABLE games").unwrap();
            let prefix = encode_key(&[Datum::Integer(index_id(games.id))]);
            assert!(
                !store
                    .list_keys()
                    .unwrap()
                    .iter()
                    .any(|k| k.starts_with(&prefix))
            );
        }
    }

    #[test]
    fn an_index_built_while_rows_change_misses_none() {
        for round in 0..6u64 {
            let dir = TempDir::new();
            let store = open(&dir, KeyOrder::Sorted);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)").unwrap();
            for n in 0..400 {
                run(
                    &db,
                    &format!(
                        "INSERT INTO computers VALUES ('k{n:03}', 'm{}', {})",
                        n % 7,
                        1970 + n % 30
                    ),
                )
                .unwrap();
            }
            std::thread::scope(|s| {
                for w in 0..3u64 {
                    let db = &db;
                    s.spawn(move || {
                        for n in 0..150u64 {
                            let k = (n * 37 + w * 101 + round * 7) % 600;
                            let text = match (n + w) % 3 {
                                0 => format!(
                                    "INSERT INTO computers VALUES ('k{k:03}', 'm{w}', {})",
                                    1990 + n % 9
                                ),
                                1 => format!(
                                    "UPDATE computers SET year = {} WHERE key = 'k{k:03}'",
                                    2000 + n % 9
                                ),
                                _ => format!("DELETE FROM computers WHERE key = 'k{k:03}'"),
                            };
                            match run(db, &text) {
                                Ok(_) | Err(Error::DuplicateKey(_)) => {}
                                Err(e) => panic!("{text}: {e}"),
                            }
                        }
                    });
                }
                run(&db, "CREATE INDEX ON computers (year)").unwrap();
            });
            assert_eq!(
                rows(&db, "SELECT attributes FROM tables WHERE key = 'computers'"),
                ["maker text, year integer indexed"]
            );
            let (entries, rows_said) = index_and_rows(&db, &store, "computers", 2);
            assert_eq!(entries, rows_said, "round {round}");
        }
    }

    #[test]
    fn drop_table_takes_its_rows_and_entries_unless_another_table_references_it() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            for text in [
                "CREATE TABLE makers (since INTEGER)",
                "CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)",
                "CREATE TABLE people (boss TEXT REFERENCES people)",
                "INSERT INTO makers VALUES ('apple', 1976)",
                "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                "INSERT INTO computers VALUES ('mac', 'apple', 1984)",
                "INSERT INTO people VALUES ('ada', 'ada')",
                "INSERT INTO people VALUES ('bob', 'ada')",
            ] {
                run(&db, text).unwrap();
            }
            let prefixes = |id: i64| {
                store
                    .list_keys()
                    .unwrap()
                    .into_iter()
                    .filter(|key| {
                        matches!(
                            crate::key::decode_key(key).ok().as_deref(),
                            Some([Datum::Integer(n), ..]) if *n == id || *n == index_id(id)
                        )
                    })
                    .count()
            };
            let computers = db
                .table("computers")
                .unwrap();
            assert_eq!(prefixes(computers.id), 4);
            assert!(matches!(
                run(&db, "DROP TABLE makers"),
                Err(Error::TableReferenced { by, .. }) if by == "computers.maker"
            ));
            assert!(matches!(
                run(&db, "DROP TABLE tables"),
                Err(Error::ReadOnlyTable(_))
            ));
            assert!(matches!(
                run(&db, "DROP TABLE nothing"),
                Err(Error::UnknownTable(_))
            ));
            assert!(matches!(
                run(&db, "DROP TABLE computers").unwrap(),
                Outcome::Dropped { rows: 2, .. }
            ));
            assert_eq!(prefixes(computers.id), 0);
            assert!(matches!(
                run(&db, "SELECT * FROM computers"),
                Err(Error::UnknownTable(_))
            ));
            // Nothing references makers now, and a table that references
            // only itself can go.
            run(&db, "DROP TABLE makers").unwrap();
            run(&db, "DROP TABLE people").unwrap();
            assert_eq!(rows(&db, "SELECT key FROM tables"), ["tables"]);
            // The name is free again, under a new id.
            let Outcome::Created(again) =
                run(&db, "CREATE TABLE computers (year INTEGER)").unwrap()
            else {
                unreachable!()
            };
            assert!(again.id > computers.id);
            assert!(rows(&db, "SELECT * FROM computers").is_empty());
        }
    }

    #[test]
    fn a_drop_and_a_create_that_references_the_table_are_never_both_done() {
        let dir = TempDir::new();
        let store = open(&dir, KeyOrder::Sorted);
        let db = Database::open(&store).unwrap();
        let (mut created, mut dropped) = (0, 0);
        for n in 0..200 {
            run(&db, &format!("CREATE TABLE t{n} (a TEXT)")).unwrap();
            let (create, drop) = std::thread::scope(|s| {
                // The create starts later each round, so that some rounds
                // it comes in the middle of the drop.
                let create = s.spawn(|| {
                    let start = std::time::Instant::now();
                    while start.elapsed() < std::time::Duration::from_micros(10 * n) {
                        std::hint::spin_loop();
                    }
                    run(&db, &format!("CREATE TABLE r{n} (a TEXT REFERENCES t{n})"))
                });
                let drop = s.spawn(|| run(&db, &format!("DROP TABLE t{n}")));
                (
                    create
                        .join()
                        .unwrap(),
                    drop.join()
                        .unwrap(),
                )
            });
            match (create, drop) {
                (Ok(_), Err(Error::TableReferenced { .. })) => created += 1,
                (Err(Error::UnknownTable(_)), Ok(_)) => dropped += 1,
                other => panic!("both or neither: {other:?}"),
            }
        }
        eprintln!("created {created}, dropped {dropped}");
        assert_eq!(created + dropped, 200);
    }

    #[test]
    fn on_delete_cascade_takes_the_rows_that_name_a_row() {
        for order in ORDERS {
            for indexed in [true, false] {
                let dir = TempDir::new();
                let store = open(&dir, order);
                let db = if indexed {
                    Database::open(&store).unwrap()
                } else {
                    Database::open(&store)
                        .unwrap()
                        .without_reference_index()
                };
                for text in [
                    "CREATE TABLE makers (since INTEGER)",
                    "CREATE TABLE computers (maker TEXT REFERENCES makers ON DELETE CASCADE, year INTEGER)",
                    "CREATE TABLE ports (computer TEXT REFERENCES computers ON DELETE CASCADE)",
                    "CREATE TABLE games (computer TEXT REFERENCES computers)",
                    "INSERT INTO makers VALUES ('apple', 1976)",
                    "INSERT INTO makers VALUES ('commodore', 1954)",
                    "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                    "INSERT INTO computers VALUES ('mac', 'apple', 1984)",
                    "INSERT INTO computers VALUES ('c64', 'commodore', 1982)",
                    "INSERT INTO ports VALUES ('apple-ii-port', 'apple-ii')",
                    "INSERT INTO ports VALUES ('mac-port', 'mac')",
                    "INSERT INTO games VALUES ('elite', 'c64')",
                ] {
                    run(&db, text).unwrap();
                }
                assert!(
                    rows(&db, "SELECT * FROM tables").contains(
                        &"computers|2|maker text references makers on delete cascade, year integer"
                            .into()
                    )
                );
                // A key change isn't a delete: still refused.
                assert!(matches!(
                    run(
                        &db,
                        "UPDATE makers SET key = 'apple-inc' WHERE key = 'apple'"
                    ),
                    Err(Error::StillReferenced { .. })
                ));
                let Outcome::Deleted(done) =
                    run(&db, "DELETE FROM makers WHERE key = 'apple'").unwrap()
                else {
                    unreachable!()
                };
                assert_eq!((done.rows, done.cascaded), (1, 4));
                assert_eq!(rows(&db, "SELECT key FROM computers"), ["c64"]);
                assert!(rows(&db, "SELECT key FROM ports").is_empty());
                // games.computer doesn't cascade, so commodore stays, and c64.
                assert!(matches!(
                    run(&db, "DELETE FROM makers WHERE key = 'commodore'"),
                    Err(Error::StillReferenced { by, .. }) if by == "games.computer"
                ));
                assert_eq!(rows(&db, "SELECT key FROM computers"), ["c64"]);
                run(&db, "DELETE FROM games WHERE key = 'elite'").unwrap();
                run(&db, "DELETE FROM makers WHERE key = 'commodore'").unwrap();
                assert!(rows(&db, "SELECT key FROM computers").is_empty());
                // The index entries went with their rows: a new apple-ii can
                // go, and go again.
                run(&db, "INSERT INTO makers VALUES ('apple', 1976)").unwrap();
                run(
                    &db,
                    "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)",
                )
                .unwrap();
                run(&db, "DELETE FROM computers WHERE key = 'apple-ii'").unwrap();
                run(&db, "DELETE FROM makers WHERE key = 'apple'").unwrap();
                // A table that references itself: a chain goes from its first
                // row, and a cycle from either.
                run(
                    &db,
                    "CREATE TABLE models (follows TEXT REFERENCES models ON DELETE CASCADE)",
                )
                .unwrap();
                for (k, f) in [("a", "a"), ("b", "a"), ("c", "b"), ("x", "x"), ("y", "x")] {
                    run(&db, &format!("INSERT INTO models VALUES ('{k}', '{f}')")).unwrap();
                }
                run(&db, "UPDATE models SET follows = 'y' WHERE key = 'x'").unwrap();
                let Outcome::Deleted(done) =
                    run(&db, "DELETE FROM models WHERE key = 'a'").unwrap()
                else {
                    unreachable!()
                };
                assert_eq!((done.rows, done.cascaded), (1, 2));
                assert_eq!(rows(&db, "SELECT key FROM models"), ["x", "y"]);
                let Outcome::Deleted(done) =
                    run(&db, "DELETE FROM models WHERE key = 'y'").unwrap()
                else {
                    unreachable!()
                };
                assert_eq!((done.rows, done.cascaded), (1, 1));
                // A statement that deletes rows a cascade reaches too.
                for (k, f) in [("a", "a"), ("b", "a"), ("c", "b")] {
                    run(&db, &format!("INSERT INTO models VALUES ('{k}', '{f}')")).unwrap();
                }
                let Outcome::Deleted(done) = run(&db, "DELETE FROM models").unwrap() else {
                    unreachable!()
                };
                assert_eq!((done.rows, done.cascaded), (3, 0));
                assert!(rows(&db, "SELECT key FROM models").is_empty());
                // No index entry outlives its row. (The counter of table ids
                // is under the catalog's index id.)
                let entries = store
                    .list_keys()
                    .unwrap()
                    .into_iter()
                    .filter(|k| {
                        matches!(
                            crate::key::decode_key(k).ok().and_then(|p| p.first().cloned()),
                            Some(Datum::Integer(n)) if n < index_id(CATALOG_ID)
                        )
                    })
                    .count();
                assert_eq!(entries, 0);
            }
        }
    }

    #[test]
    fn set_operators_chain_with_sqls_precedence() {
        for order in ORDERS {
            let dir = TempDir::new();
            let store = open(&dir, order);
            let db = Database::open(&store).unwrap();
            run(&db, "CREATE TABLE a (n INTEGER)").unwrap();
            run(&db, "CREATE TABLE b (n INTEGER)").unwrap();
            run(&db, "CREATE TABLE c (n INTEGER)").unwrap();
            let fill = |t: &str, ns: &[i64]| {
                for n in ns {
                    run(&db, &format!("INSERT INTO {t} VALUES ('{t}{n}', {n})")).unwrap();
                }
            };
            fill("a", &[1, 2, 3]);
            fill("b", &[2, 3, 4]);
            fill("c", &[3, 4, 5]);
            let set = |text: &str| -> Vec<String> { rows(&db, text) };
            let (a, b, c) = ("SELECT n FROM a", "SELECT n FROM b", "SELECT n FROM c");
            // INTERSECT first: a ∪ (b ∩ c), not (a ∪ b) ∩ c.
            assert_eq!(
                set(&format!("{a} UNION {b} INTERSECT {c}")),
                ["1", "2", "3", "4"]
            );
            assert_eq!(
                set(&format!("{b} INTERSECT {c} UNION {a}")),
                ["1", "2", "3", "4"]
            );
            // EXCEPT and UNION, left to right: (a − b) ∪ c, and (a ∪ c) − b.
            assert_eq!(
                set(&format!("{a} EXCEPT {b} UNION {c}")),
                ["1", "3", "4", "5"]
            );
            assert_eq!(set(&format!("{a} UNION {c} EXCEPT {b}")), ["1", "5"]);
            // UNION ALL keeps the repeats, and comes out in the sides' order.
            let Outcome::Rows(found) = run(&db, &format!("{a} UNION ALL {b}")).unwrap() else {
                unreachable!()
            };
            assert_eq!(
                found
                    .rows
                    .len(),
                6
            );
            assert_eq!(
                set(&format!("{a} UNION ALL {b}")),
                ["1", "2", "2", "3", "3", "4"]
            );
            // A UNION ALL under a merge is sorted, and its repeats go there.
            assert_eq!(
                set(&format!("{a} UNION ALL {b} UNION {c}")),
                ["1", "2", "3", "4", "5"]
            );
            let Statement::Query(q) = parse(&format!("{a} UNION ALL {b} UNION {c}")).unwrap()
            else {
                unreachable!()
            };
            let plan = db
                .plan(&q)
                .unwrap()
                .to_string();
            assert!(
                plan.starts_with(
                    "Union (merge)\n  Sort\n    UnionAll (one side after the other)\n"
                ),
                "{plan}"
            );
        }
    }
}
