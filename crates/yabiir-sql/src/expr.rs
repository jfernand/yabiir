//! Expressions: what a statement computes from a row's attributes, beyond
//! naming one.
//!
//! `price * 2`, `upper(maker) || ' ' || key`, `CASE WHEN year < 1980 THEN
//! 'early' ELSE 'late' END`. An expression is parsed into an [`Expr`] of
//! attribute names, then bound to a row's attributes by position, which
//! checks every domain once, before any row is read. What's left to fail on
//! a row is arithmetic: a division by zero, a value that doesn't fit in 64
//! bits, text that doesn't spell an integer. There's no `NULL`, so each of
//! those is an error, and the statement stops.

use std::fmt;

use crate::parse::{ParseError, Parser, Token};
use crate::table::{self, Cmp, Datum, Domain, Error, Sql};

/// An expression as written, attributes by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Literal(Datum),
    Attribute(String),
    Neg(Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    Call(Func, Vec<Expr>),
    /// `CASE WHEN test THEN value … ELSE value END`.
    Case(Vec<(Cond, Expr)>, Box<Expr>),
    /// `CAST(value AS domain)`.
    Cast(Box<Expr>, Domain),
}

/// An operator between two values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    /// `||`, text after text.
    Concat,
}

impl Op {
    fn sql(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
            Op::Rem => "%",
            Op::Concat => "||",
        }
    }

    /// How tightly it binds: higher first.
    fn level(self) -> u8 {
        match self {
            Op::Concat => 1,
            Op::Add | Op::Sub => 2,
            Op::Mul | Op::Div | Op::Rem => 3,
        }
    }
}

/// A function of values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    /// The number of characters in text.
    Length,
    Upper,
    Lower,
    /// Text without the spaces at its ends.
    Trim,
    /// `SUBSTR(text, start [, length])`: characters, counted from 1.
    Substr,
    /// `REPLACE(text, from, to)`: every `from` in `text` made `to`.
    Replace,
    Abs,
}

const FUNCS: [(&str, Func); 7] = [
    ("LENGTH", Func::Length),
    ("UPPER", Func::Upper),
    ("LOWER", Func::Lower),
    ("TRIM", Func::Trim),
    ("SUBSTR", Func::Substr),
    ("REPLACE", Func::Replace),
    ("ABS", Func::Abs),
];

impl Func {
    fn name(self) -> &'static str {
        FUNCS
            .iter()
            .find(|(_, f)| *f == self)
            .map_or("?", |(n, _)| n)
    }

    /// The domains of its arguments, the ones it may leave out at the end
    /// counted in `optional`, and the domain of its value.
    fn signature(self) -> (&'static [Domain], usize, Domain) {
        use Domain::{Integer as I, Text as T};
        match self {
            Func::Length => (&[T], 0, I),
            Func::Upper | Func::Lower | Func::Trim => (&[T], 0, T),
            Func::Substr => (&[T, I, I], 1, T),
            Func::Replace => (&[T, T, T], 0, T),
            Func::Abs => (&[I], 0, I),
        }
    }
}

/// A test of values: in a `CASE`, or a `WHERE` that compares expressions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cond {
    /// `left = right`, or `<>`, `<` and the like with `Some`.
    Compare(Expr, Option<Cmp>, Expr),
    /// `value [NOT] BETWEEN low AND high`, both ends included.
    Between {
        value: Expr,
        low: Expr,
        high: Expr,
        negated: bool,
    },
    And(Vec<Cond>),
    Or(Vec<Cond>),
    Not(Box<Cond>),
}

/// Words an expression gives a meaning, which can't name an attribute in one.
const KEYWORDS: [&str; 9] = [
    "CASE", "WHEN", "THEN", "ELSE", "END", "CAST", "AS", "AND", "OR",
];

/// `term {(+ | - | * | / | % | ||) term}`, with `*`, `/` and `%` binding
/// tighter than `+` and `-`, and those tighter than `||`.
pub(crate) fn expr(p: &mut Parser) -> Result<Expr, ParseError> {
    binary(p, 1)
}

fn binary(p: &mut Parser, level: u8) -> Result<Expr, ParseError> {
    let mut left = if level > 3 {
        unary(p)?
    } else {
        binary(p, level + 1)?
    };
    if level > 3 {
        return Ok(left);
    }
    loop {
        let op = match *p.peek() {
            Token::Plus => Op::Add,
            Token::Minus => Op::Sub,
            Token::Star => Op::Mul,
            Token::Slash => Op::Div,
            Token::Percent => Op::Rem,
            Token::Concat => Op::Concat,
            // `year -1` is cut as `year` and `-1`: a subtraction.
            Token::Integer(n) if n < 0 && level == 2 => {
                p.advance();
                let right = Expr::Literal(Datum::Integer(n));
                left = Expr::Binary(Op::Add, Box::new(left), Box::new(right));
                continue;
            }
            _ => return Ok(left),
        };
        if op.level() != level {
            return Ok(left);
        }
        p.advance();
        let right = binary(p, level + 1)?;
        left = Expr::Binary(op, Box::new(left), Box::new(right));
    }
}

fn unary(p: &mut Parser) -> Result<Expr, ParseError> {
    if *p.peek() == Token::Minus {
        p.advance();
        return Ok(Expr::Neg(Box::new(unary(p)?)));
    }
    primary(p)
}

fn close(p: &mut Parser) -> Result<(), ParseError> {
    if *p.peek() != Token::RightParen {
        return Err(p.error("')'"));
    }
    p.advance();
    Ok(())
}

/// A literal, an attribute, `(expr)`, a function, `CASE` or `CAST`.
fn primary(p: &mut Parser) -> Result<Expr, ParseError> {
    match p
        .peek()
        .clone()
    {
        Token::Integer(_) | Token::String(_) => Ok(Expr::Literal(table::literal(p)?)),
        Token::LeftParen => {
            p.advance();
            let inside = expr(p)?;
            close(p)?;
            Ok(inside)
        }
        Token::Word(w) if w == "CASE" => {
            p.advance();
            let mut whens = Vec::new();
            while p.is_word("WHEN") {
                p.advance();
                let test = cond(p)?;
                p.expect_word("THEN")?;
                whens.push((test, expr(p)?));
            }
            if whens.is_empty() {
                return Err(p.error("WHEN"));
            }
            p.expect_word("ELSE")?;
            let otherwise = expr(p)?;
            p.expect_word("END")?;
            Ok(Expr::Case(whens, Box::new(otherwise)))
        }
        Token::Word(w) if w == "CAST" => {
            p.advance();
            if *p.peek() != Token::LeftParen {
                return Err(p.error("'('"));
            }
            p.advance();
            let value = expr(p)?;
            p.expect_word("AS")?;
            let domain = if p.is_word("TEXT") {
                Domain::Text
            } else if p.is_word("INTEGER") {
                Domain::Integer
            } else {
                return Err(p.error("TEXT or INTEGER"));
            };
            p.advance();
            close(p)?;
            Ok(Expr::Cast(Box::new(value), domain))
        }
        Token::Word(w)
            if matches!(
                p.tokens
                    .get(p.next + 1),
                Some((_, Token::LeftParen))
            ) && FUNCS
                .iter()
                .any(|(n, _)| *n == w) =>
        {
            let func = FUNCS
                .iter()
                .find(|(n, _)| *n == w)
                .map(|(_, f)| *f)
                .expect("found");
            p.advance();
            p.advance();
            let mut args = vec![expr(p)?];
            while *p.peek() == Token::Comma {
                p.advance();
                args.push(expr(p)?);
            }
            close(p)?;
            Ok(Expr::Call(func, args))
        }
        Token::Word(w) if !KEYWORDS.contains(&w.as_str()) => {
            Ok(Expr::Attribute(table::name(p, "a value")?))
        }
        _ => Err(p.error("a value")),
    }
}

/// `conjunction {OR conjunction}`, where a conjunction is
/// `[NOT] test {AND [NOT] test}` and a test compares two expressions or is
/// a condition in parentheses.
pub(crate) fn cond(p: &mut Parser) -> Result<Cond, ParseError> {
    let mut alternatives = vec![conjunction(p)?];
    while p.is_word("OR") {
        p.advance();
        alternatives.push(conjunction(p)?);
    }
    Ok(if alternatives.len() == 1 {
        alternatives
            .pop()
            .expect("one")
    } else {
        Cond::Or(alternatives)
    })
}

fn conjunction(p: &mut Parser) -> Result<Cond, ParseError> {
    let mut all = vec![negation(p)?];
    while p.is_word("AND") {
        p.advance();
        all.push(negation(p)?);
    }
    Ok(if all.len() == 1 {
        all.pop()
            .expect("one")
    } else {
        Cond::And(all)
    })
}

fn negation(p: &mut Parser) -> Result<Cond, ParseError> {
    if p.is_word("NOT") {
        p.advance();
        return Ok(Cond::Not(Box::new(negation(p)?)));
    }
    // A parenthesis opens a condition or an expression; try the condition.
    if *p.peek() == Token::LeftParen {
        let start = p.next;
        p.advance();
        if let Ok(inside) = cond(p)
            && *p.peek() == Token::RightParen
        {
            p.advance();
            if !continues_expression(p) {
                return Ok(inside);
            }
        }
        p.next = start;
    }
    comparison(p)
}

/// Whether the next token goes on with an expression or compares one: the
/// parenthesis just closed was a value's, not a condition's.
pub(crate) fn continues_expression(p: &Parser) -> bool {
    matches!(
        p.peek(),
        Token::Plus
            | Token::Minus
            | Token::Star
            | Token::Slash
            | Token::Percent
            | Token::Concat
            | Token::Equals
            | Token::Order(_)
    ) || p.is_word("BETWEEN")
        || (p.is_word("NOT")
            && matches!(p.tokens.get(p.next + 1), Some((_, Token::Word(w))) if w == "BETWEEN"))
}

/// `expr (= | <> | < | <= | > | >=) expr`, or `expr [NOT] BETWEEN expr AND
/// expr`.
pub(crate) fn comparison(p: &mut Parser) -> Result<Cond, ParseError> {
    let left = expr(p)?;
    let negated = p.is_word("NOT");
    if negated || p.is_word("BETWEEN") {
        p.advance();
        if negated {
            p.expect_word("BETWEEN")?;
        }
        let low = expr(p)?;
        p.expect_word("AND")?;
        let high = expr(p)?;
        return Ok(Cond::Between {
            value: left,
            low,
            high,
            negated,
        });
    }
    let cmp = match *p.peek() {
        Token::Equals => None,
        Token::Order(cmp) => Some(cmp),
        _ => return Err(p.error("'=', '<>', '<', '<=', '>', '>=' or BETWEEN")),
    };
    p.advance();
    Ok(Cond::Compare(left, cmp, expr(p)?))
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.show(f, 0)
    }
}

impl Expr {
    /// The expression as SQL, in parentheses where an operator around it
    /// binds tighter than its own: `inside` is that operator's level.
    fn show(&self, f: &mut fmt::Formatter<'_>, inside: u8) -> fmt::Result {
        match self {
            Expr::Literal(d) => write!(f, "{}", Sql(d)),
            Expr::Attribute(name) => f.write_str(&name.to_ascii_lowercase()),
            Expr::Neg(e) => {
                f.write_str("-")?;
                e.show(f, 4)
            }
            Expr::Binary(op, l, r) => {
                let level = op.level();
                if level < inside {
                    f.write_str("(")?;
                }
                l.show(f, level)?;
                write!(f, " {} ", op.sql())?;
                r.show(f, level + 1)?;
                if level < inside {
                    f.write_str(")")?;
                }
                Ok(())
            }
            Expr::Call(func, args) => {
                write!(
                    f,
                    "{}(",
                    func.name()
                        .to_ascii_lowercase()
                )?;
                for (i, a) in args
                    .iter()
                    .enumerate()
                {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    a.show(f, 0)?;
                }
                f.write_str(")")
            }
            Expr::Case(whens, otherwise) => {
                f.write_str("CASE")?;
                for (test, value) in whens {
                    write!(f, " WHEN {test} THEN {value}")?;
                }
                write!(f, " ELSE {otherwise} END")
            }
            Expr::Cast(e, domain) => {
                let to = match domain {
                    Domain::Text => "TEXT",
                    Domain::Integer => "INTEGER",
                };
                write!(f, "CAST({e} AS {to})")
            }
        }
    }

    /// Whether it's an attribute and nothing else.
    pub(crate) fn as_attribute(&self) -> Option<&str> {
        match self {
            Expr::Attribute(name) => Some(name),
            _ => None,
        }
    }
}

impl fmt::Display for Cond {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cond::Compare(l, cmp, r) => {
                write!(f, "{l} {} {r}", cmp.map_or("=", Cmp::sql))
            }
            Cond::Between {
                value,
                low,
                high,
                negated,
            } => {
                let not = if *negated { "NOT " } else { "" };
                write!(f, "{value} {not}BETWEEN {low} AND {high}")
            }
            Cond::And(all) => {
                let parts: Vec<String> = all
                    .iter()
                    .map(|c| match c {
                        Cond::Or(_) => format!("({c})"),
                        _ => c.to_string(),
                    })
                    .collect();
                f.write_str(&parts.join(" AND "))
            }
            Cond::Or(any) => {
                let parts: Vec<String> = any
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                f.write_str(&parts.join(" OR "))
            }
            Cond::Not(c) => match &**c {
                Cond::Compare(..) | Cond::Between { .. } => write!(f, "NOT {c}"),
                _ => write!(f, "NOT ({c})"),
            },
        }
    }
}

/// An expression bound to a row: attributes by position, every domain
/// checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    Literal(Datum),
    Attribute(usize),
    Neg(Box<Bound>),
    Binary(Op, Box<Bound>, Box<Bound>),
    Call(Func, Vec<Bound>),
    Case(Vec<(BoundCond, Bound)>, Box<Bound>),
    Cast(Box<Bound>, Domain),
}

/// A test bound to a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundCond {
    Compare(Bound, Option<Cmp>, Bound),
    Between {
        value: Bound,
        low: Bound,
        high: Bound,
        negated: bool,
    },
    And(Vec<BoundCond>),
    Or(Vec<BoundCond>),
    Not(Box<BoundCond>),
}

/// How a name in an expression finds its attribute: its position and
/// domain.
pub(crate) type Resolve<'r> = &'r dyn Fn(&str) -> Result<(usize, Domain), Error>;

/// `what` needs `wanted`, and `e` is in `found`.
fn mismatch(e: &dyn fmt::Display, what: &str, wanted: Domain, found: Domain) -> Error {
    Error::Expression(format!("{what} needs {wanted}, and {e} is {found}"))
}

impl Expr {
    /// The expression bound to the attributes `resolve` finds, and the
    /// domain of its value.
    pub(crate) fn bind(&self, resolve: Resolve) -> Result<(Bound, Domain), Error> {
        Ok(match self {
            Expr::Literal(d) => (Bound::Literal(d.clone()), d.domain()),
            Expr::Attribute(name) => {
                let (i, domain) = resolve(name)?;
                (Bound::Attribute(i), domain)
            }
            Expr::Neg(e) => {
                let (b, domain) = e.bind(resolve)?;
                if domain != Domain::Integer {
                    return Err(mismatch(e, "'-'", Domain::Integer, domain));
                }
                (Bound::Neg(Box::new(b)), Domain::Integer)
            }
            Expr::Binary(op, l, r) => {
                let wanted = if *op == Op::Concat {
                    Domain::Text
                } else {
                    Domain::Integer
                };
                let what = format!("'{}'", op.sql());
                let mut sides = Vec::new();
                for side in [l, r] {
                    let (b, domain) = side.bind(resolve)?;
                    if domain != wanted {
                        return Err(mismatch(side, &what, wanted, domain));
                    }
                    sides.push(b);
                }
                let r = sides
                    .pop()
                    .expect("two");
                let l = sides
                    .pop()
                    .expect("two");
                (Bound::Binary(*op, Box::new(l), Box::new(r)), wanted)
            }
            Expr::Call(func, args) => {
                let (params, optional, value) = func.signature();
                if args.len() > params.len() || args.len() + optional < params.len() {
                    return Err(Error::Expression(format!(
                        "{} takes {} arguments, and has {}",
                        func.name()
                            .to_ascii_lowercase(),
                        if optional > 0 {
                            format!("{} or {}", params.len() - optional, params.len())
                        } else {
                            params
                                .len()
                                .to_string()
                        },
                        args.len()
                    )));
                }
                let what = func
                    .name()
                    .to_ascii_lowercase();
                let mut bound = Vec::new();
                for (a, wanted) in args
                    .iter()
                    .zip(params)
                {
                    let (b, domain) = a.bind(resolve)?;
                    if domain != *wanted {
                        return Err(mismatch(a, &what, *wanted, domain));
                    }
                    bound.push(b);
                }
                (Bound::Call(*func, bound), value)
            }
            Expr::Case(whens, otherwise) => {
                let (other, domain) = otherwise.bind(resolve)?;
                let mut bound = Vec::new();
                for (test, value) in whens {
                    let (v, d) = value.bind(resolve)?;
                    if d != domain {
                        return Err(Error::Expression(format!(
                            "a CASE has one domain, and {value} is {d} where {otherwise} is {domain}"
                        )));
                    }
                    bound.push((test.bind(resolve)?, v));
                }
                (Bound::Case(bound, Box::new(other)), domain)
            }
            Expr::Cast(e, domain) => {
                let (b, _) = e.bind(resolve)?;
                (Bound::Cast(Box::new(b), *domain), *domain)
            }
        })
    }
}

impl Cond {
    pub(crate) fn bind(&self, resolve: Resolve) -> Result<BoundCond, Error> {
        let same = |sides: &[&Expr]| -> Result<Vec<Bound>, Error> {
            let mut out = Vec::new();
            let mut first: Option<(Domain, &Expr)> = None;
            for e in sides {
                let (b, d) = e.bind(resolve)?;
                match first {
                    None => first = Some((d, e)),
                    Some((f, fe)) if f != d => {
                        return Err(Error::Expression(format!(
                            "{fe} is {f} and {e} is {d}: they can't be compared"
                        )));
                    }
                    Some(_) => {}
                }
                out.push(b);
            }
            Ok(out)
        };
        Ok(match self {
            Cond::Compare(l, cmp, r) => {
                let mut b = same(&[l, r])?;
                let r = b
                    .pop()
                    .expect("two");
                let l = b
                    .pop()
                    .expect("two");
                BoundCond::Compare(l, *cmp, r)
            }
            Cond::Between {
                value,
                low,
                high,
                negated,
            } => {
                let mut b = same(&[value, low, high])?;
                let high = b
                    .pop()
                    .expect("three");
                let low = b
                    .pop()
                    .expect("three");
                let value = b
                    .pop()
                    .expect("three");
                BoundCond::Between {
                    value,
                    low,
                    high,
                    negated: *negated,
                }
            }
            Cond::And(all) => BoundCond::And(
                all.iter()
                    .map(|c| c.bind(resolve))
                    .collect::<Result<_, _>>()?,
            ),
            Cond::Or(any) => BoundCond::Or(
                any.iter()
                    .map(|c| c.bind(resolve))
                    .collect::<Result<_, _>>()?,
            ),
            Cond::Not(c) => BoundCond::Not(Box::new(c.bind(resolve)?)),
        })
    }
}

/// An arithmetic error, naming the expression.
fn failed(what: impl fmt::Display) -> Error {
    Error::Arithmetic(what.to_string())
}

impl Bound {
    /// The value for `row`.
    pub(crate) fn eval(&self, row: &[Datum]) -> Result<Datum, Error> {
        let int = |d: Datum| match d {
            Datum::Integer(n) => n,
            Datum::Text(_) => unreachable!("binding checked the domain"),
        };
        let text = |d: Datum| match d {
            Datum::Text(s) => s,
            Datum::Integer(_) => unreachable!("binding checked the domain"),
        };
        Ok(match self {
            Bound::Literal(d) => d.clone(),
            Bound::Attribute(i) => row[*i].clone(),
            Bound::Neg(e) => {
                let n = int(e.eval(row)?);
                Datum::Integer(
                    n.checked_neg()
                        .ok_or_else(|| failed(format!("-({n}) doesn't fit in 64 bits")))?,
                )
            }
            Bound::Binary(Op::Concat, l, r) => {
                let mut s = text(l.eval(row)?);
                s.push_str(&text(r.eval(row)?));
                Datum::Text(s)
            }
            Bound::Binary(op, l, r) => {
                let (a, b) = (int(l.eval(row)?), int(r.eval(row)?));
                let value = match op {
                    Op::Add => a.checked_add(b),
                    Op::Sub => a.checked_sub(b),
                    Op::Mul => a.checked_mul(b),
                    Op::Div | Op::Rem if b == 0 => {
                        return Err(failed(format!("{a} {} 0 divides by zero", op.sql())));
                    }
                    Op::Div => a.checked_div(b),
                    Op::Rem => a.checked_rem(b),
                    Op::Concat => unreachable!("matched above"),
                };
                Datum::Integer(value.ok_or_else(|| {
                    failed(format!("{a} {} {b} doesn't fit in 64 bits", op.sql()))
                })?)
            }
            Bound::Call(func, args) => {
                let mut values = Vec::new();
                for a in args {
                    values.push(a.eval(row)?);
                }
                call(*func, values)?
            }
            Bound::Case(whens, otherwise) => {
                for (test, value) in whens {
                    if test.holds(row)? {
                        return value.eval(row);
                    }
                }
                otherwise.eval(row)?
            }
            Bound::Cast(e, domain) => {
                let value = e.eval(row)?;
                table::convert(&value, *domain)
                    .ok_or_else(|| failed(format!("{} isn't {domain}", Sql(&value))))?
            }
        })
    }

    /// The value, when it names no attribute: a constant.
    pub(crate) fn constant(&self) -> Result<Datum, Error> {
        self.eval(&[])
    }
}

fn call(func: Func, values: Vec<Datum>) -> Result<Datum, Error> {
    let mut values = values.into_iter();
    let mut text = || match values.next() {
        Some(Datum::Text(s)) => s,
        _ => unreachable!("binding checked the arguments"),
    };
    Ok(match func {
        Func::Length => Datum::Integer(
            text()
                .chars()
                .count() as i64,
        ),
        Func::Upper => Datum::Text(text().to_uppercase()),
        Func::Lower => Datum::Text(text().to_lowercase()),
        Func::Trim => Datum::Text(
            text()
                .trim_matches(' ')
                .to_string(),
        ),
        Func::Replace => {
            let (s, from, to) = (text(), text(), text());
            if from.is_empty() {
                Datum::Text(s)
            } else {
                Datum::Text(s.replace(&from, &to))
            }
        }
        Func::Substr => {
            let s = text();
            let mut rest = values.map(|d| match d {
                Datum::Integer(n) => n,
                Datum::Text(_) => unreachable!("binding checked the arguments"),
            });
            let start = rest
                .next()
                .unwrap_or(1);
            let length = rest.next();
            if length.is_some_and(|n| n < 0) {
                return Err(failed(format!(
                    "substr of {}: a length can't be negative",
                    Sql(&Datum::Text(s))
                )));
            }
            // Positions before the first count towards the length, as in
            // SQL's SUBSTRING.
            let first = start.max(1);
            let end = length.map(|n| start.saturating_add(n));
            let taken: String = s
                .chars()
                .enumerate()
                .filter(|(i, _)| {
                    let at = *i as i64 + 1;
                    at >= first && end.is_none_or(|e| at < e)
                })
                .map(|(_, c)| c)
                .collect();
            Datum::Text(taken)
        }
        Func::Abs => {
            let Some(Datum::Integer(n)) = values.next() else {
                unreachable!("binding checked the arguments");
            };
            Datum::Integer(
                n.checked_abs()
                    .ok_or_else(|| failed(format!("abs({n}) doesn't fit in 64 bits")))?,
            )
        }
    })
}

impl BoundCond {
    /// Whether `row` passes.
    pub(crate) fn holds(&self, row: &[Datum]) -> Result<bool, Error> {
        Ok(match self {
            BoundCond::Compare(l, cmp, r) => {
                let (a, b) = (l.eval(row)?, r.eval(row)?);
                match cmp {
                    None => a == b,
                    Some(cmp) => cmp.holds(&a, &b),
                }
            }
            BoundCond::Between {
                value,
                low,
                high,
                negated,
            } => {
                let v = value.eval(row)?;
                let inside = low.eval(row)? <= v && v <= high.eval(row)?;
                inside != *negated
            }
            BoundCond::And(all) => {
                for c in all {
                    if !c.holds(row)? {
                        return Ok(false);
                    }
                }
                true
            }
            BoundCond::Or(any) => {
                for c in any {
                    if c.holds(row)? {
                        return Ok(true);
                    }
                }
                false
            }
            BoundCond::Not(c) => !c.holds(row)?,
        })
    }

    /// The attributes it reads, by position.
    pub(crate) fn uses(&self, out: &mut std::collections::BTreeSet<usize>) {
        match self {
            BoundCond::Compare(l, _, r) => {
                l.uses(out);
                r.uses(out);
            }
            BoundCond::Between {
                value, low, high, ..
            } => {
                value.uses(out);
                low.uses(out);
                high.uses(out);
            }
            BoundCond::And(all) | BoundCond::Or(all) => {
                for c in all {
                    c.uses(out);
                }
            }
            BoundCond::Not(c) => c.uses(out),
        }
    }

    /// The same test with every attribute numbered by `map`.
    pub(crate) fn renumbered(&self, map: &dyn Fn(usize) -> usize) -> BoundCond {
        match self {
            BoundCond::Compare(l, cmp, r) => {
                BoundCond::Compare(l.renumbered(map), *cmp, r.renumbered(map))
            }
            BoundCond::Between {
                value,
                low,
                high,
                negated,
            } => BoundCond::Between {
                value: value.renumbered(map),
                low: low.renumbered(map),
                high: high.renumbered(map),
                negated: *negated,
            },
            BoundCond::And(all) => BoundCond::And(
                all.iter()
                    .map(|c| c.renumbered(map))
                    .collect(),
            ),
            BoundCond::Or(any) => BoundCond::Or(
                any.iter()
                    .map(|c| c.renumbered(map))
                    .collect(),
            ),
            BoundCond::Not(c) => BoundCond::Not(Box::new(c.renumbered(map))),
        }
    }
}

impl Bound {
    /// The attributes it reads, by position.
    pub(crate) fn uses(&self, out: &mut std::collections::BTreeSet<usize>) {
        match self {
            Bound::Literal(_) => {}
            Bound::Attribute(i) => {
                out.insert(*i);
            }
            Bound::Neg(e) | Bound::Cast(e, _) => e.uses(out),
            Bound::Binary(_, l, r) => {
                l.uses(out);
                r.uses(out);
            }
            Bound::Call(_, args) => {
                for a in args {
                    a.uses(out);
                }
            }
            Bound::Case(whens, otherwise) => {
                for (t, v) in whens {
                    t.uses(out);
                    v.uses(out);
                }
                otherwise.uses(out);
            }
        }
    }

    /// The same expression with every attribute numbered by `map`.
    pub(crate) fn renumbered(&self, map: &dyn Fn(usize) -> usize) -> Bound {
        match self {
            Bound::Literal(d) => Bound::Literal(d.clone()),
            Bound::Attribute(i) => Bound::Attribute(map(*i)),
            Bound::Neg(e) => Bound::Neg(Box::new(e.renumbered(map))),
            Bound::Cast(e, d) => Bound::Cast(Box::new(e.renumbered(map)), *d),
            Bound::Binary(op, l, r) => Bound::Binary(
                *op,
                Box::new(l.renumbered(map)),
                Box::new(r.renumbered(map)),
            ),
            Bound::Call(f, args) => Bound::Call(
                *f,
                args.iter()
                    .map(|a| a.renumbered(map))
                    .collect(),
            ),
            Bound::Case(whens, otherwise) => Bound::Case(
                whens
                    .iter()
                    .map(|(t, v)| (t.renumbered(map), v.renumbered(map)))
                    .collect(),
                Box::new(otherwise.renumbered(map)),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::tokenize;

    fn parsed(text: &str) -> Expr {
        let mut p = Parser {
            tokens: tokenize(text).unwrap(),
            next: 0,
        };
        let e = expr(&mut p).unwrap();
        assert_eq!(*p.peek(), Token::End, "{text}");
        e
    }

    /// `text` against a row with `year` = 1982 and `maker` = 'commodore'.
    fn value(text: &str) -> Result<Datum, Error> {
        let (bound, _) = parsed(text).bind(&|name| match name {
            "YEAR" => Ok((0, Domain::Integer)),
            "MAKER" => Ok((1, Domain::Text)),
            _ => Err(Error::NoSuchField(name.to_ascii_lowercase())),
        })?;
        bound.eval(&[Datum::Integer(1982), Datum::Text("commodore".into())])
    }

    fn int(n: i64) -> Datum {
        Datum::Integer(n)
    }

    fn text(s: &str) -> Datum {
        Datum::Text(s.into())
    }

    #[test]
    fn operators_bind_as_in_sql() {
        for (e, v) in [
            ("1 + 2 * 3", int(7)),
            ("(1 + 2) * 3", int(9)),
            ("10 - 2 - 3", int(5)),
            ("year -2", int(1980)),
            ("year-2", int(1980)),
            ("year - -2", int(1984)),
            ("-year + 1", int(-1981)),
            ("7 / 2", int(3)),
            ("-7 / 2", int(-3)),
            ("-7 % 3", int(-1)),
            ("year % 100", int(82)),
            ("'a' || 'b' || 'c'", text("abc")),
            ("upper(maker) || '/' || lower('X')", text("COMMODORE/x")),
            ("length(maker) + 1", int(10)),
            ("substr(maker, 4)", text("modore")),
            ("substr(maker, 1, 3)", text("com")),
            ("substr(maker, 0, 3)", text("co")),
            ("substr(maker, 20)", text("")),
            ("trim('  x ')", text("x")),
            ("replace(maker, 'o', '0')", text("c0mm0d0re")),
            ("abs(1977 - year)", int(5)),
            ("CAST(year AS TEXT) || '!'", text("1982!")),
            ("CAST('12' AS INTEGER) * 2", int(24)),
            (
                "CASE WHEN year < 1980 THEN 'early' ELSE 'late' END",
                text("late"),
            ),
            (
                "CASE WHEN year BETWEEN 1980 AND 1984 AND NOT maker = 'ibm' THEN 1 \
                 WHEN year > 1984 THEN 2 ELSE 3 END",
                int(1),
            ),
            (
                "CASE WHEN (year = 1 OR year = 1982) THEN 1 ELSE 0 END",
                int(1),
            ),
            ("CASE WHEN (year + 1) * 2 = 3966 THEN 1 ELSE 0 END", int(1)),
        ] {
            assert_eq!(value(e).unwrap(), v, "{e}");
        }
    }

    #[test]
    fn domains_are_checked_before_any_row_and_arithmetic_on_it() {
        for (e, wrong) in [
            ("year + maker", "'+' needs an integer, and maker is text"),
            ("maker || year", "'||' needs text, and year is an integer"),
            ("-maker", "'-' needs an integer"),
            ("upper(year)", "upper needs text"),
            ("substr(maker)", "substr takes 2 or 3 arguments, and has 1"),
            (
                "CASE WHEN year = 1 THEN 1 ELSE 'x' END",
                "a CASE has one domain",
            ),
            (
                "CASE WHEN year = 'x' THEN 1 ELSE 2 END",
                "they can't be compared",
            ),
            ("colour", "colour"),
        ] {
            let e = value(e)
                .unwrap_err()
                .to_string();
            assert!(e.contains(wrong), "{e}");
        }
        for (e, wrong) in [
            ("year / (year - 1982)", "1982 / 0 divides by zero"),
            ("year % 0", "divides by zero"),
            ("9223372036854775807 + 1", "doesn't fit in 64 bits"),
            ("-(-9223372036854775807 - 1)", "doesn't fit in 64 bits"),
            ("CAST(maker AS INTEGER)", "'commodore' isn't an integer"),
            ("substr(maker, 1, -1)", "can't be negative"),
        ] {
            let found = value(e).unwrap_err();
            assert!(matches!(found, Error::Arithmetic(_)), "{e}: {found:?}");
            assert!(
                found
                    .to_string()
                    .contains(wrong),
                "{found}"
            );
        }
    }

    #[test]
    fn an_expression_prints_back_as_sql_that_parses_to_it() {
        for e in [
            "1 + 2 * 3",
            "(1 + 2) * 3",
            "1 - (2 - 3)",
            "'a' || upper(maker)",
            "CASE WHEN year < 1980 OR year > 1990 THEN -year ELSE year % 10 END",
            "CAST(year AS TEXT)",
            "substr('it''s', 2, 2)",
        ] {
            let shown = parsed(e).to_string();
            assert_eq!(parsed(&shown), parsed(e), "{e} printed as {shown}");
        }
        assert_eq!(parsed("(year)  +  ( 1 )").to_string(), "year + 1");
    }
}
