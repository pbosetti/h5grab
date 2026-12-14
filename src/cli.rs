//! Non-interactive commands: `ls`, `info`, `head`, `export`.

use std::fmt::Display;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use ratatui::style::Color;

use crate::export::{self, Format, Options as ExportOptions};
use crate::h5::value::Cell;
use crate::model::attrs;
use crate::model::info::{DatasetInfo, human_bytes};
use crate::model::table::{ColSrc, Table};
use crate::model::tree::{DsClass, FileTree, GroupTable, NodeKind, group_digits};
use crate::style::{Glyphs, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum ColorMode {
    #[default]
    Auto,
    Always,
    Never,
}

/// ANSI colouring that turns itself off for pipes and `NO_COLOR`.
pub struct Paint {
    on: bool,
    pub t: Theme,
    pub g: Glyphs,
}

impl Paint {
    pub fn new(mode: ColorMode, tty: bool, g: Glyphs) -> Self {
        let on = match mode {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => tty && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        };
        Paint { on, t: Theme::detect(), g }
    }

    fn code(c: Color) -> String {
        match c {
            Color::Rgb(r, g, b) => format!("38;2;{r};{g};{b}"),
            Color::Black => "30".into(),
            Color::Red => "31".into(),
            Color::Green => "32".into(),
            Color::Yellow => "33".into(),
            Color::Blue => "34".into(),
            Color::Magenta => "35".into(),
            Color::Cyan => "36".into(),
            Color::Gray => "37".into(),
            Color::DarkGray => "90".into(),
            Color::LightRed => "91".into(),
            Color::LightGreen => "92".into(),
            Color::LightYellow => "93".into(),
            Color::LightBlue => "94".into(),
            Color::LightMagenta => "95".into(),
            Color::LightCyan => "96".into(),
            Color::White => "97".into(),
            Color::Indexed(i) => format!("38;5;{i}"),
            Color::Reset => "39".into(),
        }
    }

    pub fn fg(&self, s: impl Display, c: Color) -> String {
        if self.on { format!("\x1b[{}m{s}\x1b[0m", Self::code(c)) } else { s.to_string() }
    }

    pub fn bold(&self, s: impl Display, c: Color) -> String {
        if self.on { format!("\x1b[1;{}m{s}\x1b[0m", Self::code(c)) } else { s.to_string() }
    }

    pub fn dim(&self, s: impl Display) -> String {
        self.fg(s, self.t.dim)
    }

    fn cell(&self, cell: &Cell, text: &str) -> String {
        let c = match cell {
            Cell::Null => self.t.dim,
            _ if cell.is_non_finite() => self.t.err,
            Cell::Int(_) | Cell::UInt(_) | Cell::F32(_) | Cell::F64(_) => self.t.num,
            Cell::Bool(_) => self.t.boolean,
            Cell::Str(_) => self.t.string,
            Cell::Enum(_) => self.t.enumc,
            Cell::Other(_) => self.t.accent2,
        };
        self.fg(text, c)
    }

    fn icon(&self, tree: &FileTree, idx: usize) -> String {
        let (g, t) = (&self.g, &self.t);
        let node = &tree.nodes[idx];
        let (s, c) = match &node.kind {
            NodeKind::Group { .. } if idx == 0 => (g.root, t.accent),
            NodeKind::Group { alias_of: Some(_), .. } => (g.link, t.link),
            NodeKind::Group { table: Some(_), .. } => (g.colgroup, t.table),
            NodeKind::Group { .. } => (g.group, t.group),
            NodeKind::Dataset(s) => match s.class {
                DsClass::Table => (g.table, t.table),
                DsClass::Matrix => (g.matrix, t.matrix),
                DsClass::Cube => (g.cube, t.matrix),
                DsClass::Vector => (g.vector, t.vector),
                DsClass::Scalar => (g.scalar, t.num),
                DsClass::Empty => (g.empty, t.dim),
            },
            NodeKind::Datatype => (g.datatype, t.accent2),
            NodeKind::SoftLink { ok: true, .. } | NodeKind::ExternalLink { .. } => (g.link, t.link),
            NodeKind::SoftLink { ok: false, .. } | NodeKind::Broken(_) => (g.broken, t.err),
        };
        self.fg(s, c)
    }
}

fn width(s: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(s)
}

fn pad(s: &str, w: usize, right: bool) -> String {
    let n = w.saturating_sub(width(s));
    if right { format!("{}{s}", " ".repeat(n)) } else { format!("{s}{}", " ".repeat(n)) }
}

fn clip(s: &str, w: usize) -> String {
    let s = s.replace(['\n', '\r', '\t'], " ");
    if width(&s) <= w {
        return s;
    }
    let mut out = String::new();
    for c in s.chars() {
        if width(&out) + unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) + 1 > w {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

fn node_meta(tree: &FileTree, idx: usize, g: &Glyphs) -> (String, String) {
    let node = &tree.nodes[idx];
    match &node.kind {
        NodeKind::Dataset(s) => (s.shape_text(), s.type_text()),
        NodeKind::Group { table: Some(GroupTable::Columns { rows, members }), alias_of: None } => {
            (format!("{}×{}", group_digits(*rows), members.len()), "columns".into())
        }
        NodeKind::Group { table: Some(GroupTable::Pandas { rows }), alias_of: None } => {
            (group_digits(*rows), "pandas".into())
        }
        NodeKind::Group { alias_of: Some(p), .. } => (format!("{} {p}", g.arrow), "hard link".into()),
        NodeKind::Group { .. } => (String::new(), String::new()),
        NodeKind::SoftLink { target, ok } => {
            (format!("{} {target}", g.arrow), if *ok { "soft link" } else { "dangling" }.into())
        }
        NodeKind::ExternalLink { file, path } => (format!("{} {file}:{path}", g.arrow), "external".into()),
        NodeKind::Datatype => (String::new(), "datatype".into()),
        NodeKind::Broken(e) => (e.clone(), "error".into()),
    }
}

/// `ls`: the object tree (or the list of tables).
pub fn ls(tree: &FileTree, path: Option<&str>, depth: Option<usize>, tables: bool, p: &Paint) -> Result<()> {
    let start = match path {
        Some(ps) => tree.find(ps).with_context(|| format!("no object at {ps}"))?,
        None => 0,
    };
    let mut out = std::io::stdout().lock();
    if tables {
        let idxs: Vec<usize> = tree.subtree(start).into_iter().filter(|&i| tree.nodes[i].is_bulk_exportable()).collect();
        let pw = idxs.iter().map(|&i| width(&tree.nodes[i].path)).max().unwrap_or(4);
        for i in idxs {
            let node = &tree.nodes[i];
            let (shape, kind) = match Table::open(tree, i) {
                Ok(t) => (format!("{} × {}", group_digits(t.nrows), t.columns.len()), t.kind.label().to_owned()),
                Err(e) => (p.fg(format!("{e:#}"), p.t.err), String::new()),
            };
            writeln!(out, "{} {}  {}  {}", p.icon(tree, i), pad(&node.path, pw, false), pad(&shape, 14, true), p.dim(kind))?;
        }
        return Ok(());
    }

    // Collect rows first to align the metadata columns.
    struct Row {
        head: String,
        head_w: usize,
        name: String,
        shape: String,
        ty: String,
        idx: usize,
    }
    let mut rows = Vec::new();
    fn walk(tree: &FileTree, idx: usize, prefix: &str, level: usize, max: Option<usize>, g: &Glyphs, out: &mut Vec<(usize, String)>) {
        if max.is_some_and(|m| level >= m) {
            return;
        }
        let kids = &tree.nodes[idx].children;
        for (i, &c) in kids.iter().enumerate() {
            let last = i + 1 == kids.len();
            out.push((c, format!("{prefix}{}", if last { g.last } else { g.branch })));
            let next = format!("{prefix}{}", if last { g.blank } else { g.pipe });
            walk(tree, c, &next, level + 1, max, g, out);
        }
    }
    let mut list = vec![(start, String::new())];
    walk(tree, start, "", 0, depth, &p.g, &mut list);
    for (idx, prefix) in list {
        let node = &tree.nodes[idx];
        let name = if idx == 0 { tree.file_name() } else { node.name.clone() };
        let (shape, ty) = node_meta(tree, idx, &p.g);
        let icon_w = width(&strip_ansi(&p.icon(tree, idx)));
        rows.push(Row { head_w: width(&prefix) + icon_w + 1 + width(&name), head: prefix, name, shape, ty, idx });
    }
    let hw = rows.iter().map(|r| r.head_w).max().unwrap_or(0);
    let sw = rows.iter().map(|r| width(&r.shape)).max().unwrap_or(0).min(30);
    for r in rows {
        let node = &tree.nodes[r.idx];
        let name = if node.is_group() {
            p.bold(&r.name, p.t.group)
        } else if node.is_tabular() {
            p.bold(&r.name, p.t.fg)
        } else {
            r.name.clone()
        };
        let gap = " ".repeat(hw - r.head_w + 2);
        let line = format!(
            "{}{} {name}{gap}{}  {}",
            p.fg(&r.head, p.t.faint),
            p.icon(tree, r.idx),
            p.fg(pad(&r.shape, sw, true), p.t.fg),
            p.fg(&r.ty, p.t.accent2)
        );
        writeln!(out, "{}", line.trim_end())?;
    }
    Ok(())
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c == 'm' {
                esc = false;
            }
        } else if c == '\x1b' {
            esc = true;
        } else {
            out.push(c);
        }
    }
    out
}

/// `info`: everything about one object.
pub fn info(tree: &FileTree, path: &str, p: &Paint) -> Result<()> {
    let idx = tree.find(path).with_context(|| format!("no object at {path}"))?;
    let node = &tree.nodes[idx];
    let mut out = std::io::stdout().lock();
    let key = |k: &str| p.dim(format!("  {k:<11}"));
    let (shape, ty) = node_meta(tree, idx, &p.g);
    writeln!(out, "{} {}  {}", p.icon(tree, idx), p.bold(&node.path, p.t.fg), p.dim(format!("{shape} {ty}").trim()))?;
    let mut attrs_list = Vec::new();
    match &node.kind {
        NodeKind::Dataset(_) => {
            let ds = tree.file.dataset(&node.path)?;
            let i = DatasetInfo::read(&ds)?;
            writeln!(out, "{}{}", key("type"), p.fg(&i.type_long, p.t.accent2))?;
            if let crate::h5::raw::Extent::Simple { dims, maxdims } = &i.extent {
                let d: Vec<String> = dims.iter().map(|x| group_digits(*x)).collect();
                let m: Vec<String> = maxdims.iter().map(|x| x.map(group_digits).unwrap_or("∞".into())).collect();
                writeln!(out, "{}{}  {}", key("shape"), d.join(" × "), p.dim(format!("max {}", m.join(" × "))))?;
            }
            let mut layout = i.layout.to_string();
            if let Some(ch) = &i.chunks {
                layout.push_str(&format!(", chunks {}", ch.iter().map(|x| group_digits(*x)).collect::<Vec<_>>().join(" × ")));
            }
            writeln!(out, "{}{layout}", key("layout"))?;
            if !i.filters.is_empty() {
                let f: Vec<String> = i
                    .filters
                    .iter()
                    .map(|f| if f.available { f.label() } else { p.fg(format!("{} (not available)", f.label()), p.t.err) })
                    .collect();
                writeln!(out, "{}{}", key("filters"), f.join(", "))?;
            }
            let mut size = format!("{} stored, {} in memory", human_bytes(i.storage), human_bytes(i.logical));
            if let Some(r) = i.ratio() {
                size.push_str(&format!(" ({r:.2}×)"));
            }
            writeln!(out, "{}{size}", key("size"))?;
            attrs_list = attrs::list(&ds);
        }
        NodeKind::Group { .. } => {
            writeln!(out, "{}{}", key("members"), node.children.len())?;
            if let Ok(g) = tree.file.group(&node.path) {
                attrs_list = attrs::list(&g);
            }
        }
        _ => {}
    }
    if node.is_tabular() {
        match Table::open(tree, idx) {
            Ok(t) => {
                writeln!(out, "{}{} · {} rows × {} columns", key("table"), t.kind.label(), group_digits(t.nrows), t.columns.len())?;
                let nw = t.columns.iter().map(|c| width(&c.name)).max().unwrap_or(4).min(40);
                for (i, c) in t.columns.iter().enumerate() {
                    let desc = match &c.src {
                        ColSrc::Data { ty, .. } => ty.describe(),
                        ColSrc::Index { dim } => format!("index along dimension {dim}"),
                    };
                    writeln!(
                        out,
                        "  {} {}  {}  {}",
                        p.dim(format!("{i:>4}")),
                        p.bold(pad(&c.name, nw, false), p.t.fg),
                        p.fg(pad(&c.type_label(), 10, false), p.t.accent2),
                        p.dim(desc)
                    )?;
                }
                for n in &t.notes {
                    writeln!(out, "  {} {}", p.fg(p.g.warn, p.t.warn), n)?;
                }
            }
            Err(e) => writeln!(out, "{}{}", key("table"), p.fg(format!("{e:#}"), p.t.err))?,
        }
    }
    if !attrs_list.is_empty() {
        writeln!(out, "{}{}", key("attributes"), attrs_list.len())?;
        let nw = attrs_list.iter().map(|a| width(&a.name)).max().unwrap_or(4).min(32);
        for a in &attrs_list {
            writeln!(
                out,
                "  {} {}  {}  {}",
                p.fg(p.g.attr, p.t.faint),
                p.bold(pad(&a.name, nw, false), p.t.accent),
                p.fg(pad(&a.ty, 8, false), p.t.accent2),
                clip(&a.value_text(), 200)
            )?;
        }
    }
    Ok(())
}

/// Parses `A:B`, `A:`, `:B` or `A` (single row) into a half-open range.
pub fn parse_range(s: &str) -> Result<(u64, u64)> {
    let num = |x: &str| -> Result<Option<u64>> {
        let x = x.trim().replace('_', "");
        if x.is_empty() { Ok(None) } else { Ok(Some(x.parse().with_context(|| format!("bad row number {x:?}"))?)) }
    };
    match s.split_once(':') {
        Some((a, b)) => Ok((num(a)?.unwrap_or(0), num(b)?.unwrap_or(u64::MAX))),
        None => {
            let a = num(s)?.context("empty row range")?;
            Ok((a, a + 1))
        }
    }
}

/// `head`: the first rows of a table, aligned.
pub fn head(tree: &FileTree, path: &str, rows: (u64, u64), columns: Option<&[String]>, p: &Paint) -> Result<()> {
    let mut table = Table::open_path(tree, path)?;
    if let Some(c) = columns {
        table.select_columns(c)?;
    }
    let (start, end) = (rows.0.min(table.nrows), rows.1.min(table.nrows));
    let data = table.read(start, end.saturating_sub(start))?;
    let cells: Vec<Vec<Cell>> =
        (0..data.len).map(|r| (0..table.columns.len()).map(|c| data.cell(r, c)).collect()).collect();
    let max_w = 32;
    let gutter = width(&end.saturating_sub(1).to_string()).max(1);
    let widths: Vec<usize> = table
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let w = width(&col.name).max(width(&col.type_label()));
            cells.iter().map(|r| width(&r[c].text())).fold(w, usize::max).min(max_w)
        })
        .collect();
    let term_w = if std::io::stdout().is_terminal() {
        ratatui::crossterm::terminal::size().map(|(w, _)| w as usize).unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    let mut shown = 0;
    let mut used = gutter + 2;
    for w in &widths {
        if used + w + 2 > term_w && shown > 0 {
            break;
        }
        used += w + 2;
        shown += 1;
    }
    let numeric: Vec<bool> = table
        .columns
        .iter()
        .map(|c| c.ty().is_some_and(|t| t.is_numeric()) || matches!(c.src, ColSrc::Index { .. }))
        .collect();
    let mut out = std::io::stdout().lock();
    let mut line = format!("{}  ", p.dim(pad("#", gutter, true)));
    for c in 0..shown {
        line.push_str(&p.bold(pad(&clip(&table.columns[c].name, widths[c]), widths[c], numeric[c]), p.t.accent));
        line.push_str("  ");
    }
    writeln!(out, "{}", line.trim_end())?;
    let mut line = " ".repeat(gutter + 2);
    for c in 0..shown {
        line.push_str(&p.dim(pad(&table.columns[c].type_label(), widths[c], numeric[c])));
        line.push_str("  ");
    }
    writeln!(out, "{}", line.trim_end())?;
    for (r, row) in cells.iter().enumerate() {
        let mut line = format!("{}  ", p.dim(pad(&(start + r as u64).to_string(), gutter, true)));
        for c in 0..shown {
            let text = row[c].text();
            line.push_str(&p.cell(&row[c], &pad(&clip(&text, widths[c]), widths[c], row[c].is_number())));
            line.push_str("  ");
        }
        writeln!(out, "{}", line.trim_end())?;
    }
    let hidden = table.columns.len() - shown;
    let mut notes = Vec::new();
    if hidden > 0 {
        notes.push(format!("{hidden} more column(s) not shown; pick some with --columns"));
    }
    if end < table.nrows {
        notes.push(format!("{} of {} rows", group_digits(end - start), group_digits(table.nrows)));
    }
    notes.extend(table.notes.iter().cloned());
    if !notes.is_empty() {
        writeln!(out, "{}", p.dim(format!("{} {}", p.g.dot, notes.join(&format!(" {} ", p.g.dot)))))?;
    }
    Ok(())
}

pub struct ExportArgs<'a> {
    pub objects: &'a [String],
    pub all: bool,
    pub format: Option<Format>,
    pub output: Option<&'a Path>,
    pub dir: Option<&'a Path>,
    pub header: bool,
    pub columns: Option<&'a [String]>,
    pub rows: Option<(u64, u64)>,
    pub quiet: bool,
}

/// `export`: one table to a file/stdout, or many tables to a folder.
pub fn export(tree: &FileTree, a: &ExportArgs, p: &Paint) -> Result<()> {
    if a.objects.is_empty() && !a.all {
        bail!("name the object(s) to export, or use --all (see `hdf5browsr ls --tables`)");
    }
    let roots: Vec<usize> = if a.objects.is_empty() {
        vec![0]
    } else {
        a.objects
            .iter()
            .map(|o| tree.find(o).with_context(|| format!("no object at {o}")))
            .collect::<Result<_>>()?
    };
    // Expand groups (and --all) into the tables they contain.
    let mut targets = Vec::new();
    for &r in &roots {
        let node = &tree.nodes[r];
        if node.is_tabular() && !a.all {
            targets.push(r);
        } else if node.is_group() {
            targets.extend(tree.subtree(r).into_iter().filter(|&i| tree.nodes[i].is_bulk_exportable()));
        } else {
            bail!("{} is not a table", node.path);
        }
    }
    targets.dedup();
    if targets.is_empty() {
        bail!("no tables found");
    }
    let batch = targets.len() > 1 || a.dir.is_some() || a.all;
    let format = a.format.or_else(|| a.output.and_then(Format::from_path)).unwrap_or(Format::Csv);
    let opts = ExportOptions { format, header: a.header, range: a.rows };
    let progress_on = !a.quiet && std::io::stderr().is_terminal();
    let mut failed = 0;

    let jobs: Vec<(usize, PathBuf)> = if batch {
        if a.output.is_some() && a.dir.is_none() && targets.len() > 1 {
            bail!("several tables selected: use --dir instead of --output");
        }
        let dir = a.dir.map(Path::to_path_buf).unwrap_or_else(|| {
            PathBuf::from(tree.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or("export".into()))
        });
        targets.iter().map(|&i| (i, export::output_path_for(&dir, tree, &tree.nodes[i].path, format))).collect()
    } else {
        let out = a.output.map(Path::to_path_buf).unwrap_or_else(|| export::default_file_name(tree, &tree.nodes[targets[0]].path, format));
        vec![(targets[0], out)]
    };

    for (idx, dest) in jobs {
        let obj = tree.nodes[idx].path.clone();
        let started = Instant::now();
        let result = Table::open(tree, idx).and_then(|mut table| {
            if let Some(c) = a.columns {
                table.select_columns(c)?;
            }
            let mut last = Instant::now();
            let mut err = std::io::stderr();
            let r = export::export_to_path(&table, &opts, &dest, &mut |done, total| {
                if progress_on && last.elapsed().as_millis() > 80 {
                    last = Instant::now();
                    let frac = if total > 0 { done as f64 / total as f64 } else { 1.0 };
                    let bar_w = 24;
                    let full = (frac * bar_w as f64).round() as usize;
                    let _ = write!(
                        err,
                        "\r\x1b[2K{} {} {}{} {:>3.0}%  {} rows",
                        p.fg(p.g.export, p.t.accent),
                        clip(&obj, 40),
                        p.fg("━".repeat(full), p.t.accent),
                        p.fg("━".repeat(bar_w - full), p.t.faint),
                        frac * 100.0,
                        group_digits(done)
                    );
                    let _ = err.flush();
                }
                true
            });
            if progress_on {
                let _ = write!(err, "\r\x1b[2K");
            }
            r.map(|s| (s, table.notes.clone()))
        });
        match result {
            Ok((s, notes)) => {
                if !a.quiet {
                    let target = if s.path.as_os_str() == "-" { "stdout".into() } else { s.path.display().to_string() };
                    let size = if s.bytes > 0 { format!(" · {}", human_bytes(s.bytes)) } else { String::new() };
                    eprintln!(
                        "{} {} {} {}  {}",
                        p.fg(p.g.ok, p.t.ok),
                        obj,
                        p.dim(p.g.arrow),
                        p.bold(target, p.t.fg),
                        p.dim(format!("{} rows{size} · {:.2}s", group_digits(s.rows), started.elapsed().as_secs_f64()))
                    );
                    for n in notes {
                        eprintln!("  {} {n}", p.fg(p.g.warn, p.t.warn));
                    }
                }
            }
            Err(e) if export::is_broken_pipe(&e) => return Ok(()),
            Err(e) => {
                failed += 1;
                eprintln!("{} {} {}", p.fg(p.g.err, p.t.err), obj, p.fg(format!("{e:#}"), p.t.err));
            }
        }
    }
    if failed > 0 {
        bail!("{failed} export(s) failed");
    }
    Ok(())
}
