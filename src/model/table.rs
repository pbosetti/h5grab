//! Viewing datasets (and some groups) as tables of rows and columns.
//!
//! HDF5 has no table type, so several layouts are mapped onto one model:
//!
//! * compound datasets (PyTables/H5TB tables, numpy structured arrays):
//!   one row per element, one column per (flattened) field;
//! * 1-D arrays: one column; 2-D arrays: one column per index of the last
//!   dimension (names from a `columns`-like attribute when present);
//! * N-D arrays: like 2-D, plus index columns for the leading dimensions;
//! * groups holding equal-length 1-D datasets: one column per dataset;
//! * pandas `to_hdf(format="fixed")` frames.

use anyhow::{Context, Result, bail};
use hdf5::{Dataset, File, Group};

use crate::h5::htype::{HType, MemType};
use crate::h5::raw::{Block, Extent, read_dataset};
use crate::h5::value::{Cell, Ctx, cell_json, decode_cell, json_str, write_json};
use crate::model::attrs;
use crate::model::tree::{FileTree, GroupTable, NodeKind};

/// Fixed arrays with at most this many elements are split into columns.
const MAX_FLAT: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    Compound,
    Vector,
    Matrix,
    NdArray,
    Scalar,
    Columns,
    Pandas,
}

impl TableKind {
    pub fn label(self) -> &'static str {
        match self {
            TableKind::Compound => "compound table",
            TableKind::Vector => "vector",
            TableKind::Matrix => "matrix",
            TableKind::NdArray => "n-d array",
            TableKind::Scalar => "scalar",
            TableKind::Columns => "column group",
            TableKind::Pandas => "pandas frame",
        }
    }
}

/// One dataset feeding a table.
pub struct Source {
    pub path: String,
    ds: Dataset,
    mem: MemType,
    pub dims: Vec<u64>,
    pub rows: u64,
    /// Elements per row.
    inner: u64,
    /// Rows per index of the first dimension.
    rpd0: u64,
    row_dims: Vec<u64>,
    missing_filters: Vec<String>,
}

impl Source {
    fn open(file: &File, path: &str, split_last: bool) -> Result<Self> {
        let ds = file.dataset(path).with_context(|| format!("cannot open dataset {path}"))?;
        let mem = MemType::for_dataset(ds.id()).with_context(|| format!("unsupported type in {path}"))?;
        let extent = Extent::of_dataset(ds.id())?;
        let dims = extent.dims().to_vec();
        let (row_dims, inner) = match &extent {
            Extent::Null => (vec![0], 1),
            Extent::Scalar => (vec![], 1),
            Extent::Simple { dims, .. } => {
                if split_last && dims.len() >= 2 && !mem.ty.is_compound() {
                    (dims[..dims.len() - 1].to_vec(), *dims.last().unwrap())
                } else {
                    (dims.clone(), 1)
                }
            }
        };
        let rows = row_dims.iter().product::<u64>();
        let rpd0 = row_dims.iter().skip(1).product::<u64>().max(1);
        let missing_filters = crate::model::info::missing_filters(&ds);
        Ok(Source { path: path.to_owned(), ds, mem, dims, rows, inner, rpd0, row_dims, missing_filters })
    }

    fn row_bytes(&self) -> usize {
        self.inner as usize * self.mem.ty.size()
    }

    /// Reads the slab covering rows `[start, start+count)`; returns it with its first row.
    fn read(&self, start: u64, count: u64) -> Result<(Block, u64)> {
        self.read_raw(start, count).map_err(|e| {
            if self.missing_filters.is_empty() {
                e
            } else {
                anyhow::anyhow!(crate::model::info::missing_filter_hint(&self.missing_filters))
            }
        })
    }

    fn read_raw(&self, start: u64, count: u64) -> Result<(Block, u64)> {
        if self.dims.is_empty() {
            return Ok((read_dataset(self.ds.id(), &self.mem, None)?, 0));
        }
        let d0 = start / self.rpd0;
        let d1 = (start + count).div_ceil(self.rpd0);
        let block = read_dataset(self.ds.id(), &self.mem, Some((d0, d1.saturating_sub(d0))))?;
        Ok((block, d0 * self.rpd0))
    }
}

/// Where a column's values come from.
#[derive(Clone, Debug)]
pub enum ColSrc {
    Data { src: usize, inner: u64, offset: usize, ty: HType },
    /// Index along a leading dimension of an N-D array.
    Index { dim: usize },
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub src: ColSrc,
}

impl Column {
    pub fn type_label(&self) -> String {
        match &self.src {
            ColSrc::Data { ty, .. } => ty.short(),
            ColSrc::Index { .. } => "index".into(),
        }
    }

    pub fn ty(&self) -> Option<&HType> {
        match &self.src {
            ColSrc::Data { ty, .. } => Some(ty),
            ColSrc::Index { .. } => None,
        }
    }
}

pub struct Table {
    pub kind: TableKind,
    pub nrows: u64,
    /// Flattened leaf columns (CSV, preview).
    pub columns: Vec<Column>,
    /// Top-level fields, values possibly nested (JSON).
    pub fields: Vec<Column>,
    pub sources: Vec<Source>,
    /// Things the user should know (skipped columns…).
    pub notes: Vec<String>,
    index_dims: Vec<u64>,
    ctx: Ctx,
}

struct Leaf {
    name: String,
    offset: usize,
    ty: HType,
}

fn leaves(ty: &HType, prefix: &str, offset: usize, out: &mut Vec<Leaf>) {
    match ty {
        HType::Compound { fields, .. } => {
            for f in fields {
                let name = if prefix.is_empty() { f.name.clone() } else { format!("{prefix}.{}", f.name) };
                leaves(&f.ty, &name, offset + f.offset, out);
            }
        }
        HType::Array { dims, base } if dims.iter().product::<usize>() <= MAX_FLAT => {
            let total: usize = dims.iter().product();
            for i in 0..total {
                let idx = unravel(i as u64, &dims.iter().map(|&d| d as u64).collect::<Vec<_>>());
                let idx: Vec<String> = idx.iter().map(|x| x.to_string()).collect();
                let name = format!("{prefix}[{}]", idx.join(","));
                leaves(base, &name, offset + i * base.size(), out);
            }
        }
        _ => out.push(Leaf {
            name: if prefix.is_empty() { "value".into() } else { prefix.to_owned() },
            offset,
            ty: ty.clone(),
        }),
    }
}

fn unravel(mut i: u64, dims: &[u64]) -> Vec<u64> {
    let mut idx = vec![0; dims.len()];
    for (k, &d) in dims.iter().enumerate().rev() {
        if d > 0 {
            idx[k] = i % d;
            i /= d;
        }
    }
    idx
}

fn base_name(path: &str) -> String {
    path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("value").to_owned()
}

impl Table {
    /// Opens the table view of a tree node.
    pub fn open(tree: &FileTree, idx: usize) -> Result<Self> {
        let node = &tree.nodes[idx];
        Self::open_kind(&tree.file, &node.path, &node.kind)
    }

    /// Opens the table view of the object at `path`, described by `kind`.
    pub fn open_kind(file: &File, path: &str, kind: &NodeKind) -> Result<Self> {
        match kind {
            NodeKind::Dataset(_) => Self::from_dataset(file, path),
            NodeKind::Group { table: Some(GroupTable::Columns { members, .. }), .. } => {
                Self::from_columns(file, path, members)
            }
            NodeKind::Group { table: Some(GroupTable::Pandas { .. }), .. } => {
                Self::from_pandas(file, path)
            }
            _ => bail!("{path} is not a table"),
        }
    }

    /// Keeps only the named columns, in the given order.
    ///
    /// A name selects a leaf column (`pos.x`) or everything below a compound
    /// or array field (`pos` selects `pos.x` and `pos.y`).
    pub fn select_columns(&mut self, names: &[String]) -> Result<()> {
        let under = |col: &str, sel: &str| {
            col == sel || col.starts_with(&format!("{sel}.")) || col.starts_with(&format!("{sel}["))
        };
        let mut columns = Vec::new();
        let mut fields = Vec::new();
        for sel in names {
            let picked: Vec<Column> =
                self.columns.iter().filter(|c| under(&c.name, sel)).cloned().collect();
            if picked.is_empty() {
                let all: Vec<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
                bail!("no column named {sel:?}; available: {}", all.join(", "));
            }
            for c in picked {
                if !columns.iter().any(|x: &Column| x.name == c.name) {
                    columns.push(c);
                }
            }
            for f in &self.fields {
                let hit = under(&f.name, sel) || under(sel, &f.name);
                if hit && !fields.iter().any(|x: &Column| x.name == f.name) {
                    fields.push(f.clone());
                }
            }
        }
        self.columns = columns;
        self.fields = fields;
        Ok(())
    }

    /// Opens a table by path, detecting group tables like the tree does.
    pub fn open_path(tree: &FileTree, path: &str) -> Result<Self> {
        match tree.find(path) {
            Some(idx) => Self::open(tree, idx),
            None => bail!("no object at {path}"),
        }
    }

    pub fn from_dataset(file: &File, path: &str) -> Result<Self> {
        let src = Source::open(file, path, true)?;
        let ty = src.mem.ty.clone();
        let name = base_name(path);
        let rank = src.dims.len();
        let kind = if ty.is_compound() {
            if rank == 0 { TableKind::Scalar } else { TableKind::Compound }
        } else {
            match rank {
                0 => TableKind::Scalar,
                1 => TableKind::Vector,
                2 => TableKind::Matrix,
                _ => TableKind::NdArray,
            }
        };
        let mut columns = Vec::new();
        let mut fields = Vec::new();
        let index_dims = if src.row_dims.len() >= 2 { src.row_dims.clone() } else { Vec::new() };
        for d in 0..index_dims.len() {
            let c = Column { name: format!("i{d}"), src: ColSrc::Index { dim: d } };
            columns.push(c.clone());
            fields.push(c);
        }
        if ty.is_compound() {
            let mut lv = Vec::new();
            leaves(&ty, "", 0, &mut lv);
            for l in lv {
                columns.push(Column {
                    name: l.name,
                    src: ColSrc::Data { src: 0, inner: 0, offset: l.offset, ty: l.ty },
                });
            }
            if let HType::Compound { fields: fs, .. } = &ty {
                for f in fs {
                    fields.push(Column {
                        name: f.name.clone(),
                        src: ColSrc::Data { src: 0, inner: 0, offset: f.offset, ty: f.ty.clone() },
                    });
                }
            }
        } else {
            let header = if src.inner > 1 {
                attrs::header_names(&src.ds, src.inner as usize)
            } else {
                None
            };
            for k in 0..src.inner {
                let cname = match &header {
                    Some(h) => h[k as usize].clone(),
                    None if rank >= 2 => format!("{name}[{k}]"),
                    None => name.clone(),
                };
                let mut lv = Vec::new();
                leaves(&ty, &cname, 0, &mut lv);
                for l in lv {
                    columns.push(Column {
                        name: l.name,
                        src: ColSrc::Data { src: 0, inner: k, offset: l.offset, ty: l.ty },
                    });
                }
                fields.push(Column {
                    name: cname,
                    src: ColSrc::Data { src: 0, inner: k, offset: 0, ty: ty.clone() },
                });
            }
        }
        let ctx = Ctx { loc: src.ds.id() };
        Ok(Table {
            kind,
            nrows: src.rows,
            columns,
            fields,
            sources: vec![src],
            notes: Vec::new(),
            index_dims,
            ctx,
        })
    }

    pub fn from_columns(file: &File, path: &str, members: &[String]) -> Result<Self> {
        let mut sources = Vec::new();
        let mut columns = Vec::new();
        let mut fields = Vec::new();
        let mut nrows = u64::MAX;
        for m in members {
            let p = crate::model::tree::join(path, m);
            let s = Source::open(file, &p, false)?;
            let si = sources.len();
            let mut lv = Vec::new();
            leaves(&s.mem.ty, m, 0, &mut lv);
            for l in lv {
                columns.push(Column {
                    name: l.name,
                    src: ColSrc::Data { src: si, inner: 0, offset: l.offset, ty: l.ty },
                });
            }
            fields.push(Column {
                name: m.clone(),
                src: ColSrc::Data { src: si, inner: 0, offset: 0, ty: s.mem.ty.clone() },
            });
            nrows = nrows.min(s.rows);
            sources.push(s);
        }
        let ctx = Ctx { loc: file.id() };
        Ok(Table {
            kind: TableKind::Columns,
            nrows: if sources.is_empty() { 0 } else { nrows },
            columns,
            fields,
            sources,
            notes: Vec::new(),
            index_dims: Vec::new(),
            ctx,
        })
    }

    pub fn from_pandas(file: &File, path: &str) -> Result<Self> {
        let group: Group = file.group(path)?;
        let join = |n: &str| crate::model::tree::join(path, n);
        let mut sources = Vec::new();
        let mut cols: Vec<(String, Column, Column)> = Vec::new(); // (name, leaf, field)
        let mut notes = Vec::new();

        let index = Source::open(file, &join("axis1"), false)?;
        let nrows = index.rows;
        let mut lv = Vec::new();
        leaves(&index.mem.ty, "index", 0, &mut lv);
        let index_cols: Vec<Column> = lv
            .into_iter()
            .map(|l| Column { name: l.name, src: ColSrc::Data { src: 0, inner: 0, offset: l.offset, ty: l.ty } })
            .collect();
        let index_field = Column {
            name: "index".into(),
            src: ColSrc::Data { src: 0, inner: 0, offset: 0, ty: index.mem.ty.clone() },
        };
        sources.push(index);

        let members = group.member_names().unwrap_or_default();
        let mut b = 0;
        while members.contains(&format!("block{b}_items")) {
            let items_ds = file.dataset(&join(&format!("block{b}_items")))?;
            let items = read_strings(&items_ds).unwrap_or_default();
            let vpath = join(&format!("block{b}_values"));
            match Source::open(file, &vpath, true) {
                Ok(s) if s.dims.len() == 2 && s.dims[0] == nrows && s.inner as usize == items.len() => {
                    let si = sources.len();
                    for (k, item) in items.iter().enumerate() {
                        let leaf = Column {
                            name: item.clone(),
                            src: ColSrc::Data { src: si, inner: k as u64, offset: 0, ty: s.mem.ty.clone() },
                        };
                        cols.push((item.clone(), leaf.clone(), leaf));
                    }
                    sources.push(s);
                }
                _ => notes.push(format!(
                    "skipped column(s) {}: stored as pickled Python objects",
                    items.join(", ")
                )),
            }
            b += 1;
        }
        // Order columns as in axis0.
        if let Ok(ax0) = file.dataset(&join("axis0"))
            && let Ok(order) = read_strings(&ax0) {
                cols.sort_by_key(|(n, _, _)| order.iter().position(|o| o == n).unwrap_or(usize::MAX));
            }
        let mut columns = index_cols;
        let mut fields = vec![index_field];
        for (_, leaf, field) in cols {
            columns.push(leaf);
            fields.push(field);
        }
        let ctx = Ctx { loc: file.id() };
        Ok(Table {
            kind: TableKind::Pandas,
            nrows,
            columns,
            fields,
            sources,
            notes,
            index_dims: Vec::new(),
            ctx,
        })
    }

    /// Approximate bytes read per row (for chunking).
    pub fn row_bytes(&self) -> usize {
        self.sources.iter().map(|s| s.row_bytes()).sum::<usize>().max(1)
    }

    /// Reads rows `[start, start+count)` (clamped to the table).
    pub fn read(&self, start: u64, count: u64) -> Result<Rows<'_>> {
        let start = start.min(self.nrows);
        let count = count.min(self.nrows - start);
        let mut blocks = Vec::with_capacity(self.sources.len());
        if count > 0 {
            for s in &self.sources {
                blocks.push(s.read(start, count).with_context(|| format!("reading {}", s.path))?);
            }
        }
        Ok(Rows { table: self, start, len: count, blocks })
    }
}

/// A window of decoded-on-demand rows.
pub struct Rows<'a> {
    table: &'a Table,
    pub start: u64,
    pub len: u64,
    blocks: Vec<(Block, u64)>,
}

impl Rows<'_> {
    fn bytes(&self, row: u64, src: usize, inner: u64, offset: usize) -> &[u8] {
        let s = &self.table.sources[src];
        let (block, first) = &self.blocks[src];
        let abs = self.start + row;
        let elem = ((abs - first) * s.inner + inner) as usize;
        &block.elem(elem)[offset..]
    }

    fn index_value(&self, row: u64, dim: usize) -> u64 {
        unravel(self.start + row, &self.table.index_dims)[dim]
    }

    /// Decoded value of leaf column `col` at row `row` (relative to `start`).
    pub fn cell(&self, row: u64, col: usize) -> Cell {
        match &self.table.columns[col].src {
            ColSrc::Data { src, inner, offset, ty } => {
                decode_cell(ty, self.bytes(row, *src, *inner, *offset), self.table.ctx)
            }
            ColSrc::Index { dim } => Cell::UInt(self.index_value(row, *dim)),
        }
    }

    /// Appends field `field` of row `row` as JSON.
    pub fn field_json(&self, row: u64, field: usize, out: &mut Vec<u8>) {
        match &self.table.fields[field].src {
            ColSrc::Data { src, inner, offset, ty } => {
                write_json(ty, self.bytes(row, *src, *inner, *offset), self.table.ctx, out)
            }
            ColSrc::Index { dim } => cell_json(&Cell::UInt(self.index_value(row, *dim)), out),
        }
    }

    /// Appends row `row` as a JSON object.
    pub fn record_json(&self, row: u64, out: &mut Vec<u8>) {
        out.push(b'{');
        for f in 0..self.table.fields.len() {
            if f > 0 {
                out.push(b',');
            }
            json_str(&self.table.fields[f].name, out);
            out.push(b':');
            self.field_json(row, f, out);
        }
        out.push(b'}');
    }
}

fn read_strings(ds: &Dataset) -> Result<Vec<String>> {
    let mem = MemType::for_dataset(ds.id())?;
    let block = read_dataset(ds.id(), &mem, None)?;
    let ctx = Ctx { loc: ds.id() };
    Ok((0..block.n).map(|i| decode_cell(&mem.ty, block.elem(i), ctx).text().into_owned()).collect())
}
