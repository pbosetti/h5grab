//! hdf5browsr: browse HDF5 files in the terminal and extract tables to CSV/JSON.

mod cli;
mod export;
mod h5;
mod model;
mod style;
mod tui;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

use crate::cli::{ColorMode, Paint};
use crate::export::Format;
use crate::model::tree::FileTree;
use crate::style::{Glyphs, IconSet};

#[derive(Parser)]
#[command(
    name = "hdf5browsr",
    version = env!("HDF5BROWSR_VERSION"),
    disable_version_flag = true,
    about = "Browse HDF5 files in the terminal and extract tables to CSV and JSON",
    long_about = "Browse HDF5 files in the terminal and extract tables to CSV and JSON.\n\n\
        Run with just a file to open the interactive browser. The subcommands do the \
        same work non-interactively, for scripts.\n\n\
        Tables are compound datasets (PyTables, h5py structured arrays), 1-D/2-D/N-D \
        arrays, groups of equal-length 1-D datasets, and pandas `to_hdf` frames.",
    args_conflicts_with_subcommands = true,
    after_help = "Examples:\n  \
        hdf5browsr data.h5                         browse interactively\n  \
        hdf5browsr ls data.h5 --tables             list what can be exported\n  \
        hdf5browsr head data.h5 /run/imu -n 20     peek at a table\n  \
        hdf5browsr export data.h5 /run/imu -o imu.csv\n  \
        hdf5browsr export data.h5 /run/imu -f ndjson -o - | jq .\n  \
        hdf5browsr export data.h5 --all -f json -d out/"
)]
struct Cli {
    /// HDF5 file to browse
    file: Option<PathBuf>,

    /// Object to select when the browser opens
    object: Option<String>,

    /// Icon set: unicode, nerd (Nerd Fonts) or ascii [env: HDF5BROWSR_ICONS]
    #[arg(long, global = true, value_enum)]
    icons: Option<IconSet>,

    /// Colour output of the subcommands
    #[arg(long, global = true, value_enum, default_value_t = ColorMode::Auto)]
    color: ColorMode,

    /// Do not capture the mouse (keeps the terminal's own text selection)
    #[arg(long)]
    no_mouse: bool,

    /// Print version
    #[arg(short = 'v', short_alias = 'V', long, action = clap::ArgAction::Version)]
    version: Option<bool>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Browse a file interactively (the default)
    Browse {
        file: PathBuf,
        /// Object to select on start
        object: Option<String>,
        /// Do not capture the mouse
        #[arg(long)]
        no_mouse: bool,
    },
    /// Print the object tree
    #[command(visible_alias = "tree")]
    Ls {
        file: PathBuf,
        /// Start from this group
        path: Option<String>,
        /// Maximum depth
        #[arg(short, long)]
        depth: Option<usize>,
        /// List only the tables that can be exported, with their size
        #[arg(short, long)]
        tables: bool,
    },
    /// Show type, layout, compression, columns and attributes of an object
    Info { file: PathBuf, object: String },
    /// Print the first rows of a table
    #[command(visible_alias = "cat")]
    Head {
        file: PathBuf,
        object: String,
        /// Number of rows
        #[arg(short = 'n', long, default_value_t = 10)]
        rows: u64,
        /// Rows to skip first
        #[arg(short, long, default_value_t = 0)]
        skip: u64,
        /// Only these columns (comma separated; a compound field selects all its parts)
        #[arg(short, long, value_delimiter = ',')]
        columns: Option<Vec<String>>,
    },
    /// Write tables to CSV, TSV, JSON or NDJSON
    Export(ExportCmd),
}

#[derive(Args)]
struct ExportCmd {
    file: PathBuf,
    /// Tables to export; a group exports every table below it
    objects: Vec<String>,
    /// Output format (default: from the --output extension, else csv)
    #[arg(short, long, value_enum)]
    format: Option<Format>,
    /// Output file for a single table ('-' for stdout)
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Output folder when exporting several tables (default: named after the file)
    #[arg(short, long)]
    dir: Option<PathBuf>,
    /// Export every table in the file (or below the given groups)
    #[arg(short, long)]
    all: bool,
    /// Do not write the CSV/TSV header line
    #[arg(long)]
    no_header: bool,
    /// Only these columns, in this order (comma separated)
    #[arg(short, long, value_delimiter = ',')]
    columns: Option<Vec<String>>,
    /// Row range START:END (end excluded), e.g. 1000:2000, :500, 100:
    #[arg(short, long)]
    rows: Option<String>,
    /// No progress or summary on stderr
    #[arg(short, long)]
    quiet: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        // Piping into `head` and friends closes stdout early: not an error.
        Err(e) if export::is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            let red = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
            if red {
                eprintln!("\x1b[1;31merror:\x1b[0m {e:#}");
            } else {
                eprintln!("error: {e:#}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let icons = IconSet::resolve(cli.icons);
    let paint = || Paint::new(cli.color, std::io::stdout().is_terminal(), Glyphs::new(icons));
    let browse = |file: PathBuf, object: Option<String>, no_mouse: bool| {
        tui::run(&file, tui::Options { icons, mouse: !no_mouse, select: object })
    };
    match cli.command {
        None => match cli.file {
            Some(file) => browse(file, cli.object, cli.no_mouse),
            None => {
                use clap::CommandFactory;
                Cli::command().print_help()?;
                Ok(())
            }
        },
        Some(Command::Browse { file, object, no_mouse }) => browse(file, object, no_mouse || cli.no_mouse),
        Some(Command::Ls { file, path, depth, tables }) => {
            let tree = FileTree::open(&file)?;
            cli::ls(&tree, path.as_deref(), depth, tables, &paint())
        }
        Some(Command::Info { file, object }) => {
            let tree = FileTree::open(&file)?;
            cli::info(&tree, &object, &paint())
        }
        Some(Command::Head { file, object, rows, skip, columns }) => {
            let tree = FileTree::open(&file)?;
            cli::head(&tree, &object, (skip, skip.saturating_add(rows)), columns.as_deref(), &paint())
        }
        Some(Command::Export(e)) => {
            let tree = FileTree::open(&e.file)?;
            let rows = e.rows.as_deref().map(cli::parse_range).transpose()?;
            let err_paint = Paint::new(cli.color, std::io::stderr().is_terminal(), Glyphs::new(icons));
            cli::export(
                &tree,
                &cli::ExportArgs {
                    objects: &e.objects,
                    all: e.all,
                    format: e.format,
                    output: e.output.as_deref(),
                    dir: e.dir.as_deref(),
                    header: !e.no_header,
                    columns: e.columns.as_deref(),
                    rows,
                    quiet: e.quiet,
                },
                &err_paint,
            )
        }
    }
}
