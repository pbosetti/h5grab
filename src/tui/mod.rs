//! The interactive terminal browser.

mod draw;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;

use crate::export::{self, Format, Options as ExportOptions, Summary};
use crate::h5::value::Cell;
use crate::model::attrs::{self, AttrEntry};
use crate::model::info::DatasetInfo;
use crate::model::table::Table;
use crate::model::tree::{FileTree, NodeKind};
use crate::style::{Glyphs, IconSet, Theme};

pub struct Options {
    pub icons: IconSet,
    pub mouse: bool,
    pub select: Option<String>,
}

pub fn run(path: &Path, opts: Options) -> Result<()> {
    let tree = FileTree::open(path)?;
    let mut app = App::new(tree, &opts);
    let mut terminal = ratatui::init();
    if opts.mouse {
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
    }
    let result = app.run(&mut terminal);
    if opts.mouse {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
    ratatui::restore();
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Tree,
    Detail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Data,
    Schema,
    Attrs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    Filter,
    Goto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Ok,
    Info,
    Error,
}

struct Toast {
    text: String,
    level: Level,
    until: Instant,
}

struct VisRow {
    node: usize,
    prefix: String,
}

/// Rows decoded around the viewport.
struct RowCache {
    start: u64,
    /// First decoded column: very wide tables are decoded in a window.
    col0: usize,
    ncols: usize,
    rows: Vec<Vec<Cell>>,
}

impl RowCache {
    fn get(&self, row: u64, col: usize) -> Option<&Cell> {
        let r = self.rows.get(row.checked_sub(self.start)? as usize)?;
        r.get(col.checked_sub(self.col0)?)
    }
}

/// Columns decoded around the cursor column.
const COL_WINDOW: usize = 256;

#[derive(Default)]
struct DataView {
    row: u64,
    col: usize,
    top: u64,
    left: usize,
    cache: Option<RowCache>,
    widths: Vec<usize>,
    error: Option<String>,
}

struct Detail {
    node: usize,
    info: Option<Result<DatasetInfo, String>>,
    attrs: Vec<AttrEntry>,
    table: Option<Result<Table, String>>,
    view: DataView,
    attr_cursor: usize,
    schema_scroll: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DlgField {
    Format,
    Path,
    Header,
}

struct ExportDialog {
    /// (object path, kind, output path) per table; output is ignored for single exports.
    targets: Vec<(String, NodeKind, PathBuf)>,
    batch: bool,
    title: String,
    format: Format,
    path: String,
    cursor: usize,
    header: bool,
    field: DlgField,
    error: Option<String>,
}

enum JobMsg {
    Progress { done: u64, total: u64, current: String, index: usize },
    Finished { ok: Vec<Summary>, failed: Vec<(String, String)>, cancelled: bool },
}

struct Job {
    rx: Receiver<JobMsg>,
    cancel: Arc<AtomicBool>,
    done: u64,
    total: u64,
    current: String,
    index: usize,
    count: usize,
    started: Instant,
}

pub struct App {
    tree: FileTree,
    theme: Theme,
    g: Glyphs,
    expanded: Vec<bool>,
    visible: Vec<VisRow>,
    cursor: usize,
    tree_offset: usize,
    focus: Focus,
    tab: Tab,
    filter: String,
    prompt: Option<Prompt>,
    input: String,
    detail: Option<Detail>,
    dialog: Option<ExportDialog>,
    job: Option<Job>,
    toast: Option<Toast>,
    help: bool,
    quit: bool,
    // Geometry from the last frame, for scrolling and mouse hits.
    tree_area: Rect,
    detail_area: Rect,
    data_height: usize,
}

impl App {
    fn new(tree: FileTree, opts: &Options) -> Self {
        let n = tree.nodes.len();
        let mut expanded = vec![false; n];
        expanded[0] = true;
        // Open the first level of small files.
        if n < 200 {
            for (i, node) in tree.nodes.iter().enumerate() {
                if node.depth <= 1 && node.is_group() {
                    expanded[i] = true;
                }
            }
        }
        let mut app = App {
            tree,
            theme: Theme::detect(),
            g: Glyphs::new(opts.icons),
            expanded,
            visible: Vec::new(),
            cursor: 0,
            tree_offset: 0,
            focus: Focus::Tree,
            tab: Tab::Data,
            filter: String::new(),
            prompt: None,
            input: String::new(),
            detail: None,
            dialog: None,
            job: None,
            toast: None,
            help: false,
            quit: false,
            tree_area: Rect::default(),
            detail_area: Rect::default(),
            data_height: 20,
        };
        app.rebuild_visible();
        match opts.select.as_deref().and_then(|p| app.tree.find(p)) {
            Some(idx) => {
                app.reveal(idx);
                if app.tree.nodes[idx].is_tabular() {
                    app.focus = Focus::Detail;
                }
            }
            None => {
                // Start on the first table, which is what people usually want.
                if let Some(first) = app.visible.iter().position(|r| app.tree.nodes[r.node].is_tabular()) {
                    app.cursor = first;
                }
            }
        }
        app
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            self.sync_detail();
            terminal.draw(|f| draw::draw(f, self))?;
            let timeout = if self.job.is_some() || self.toast.is_some() {
                Duration::from_millis(80)
            } else {
                Duration::from_millis(1000)
            };
            if event::poll(timeout)? {
                loop {
                    let ev = event::read()?;
                    self.on_event(ev);
                    if self.quit || !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
            self.poll_job();
            if self.toast.as_ref().is_some_and(|t| Instant::now() > t.until) {
                self.toast = None;
            }
        }
        Ok(())
    }

    // ── tree ────────────────────────────────────────────────────────────

    fn selected(&self) -> usize {
        self.visible.get(self.cursor).map(|r| r.node).unwrap_or(0)
    }

    fn rebuild_visible(&mut self) {
        let keep_node = self.visible.get(self.cursor).map(|r| r.node);
        let q = self.filter.to_lowercase();
        let keep: Option<Vec<bool>> = (!q.is_empty()).then(|| {
            let mut keep = vec![false; self.tree.nodes.len()];
            for (i, node) in self.tree.nodes.iter().enumerate() {
                if node.name.to_lowercase().contains(&q) {
                    let mut j = Some(i);
                    while let Some(k) = j {
                        if keep[k] {
                            break;
                        }
                        keep[k] = true;
                        j = self.tree.nodes[k].parent;
                    }
                }
            }
            keep[0] = true;
            keep
        });
        let mut out = vec![VisRow { node: 0, prefix: String::new() }];
        self.push_children(0, String::new(), keep.as_deref(), &mut out);
        self.visible = out;
        self.cursor = keep_node
            .and_then(|n| self.visible.iter().position(|r| r.node == n))
            .unwrap_or(self.cursor.min(self.visible.len().saturating_sub(1)));
    }

    fn push_children(&self, idx: usize, prefix: String, keep: Option<&[bool]>, out: &mut Vec<VisRow>) {
        if keep.is_none() && !self.expanded[idx] {
            return;
        }
        let kids: Vec<usize> = self.tree.nodes[idx]
            .children
            .iter()
            .copied()
            .filter(|&c| keep.is_none_or(|k| k[c]))
            .collect();
        for (i, &c) in kids.iter().enumerate() {
            let last = i + 1 == kids.len();
            out.push(VisRow { node: c, prefix: format!("{prefix}{}", if last { self.g.last } else { self.g.branch }) });
            let next = format!("{prefix}{}", if last { self.g.blank } else { self.g.pipe });
            self.push_children(c, next, keep, out);
        }
    }

    /// Expands the ancestors of `idx` and moves the cursor onto it.
    fn reveal(&mut self, idx: usize) {
        let mut p = self.tree.nodes[idx].parent;
        while let Some(i) = p {
            self.expanded[i] = true;
            p = self.tree.nodes[i].parent;
        }
        if !self.filter.is_empty() && !self.tree.nodes[idx].name.to_lowercase().contains(&self.filter.to_lowercase()) {
            self.filter.clear();
        }
        self.rebuild_visible();
        if let Some(pos) = self.visible.iter().position(|r| r.node == idx) {
            self.cursor = pos;
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let n = self.visible.len() as isize;
        self.cursor = (self.cursor as isize + delta).clamp(0, (n - 1).max(0)) as usize;
    }

    fn set_expanded(&mut self, idx: usize, on: bool) {
        if self.tree.nodes[idx].is_group() && !self.tree.nodes[idx].children.is_empty() {
            self.expanded[idx] = on;
            self.rebuild_visible();
        }
    }

    fn follow_link(&mut self, idx: usize) -> bool {
        let target = match &self.tree.nodes[idx].kind {
            NodeKind::SoftLink { target, ok: true } => target.clone(),
            NodeKind::Group { alias_of: Some(t), .. } => t.clone(),
            _ => return false,
        };
        let abs = if target.starts_with('/') {
            target
        } else {
            let parent = self.tree.nodes[idx].parent.map(|p| self.tree.nodes[p].path.clone()).unwrap_or("/".into());
            crate::model::tree::join(&parent, &target)
        };
        match self.tree.find(&abs) {
            Some(t) => {
                self.reveal(t);
                true
            }
            None => {
                self.notify(Level::Error, format!("link target {abs} not found"));
                false
            }
        }
    }

    // ── detail ──────────────────────────────────────────────────────────

    fn sync_detail(&mut self) {
        let node = self.selected();
        if self.detail.as_ref().is_some_and(|d| d.node == node) {
            return;
        }
        self.detail = Some(self.load_detail(node));
    }

    fn load_detail(&self, idx: usize) -> Detail {
        let node = &self.tree.nodes[idx];
        let file = &self.tree.file;
        let (info, attrs) = match &node.kind {
            NodeKind::Dataset(_) => match file.dataset(&node.path) {
                Ok(ds) => (Some(DatasetInfo::read(&ds).map_err(|e| e.to_string())), attrs::list(&ds)),
                Err(e) => (Some(Err(e.to_string())), Vec::new()),
            },
            NodeKind::Group { .. } => match file.group(&node.path) {
                Ok(g) => (None, attrs::list(&g)),
                Err(_) => (None, Vec::new()),
            },
            _ => (None, Vec::new()),
        };
        let table = node.is_tabular().then(|| Table::open(&self.tree, idx).map_err(|e| format!("{e:#}")));
        Detail { node: idx, info, attrs, table, view: DataView::default(), attr_cursor: 0, schema_scroll: 0 }
    }

    /// Makes sure the rows `[top, top + height)` are decoded.
    fn ensure_rows(&mut self, height: usize) {
        let Some(d) = self.detail.as_mut() else { return };
        let Some(Ok(table)) = &d.table else { return };
        let v = &mut d.view;
        let need_end = (v.top + height as u64).min(table.nrows);
        let ncols = table.columns.len();
        let col0 = v.col.saturating_sub(COL_WINDOW / 2);
        let col1 = (col0 + COL_WINDOW).min(ncols);
        if let Some(c) = &v.cache {
            let rows_ok = c.start <= v.top && c.start + c.rows.len() as u64 >= need_end;
            let cols_ok = c.col0 <= v.col.saturating_sub(COL_WINDOW / 4)
                && (c.col0 + c.ncols >= (v.col + COL_WINDOW / 4).min(ncols));
            if rows_ok && cols_ok {
                return;
            }
        }
        if v.error.is_some() {
            return;
        }
        let start = v.top.saturating_sub(height as u64);
        let count = (height as u64 * 3).max(64);
        match table.read(start, count) {
            Ok(rows) => {
                let decoded: Vec<Vec<Cell>> =
                    (0..rows.len).map(|r| (col0..col1).map(|c| rows.cell(r, c)).collect()).collect();
                if v.widths.len() != ncols {
                    v.widths = table
                        .columns
                        .iter()
                        .map(|c| draw::text_width(&c.name).max(draw::text_width(&c.type_label())))
                        .collect();
                }
                for row in &decoded {
                    for (k, cell) in row.iter().enumerate() {
                        let w = draw::text_width(&cell.display());
                        if w > v.widths[col0 + k] {
                            v.widths[col0 + k] = w;
                        }
                    }
                }
                for w in &mut v.widths {
                    *w = (*w).clamp(3, 40);
                }
                v.cache = Some(RowCache { start: rows.start, col0, ncols: col1 - col0, rows: decoded });
            }
            Err(e) => v.error = Some(format!("{e:#}")),
        }
    }

    fn data_move(&mut self, drow: i64, dcol: i64) {
        let page = self.data_height.max(1) as u64;
        let Some(d) = self.detail.as_mut() else { return };
        let Some(Ok(table)) = &d.table else { return };
        let v = &mut d.view;
        let nrows = table.nrows;
        let ncols = table.columns.len();
        if nrows > 0 {
            v.row = (v.row as i64 + drow).clamp(0, nrows as i64 - 1) as u64;
        }
        if ncols > 0 {
            v.col = (v.col as i64 + dcol).clamp(0, ncols as i64 - 1) as usize;
        }
        if v.row < v.top {
            v.top = v.row;
        } else if v.row >= v.top + page {
            v.top = v.row + 1 - page;
        }
    }

    fn data_goto(&mut self, row: u64) {
        let cur = self.detail.as_ref().map(|d| d.view.row).unwrap_or(0);
        self.data_move(row as i64 - cur as i64, 0);
    }

    // ── events ──────────────────────────────────────────────────────────

    fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.on_key(k),
            Event::Mouse(m) => self.on_mouse(m),
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            if let Some(job) = &self.job {
                job.cancel.store(true, Ordering::Relaxed);
            } else {
                self.quit = true;
            }
            return;
        }
        if self.help {
            self.help = false;
            return;
        }
        if self.dialog.is_some() {
            self.on_dialog_key(k);
            return;
        }
        if let Some(p) = self.prompt {
            self.on_prompt_key(p, k);
            return;
        }
        // Global keys.
        match k.code {
            KeyCode::Char('q') => {
                self.quit = true;
                return;
            }
            KeyCode::Char('?') | KeyCode::F(1) => {
                self.help = true;
                return;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = if self.focus == Focus::Tree { Focus::Detail } else { Focus::Tree };
                return;
            }
            KeyCode::Char('1') => {
                self.tab = Tab::Data;
                return;
            }
            KeyCode::Char('2') => {
                self.tab = Tab::Schema;
                return;
            }
            KeyCode::Char('3') => {
                self.tab = Tab::Attrs;
                return;
            }
            KeyCode::Char('e') => {
                self.open_export(false);
                return;
            }
            KeyCode::Char('E') => {
                self.open_export(true);
                return;
            }
            KeyCode::Char('y') => {
                self.yank();
                return;
            }
            KeyCode::Char('r') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.reload();
                return;
            }
            KeyCode::Char('/') => {
                self.prompt = Some(Prompt::Filter);
                self.input = self.filter.clone();
                self.focus = Focus::Tree;
                return;
            }
            _ => {}
        }
        match self.focus {
            Focus::Tree => self.on_tree_key(k),
            Focus::Detail => self.on_detail_key(k),
        }
    }

    fn on_tree_key(&mut self, k: KeyEvent) {
        let idx = self.selected();
        let page = self.tree_area.height.saturating_sub(2).max(1) as isize;
        let is_group = self.tree.nodes[idx].is_group();
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-page),
            KeyCode::PageDown => self.move_cursor(page),
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.cursor = self.visible.len().saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => {
                if is_group && !self.tree.nodes[idx].children.is_empty() {
                    if self.expanded[idx] && self.filter.is_empty() {
                        self.move_cursor(1);
                    } else {
                        self.set_expanded(idx, true);
                    }
                } else if !self.follow_link(idx) && self.tree.nodes[idx].is_tabular() {
                    self.focus = Focus::Detail;
                }
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if is_group && self.expanded[idx] && idx != 0 && self.filter.is_empty() {
                    self.set_expanded(idx, false);
                } else if let Some(p) = self.tree.nodes[idx].parent
                    && let Some(pos) = self.visible.iter().position(|r| r.node == p) {
                        self.cursor = pos;
                    }
            }
            KeyCode::Enter => {
                if self.follow_link(idx) {
                    return;
                }
                if self.tree.nodes[idx].is_tabular() {
                    self.focus = Focus::Detail;
                    self.tab = Tab::Data;
                } else if is_group {
                    let on = !self.expanded[idx];
                    self.set_expanded(idx, on);
                }
            }
            KeyCode::Char(' ') if is_group => {
                let on = !self.expanded[idx];
                self.set_expanded(idx, on);
            }
            KeyCode::Char('+') | KeyCode::Char('*') => {
                self.expanded.iter_mut().for_each(|e| *e = true);
                self.rebuild_visible();
            }
            KeyCode::Char('-') => {
                self.expanded.iter_mut().for_each(|e| *e = false);
                self.expanded[0] = true;
                self.rebuild_visible();
            }
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.rebuild_visible();
            }
            _ => {}
        }
    }

    fn on_detail_key(&mut self, k: KeyEvent) {
        let page = self.data_height.max(1) as i64;
        match self.tab {
            Tab::Data => match k.code {
                KeyCode::Up | KeyCode::Char('k') => self.data_move(-1, 0),
                KeyCode::Down | KeyCode::Char('j') => self.data_move(1, 0),
                KeyCode::Left | KeyCode::Char('h') => self.data_move(0, -1),
                KeyCode::Right | KeyCode::Char('l') => self.data_move(0, 1),
                KeyCode::PageUp => self.data_move(-page, 0),
                KeyCode::PageDown | KeyCode::Char(' ') => self.data_move(page, 0),
                KeyCode::Home | KeyCode::Char('g') => self.data_move(i64::MIN / 2, 0),
                KeyCode::End | KeyCode::Char('G') => self.data_move(i64::MAX / 2, 0),
                KeyCode::Char('0') | KeyCode::Char('^') => self.data_move(0, i64::MIN / 2),
                KeyCode::Char('$') => self.data_move(0, i64::MAX / 2),
                KeyCode::Char(':') => {
                    self.prompt = Some(Prompt::Goto);
                    self.input.clear();
                }
                KeyCode::Esc => self.focus = Focus::Tree,
                _ => {}
            },
            Tab::Attrs => {
                let Some(d) = self.detail.as_mut() else { return };
                let n = d.attrs.len();
                match k.code {
                    KeyCode::Up | KeyCode::Char('k') => d.attr_cursor = d.attr_cursor.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => d.attr_cursor = (d.attr_cursor + 1).min(n.saturating_sub(1)),
                    KeyCode::Home | KeyCode::Char('g') => d.attr_cursor = 0,
                    KeyCode::End | KeyCode::Char('G') => d.attr_cursor = n.saturating_sub(1),
                    KeyCode::Esc => self.focus = Focus::Tree,
                    _ => {}
                }
            }
            Tab::Schema => {
                let Some(d) = self.detail.as_mut() else { return };
                match k.code {
                    KeyCode::Up | KeyCode::Char('k') => d.schema_scroll = d.schema_scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => d.schema_scroll += 1,
                    KeyCode::PageUp => d.schema_scroll = d.schema_scroll.saturating_sub(page as usize),
                    KeyCode::PageDown => d.schema_scroll += page as usize,
                    KeyCode::Home | KeyCode::Char('g') => d.schema_scroll = 0,
                    KeyCode::Esc => self.focus = Focus::Tree,
                    _ => {}
                }
            }
        }
    }

    fn on_prompt_key(&mut self, p: Prompt, k: KeyEvent) {
        match k.code {
            KeyCode::Esc => {
                if p == Prompt::Filter {
                    self.filter.clear();
                    self.rebuild_visible();
                }
                self.prompt = None;
            }
            KeyCode::Enter => {
                if p == Prompt::Goto {
                    let s: String = self.input.chars().filter(|c| c.is_ascii_digit()).collect();
                    if let Ok(n) = s.parse::<u64>() {
                        self.data_goto(n);
                    }
                }
                self.prompt = None;
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) => self.input.push(c),
            KeyCode::Down | KeyCode::Up if p == Prompt::Filter => {
                self.prompt = None;
                self.on_tree_key(k);
            }
            _ => {}
        }
        if p == Prompt::Filter && self.prompt.is_some() && self.filter != self.input {
            self.filter = self.input.clone();
            self.rebuild_visible();
            // Jump to the first match.
            let q = self.filter.to_lowercase();
            if let Some(pos) = self.visible.iter().position(|r| {
                !q.is_empty() && self.tree.nodes[r.node].name.to_lowercase().contains(&q)
            }) {
                self.cursor = pos;
            }
        }
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        let inside = |r: Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
        if self.dialog.is_some() || self.help {
            return;
        }
        match m.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let d = if m.kind == MouseEventKind::ScrollDown { 3 } else { -3 };
                if inside(self.tree_area) {
                    self.move_cursor(d);
                } else if inside(self.detail_area) {
                    match self.tab {
                        Tab::Data => self.data_move(d as i64, 0),
                        Tab::Schema => {
                            if let Some(det) = self.detail.as_mut() {
                                det.schema_scroll = (det.schema_scroll as isize + d).max(0) as usize;
                            }
                        }
                        Tab::Attrs => {
                            if let Some(det) = self.detail.as_mut() {
                                let n = det.attrs.len().saturating_sub(1) as isize;
                                det.attr_cursor = (det.attr_cursor as isize + d).clamp(0, n.max(0)) as usize;
                            }
                        }
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if inside(self.tree_area) {
                    self.focus = Focus::Tree;
                    let row = (m.row.saturating_sub(self.tree_area.y + 1)) as usize + self.tree_offset;
                    if row < self.visible.len() {
                        if row == self.cursor {
                            let idx = self.selected();
                            if self.tree.nodes[idx].is_group() {
                                let on = !self.expanded[idx];
                                self.set_expanded(idx, on);
                            }
                        } else {
                            self.cursor = row;
                        }
                    }
                } else if inside(self.detail_area) {
                    self.focus = Focus::Detail;
                }
            }
            _ => {}
        }
    }

    // ── actions ─────────────────────────────────────────────────────────

    fn notify(&mut self, level: Level, text: String) {
        let secs = if level == Level::Error { 8 } else { 4 };
        self.toast = Some(Toast { text, level, until: Instant::now() + Duration::from_secs(secs) });
    }

    fn yank(&mut self) {
        let path = self.tree.nodes[self.selected()].path.clone();
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b]52;c;{}\x07", base64(path.as_bytes()));
        let _ = out.flush();
        self.notify(Level::Info, format!("copied {path} to the clipboard"));
    }

    fn reload(&mut self) {
        let path = self.tree.nodes[self.selected()].path.clone();
        let open: Vec<String> = self
            .tree
            .nodes
            .iter()
            .zip(&self.expanded)
            .filter(|(_, e)| **e)
            .map(|(n, _)| n.path.clone())
            .collect();
        match FileTree::open(&self.tree.path.clone()) {
            Ok(tree) => {
                self.expanded = tree.nodes.iter().map(|n| open.contains(&n.path)).collect();
                self.expanded[0] = true;
                self.tree = tree;
                self.detail = None;
                self.visible.clear();
                self.rebuild_visible();
                if let Some(idx) = self.tree.find(&path) {
                    self.reveal(idx);
                }
                self.notify(Level::Ok, "file reloaded".into());
            }
            Err(e) => self.notify(Level::Error, format!("reload failed: {e:#}")),
        }
    }

    fn open_export(&mut self, batch: bool) {
        let idx = self.selected();
        let node = &self.tree.nodes[idx];
        let format = Format::Csv;
        if batch {
            let targets: Vec<(String, NodeKind, PathBuf)> = self
                .tree
                .subtree(idx)
                .into_iter()
                .filter(|&i| self.tree.nodes[i].is_bulk_exportable())
                .map(|i| (self.tree.nodes[i].path.clone(), self.tree.nodes[i].kind.clone(), PathBuf::new()))
                .collect();
            if targets.is_empty() {
                self.notify(Level::Error, format!("no tables under {}", node.path));
                return;
            }
            let stem = self.tree.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or("export".into());
            let dir = if node.path == "/" { stem } else { format!("{stem}{}", node.path.replace('/', "_")) };
            let path = format!("{dir}/");
            self.dialog = Some(ExportDialog {
                title: format!("{} tables under {}", targets.len(), node.path),
                targets,
                batch: true,
                format,
                cursor: path.chars().count(),
                path,
                header: true,
                field: DlgField::Path,
                error: None,
            });
        } else {
            if !node.is_tabular() {
                let hint = if node.is_group() { " (E exports every table below it)" } else { "" };
                self.notify(Level::Error, format!("{} is not a table{hint}", node.path));
                return;
            }
            let path = export::default_file_name(&self.tree, &node.path, format).to_string_lossy().into_owned();
            self.dialog = Some(ExportDialog {
                title: node.path.clone(),
                targets: vec![(node.path.clone(), node.kind.clone(), PathBuf::new())],
                batch: false,
                format,
                cursor: path.chars().count(),
                path,
                header: true,
                field: DlgField::Path,
                error: None,
            });
        }
    }

    fn on_dialog_key(&mut self, k: KeyEvent) {
        if let Some(job) = &self.job {
            if k.code == KeyCode::Esc {
                job.cancel.store(true, Ordering::Relaxed);
            }
            return;
        }
        let Some(d) = self.dialog.as_mut() else { return };
        let fields = [DlgField::Format, DlgField::Path, DlgField::Header];
        let pos = fields.iter().position(|f| *f == d.field).unwrap_or(0);
        match k.code {
            KeyCode::Esc => {
                self.dialog = None;
                return;
            }
            KeyCode::Enter => {
                self.start_export();
                return;
            }
            KeyCode::Tab | KeyCode::Down => d.field = fields[(pos + 1) % fields.len()],
            KeyCode::BackTab | KeyCode::Up => d.field = fields[(pos + fields.len() - 1) % fields.len()],
            _ => match d.field {
                DlgField::Format => {
                    let i = Format::ALL.iter().position(|f| *f == d.format).unwrap_or(0) as isize;
                    let delta = match k.code {
                        KeyCode::Left | KeyCode::Char('h') => -1,
                        KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => 1,
                        _ => 0,
                    };
                    if delta != 0 {
                        let n = Format::ALL.len() as isize;
                        d.format = Format::ALL[((i + delta).rem_euclid(n)) as usize];
                        if !d.batch {
                            d.path = export::retarget_extension(&d.path, d.format);
                            d.cursor = d.path.chars().count();
                        }
                    }
                }
                DlgField::Header => {
                    if matches!(k.code, KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right) {
                        d.header = !d.header;
                    }
                }
                DlgField::Path => edit_line(&mut d.path, &mut d.cursor, k),
            },
        }
        d.error = None;
    }

    fn start_export(&mut self) {
        let Some(d) = self.dialog.as_mut() else { return };
        if d.path.trim().is_empty() {
            d.error = Some("output path is empty".into());
            return;
        }
        let out = PathBuf::from(expand_tilde(d.path.trim()));
        let opts = ExportOptions { format: d.format, header: d.header, range: None };
        let mut targets = d.targets.clone();
        if d.batch {
            for t in &mut targets {
                t.2 = export::output_path_for(&out, &self.tree, &t.0, d.format);
            }
        } else {
            targets[0].2 = out;
        }
        let file_path = self.tree.path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let flag = cancel.clone();
        let count = targets.len();
        std::thread::spawn(move || {
            let mut ok = Vec::new();
            let mut failed = Vec::new();
            let file = match hdf5::File::open(&file_path) {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.send(JobMsg::Finished { ok, failed: vec![("file".into(), e.to_string())], cancelled: false });
                    return;
                }
            };
            for (index, (obj, kind, dest)) in targets.into_iter().enumerate() {
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                let result = Table::open_kind(&file, &obj, &kind).and_then(|table| {
                    let _ = tx.send(JobMsg::Progress { done: 0, total: table.nrows, current: obj.clone(), index });
                    let mut last = Instant::now();
                    export::export_to_path(&table, &opts, &dest, &mut |done, total| {
                        if last.elapsed() > Duration::from_millis(50) {
                            last = Instant::now();
                            let _ = tx.send(JobMsg::Progress { done, total, current: obj.clone(), index });
                        }
                        !flag.load(Ordering::Relaxed)
                    })
                });
                match result {
                    Ok(s) => ok.push(s),
                    Err(e) if e.is::<export::Cancelled>() => break,
                    Err(e) => failed.push((obj, format!("{e:#}"))),
                }
            }
            let cancelled = flag.load(Ordering::Relaxed);
            let _ = tx.send(JobMsg::Finished { ok, failed, cancelled });
        });
        self.job = Some(Job {
            rx,
            cancel,
            done: 0,
            total: 0,
            current: String::new(),
            index: 0,
            count,
            started: Instant::now(),
        });
    }

    fn poll_job(&mut self) {
        let Some(job) = self.job.as_mut() else { return };
        let mut finished = None;
        while let Ok(msg) = job.rx.try_recv() {
            match msg {
                JobMsg::Progress { done, total, current, index } => {
                    job.done = done;
                    job.total = total;
                    job.current = current;
                    job.index = index;
                }
                JobMsg::Finished { ok, failed, cancelled } => finished = Some((ok, failed, cancelled)),
            }
        }
        let Some((ok, failed, cancelled)) = finished else { return };
        let batch = self.dialog.as_ref().is_some_and(|d| d.batch);
        let folder = self.dialog.as_ref().map(|d| d.path.trim().to_owned()).unwrap_or_default();
        let elapsed = job.started.elapsed();
        self.job = None;
        if cancelled {
            self.notify(Level::Info, "export cancelled".into());
            self.dialog = None;
            return;
        }
        if !failed.is_empty() && ok.is_empty() {
            if let Some(d) = self.dialog.as_mut() {
                let (obj, err) = &failed[0];
                d.error = Some(if batch { format!("{obj}: {err}") } else { err.clone() });
            }
            return;
        }
        self.dialog = None;
        let secs = elapsed.as_secs_f64();
        if batch {
            let rows: u64 = ok.iter().map(|s| s.rows).sum();
            let mut msg = format!("{} tables, {} rows → {folder} ({secs:.1}s)", ok.len(), crate::model::tree::group_digits(rows));
            if !failed.is_empty() {
                msg.push_str(&format!(" · {} failed: {}", failed.len(), failed[0].0));
                self.notify(Level::Error, msg);
            } else {
                self.notify(Level::Ok, msg);
            }
        } else if let Some(s) = ok.first() {
            self.notify(
                Level::Ok,
                format!(
                    "{} rows → {} ({}, {secs:.1}s)",
                    crate::model::tree::group_digits(s.rows),
                    s.path.display(),
                    crate::model::info::human_bytes(s.bytes)
                ),
            );
        }
    }
}

/// Single-line text editing (cursor is a char index).
fn edit_line(s: &mut String, cursor: &mut usize, k: KeyEvent) {
    let len = s.chars().count();
    let byte = |s: &String, i: usize| s.char_indices().nth(i).map(|(b, _)| b).unwrap_or(s.len());
    match k.code {
        KeyCode::Left => *cursor = cursor.saturating_sub(1),
        KeyCode::Right => *cursor = (*cursor + 1).min(len),
        KeyCode::Home => *cursor = 0,
        KeyCode::End => *cursor = len,
        KeyCode::Backspace if *cursor > 0 => {
            let b = byte(s, *cursor - 1);
            s.remove(b);
            *cursor -= 1;
        }
        KeyCode::Delete if *cursor < len => {
            let b = byte(s, *cursor);
            s.remove(b);
        }
        KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => {
            s.clear();
            *cursor = 0;
        }
        KeyCode::Char('a') if k.modifiers.contains(KeyModifiers::CONTROL) => *cursor = 0,
        KeyCode::Char('e') if k.modifiers.contains(KeyModifiers::CONTROL) => *cursor = len,
        KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
            let b = byte(s, *cursor);
            s.insert(b, c);
            *cursor += 1;
        }
        _ => {}
    }
}

fn expand_tilde(p: &str) -> String {
    let rest = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\"));
    if let Some(rest) = rest
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return std::path::Path::new(&home).join(rest).to_string_lossy().into_owned();
    }
    p.to_owned()
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"f"), "Zg==");
        assert_eq!(super::base64(b"fo"), "Zm8=");
        assert_eq!(super::base64(b"foo"), "Zm9v");
        assert_eq!(super::base64(b"/sensors/imu"), "L3NlbnNvcnMvaW11");
    }
}
