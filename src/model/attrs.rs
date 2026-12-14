//! Reading attributes as decoded values.

use anyhow::Result;
use hdf5::Location;

use crate::h5::htype::MemType;
use crate::h5::raw::{Extent, read_attr};
use crate::h5::value::{Cell, Ctx, decode_cell};

/// Max number of elements decoded per attribute (previews only).
const MAX_ELEMS: usize = 10_000;

#[derive(Clone, Debug)]
pub struct AttrEntry {
    pub name: String,
    pub ty: String,
    pub ty_long: String,
    pub shape: String,
    pub values: Vec<Cell>,
    pub total: u64,
    pub scalar: bool,
    pub error: Option<String>,
}

impl AttrEntry {
    /// Compact one-line rendering of the value.
    pub fn value_text(&self) -> String {
        if let Some(e) = &self.error {
            return format!("<{e}>");
        }
        if self.scalar && self.values.len() == 1 {
            return self.values[0].text().into_owned();
        }
        let mut parts: Vec<String> = self
            .values
            .iter()
            .map(|c| match c {
                Cell::Str(s) | Cell::Enum(s) => format!("{s:?}"),
                other => other.text().into_owned(),
            })
            .collect();
        if self.total as usize > self.values.len() {
            parts.push(format!("… +{}", self.total as usize - self.values.len()));
        }
        format!("[{}]", parts.join(", "))
    }
}

/// Decodes every element of the attribute `name` of `loc`.
pub fn read(loc: &Location, name: &str) -> Result<(Extent, MemType, Vec<Cell>)> {
    let attr = loc.attr(name)?;
    let mem = MemType::for_attr(attr.id())?;
    let (extent, block) = read_attr(attr.id(), &mem)?;
    let ctx = Ctx { loc: loc.id() };
    let n = block.n.min(MAX_ELEMS);
    let cells = (0..n).map(|i| decode_cell(&mem.ty, block.elem(i), ctx)).collect();
    Ok((extent, mem, cells))
}

/// All attributes of an object, in creation order when tracked.
pub fn list(loc: &Location) -> Vec<AttrEntry> {
    let names = loc.attr_names().unwrap_or_default();
    names
        .into_iter()
        .map(|name| match read(loc, &name) {
            Ok((extent, mem, values)) => AttrEntry {
                ty: mem.ty.short(),
                ty_long: mem.ty.describe(),
                shape: match &extent {
                    Extent::Scalar => "scalar".into(),
                    Extent::Null => "null".into(),
                    Extent::Simple { dims, .. } => {
                        dims.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("×")
                    }
                },
                scalar: matches!(extent, Extent::Scalar)
                    || (extent.dims().len() == 1 && extent.dims()[0] == 1),
                total: extent.npoints(),
                values,
                error: None,
                name,
            },
            Err(e) => AttrEntry {
                name,
                ty: "?".into(),
                ty_long: "?".into(),
                shape: "?".into(),
                values: Vec::new(),
                total: 0,
                scalar: true,
                error: Some(e.to_string()),
            },
        })
        .collect()
}

/// A single string attribute (first element if it is an array).
pub fn string_attr(loc: &Location, name: &str) -> Option<String> {
    if !loc.attr_names().ok()?.iter().any(|n| n == name) {
        return None;
    }
    let (_, _, cells) = read(loc, name).ok()?;
    match cells.into_iter().next()? {
        Cell::Str(s) | Cell::Enum(s) => Some(s),
        _ => None,
    }
}

/// A string-array attribute.
pub fn strings_attr(loc: &Location, name: &str) -> Option<Vec<String>> {
    let (_, _, cells) = read(loc, name).ok()?;
    cells
        .into_iter()
        .map(|c| match c {
            Cell::Str(s) | Cell::Enum(s) => Some(s),
            _ => None,
        })
        .collect()
}

/// Attribute names conventionally holding the column names of a 2-D array.
const HEADER_ATTRS: &[&str] = &[
    "columns",
    "column_names",
    "colnames",
    "col_names",
    "field_names",
    "fields",
    "names",
    "header",
    "headers",
    "labels",
];

/// Column names stored in an attribute, if one matches the expected count.
pub fn header_names(loc: &Location, ncols: usize) -> Option<Vec<String>> {
    let names = loc.attr_names().ok()?;
    for cand in HEADER_ATTRS {
        if let Some(found) = names.iter().find(|n| n.eq_ignore_ascii_case(cand))
            && let Some(v) = strings_attr(loc, found)
                && v.len() == ncols {
                    return Some(v);
                }
    }
    None
}
