//! Native SpreadsheetML reader and incremental calculation.
pub mod eval;
pub mod fixture;
pub mod formula;
mod graph;
mod layout;
mod reader;
mod writer;
pub use eval::Value;
pub use graph::*;
pub use layout::*;
use pe_core::{CellCoord, CellRange, CellRef, Decimal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use thiserror::Error;
pub use writer::{valid_input_text, write_verified_copy, write_verified_inputs};
#[derive(Debug, Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
    #[error(transparent)]
    Xml(#[from] quick_xml::Error),
}
type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug, Default)]
pub struct Style {
    pub num_fmt: u32,
    pub percent_places: Option<u32>,
    pub decimal_places: Option<u32>,
    pub indent: u32,
}
#[derive(Clone, Debug)]
pub struct Formula {
    pub text: String,
    pub ast: std::result::Result<formula::Expr, String>,
}
#[derive(Clone, Debug)]
pub struct Cell {
    pub value: Value,
    pub style: usize,
    pub formula: Option<Formula>,
}
#[derive(Clone, Debug, Default)]
pub struct Sheet {
    pub cells: HashMap<CellCoord, Cell>,
    pub merges: Vec<CellRange>,
    pub headers: BTreeMap<u32, Header>,
    pub rows: BTreeMap<u32, RowLayout>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChartSeries {
    pub title: String,
    pub x_range: String,
    pub y_range: String,
    pub x_samples: BTreeMap<u32, String>,
    pub y_samples: BTreeMap<u32, String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Chart {
    pub part: String,
    pub title: String,
    pub series: Vec<ChartSeries>,
}
#[derive(Debug, Default)]
pub struct Workbook {
    pub sheets: BTreeMap<String, Sheet>,
    pub sheet_order: Vec<String>,
    sheet_parts: HashMap<String, String>,
    pub styles: Vec<Style>,
    pub charts: Vec<Chart>,
    pub upstream: HashMap<CellRef, Vec<CellRef>>,
    pub downstream: HashMap<CellRef, Vec<CellRef>>,
    pub(crate) invalid: HashMap<CellRef, String>,
    pub(crate) iteration_limit: usize,
    pub(crate) cycles: std::collections::HashSet<CellRef>,
    pub(crate) untrusted: std::collections::HashSet<CellRef>,
}
impl Workbook {
    fn sheet_name(&self, name: &str) -> Option<&str> {
        self.sheets
            .get_key_value(name)
            .map(|(key, _)| key.as_str())
            .or_else(|| {
                self.sheet_order
                    .iter()
                    .find(|key| key.eq_ignore_ascii_case(name))
                    .map(String::as_str)
            })
    }
    fn resolved<'a>(&self, r: &'a CellRef) -> std::borrow::Cow<'a, CellRef> {
        match self.sheet_name(&r.sheet) {
            Some(name) if name != r.sheet => std::borrow::Cow::Owned(CellRef {
                sheet: name.to_owned(),
                coord: r.coord,
            }),
            _ => std::borrow::Cow::Borrowed(r),
        }
    }
    pub fn cell(&self, r: &CellRef) -> Option<&Cell> {
        self.sheets
            .get(self.sheet_name(&r.sheet)?)?
            .cells
            .get(&r.coord)
    }
    pub fn cell_count(&self) -> usize {
        self.sheets.values().map(|s| s.cells.len()).sum()
    }
    pub fn formula_count(&self) -> usize {
        self.sheets
            .values()
            .map(|s| s.cells.values().filter(|c| c.formula.is_some()).count())
            .sum()
    }
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        Self::read(std::fs::File::open(path)?)
    }
    pub fn read(input: impl std::io::Read + std::io::Seek) -> Result<Self> {
        reader::load(input)
    }
}
