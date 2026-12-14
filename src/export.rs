//! Writing tables as CSV, TSV, JSON and NDJSON.

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::h5::value::json_str;
use crate::model::table::Table;
use crate::model::tree::FileTree;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    /// Comma separated values, one header line
    Csv,
    /// Tab separated values, one header line
    Tsv,
    /// JSON array of records: [{"col": value, …}, …]
    Json,
    /// JSON object of columns: {"col": [values…], …}
    #[value(name = "json-columns", alias = "jsonc")]
    JsonColumns,
    /// Newline-delimited JSON: one record per line
    #[value(alias = "jsonl")]
    Ndjson,
}

impl Format {
    pub const ALL: [Format; 5] =
        [Format::Csv, Format::Tsv, Format::Json, Format::JsonColumns, Format::Ndjson];

    pub fn ext(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Tsv => "tsv",
            Format::Json | Format::JsonColumns => "json",
            Format::Ndjson => "ndjson",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Tsv => "TSV",
            Format::Json => "JSON records",
            Format::JsonColumns => "JSON columns",
            Format::Ndjson => "NDJSON",
        }
    }

    pub fn is_delimited(self) -> bool {
        matches!(self, Format::Csv | Format::Tsv)
    }

    /// Guesses the format from a file extension.
    pub fn from_path(path: &Path) -> Option<Format> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "csv" => Some(Format::Csv),
            "tsv" | "tab" => Some(Format::Tsv),
            "json" => Some(Format::Json),
            "ndjson" | "jsonl" => Some(Format::Ndjson),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub format: Format,
    /// Write the header line (CSV/TSV).
    pub header: bool,
    /// Row range `[start, end)`; `None` exports everything.
    pub range: Option<(u64, u64)>,
}

impl Default for Options {
    fn default() -> Self {
        Self { format: Format::Csv, header: true, range: None }
    }
}

/// Target bytes read from HDF5 per chunk.
const CHUNK_BYTES: usize = 8 << 20;

/// Streams `table` to `out`. `progress(done, total)` returning `false` cancels.
pub fn write_table(
    table: &Table,
    opts: &Options,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<u64> {
    let (start, end) = match opts.range {
        Some((a, b)) => (a.min(table.nrows), b.min(table.nrows).max(a.min(table.nrows))),
        None => (0, table.nrows),
    };
    let total = end - start;
    let chunk = (CHUNK_BYTES / table.row_bytes()).clamp(1, 1 << 20) as u64;
    let mut done = 0u64;
    let mut buf: Vec<u8> = Vec::with_capacity(1 << 16);

    match opts.format {
        Format::Csv | Format::Tsv => {
            let delim = if opts.format == Format::Csv { b',' } else { b'\t' };
            let mut w = csv::WriterBuilder::new().delimiter(delim).from_writer(&mut *out);
            if opts.header {
                w.write_record(table.columns.iter().map(|c| c.name.as_str()))?;
            }
            while done < total {
                let rows = table.read(start + done, chunk.min(total - done))?;
                for r in 0..rows.len {
                    for c in 0..table.columns.len() {
                        w.write_field(rows.cell(r, c).text().as_bytes())?;
                    }
                    w.write_record(None::<&[u8]>)?;
                    tick(r, done, total, progress)?;
                }
                done += rows.len;
                if rows.len == 0 {
                    break;
                }
                if !progress(done, total) {
                    bail!(Cancelled);
                }
            }
            w.flush()?;
        }
        Format::Json | Format::Ndjson => {
            let json = opts.format == Format::Json;
            if json {
                out.write_all(b"[")?;
            }
            while done < total {
                let rows = table.read(start + done, chunk.min(total - done))?;
                for r in 0..rows.len {
                    buf.clear();
                    if json {
                        buf.extend_from_slice(if done + r == 0 { b"\n" } else { b",\n" });
                    }
                    rows.record_json(r, &mut buf);
                    if !json {
                        buf.push(b'\n');
                    }
                    out.write_all(&buf)?;
                    tick(r, done, total, progress)?;
                }
                done += rows.len;
                if rows.len == 0 {
                    break;
                }
                if !progress(done, total) {
                    bail!(Cancelled);
                }
            }
            if json {
                out.write_all(if total > 0 { b"\n]\n" } else { b"]\n" })?;
            }
        }
        Format::JsonColumns => {
            // Columns are buffered in memory as JSON text, then written in one go.
            let mut cols: Vec<Vec<u8>> = vec![Vec::new(); table.fields.len()];
            while done < total {
                let rows = table.read(start + done, chunk.min(total - done))?;
                for r in 0..rows.len {
                    for (f, col) in cols.iter_mut().enumerate() {
                        if done + r > 0 {
                            col.push(b',');
                        }
                        rows.field_json(r, f, col);
                    }
                    tick(r, done, total, progress)?;
                }
                done += rows.len;
                if rows.len == 0 {
                    break;
                }
                if !progress(done, total) {
                    bail!(Cancelled);
                }
            }
            out.write_all(b"{")?;
            for (f, col) in cols.iter().enumerate() {
                buf.clear();
                buf.extend_from_slice(if f == 0 { b"\n" } else { b",\n" });
                json_str(&table.fields[f].name, &mut buf);
                buf.extend_from_slice(b":[");
                out.write_all(&buf)?;
                out.write_all(col)?;
                out.write_all(b"]")?;
            }
            out.write_all(if cols.is_empty() { b"}\n" } else { b"\n}\n" })?;
        }
    }
    out.flush()?;
    Ok(done)
}

/// Reports progress every 32k rows inside a chunk, so the UI stays responsive.
fn tick(r: u64, done: u64, total: u64, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<()> {
    if r > 0 && r.is_multiple_of(32_768) && !progress(done + r, total) {
        bail!(Cancelled);
    }
    Ok(())
}

/// True when the reader of our output went away (e.g. `| head`).
pub fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        let io = c.downcast_ref::<io::Error>().or_else(|| match c.downcast_ref::<csv::Error>()?.kind() {
            csv::ErrorKind::Io(io) => Some(io),
            _ => None,
        });
        io.is_some_and(|io| io.kind() == io::ErrorKind::BrokenPipe)
    })
}

/// Marker error for a user-cancelled export.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("export cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Clone, Debug)]
pub struct Summary {
    pub path: PathBuf,
    pub rows: u64,
    pub bytes: u64,
}

/// Exports to a file (or stdout for `-`), atomically via a `.partial` file.
pub fn export_to_path(
    table: &Table,
    opts: &Options,
    path: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Summary> {
    if path.as_os_str() == "-" {
        let stdout = io::stdout();
        let mut lock = BufWriter::with_capacity(1 << 20, stdout.lock());
        let rows = write_table(table, opts, &mut lock, progress)?;
        return Ok(Summary { path: path.to_owned(), rows, bytes: 0 });
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let result = (|| {
        let file = fs::File::create(&partial)
            .with_context(|| format!("cannot create {}", partial.display()))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let rows = write_table(table, opts, &mut w, progress)?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok::<u64, anyhow::Error>(rows)
    })();
    match result {
        Ok(rows) => {
            fs::rename(&partial, path)
                .with_context(|| format!("cannot write {}", path.display()))?;
            let bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            Ok(Summary { path: path.to_owned(), rows, bytes })
        }
        Err(e) => {
            let _ = fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// File name for an object exported into a directory: `/a/b` → `dir/a/b.csv`.
pub fn output_path_for(dir: &Path, tree: &FileTree, object_path: &str, format: Format) -> PathBuf {
    let mut p = dir.to_path_buf();
    let parts: Vec<&str> = object_path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        let stem = tree.path.file_stem().map(|s| s.to_string_lossy().into_owned());
        p.push(format!("{}.{}", stem.unwrap_or_else(|| "root".into()), format.ext()));
        return p;
    }
    for (i, part) in parts.iter().enumerate() {
        let clean = sanitize(part);
        if i + 1 == parts.len() {
            p.push(format!("{clean}.{}", format.ext()));
        } else {
            p.push(clean);
        }
    }
    p
}

/// Default file name for a single export into the current directory.
pub fn default_file_name(tree: &FileTree, object_path: &str, format: Format) -> PathBuf {
    let name = object_path.rsplit('/').find(|s| !s.is_empty()).map(sanitize);
    let stem = name.unwrap_or_else(|| {
        tree.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or("root".into())
    });
    PathBuf::from(format!("{stem}.{}", format.ext()))
}

fn sanitize(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    match out.as_str() {
        "" | "." | ".." => "_".into(),
        _ => out,
    }
}

/// Swaps the extension of `path` when it is one of ours.
pub fn retarget_extension(path: &str, format: Format) -> String {
    let p = Path::new(path);
    if Format::from_path(p).is_some() || p.extension().is_none() {
        let mut pb = p.to_path_buf();
        pb.set_extension(format.ext());
        pb.to_string_lossy().into_owned()
    } else {
        path.to_owned()
    }
}
