use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};
pub const MAX_ROW: u32 = 1_048_576;
pub const MAX_COL: u32 = 16_384;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "WireCoord")]
pub struct CellCoord {
    pub row: u32,
    pub col: u32,
}
#[derive(Deserialize)]
struct WireCoord {
    row: u32,
    col: u32,
}
impl TryFrom<WireCoord> for CellCoord {
    type Error = &'static str;
    fn try_from(v: WireCoord) -> Result<Self, Self::Error> {
        Self::new(v.row, v.col)
    }
}
impl CellCoord {
    pub fn new(row: u32, col: u32) -> Result<Self, &'static str> {
        if (1..=MAX_ROW).contains(&row) && (1..=MAX_COL).contains(&col) {
            Ok(Self { row, col })
        } else {
            Err("address outside Excel grid")
        }
    }
}
impl FromStr for CellCoord {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.strip_prefix('$').unwrap_or(s);
        let n = s.bytes().take_while(u8::is_ascii_alphabetic).count();
        if n == 0 || n > 3 {
            return Err("invalid A1 column");
        }
        let col = s[..n].bytes().fold(0u32, |c, b| {
            c * 26 + u32::from(b.to_ascii_uppercase() - b'A') + 1
        });
        let digits = s[n..].strip_prefix('$').unwrap_or(&s[n..]);
        if digits.is_empty()
            || !digits.bytes().all(|c| c.is_ascii_digit())
            || digits.starts_with('0')
        {
            return Err("invalid A1 row");
        }
        Self::new(digits.parse().map_err(|_| "invalid A1 row")?, col)
    }
}
impl fmt::Display for CellCoord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut n = self.col;
        let mut buf = [0; 7];
        let mut i = buf.len();
        while n > 0 {
            n -= 1;
            i -= 1;
            buf[i] = b'A' + (n % 26) as u8;
            n /= 26;
        }
        write!(
            f,
            "{}{}",
            std::str::from_utf8(&buf[i..]).map_err(|_| fmt::Error)?,
            self.row
        )
    }
}
pub fn format_sheet(name: &str) -> String {
    if name.is_empty()
        || name
            .chars()
            .any(|c| !c.is_alphanumeric() && c != '_' && c != '.')
    {
        format!("'{}'", name.replace('\'', "''"))
    } else {
        name.to_owned()
    }
}
fn split_sheet(s: &str) -> Result<(String, &str), &'static str> {
    let (sheet, address) = s.rsplit_once('!').ok_or("a sheet name is required")?;
    let name = if let Some(q) = sheet.strip_prefix('\'').and_then(|q| q.strip_suffix('\'')) {
        let mut chars = q.chars();
        let mut name = String::new();
        while let Some(c) = chars.next() {
            if c == '\'' && chars.next() != Some('\'') {
                return Err("invalid quoted sheet");
            }
            name.push(c)
        }
        name
    } else {
        if sheet.contains(['\'', '!']) {
            return Err("invalid sheet name");
        }
        sheet.to_owned()
    };
    if name.is_empty() {
        return Err("empty sheet name");
    }
    Ok((name, address))
}
#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub struct CellRef {
    pub sheet: String,
    pub coord: CellCoord,
}
impl FromStr for CellRef {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (sheet, addr) = split_sheet(s)?;
        Ok(Self {
            sheet,
            coord: addr.parse()?,
        })
    }
}
impl fmt::Display for CellRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}!{}", format_sheet(&self.sheet), self.coord)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CellRange {
    pub sheet: String,
    pub start: CellCoord,
    pub end: CellCoord,
}
impl FromStr for CellRange {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (sheet, addr) = split_sheet(s)?;
        let (a, b) = addr.split_once(':').unwrap_or((addr, addr));
        let start: CellCoord = a.parse()?;
        let end: CellCoord = b.parse()?;
        if start.row > end.row || start.col > end.col {
            return Err("inverted range");
        }
        Ok(Self { sheet, start, end })
    }
}
impl fmt::Display for CellRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}!{}:{}",
            format_sheet(&self.sheet),
            self.start,
            self.end
        )
    }
}
