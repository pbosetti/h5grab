//! Rendering of the TUI.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Gauge, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{App, DlgField, Focus, Level, Prompt, Tab};
use crate::export::Format;
use crate::h5::value::Cell;
use crate::model::info::human_bytes;
use crate::model::table::ColSrc;
use crate::model::tree::{DsClass, GroupTable, NodeKind, group_digits};

pub fn text_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Truncates (with an ellipsis) or pads `s` to exactly `w` columns.
fn fit(s: &str, w: usize, right: bool) -> String {
    let s = s.replace(['\n', '\r', '\t'], " ");
    let sw = text_width(&s);
    if sw <= w {
        let pad = " ".repeat(w - sw);
        return if right { format!("{pad}{s}") } else { format!("{s}{pad}") };
    }
    if w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    used += 1;
    out.push_str(&" ".repeat(w.saturating_sub(used)));
    out
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let [title, main, status] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
    let tree_w = (main.width as u32 * 34 / 100).clamp(24, 64) as u16;
    let [tree_area, detail_area] =
        Layout::horizontal([Constraint::Length(tree_w.min(main.width)), Constraint::Min(10)]).areas(main);
    app.tree_area = tree_area;
    app.detail_area = detail_area;

    draw_title(f, title, app);
    draw_tree(f, tree_area, app);
    draw_detail(f, detail_area, app);
    draw_status(f, status, app);
    if app.dialog.is_some() {
        draw_dialog(f, app);
    }
    if app.help {
        draw_help(f, app);
    }
}

fn panel<'a>(app: &App, title: Line<'a>, focused: bool) -> Block<'a> {
    let t = &app.theme;
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(if focused { t.accent } else { t.faint }))
        .title(title)
}

fn draw_title(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let g = &app.g;
    let nodes = &app.tree.nodes;
    let tables = nodes.iter().filter(|n| n.is_bulk_exportable()).count();
    let (maj, min, rel) = hdf5::library_version();
    let left = vec![
        Span::styled(format!(" {} hdf5browsr ", g.app), Style::new().fg(Color::Black).bg(t.accent).add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {} ", app.tree.file_name()), Style::new().fg(t.fg).add_modifier(Modifier::BOLD)),
        Span::styled(
            format!(
                "{} {} {} objects {} {} tables",
                human_bytes(app.tree.size),
                g.dot,
                nodes.len().saturating_sub(1),
                g.dot,
                tables
            ),
            Style::new().fg(t.dim),
        ),
    ];
    let right = format!("HDF5 {maj}.{min}.{rel}  ? help ");
    let used: usize = left.iter().map(|s| text_width(&s.content)).sum();
    let mut spans = left;
    let gap = (area.width as usize).saturating_sub(used + text_width(&right));
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(Span::styled(right, Style::new().fg(t.dim)));
    let bg = if t.rich { Style::new().bg(t.bar_bg) } else { Style::new() };
    f.render_widget(Paragraph::new(Line::from(spans)).style(bg), area);
}

/// Icon and colour of a node.
fn node_icon(app: &App, idx: usize) -> (&'static str, Color) {
    let t = &app.theme;
    let g = &app.g;
    let node = &app.tree.nodes[idx];
    match &node.kind {
        NodeKind::Group { .. } if idx == 0 => (g.root, t.accent),
        NodeKind::Group { alias_of: Some(_), .. } => (g.link, t.link),
        NodeKind::Group { table: Some(_), .. } => (g.colgroup, t.table),
        NodeKind::Group { .. } => (if app.expanded[idx] { g.group_open } else { g.group }, t.group),
        NodeKind::Dataset(s) => {
            let string = s.ty.as_ref().is_some_and(|t| t.is_string());
            match s.class {
                DsClass::Table => (g.table, t.table),
                DsClass::Matrix => (g.matrix, t.matrix),
                DsClass::Cube => (g.cube, t.matrix),
                DsClass::Vector => (g.vector, if string { t.string } else { t.vector }),
                DsClass::Scalar => (g.scalar, if string { t.string } else { t.num }),
                DsClass::Empty => (g.empty, t.dim),
            }
        }
        NodeKind::Datatype => (g.datatype, t.accent2),
        NodeKind::SoftLink { ok: true, .. } => (g.link, t.link),
        NodeKind::SoftLink { ok: false, .. } => (g.broken, t.err),
        NodeKind::ExternalLink { .. } => (g.ext_link, t.link),
        NodeKind::Broken(_) => (g.broken, t.err),
    }
}

fn node_meta(app: &App, idx: usize) -> String {
    let node = &app.tree.nodes[idx];
    match &node.kind {
        NodeKind::Dataset(s) => format!("{} {}", s.shape_text(), s.type_text()),
        NodeKind::Group { table: Some(GroupTable::Columns { rows, members }), alias_of: None } => {
            format!("{}×{}", group_digits(*rows), members.len())
        }
        NodeKind::Group { table: Some(GroupTable::Pandas { rows }), alias_of: None } => {
            format!("{} rows pandas", group_digits(*rows))
        }
        NodeKind::Group { alias_of: Some(p), .. } => format!("{} {p}", app.g.arrow),
        NodeKind::Group { .. } => format!("{}", node.children.len()),
        NodeKind::SoftLink { target, .. } => format!("{} {target}", app.g.arrow),
        NodeKind::ExternalLink { file, path } => format!("{file}:{path}"),
        NodeKind::Datatype => "type".into(),
        NodeKind::Broken(_) => "error".into(),
    }
}

fn draw_tree(f: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Focus::Tree && app.dialog.is_none();
    let t = app.theme.clone();
    let title = if app.filter.is_empty() {
        Line::from(Span::styled(" Structure ", Style::new().fg(t.fg).add_modifier(Modifier::BOLD)))
    } else {
        Line::from(vec![
            Span::styled(" Structure ", Style::new().fg(t.fg).add_modifier(Modifier::BOLD)),
            Span::styled(format!("/{} ", app.filter), Style::new().fg(t.warn)),
        ])
    };
    let block = panel(app, title, focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let h = inner.height as usize;
    if app.cursor < app.tree_offset {
        app.tree_offset = app.cursor;
    } else if h > 0 && app.cursor >= app.tree_offset + h {
        app.tree_offset = app.cursor + 1 - h;
    }
    let w = inner.width as usize;
    let mut lines = Vec::with_capacity(h);
    for (vi, row) in app.visible.iter().enumerate().skip(app.tree_offset).take(h) {
        let idx = row.node;
        let node = &app.tree.nodes[idx];
        let selected = vi == app.cursor;
        let (icon, color) = node_icon(app, idx);
        let expander = if node.is_group() && !node.children.is_empty() && idx != 0 {
            if app.expanded[idx] || !app.filter.is_empty() { app.g.expanded } else { app.g.collapsed }
        } else if idx == 0 {
            ""
        } else {
            app.g.leaf
        };
        let name = if idx == 0 { app.tree.file_name() } else { node.name.clone() };
        let meta = node_meta(app, idx);
        let head = if idx == 0 { String::new() } else { format!("{}{expander} ", row.prefix) };
        let head_w = text_width(&head) + text_width(icon) + 1;
        let meta_w = text_width(&meta);
        let room = w.saturating_sub(head_w);
        let (name_s, meta_s) = if room > text_width(&name) + meta_w + 2 {
            let gap = room - text_width(&name) - meta_w;
            (format!("{name}{}", " ".repeat(gap.saturating_sub(1))), format!("{meta} "))
        } else {
            (fit(&name, room, false), String::new())
        };
        let mut name_style = Style::new().fg(if node.is_group() { t.group } else { t.fg });
        if node.is_group() || node.is_tabular() {
            name_style = name_style.add_modifier(Modifier::BOLD);
        }
        if matches!(node.kind, NodeKind::SoftLink { .. } | NodeKind::ExternalLink { .. }) {
            name_style = name_style.add_modifier(Modifier::ITALIC);
        }
        let mut spans = vec![
            Span::styled(head, Style::new().fg(t.faint)),
            Span::styled(format!("{icon} "), Style::new().fg(color)),
            Span::styled(name_s, name_style),
            Span::styled(meta_s, Style::new().fg(t.dim)),
        ];
        if selected {
            let sel = if t.rich {
                Style::new().bg(if focused { t.sel_bg } else { t.faint })
            } else {
                Style::new().add_modifier(Modifier::REVERSED)
            };
            for s in &mut spans[1..] {
                s.style = s.style.patch(sel);
            }
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_detail(f: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Focus::Detail && app.dialog.is_none();
    let t = app.theme.clone();
    let Some(idx) = app.detail.as_ref().map(|d| d.node) else { return };
    let (icon, color) = node_icon(app, idx);
    let node = app.tree.nodes[idx].clone();
    let title = Line::from(vec![
        Span::styled(format!(" {icon} "), Style::new().fg(color)),
        Span::styled(format!("{} ", node.path), Style::new().fg(t.fg).add_modifier(Modifier::BOLD)),
    ]);
    let block = panel(app, title, focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height < 3 {
        return;
    }
    let [badges, tabs, body] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(2), Constraint::Min(1)]).areas(inner);

    // Badges line.
    let mut spans: Vec<Span> = Vec::new();
    let badge = |text: String, c: Color| Span::styled(format!(" {text} "), Style::new().fg(c).add_modifier(Modifier::BOLD));
    let sep = || Span::styled(app.g.dot.to_string(), Style::new().fg(t.faint));
    let d = app.detail.as_ref().unwrap();
    match &d.table {
        Some(Ok(table)) => {
            spans.push(badge(table.kind.label().to_uppercase(), color));
            spans.push(sep());
            spans.push(Span::styled(
                format!(
                    " {} row{} × {} col{} ",
                    group_digits(table.nrows),
                    if table.nrows == 1 { "" } else { "s" },
                    table.columns.len(),
                    if table.columns.len() == 1 { "" } else { "s" }
                ),
                Style::new().fg(t.fg),
            ));
        }
        Some(Err(_)) => spans.push(badge("UNREADABLE".into(), t.err)),
        None => {
            let label = match &node.kind {
                NodeKind::Group { .. } => format!("GROUP {} {} members", app.g.dot, node.children.len()),
                NodeKind::SoftLink { target, ok } => {
                    format!("SOFT LINK {} {target}{}", app.g.arrow, if *ok { "" } else { " (dangling)" })
                }
                NodeKind::ExternalLink { file, path } => format!("EXTERNAL LINK {} {file}:{path}", app.g.arrow),
                NodeKind::Datatype => "NAMED DATATYPE".into(),
                NodeKind::Broken(e) => format!("ERROR {e}"),
                NodeKind::Dataset(s) => format!("DATASET {}", s.shape_text()),
            };
            spans.push(badge(label, color));
        }
    }
    if let Some(Ok(info)) = &d.info {
        let missing = info.missing_filters();
        if !missing.is_empty() {
            spans.push(Span::styled(
                format!(" {} missing filter: {} ", app.g.warn, missing.join(", ")),
                Style::new().fg(t.err).add_modifier(Modifier::BOLD),
            ));
        }
        spans.push(sep());
        spans.push(Span::styled(format!(" {} ", info.type_short), Style::new().fg(t.accent2)));
        spans.push(sep());
        let mut storage = info.layout.to_string();
        if !info.filters.is_empty() {
            let fl: Vec<String> = info.filters.iter().map(|f| f.label()).collect();
            storage.push_str(&format!(" {}", fl.join("+")));
        }
        spans.push(Span::styled(format!(" {storage} "), Style::new().fg(t.dim)));
        spans.push(sep());
        let mut size = format!(" {}", human_bytes(info.storage));
        if let Some(r) = info.ratio() {
            size.push_str(&format!(" ({r:.1}×)"));
        }
        spans.push(Span::styled(size, Style::new().fg(t.dim)));
    }
    let mut used = 0;
    let fitting: Vec<Span> = spans
        .into_iter()
        .take_while(|s| {
            used += text_width(&s.content);
            used <= badges.width as usize
        })
        .collect();
    let fitting = match fitting.last() {
        Some(last) if last.content == app.g.dot => fitting[..fitting.len() - 1].to_vec(),
        _ => fitting,
    };
    f.render_widget(Paragraph::new(Line::from(fitting)), badges);

    // Tabs.
    let n_attrs = d.attrs.len();
    let tab_names = [(Tab::Data, "Data".to_string()), (Tab::Schema, "Schema".to_string()), (Tab::Attrs, format!("Attributes {n_attrs}"))];
    let mut ts = vec![Span::raw(" ")];
    for (i, (tab, name)) in tab_names.iter().enumerate() {
        let active = *tab == app.tab;
        let style = if active {
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new().fg(t.dim)
        };
        ts.push(Span::styled(format!("{} ", i + 1), Style::new().fg(t.faint)));
        ts.push(Span::styled(name.clone(), style));
        ts.push(Span::raw("   "));
    }
    let rule = Line::from(Span::styled("─".repeat(tabs.width as usize), Style::new().fg(t.faint)));
    f.render_widget(Paragraph::new(vec![Line::from(ts), rule]), tabs);

    match app.tab {
        Tab::Data => draw_data(f, body, app),
        Tab::Schema => draw_schema(f, body, app),
        Tab::Attrs => draw_attrs(f, body, app),
    }
}

fn cell_style(t: &crate::style::Theme, cell: &Cell) -> Style {
    let c = match cell {
        Cell::Null => t.dim,
        _ if cell.is_non_finite() => t.err,
        Cell::Int(_) | Cell::UInt(_) | Cell::F32(_) | Cell::F64(_) => t.num,
        Cell::Bool(_) => t.boolean,
        Cell::Str(_) => t.string,
        Cell::Enum(_) => t.enumc,
        Cell::Other(_) => t.accent2,
    };
    Style::new().fg(c)
}

fn message(f: &mut Frame, area: Rect, app: &App, icon: &str, color: Color, text: &str) {
    let t = &app.theme;
    let mut lines = vec![Line::raw("")];
    for (i, l) in text.lines().enumerate() {
        let lead = if i == 0 { format!("  {icon} ") } else { "    ".into() };
        lines.push(Line::from(vec![Span::styled(lead, Style::new().fg(color)), Span::styled(l.to_owned(), Style::new().fg(t.fg))]));
    }
    f.render_widget(Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }), area);
}

fn draw_data(f: &mut Frame, area: Rect, app: &mut App) {
    let t = app.theme.clone();
    let g = app.g.clone();
    let node_idx = app.detail.as_ref().map(|d| d.node).unwrap_or(0);
    let has_table = matches!(app.detail.as_ref().and_then(|d| d.table.as_ref()), Some(Ok(_)));
    if !has_table {
        let d = app.detail.as_ref().unwrap();
        let node = &app.tree.nodes[node_idx];
        let (icon, color, text) = match (&d.table, &node.kind) {
            (Some(Err(e)), _) => (g.err, t.err, format!("Cannot read this table:\n{e}")),
            (_, NodeKind::Group { alias_of: Some(p), .. }) => {
                (g.link, t.link, format!("Same group as {p} (hard link).\nPress → or ⏎ to go there."))
            }
            (_, NodeKind::Group { .. }) => {
                let n = app.tree.subtree(node_idx).iter().filter(|&&i| app.tree.nodes[i].is_bulk_exportable()).count();
                (g.info, t.accent, format!(
                    "Group with {} members and {} table(s) below it.\nPress E to export all of them, or open one in the tree.",
                    node.children.len(), n
                ))
            }
            (_, NodeKind::SoftLink { target, ok: true }) => (g.link, t.link, format!("Soft link to {target}.\nPress → or ⏎ to follow it.")),
            (_, NodeKind::SoftLink { target, ok: false }) => (g.broken, t.err, format!("Dangling soft link: {target} does not exist.")),
            (_, NodeKind::ExternalLink { file, path }) => (g.ext_link, t.link, format!("External link to {path} in {file}.\nOpen that file to browse it.")),
            (_, NodeKind::Datatype) => (g.datatype, t.accent2, "Named (committed) datatype: no data. See the Schema tab.".into()),
            (_, NodeKind::Broken(e)) => (g.err, t.err, e.clone()),
            _ => (g.info, t.dim, "No data.".into()),
        };
        message(f, area, app, icon, color, &text);
        return;
    }
    if area.height < 4 {
        return;
    }
    let data_h = area.height as usize - 3; // header, types, footer
    app.data_height = data_h;
    app.ensure_rows(data_h);
    let focused = app.focus == Focus::Detail && app.dialog.is_none();
    let d = app.detail.as_mut().unwrap();
    let table = d.table.as_ref().unwrap().as_ref().unwrap();
    let v = &mut d.view;
    if let Some(e) = &v.error {
        let e = e.clone();
        message(f, area, app, g.err, t.err, &format!("Cannot read data:\n{e}"));
        return;
    }
    if table.nrows == 0 || table.columns.is_empty() {
        message(f, area, app, g.empty, t.dim, "This table has no rows.");
        return;
    }
    let ncols = table.columns.len();
    let gutter = group_digits(table.nrows.saturating_sub(1)).chars().count().max(1);
    let avail = (area.width as usize).saturating_sub(gutter + 1);
    let widths: Vec<usize> = (0..ncols).map(|c| v.widths.get(c).copied().unwrap_or(8)).collect();
    // Keep the cursor column visible.
    v.left = v.left.min(v.col);
    while v.left < v.col && widths[v.left..=v.col].iter().map(|w| w + 2).sum::<usize>() > avail {
        v.left += 1;
    }
    let mut shown = Vec::new();
    let mut used = 0;
    #[allow(clippy::needless_range_loop)]
    for c in v.left..ncols {
        let w = widths[c] + 2;
        if used + w > avail && !shown.is_empty() {
            // Show a truncated last column rather than wasting the space.
            let rest = avail.saturating_sub(used + 2);
            if rest >= 6 {
                shown.push((c, rest));
            }
            break;
        }
        shown.push((c, widths[c].min(avail.saturating_sub(2))));
        used += w;
    }
    let more_left = v.left > 0;
    let more_right = shown.last().is_some_and(|(c, w)| *c + 1 < ncols || *w < widths[*c]);

    let mut lines: Vec<Line> = Vec::with_capacity(area.height as usize);
    // Header: names.
    let mut hs = vec![Span::styled(fit(if more_left { "◂" } else { "#" }, gutter, true), Style::new().fg(t.faint)), Span::raw(" ")];
    for &(c, w) in &shown {
        let col = &table.columns[c];
        let numeric = col.ty().is_some_and(|t| t.is_numeric()) || matches!(col.src, ColSrc::Index { .. });
        let mut style = Style::new().fg(t.accent).add_modifier(Modifier::BOLD);
        if c == v.col && focused {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        hs.push(Span::styled(fit(&col.name, w, numeric), style));
        hs.push(Span::raw("  "));
    }
    if more_right {
        hs.push(Span::styled("▸", Style::new().fg(t.faint)));
    }
    lines.push(Line::from(hs));
    // Header: types.
    let mut ty = vec![Span::raw(" ".repeat(gutter + 1))];
    for &(c, w) in &shown {
        let col = &table.columns[c];
        let numeric = col.ty().is_some_and(|t| t.is_numeric()) || matches!(col.src, ColSrc::Index { .. });
        ty.push(Span::styled(fit(&col.type_label(), w, numeric), Style::new().fg(t.dim).add_modifier(Modifier::ITALIC)));
        ty.push(Span::raw("  "));
    }
    lines.push(Line::from(ty));
    // Rows.
    let cache = v.cache.as_ref();
    for i in 0..data_h as u64 {
        let r = v.top + i;
        if r >= table.nrows {
            break;
        }

        let is_cur = r == v.row;
        let zebra = t.rich && r % 2 == 1;
        let row_bg = if is_cur && t.rich {
            Some(if focused { t.sel_bg } else { t.faint })
        } else if zebra {
            Some(t.bar_bg)
        } else {
            None
        };
        let mut spans = vec![Span::styled(
            fit(&r.to_string(), gutter, true),
            Style::new().fg(if is_cur { t.accent } else { t.faint }),
        ), Span::raw(" ")];
        for &(c, w) in &shown {
            let (text, mut style, numeric) = match cache.and_then(|cache| cache.get(r, c)) {
                Some(cell) => (cell.display().into_owned(), cell_style(&t, cell), cell.is_number()),
                None => ("…".into(), Style::new().fg(t.faint), false),
            };
            if is_cur && c == v.col && focused {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            } else if is_cur && !t.rich {
                style = style.add_modifier(Modifier::REVERSED);
            }
            spans.push(Span::styled(fit(&text, w, numeric), style));
            spans.push(Span::raw("  "));
        }
        let mut line = Line::from(spans);
        if let Some(bg) = row_bg {
            line = line.style(Style::new().bg(bg));
        }
        lines.push(line);
    }
    while lines.len() < area.height as usize - 1 {
        lines.push(Line::raw(""));
    }
    // Footer: position and full value of the current cell.
    let col = &table.columns[v.col];
    let current = cache.and_then(|c| c.get(v.row, v.col)).map(|c| c.text().into_owned()).unwrap_or_default();
    let pos = format!(
        " row {} of {} {} col {} of {} ",
        group_digits(v.row),
        group_digits(table.nrows),
        g.dot,
        v.col + 1,
        ncols
    );
    let label = format!("{} ({}) = ", col.name, col.type_label());
    let rest = (area.width as usize).saturating_sub(text_width(&pos) + text_width(&label) + 1);
    let mut footer = vec![
        Span::styled(pos, Style::new().fg(t.fg).bg(t.faint)),
        Span::raw(" "),
        Span::styled(label, Style::new().fg(t.dim)),
        Span::styled(fit(&current, rest, false), Style::new().fg(t.fg)),
    ];
    if !table.notes.is_empty() {
        footer = vec![Span::styled(format!(" {} {}", g.warn, table.notes.join("; ")), Style::new().fg(t.warn))];
    }
    lines.push(Line::from(footer));
    f.render_widget(Paragraph::new(lines), area);
}

fn kv<'a>(app: &App, key: &str, value: Vec<Span<'a>>) -> Line<'a> {
    let mut spans = vec![Span::styled(format!("  {key:<10} "), Style::new().fg(app.theme.dim))];
    spans.extend(value);
    Line::from(spans)
}

fn draw_schema(f: &mut Frame, area: Rect, app: &mut App) {
    let t = app.theme.clone();
    let d = app.detail.as_ref().unwrap();
    let node = &app.tree.nodes[d.node];
    let fg = |s: String| Span::styled(s, Style::new().fg(t.fg));
    let mut lines: Vec<Line> = vec![Line::raw("")];
    match &node.kind {
        NodeKind::Dataset(s) => {
            lines.push(kv(app, "shape", vec![fg(s.shape_text())]));
            if let crate::h5::raw::Extent::Simple { maxdims, .. } = &s.extent {
                let m: Vec<String> = maxdims.iter().map(|d| d.map(group_digits).unwrap_or_else(|| "∞".into())).collect();
                lines.push(kv(app, "max shape", vec![fg(m.join("×"))]));
            }
        }
        NodeKind::Group { table: Some(GroupTable::Columns { members, rows }), .. } => {
            lines.push(kv(app, "layout", vec![fg(format!("{} columns stored as separate 1-D datasets", members.len()))]));
            lines.push(kv(app, "rows", vec![fg(group_digits(*rows))]));
        }
        NodeKind::Group { table: Some(GroupTable::Pandas { rows }), .. } => {
            lines.push(kv(app, "layout", vec![fg("pandas DataFrame (to_hdf format=\"fixed\")".into())]));
            lines.push(kv(app, "rows", vec![fg(group_digits(*rows))]));
        }
        NodeKind::Group { .. } => lines.push(kv(app, "members", vec![fg(node.children.len().to_string())])),
        NodeKind::SoftLink { target, ok } => {
            lines.push(kv(app, "target", vec![fg(target.clone())]));
            lines.push(kv(app, "resolves", vec![fg(if *ok { "yes".into() } else { "no (dangling)".into() })]));
        }
        NodeKind::ExternalLink { file, path } => {
            lines.push(kv(app, "file", vec![fg(file.clone())]));
            lines.push(kv(app, "object", vec![fg(path.clone())]));
        }
        _ => {}
    }
    if let Some(info) = &d.info {
        match info {
            Ok(info) => {
                lines.push(kv(app, "type", vec![Span::styled(info.type_long.clone(), Style::new().fg(t.accent2))]));
                let mut layout = info.layout.to_string();
                if let Some(ch) = &info.chunks {
                    let c: Vec<String> = ch.iter().map(|x| group_digits(*x)).collect();
                    layout.push_str(&format!(", chunks {}", c.join("×")));
                }
                lines.push(kv(app, "layout", vec![fg(layout)]));
                if !info.filters.is_empty() {
                    let mut spans = Vec::new();
                    for fi in &info.filters {
                        let (mark, c) = if fi.available { (app.g.ok, t.ok) } else { (app.g.err, t.err) };
                        spans.push(Span::styled(format!("{mark} "), Style::new().fg(c)));
                        spans.push(fg(format!("{}  ", fi.label())));
                    }
                    lines.push(kv(app, "filters", spans));
                }
                let mut size = format!("{} stored, {} in memory", human_bytes(info.storage), human_bytes(info.logical));
                if let Some(r) = info.ratio() {
                    size.push_str(&format!(" — {r:.2}× compression"));
                }
                lines.push(kv(app, "size", vec![fg(size)]));
            }
            Err(e) => lines.push(kv(app, "error", vec![Span::styled(e.clone(), Style::new().fg(t.err))])),
        }
    }
    if let Some(Ok(table)) = &d.table {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            format!("  COLUMNS ({})", table.columns.len()),
            Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
        )));
        let name_w = table.columns.iter().map(|c| text_width(&c.name)).max().unwrap_or(4).clamp(4, 40);
        for (i, c) in table.columns.iter().enumerate() {
            let desc = match &c.src {
                ColSrc::Data { ty, src, .. } if table.sources.len() > 1 => {
                    format!("{}  {} {}", ty.describe(), app.g.arrow, table.sources[*src].path)
                }
                ColSrc::Data { ty, .. } => ty.describe(),
                ColSrc::Index { dim } => format!("index along dimension {dim}"),
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {i:>4}  "), Style::new().fg(t.faint)),
                Span::styled(fit(&c.name, name_w, false), Style::new().fg(t.fg).add_modifier(Modifier::BOLD)),
                Span::styled(format!("  {:<10} ", c.type_label()), Style::new().fg(t.accent2)),
                Span::styled(desc, Style::new().fg(t.dim)),
            ]));
        }
        for n in &table.notes {
            lines.push(Line::from(Span::styled(format!("  {} {n}", app.g.warn), Style::new().fg(t.warn))));
        }
    }
    let max_scroll = lines.len().saturating_sub(area.height as usize);
    let d = app.detail.as_mut().unwrap();
    d.schema_scroll = d.schema_scroll.min(max_scroll);
    let scroll = d.schema_scroll;
    let lines: Vec<Line> = lines.into_iter().skip(scroll).collect();
    f.render_widget(Paragraph::new(lines), area);
}

fn draw_attrs(f: &mut Frame, area: Rect, app: &mut App) {
    let t = app.theme.clone();
    let focused = app.focus == Focus::Detail;
    let d = app.detail.as_ref().unwrap();
    if d.attrs.is_empty() {
        message(f, area, app, app.g.attr, t.dim, "No attributes.");
        return;
    }
    let name_w = d.attrs.iter().map(|a| text_width(&a.name)).max().unwrap_or(4).clamp(4, 32);
    let type_w = d.attrs.iter().map(|a| text_width(&a.ty)).max().unwrap_or(3).clamp(3, 16);
    let list_h = (area.height as usize).saturating_sub(4).max(1);
    let cur = d.attr_cursor.min(d.attrs.len() - 1);
    let top = cur.saturating_sub(list_h - 1);
    let val_w = (area.width as usize).saturating_sub(name_w + type_w + 8);
    let mut lines = vec![Line::raw("")];
    for (i, a) in d.attrs.iter().enumerate().skip(top).take(list_h) {
        let selected = i == cur;
        let style = match a.values.first() {
            _ if a.error.is_some() => Style::new().fg(t.err),
            Some(c) if a.values.len() == 1 => cell_style(&t, c),
            Some(Cell::Str(_)) => Style::new().fg(t.string),
            Some(c) if c.is_number() => Style::new().fg(t.num),
            _ => Style::new().fg(t.fg),
        };
        let mut spans = vec![
            Span::styled(format!(" {} ", app.g.attr), Style::new().fg(t.faint)),
            Span::styled(fit(&a.name, name_w, false), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)),
            Span::raw("  "),
            Span::styled(fit(&a.ty, type_w, false), Style::new().fg(t.accent2)),
            Span::raw("  "),
            Span::styled(fit(&a.value_text(), val_w, false), style),
        ];
        if selected && focused {
            let sel = if t.rich { Style::new().bg(t.sel_bg) } else { Style::new().add_modifier(Modifier::REVERSED) };
            for s in &mut spans[1..] {
                s.style = s.style.patch(sel);
            }
        }
        lines.push(Line::from(spans));
    }
    // Full value of the selected attribute.
    let a = &d.attrs[cur];
    let used = lines.len();
    let rest = area.height as usize - used.min(area.height as usize);
    if rest >= 2 {
        lines.push(Line::from(Span::styled(
            format!("  {} {} {} {}  ", a.name, app.g.dot, a.ty_long, a.shape),
            Style::new().fg(t.dim),
        )));
        let width = (area.width as usize).saturating_sub(4).max(10);
        let text = a.value_text();
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(width).take(rest - 1) {
            lines.push(Line::from(Span::styled(format!("  {}", chunk.iter().collect::<String>()), Style::new().fg(t.fg))));
        }
    }
    f.render_widget(Paragraph::new(lines), area);
}

fn key_hints<'a>(app: &App, pairs: &[(&'a str, &'a str)]) -> Vec<Span<'a>> {
    let t = &app.theme;
    let mut spans = Vec::new();
    for (k, v) in pairs {
        spans.push(Span::styled(format!(" {k}"), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
        spans.push(Span::styled(format!(" {v} "), Style::new().fg(t.dim)));
    }
    spans
}

fn draw_status(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let line = if let Some(p) = app.prompt {
        let (lead, hint) = match p {
            Prompt::Filter => ("/", "  type to filter by name · ⏎ keep · esc clear"),
            Prompt::Goto => (":", "  row number · ⏎ go · esc cancel"),
        };
        Line::from(vec![
            Span::styled(format!(" {lead} "), Style::new().fg(Color::Black).bg(t.warn).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {}", app.input), Style::new().fg(t.fg)),
            Span::styled("▏", Style::new().fg(t.accent)),
            Span::styled(hint, Style::new().fg(t.dim)),
        ])
    } else if let Some(toast) = &app.toast {
        let (icon, c) = match toast.level {
            Level::Ok => (app.g.ok, t.ok),
            Level::Info => (app.g.info, t.accent),
            Level::Error => (app.g.err, t.err),
        };
        Line::from(vec![
            Span::styled(format!(" {icon} "), Style::new().fg(Color::Black).bg(c).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {}", toast.text), Style::new().fg(c)),
        ])
    } else {
        let pairs: &[(&str, &str)] = match (app.focus, app.tab) {
            (Focus::Tree, _) => &[("↑↓", "move"), ("←→", "fold"), ("⏎", "open"), ("/", "filter"), ("e", "export"), ("E", "export all"), ("⇥", "focus"), ("?", "help"), ("q", "quit")],
            (Focus::Detail, Tab::Data) => &[("↑↓←→", "move"), ("PgUp/PgDn", "page"), ("g/G", "top/end"), (":", "go to row"), ("1-3", "tabs"), ("e", "export"), ("esc", "tree"), ("q", "quit")],
            (Focus::Detail, _) => &[("↑↓", "scroll"), ("1-3", "tabs"), ("e", "export"), ("esc", "tree"), ("?", "help"), ("q", "quit")],
        };
        let mut used = 0;
        let mut spans = Vec::new();
        for pair in key_hints(app, pairs).chunks(2) {
            let w: usize = pair.iter().map(|s| text_width(&s.content)).sum();
            if used + w > area.width as usize {
                break;
            }
            used += w;
            spans.extend(pair.iter().cloned());
        }
        Line::from(spans)
    };
    let bg = if t.rich { Style::new().bg(t.bar_bg) } else { Style::new() };
    f.render_widget(Paragraph::new(line).style(bg), area);
}

fn draw_dialog(f: &mut Frame, app: &App) {
    let Some(d) = &app.dialog else { return };
    let t = &app.theme;
    let g = &app.g;
    let area = centered(f.area(), 76, if d.batch { 15 } else { 14 });
    f.render_widget(Clear, area);
    let title = Line::from(vec![
        Span::styled(format!(" {} ", g.export), Style::new().fg(t.accent)),
        Span::styled(if d.batch { "Export tables " } else { "Export table " }, Style::new().fg(t.fg).add_modifier(Modifier::BOLD)),
    ]);
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(t.accent)).title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let label = |name: &str, field: Option<DlgField>| {
        let active = field.is_some_and(|fl| fl == d.field) && app.job.is_none();
        Span::styled(
            format!("  {}{name:<8}", if active { "▸ " } else { "  " }),
            Style::new().fg(if active { t.accent } else { t.dim }).add_modifier(if active { Modifier::BOLD } else { Modifier::empty() }),
        )
    };
    let mut lines = vec![Line::raw("")];
    let src = if d.batch {
        d.title.clone()
    } else {
        let rows = app
            .detail
            .as_ref()
            .and_then(|det| det.table.as_ref())
            .and_then(|r| r.as_ref().ok())
            .map(|tb| format!(" {} {} rows × {} cols", g.dot, group_digits(tb.nrows), tb.columns.len()))
            .unwrap_or_default();
        format!("{}{rows}", d.title)
    };
    lines.push(Line::from(vec![label("Source", None), Span::styled(src, Style::new().fg(t.fg))]));
    lines.push(Line::raw(""));
    let mut fmt = vec![label("Format", Some(DlgField::Format))];
    for fm in Format::ALL {
        let on = fm == d.format;
        let name = match fm {
            Format::JsonColumns => "JSON cols",
            Format::Json => "JSON",
            other => other.label(),
        };
        fmt.push(Span::styled(
            format!("{} {name}  ", if on { g.radio_on } else { g.radio_off }),
            Style::new().fg(if on { t.accent } else { t.dim }).add_modifier(if on { Modifier::BOLD } else { Modifier::empty() }),
        ));
    }
    lines.push(Line::from(fmt));
    // Path with a visible cursor.
    let editing = d.field == DlgField::Path && app.job.is_none();
    let chars: Vec<char> = d.path.chars().collect();
    let before: String = chars[..d.cursor.min(chars.len())].iter().collect();
    let at: String = chars.get(d.cursor).map(|c| c.to_string()).unwrap_or_else(|| " ".into());
    let after: String = chars.iter().skip(d.cursor + 1).collect();
    let mut path_spans = vec![label(if d.batch { "Folder" } else { "Output" }, Some(DlgField::Path))];
    path_spans.push(Span::styled(before, Style::new().fg(t.fg)));
    path_spans.push(Span::styled(at, if editing { Style::new().fg(Color::Black).bg(t.accent) } else { Style::new().fg(t.fg) }));
    path_spans.push(Span::styled(after, Style::new().fg(t.fg)));
    lines.push(Line::from(path_spans));
    let header_on = d.header && d.format.is_delimited();
    let header_text = if d.format.is_delimited() { "write column names as first line" } else { "(CSV/TSV only)" };
    lines.push(Line::from(vec![
        label("Header", Some(DlgField::Header)),
        Span::styled(
            format!("{} ", if header_on { g.check_on } else { g.check_off }),
            Style::new().fg(if header_on { t.ok } else { t.dim }),
        ),
        Span::styled(header_text, Style::new().fg(t.dim)),
    ]));
    if d.batch {
        lines.push(Line::from(vec![
            label("", None),
            Span::styled(format!("one file per table, e.g. sensors/imu.{}", d.format.ext()), Style::new().fg(t.dim)),
        ]));
    }
    lines.push(Line::raw(""));
    // Warnings / errors.
    let warn = if let Some(e) = &d.error {
        Some((g.err, t.err, e.clone()))
    } else if !d.batch && std::path::Path::new(d.path.trim()).is_file() {
        Some((g.warn, t.warn, "file exists and will be overwritten".into()))
    } else if d.format == Format::JsonColumns {
        Some((g.info, t.dim, "JSON columns is assembled in memory: prefer NDJSON for huge tables".into()))
    } else {
        None
    };
    match warn {
        Some((icon, c, text)) => lines.push(Line::from(Span::styled(format!("  {icon} {text}"), Style::new().fg(c)))),
        None => lines.push(Line::raw("")),
    }
    lines.push(Line::raw(""));
    let body_h = lines.len() as u16;
    f.render_widget(Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }), inner);

    let bottom = Rect { x: inner.x + 2, y: inner.y + body_h.min(inner.height.saturating_sub(2)), width: inner.width.saturating_sub(4), height: 2 };
    if let Some(job) = &app.job {
        let ratio = if job.total > 0 { job.done as f64 / job.total as f64 } else { 0.0 };
        let label = if job.count > 1 {
            format!("{}/{} {}  {:.0}%", job.index + 1, job.count, job.current, ratio * 100.0)
        } else {
            format!("{} / {} rows  {:.0}%", group_digits(job.done), group_digits(job.total), ratio * 100.0)
        };
        let gauge = Gauge::default()
            .gauge_style(Style::new().fg(t.accent).bg(t.faint))
            .ratio(ratio.clamp(0.0, 1.0))
            .label(Span::styled(label, Style::new().fg(t.fg).add_modifier(Modifier::BOLD)));
        f.render_widget(gauge, Rect { height: 1, ..bottom });
        f.render_widget(
            Paragraph::new(Span::styled("esc cancel", Style::new().fg(t.dim))),
            Rect { y: bottom.y + 1, height: 1, ..bottom },
        );
    } else {
        let hints = key_hints(app, &[("⏎", "export"), ("⇥", "next field"), ("←→", "change"), ("esc", "cancel")]);
        f.render_widget(Paragraph::new(Line::from(hints)), Rect { height: 1, ..bottom });
    }
}

fn draw_help(f: &mut Frame, app: &App) {
    let t = &app.theme;
    let g = &app.g;
    let area = centered(f.area(), 76, 30);
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(t.accent))
        .title(Line::from(Span::styled(" Keys ", Style::new().fg(t.fg).add_modifier(Modifier::BOLD))));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let section = |s: &str| Line::from(Span::styled(format!(" {s}"), Style::new().fg(t.accent).add_modifier(Modifier::BOLD)));
    let row = |k: &str, v: &str| {
        Line::from(vec![
            Span::styled(format!("   {k:<14}"), Style::new().fg(t.warn).add_modifier(Modifier::BOLD)),
            Span::styled(v.to_owned(), Style::new().fg(t.fg)),
        ])
    };
    let legend = Line::from(vec![
        Span::raw("   "),
        Span::styled(format!("{} ", g.group), Style::new().fg(t.group)),
        Span::raw("group  "),
        Span::styled(format!("{} ", g.table), Style::new().fg(t.table)),
        Span::raw("table  "),
        Span::styled(format!("{} ", g.colgroup), Style::new().fg(t.table)),
        Span::raw("column group  "),
    ]);
    let legend2 = Line::from(vec![
        Span::raw("   "),
        Span::styled(format!("{} ", g.matrix), Style::new().fg(t.matrix)),
        Span::raw("matrix  "),
        Span::styled(format!("{} ", g.cube), Style::new().fg(t.matrix)),
        Span::raw("n-d array  "),
        Span::styled(format!("{} ", g.vector), Style::new().fg(t.vector)),
        Span::raw("vector  "),
        Span::styled(format!("{} ", g.scalar), Style::new().fg(t.num)),
        Span::raw("scalar  "),
        Span::styled(format!("{} ", g.link), Style::new().fg(t.link)),
        Span::raw("link"),
    ]);
    let lines = vec![
        section("Everywhere"),
        row("⇥ / shift-⇥", "switch focus between tree and data"),
        row("1  2  3", "Data · Schema · Attributes tab"),
        row("e", "export the selected table"),
        row("E", "export every table below the selection"),
        row("/", "filter the tree by name"),
        row("y", "copy the object path (OSC 52)"),
        row("ctrl-r", "reload the file"),
        row("q  ctrl-c", "quit"),
        Line::raw(""),
        section("Tree"),
        row("↑↓  j k", "move · PgUp/PgDn · g/G first/last"),
        row("→ ←  l h", "expand / collapse, go to parent"),
        row("⏎", "open table · follow link · toggle group"),
        row("+  -", "expand / collapse everything"),
        Line::raw(""),
        section("Data"),
        row("↑↓←→  hjkl", "move between cells"),
        row("PgUp PgDn", "page up / down"),
        row("g G  0 $", "first/last row · first/last column"),
        row(":", "go to row number"),
        row("esc", "back to the tree"),
        Line::raw(""),
        section("Icons"),
        legend,
        legend2,
        Line::from(Span::styled("   press any key to close", Style::new().fg(t.dim))),
    ];
    f.render_widget(Paragraph::new(lines), inner);
}
