//! Excel formula syntax, reference geometry and shared-formula translation.
use pe_core::{format_sheet, CellCoord, CellRef, Decimal};
use std::{fmt, str::FromStr};
#[derive(Clone, Debug)]
pub enum Atom {
    Number(Decimal),
    Text(String),
    Bool(bool),
    Error(String),
    Blank,
}
#[derive(Clone, Debug)]
pub struct Address {
    pub sheet: Option<String>,
    pub coord: CellCoord,
    abs_row: bool,
    abs_col: bool,
}
impl Address {
    fn parse(raw: &str, sheet: Option<String>) -> Result<Self, String> {
        let coord = raw.parse().map_err(str::to_owned)?;
        Ok(Self {
            sheet,
            coord,
            abs_col: raw.starts_with('$'),
            abs_row: raw.trim_start_matches('$').contains('$'),
        })
    }
    pub fn resolve(&self, home: &str) -> CellRef {
        CellRef {
            sheet: self.sheet.as_deref().unwrap_or(home).into(),
            coord: self.coord,
        }
    }
    fn translate(&mut self, dr: i64, dc: i64) -> Result<(), String> {
        let r = i64::from(self.coord.row) + if self.abs_row { 0 } else { dr };
        let c = i64::from(self.coord.col) + if self.abs_col { 0 } else { dc };
        self.coord = CellCoord::new(
            r.try_into().map_err(|_| "#REF!")?,
            c.try_into().map_err(|_| "#REF!")?,
        )?;
        Ok(())
    }
}
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(s) = &self.sheet {
            write!(f, "{}!", format_sheet(s))?;
        }
        let addr = self.coord.to_string();
        let split = addr.find(|c: char| c.is_ascii_digit()).unwrap();
        write!(
            f,
            "{}{}{}{}",
            if self.abs_col { "$" } else { "" },
            &addr[..split],
            if self.abs_row { "$" } else { "" },
            &addr[split..]
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}
impl Op {
    fn level(self) -> u8 {
        match self {
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge => 1,
            Self::Concat => 2,
            Self::Add | Self::Sub => 3,
            Self::Mul | Self::Div => 4,
            Self::Pow => 5,
        }
    }
    fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Pow => "^",
            Self::Concat => "&",
            Self::Eq => "=",
            Self::Ne => "<>",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}
#[derive(Clone, Debug)]
pub enum Expr {
    Literal(Atom),
    Ref(Address),
    Range(Address, Address),
    Unary(bool, Box<Self>),
    Percent(Box<Self>),
    Binary(Op, Box<Self>, Box<Self>),
    Call(String, Vec<Self>),
}
pub fn rectangle(
    a: &Address,
    b: &Address,
    home: &str,
) -> Result<(String, CellCoord, CellCoord), String> {
    let sheet = a.sheet.as_deref().unwrap_or(home);
    if b.sheet.as_ref().is_some_and(|s| s != sheet) {
        return Err("3-D range unsupported".into());
    }
    Ok((
        sheet.into(),
        CellCoord {
            row: a.coord.row.min(b.coord.row),
            col: a.coord.col.min(b.coord.col),
        },
        CellCoord {
            row: a.coord.row.max(b.coord.row),
            col: a.coord.col.max(b.coord.col),
        },
    ))
}
impl Expr {
    pub fn references(&self, home: &str, out: &mut Vec<CellRef>) -> Result<(), String> {
        match self {
            Self::Ref(a) => out.push(a.resolve(home)),
            Self::Range(a, b) => {
                let (sheet, start, end) = rectangle(a, b, home)?;
                for row in start.row..=end.row {
                    for col in start.col..=end.col {
                        out.push(CellRef {
                            sheet: sheet.clone(),
                            coord: CellCoord { row, col },
                        })
                    }
                }
            }
            Self::Unary(_, x) | Self::Percent(x) => x.references(home, out)?,
            Self::Binary(_, a, b) => {
                a.references(home, out)?;
                b.references(home, out)?
            }
            Self::Call(_, args) => {
                for x in args {
                    x.references(home, out)?
                }
            }
            Self::Literal(_) => {}
        }
        Ok(())
    }
    pub fn translate(&mut self, dr: i64, dc: i64) -> Result<(), String> {
        match self {
            Self::Ref(a) => a.translate(dr, dc)?,
            Self::Range(a, b) => {
                a.translate(dr, dc)?;
                b.translate(dr, dc)?
            }
            Self::Unary(_, x) | Self::Percent(x) => x.translate(dr, dc)?,
            Self::Binary(_, a, b) => {
                a.translate(dr, dc)?;
                b.translate(dr, dc)?
            }
            Self::Call(_, a) => {
                for x in a {
                    x.translate(dr, dc)?
                }
            }
            Self::Literal(_) => {}
        }
        Ok(())
    }
    pub fn unsupported(&self) -> Option<String> {
        match self {
            Self::Call(n, _) if !crate::eval::supported(n) => Some(n.clone()),
            Self::Call(_, a) => a.iter().find_map(Self::unsupported),
            Self::Binary(_, a, b) => a.unsupported().or_else(|| b.unsupported()),
            Self::Unary(_, a) | Self::Percent(a) => a.unsupported(),
            _ => None,
        }
    }
}
impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Literal(a) => match a {
                Atom::Number(n) => n.fmt(f),
                Atom::Bool(b) => f.write_str(if *b { "TRUE" } else { "FALSE" }),
                Atom::Text(s) => write!(f, "\"{}\"", s.replace('"', "\"\"")),
                Atom::Error(e) => f.write_str(e),
                Atom::Blank => Ok(()),
            },
            Self::Ref(a) => a.fmt(f),
            Self::Range(a, b) => write!(f, "{a}:{b}"),
            Self::Unary(minus, x) => write!(f, "({}{x})", if *minus { "-" } else { "+" }),
            Self::Percent(x) => write!(f, "({x})%"),
            Self::Binary(op, a, b) => write!(f, "({a}{}{b})", op.symbol()),
            Self::Call(n, args) => {
                write!(f, "{n}(")?;
                for (i, v) in args.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?
                    }
                    v.fmt(f)?
                }
                f.write_str(")")
            }
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Number(Decimal),
    Word(String),
    Quoted(String),
    Text(String),
    Error(String),
    Op(Op),
    Percent,
    Bang,
    Colon,
    L,
    R,
    Comma,
    End,
}
struct Lexer<'a> {
    src: &'a str,
}
impl Lexer<'_> {
    fn next(&mut self) -> Result<Tok, String> {
        self.src = self.src.trim_start();
        let s = self.src;
        let Some(c) = s.chars().next() else {
            return Ok(Tok::End);
        };
        if c == '\'' || c == '"' {
            let mut chars = s.char_indices().peekable();
            chars.next();
            let mut v = String::new();
            while let Some((i, ch)) = chars.next() {
                if ch == c {
                    if chars.peek().is_some_and(|(_, next)| *next == c) {
                        chars.next();
                        v.push(c);
                        continue;
                    }
                    self.src = &s[i + c.len_utf8()..];
                    return Ok(if c == '\'' {
                        Tok::Quoted(v)
                    } else {
                        Tok::Text(v)
                    });
                }
                v.push(ch)
            }
            return Err("unterminated quote".into());
        }
        if c == '#' {
            for err in [
                "#DIV/0!", "#VALUE!", "#REF!", "#N/A", "#NUM!", "#NULL!", "#NAME?",
            ] {
                if let Some(t) = s.strip_prefix(err) {
                    self.src = t;
                    return Ok(Tok::Error(err.into()));
                }
            }
        }
        if c.is_ascii_digit() || c == '.' && s.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
            let b = s.as_bytes();
            let mut j = 0;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'.') {
                j += 1
            }
            if matches!(b.get(j), Some(b'e' | b'E')) {
                j += 1;
                if matches!(b.get(j), Some(b'+' | b'-')) {
                    j += 1
                }
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1
                }
            }
            let num = Decimal::from_str(&s[..j])
                .or_else(|_| Decimal::from_scientific(&s[..j]))
                .map_err(|e| e.to_string())?;
            self.src = &s[j..];
            return Ok(Tok::Number(num));
        }
        if c.is_alphabetic() || c == '_' || c == '$' {
            let n = s
                .find(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '_' | '.' | '$'))
                .unwrap_or(s.len());
            self.src = &s[n..];
            return Ok(Tok::Word(s[..n].into()));
        }
        for (p, t) in [
            ("<=", Tok::Op(Op::Le)),
            (">=", Tok::Op(Op::Ge)),
            ("<>", Tok::Op(Op::Ne)),
            ("+", Tok::Op(Op::Add)),
            ("-", Tok::Op(Op::Sub)),
            // Recognize operator glyphs at token boundaries only. Do not
            // rewrite string constants, quoted sheet names or stored XML.
            ("−", Tok::Op(Op::Sub)),
            ("×", Tok::Op(Op::Mul)),
            ("÷", Tok::Op(Op::Div)),
            ("*", Tok::Op(Op::Mul)),
            ("/", Tok::Op(Op::Div)),
            ("^", Tok::Op(Op::Pow)),
            ("&", Tok::Op(Op::Concat)),
            ("=", Tok::Op(Op::Eq)),
            ("<", Tok::Op(Op::Lt)),
            (">", Tok::Op(Op::Gt)),
            ("!", Tok::Bang),
            (":", Tok::Colon),
            ("%", Tok::Percent),
            ("(", Tok::L),
            (")", Tok::R),
            (",", Tok::Comma),
            (";", Tok::Comma),
        ] {
            if let Some(tail) = s.strip_prefix(p) {
                self.src = tail;
                return Ok(t);
            }
        }
        Err(format!("unexpected formula character {c}"))
    }
}
struct Parser<'a> {
    lex: Lexer<'a>,
    look: Tok,
}
impl Parser<'_> {
    fn take(&mut self) -> Result<Tok, String> {
        Ok(std::mem::replace(&mut self.look, self.lex.next()?))
    }
    fn expect(&mut self, t: Tok) -> Result<(), String> {
        if self.look != t {
            return Err(format!("expected {t:?}"));
        }
        self.take()?;
        Ok(())
    }
    fn address(&mut self, word: String) -> Result<Address, String> {
        if self.look == Tok::Bang {
            self.take()?;
            let Tok::Word(cell) = self.take()? else {
                return Err("expected cell after !".into());
            };
            Address::parse(&cell, Some(word))
        } else {
            Address::parse(&word, None)
        }
    }
    fn primary(&mut self) -> Result<Expr, String> {
        let tok = self.take()?;
        let mut x = match tok {
            Tok::Number(n) => Expr::Literal(Atom::Number(n)),
            Tok::Text(s) => Expr::Literal(Atom::Text(s)),
            Tok::Error(e) => Expr::Literal(Atom::Error(e)),
            Tok::L => {
                let x = self.expression(1)?;
                self.expect(Tok::R)?;
                x
            }
            Tok::Op(op @ (Op::Add | Op::Sub)) => {
                Expr::Unary(op == Op::Sub, Box::new(self.primary()?))
            }
            Tok::Word(w) if self.look == Tok::L => {
                self.take()?;
                let mut args = Vec::new();
                if self.look != Tok::R {
                    loop {
                        args.push(if matches!(self.look, Tok::Comma | Tok::R) {
                            Expr::Literal(Atom::Blank)
                        } else {
                            self.expression(1)?
                        });
                        if self.look != Tok::Comma {
                            break;
                        }
                        self.take()?;
                    }
                }
                self.expect(Tok::R)?;
                Expr::Call(
                    w.to_ascii_uppercase()
                        .trim_start_matches("_XLFN.")
                        .to_owned(),
                    args,
                )
            }
            Tok::Word(w)
                if self.look != Tok::Bang
                    && (w.eq_ignore_ascii_case("true") || w.eq_ignore_ascii_case("false")) =>
            {
                Expr::Literal(Atom::Bool(w.eq_ignore_ascii_case("true")))
            }
            Tok::Word(w) | Tok::Quoted(w) => {
                let a = self.address(w)?;
                if self.look == Tok::Colon {
                    self.take()?;
                    let w = match self.take()? {
                        Tok::Word(w) | Tok::Quoted(w) => w,
                        _ => return Err("expected range endpoint".into()),
                    };
                    Expr::Range(a, self.address(w)?)
                } else {
                    Expr::Ref(a)
                }
            }
            _ => return Err(format!("unexpected token {tok:?}")),
        };
        while self.look == Tok::Percent {
            self.take()?;
            x = Expr::Percent(Box::new(x))
        }
        Ok(x)
    }
    fn expression(&mut self, min: u8) -> Result<Expr, String> {
        let mut x = self.primary()?;
        while let Tok::Op(op) = self.look {
            let l = op.level();
            if l < min {
                break;
            }
            self.take()?;
            let rhs = self.expression(l + 1)?;
            x = Expr::Binary(op, Box::new(x), Box::new(rhs))
        }
        Ok(x)
    }
}
pub fn parse(formula: &str) -> Result<Expr, String> {
    let s = formula.trim();
    let mut lex = Lexer {
        src: s.strip_prefix('=').unwrap_or(s),
    };
    let look = lex.next()?;
    let mut p = Parser { lex, look };
    let x = p.expression(1)?;
    p.expect(Tok::End)?;
    Ok(x)
}
