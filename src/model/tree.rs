//! The object tree of an HDF5 file, loaded eagerly.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use hdf5::{File, Group, IndexType, IterationOrder, LinkType, LocationType};

use crate::h5::htype::{HType, MemType};
use crate::h5::raw::Extent;
use crate::model::attrs;

/// What a dataset looks like, for icons and table detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsClass {
    /// 1-D (or N-D) array of compound elements.
    Table,
    Matrix,
    Vector,
    Cube,
    Scalar,
    Empty,
}

#[derive(Clone, Debug)]
pub struct DsSummary {
    pub extent: Extent,
    pub ty: Option<HType>,
    pub class: DsClass,
}

impl DsSummary {
    pub fn shape_text(&self) -> String {
        match &self.extent {
            Extent::Null => "null".into(),
            Extent::Scalar => "scalar".into(),
            Extent::Simple { dims, .. } => {
                dims.iter().map(|d| group_digits(*d)).collect::<Vec<_>>().join("×")
            }
        }
    }

    pub fn type_text(&self) -> String {
        self.ty.as_ref().map(|t| t.short()).unwrap_or_else(|| "?".into())
    }
}

/// How a group can be read as a single table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupTable {
    /// Equal-length 1-D datasets, one per column (member names in order).
    Columns { rows: u64, members: Vec<String> },
    /// A DataFrame written by `pandas.to_hdf(format="fixed")`.
    Pandas { rows: u64 },
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Group { table: Option<GroupTable>, alias_of: Option<String> },
    Dataset(DsSummary),
    Datatype,
    SoftLink { target: String, ok: bool },
    ExternalLink { file: String, path: String },
    Broken(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub path: String,
    pub kind: NodeKind,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub depth: usize,
    /// Set on datasets that are columns of a group table (index of that group).
    pub covered_by: Option<usize>,
    /// Bookkeeping written by a library (PyTables indexes), not user data.
    pub internal: bool,
}

impl Node {
    pub fn is_group(&self) -> bool {
        matches!(self.kind, NodeKind::Group { .. })
    }

    /// True if this node can be previewed/exported as a table.
    pub fn is_tabular(&self) -> bool {
        match &self.kind {
            NodeKind::Dataset(s) => s.ty.is_some() && s.extent != Extent::Null,
            NodeKind::Group { table, alias_of } => table.is_some() && alias_of.is_none(),
            _ => false,
        }
    }

    /// True for "real" tables worth exporting in bulk (not scalars or empties).
    pub fn is_bulk_exportable(&self) -> bool {
        match &self.kind {
            _ if self.internal => false,
            NodeKind::Dataset(s) => {
                s.ty.is_some()
                    && self.covered_by.is_none()
                    && matches!(s.class, DsClass::Table | DsClass::Matrix | DsClass::Vector | DsClass::Cube)
            }
            NodeKind::Group { .. } => self.is_tabular(),
            _ => false,
        }
    }
}

pub struct FileTree {
    pub file: File,
    pub path: PathBuf,
    pub size: u64,
    pub nodes: Vec<Node>,
}

const MAX_DEPTH: usize = 64;

impl FileTree {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut tree = FileTree { file, path: path.to_owned(), size, nodes: Vec::new() };
        tree.nodes.push(Node {
            name: "/".into(),
            path: "/".into(),
            kind: NodeKind::Group { table: None, alias_of: None },
            parent: None,
            children: Vec::new(),
            depth: 0,
            covered_by: None,
            internal: false,
        });
        let mut seen = HashMap::new();
        if let Ok(info) = tree.file.loc_info() {
            seen.insert(format!("{:?}", info.token), "/".to_owned());
        }
        let root: Group = (*tree.file).clone();
        tree.walk(&root, 0, &mut seen);
        Ok(tree)
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        let norm = normalize(path);
        self.nodes.iter().position(|n| n.path == norm)
    }

    pub fn file_name(&self) -> String {
        self.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Indices of all descendants of `idx` (including itself), depth-first.
    pub fn subtree(&self, idx: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![idx];
        while let Some(i) = stack.pop() {
            out.push(i);
            stack.extend(self.nodes[i].children.iter().rev());
        }
        out
    }

    fn walk(&mut self, group: &Group, idx: usize, seen: &mut HashMap<String, String>) {
        let links = group
            .links(IndexType::CreationOrder, IterationOrder::Increasing)
            .or_else(|_| group.links(IndexType::Name, IterationOrder::Increasing))
            .unwrap_or_default();
        let depth = self.nodes[idx].depth + 1;
        for (name, info) in links {
            let path = join(&self.nodes[idx].path, &name);
            let kind = match info.link_type {
                LinkType::Soft => {
                    let target = link_value(group, &name).unwrap_or_else(|| "?".into());
                    let ok = group.loc_type_by_name(&name).is_ok();
                    NodeKind::SoftLink { target, ok }
                }
                LinkType::External => {
                    let (file, path) = external_link(group, &name).unwrap_or_default();
                    NodeKind::ExternalLink { file, path }
                }
                LinkType::Hard => match group.loc_info_by_name(&name) {
                    Err(e) => NodeKind::Broken(e.to_string()),
                    Ok(li) => {
                        let token = format!("{:?}", li.token);
                        match li.loc_type {
                            LocationType::Group => {
                                let alias_of = seen.get(&token).cloned();
                                if alias_of.is_none() {
                                    seen.insert(token, path.clone());
                                }
                                NodeKind::Group { table: None, alias_of }
                            }
                            LocationType::Dataset => match group.dataset(&name) {
                                Ok(ds) => NodeKind::Dataset(summarize(&ds)),
                                Err(e) => NodeKind::Broken(e.to_string()),
                            },
                            LocationType::NamedDatatype => NodeKind::Datatype,
                            #[allow(unreachable_patterns)]
                            _ => NodeKind::Broken("unsupported object type".into()),
                        }
                    }
                },
            };
            let child = self.nodes.len();
            let recurse = matches!(kind, NodeKind::Group { alias_of: None, .. });
            let sub = if recurse { group.group(&name).ok() } else { None };
            let internal = self.nodes[idx].internal
                || sub.as_ref().is_some_and(|g| {
                    matches!(attrs::string_attr(g, "CLASS").as_deref(), Some("TINDEX" | "INDEX"))
                });
            self.nodes.push(Node {
                name: name.clone(),
                path,
                kind,
                parent: Some(idx),
                children: Vec::new(),
                depth,
                covered_by: None,
                internal,
            });
            self.nodes[idx].children.push(child);
            if let Some(sub) = sub.filter(|_| depth < MAX_DEPTH) {
                self.walk(&sub, child, seen);
            }
        }
        self.detect_group_table(group, idx);
    }

    fn detect_group_table(&mut self, group: &Group, idx: usize) {
        let children = self.nodes[idx].children.clone();
        let child_named = |tree: &FileTree, n: &str| {
            children.iter().copied().find(|&c| tree.nodes[c].name == n)
        };

        // pandas.to_hdf(format="fixed")
        let pandas = attrs::string_attr(group, "pandas_type").as_deref() == Some("frame");
        if pandas
            && let Some(ax1) = child_named(self, "axis1")
                && let NodeKind::Dataset(s) = &self.nodes[ax1].kind {
                    let rows = s.extent.dims().first().copied().unwrap_or(0);
                    for &c in &children {
                        self.nodes[c].covered_by = Some(idx);
                    }
                    if let NodeKind::Group { table, .. } = &mut self.nodes[idx].kind {
                        *table = Some(GroupTable::Pandas { rows });
                    }
                    return;
                }

        // Equal-length 1-D datasets of plain types (compound datasets are tables
        // of their own), making up at least half of the group's datasets.
        let mut by_len: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut datasets = 0;
        for &c in &children {
            if let NodeKind::Dataset(s) = &self.nodes[c].kind {
                datasets += 1;
                let plain = matches!(
                    s.ty,
                    Some(HType::Int { .. } | HType::Float { .. } | HType::Bool | HType::Enum { .. } | HType::Str { .. })
                );
                if plain && s.extent.dims().len() == 1 && s.extent.dims()[0] > 0 {
                    by_len.entry(s.extent.dims()[0]).or_default().push(c);
                }
            }
        }
        let best = by_len.into_iter().max_by_key(|(len, members)| (members.len(), *len));
        if let Some((rows, members)) = best
            && members.len() >= 2 && members.len() * 2 >= datasets {
                let names = members.iter().map(|&c| self.nodes[c].name.clone()).collect();
                for &c in &members {
                    self.nodes[c].covered_by = Some(idx);
                }
                if let NodeKind::Group { table, .. } = &mut self.nodes[idx].kind {
                    *table = Some(GroupTable::Columns { rows, members: names });
                }
            }
    }
}

pub fn summarize(ds: &hdf5::Dataset) -> DsSummary {
    let extent = Extent::of_dataset(ds.id()).unwrap_or(Extent::Null);
    let ty = MemType::for_dataset(ds.id()).ok().map(|m| m.ty);
    let class = classify(&extent, ty.as_ref());
    DsSummary { extent, ty, class }
}

pub fn classify(extent: &Extent, ty: Option<&HType>) -> DsClass {
    let compound = ty.is_some_and(|t| t.is_compound());
    match extent {
        Extent::Null => DsClass::Empty,
        Extent::Scalar => DsClass::Scalar,
        Extent::Simple { dims, .. } if dims.contains(&0) => DsClass::Empty,
        Extent::Simple { .. } if compound => DsClass::Table,
        Extent::Simple { dims, .. } => match dims.len() {
            0 => DsClass::Scalar,
            1 => DsClass::Vector,
            2 => DsClass::Matrix,
            _ => DsClass::Cube,
        },
    }
}

/// Raw value of a soft or external link (zero padded).
fn link_raw(group: &Group, name: &str) -> Option<Vec<u8>> {
    let cname = std::ffi::CString::new(name).ok()?;
    let mut size = 1024usize;
    loop {
        let mut buf = vec![0u8; size];
        let rc = crate::h5::locked(|| unsafe {
            hdf5_sys::h5l::H5Lget_val(
                group.id(),
                cname.as_ptr(),
                buf.as_mut_ptr().cast(),
                size,
                hdf5_sys::h5p::H5P_DEFAULT,
            )
        });
        if rc < 0 {
            return None;
        }
        // The value ends with NUL padding when it fit in the buffer.
        if buf[size - 2..].iter().all(|&b| b == 0) || size >= 1 << 20 {
            return Some(buf);
        }
        size *= 4;
    }
}

fn cstr_at(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn link_value(group: &Group, name: &str) -> Option<String> {
    link_raw(group, name).map(|b| cstr_at(&b))
}

/// `(file, object path)` of an external link. The value is a flags byte
/// followed by two NUL-terminated strings.
fn external_link(group: &Group, name: &str) -> Option<(String, String)> {
    let buf = link_raw(group, name)?;
    let rest = buf.get(1..)?;
    let file = cstr_at(rest);
    let path = cstr_at(rest.get(file.len() + 1..)?);
    Some((file, path))
}

pub fn join(parent: &str, name: &str) -> String {
    if parent == "/" { format!("/{name}") } else { format!("{parent}/{name}") }
}

pub fn normalize(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    format!("/{}", parts.join("/"))
}

/// `1234567` → `1 234 567` (thin grouping, easier to read in tables).
pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}
