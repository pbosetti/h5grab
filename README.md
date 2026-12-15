# hdf5browsr

A terminal browser for HDF5 files, built for getting tables out of them as CSV or JSON.

![Browsing a compound table](docs/browse.png)

```sh
hdf5browsr data.h5                                # interactive browser
hdf5browsr ls data.h5 --tables                    # what can be exported
hdf5browsr head data.h5 /run/imu -n 20            # peek at a table
hdf5browsr export data.h5 /run/imu -o imu.csv     # one table
hdf5browsr export data.h5 /run/imu -f ndjson -o - | jq .
hdf5browsr export data.h5 --all -f json -d out/   # every table, mirrored folders
```

## Installing

Download the zip for your system from the [releases page](https://github.com/pbosetti/hdf5browsr/releases), unzip it, and put `hdf5browsr` (`hdf5browsr.exe` on Windows) in a folder on your `PATH`. HDF5 is compiled into the binary, so nothing else needs installing.

| Zip | Runs on |
|---|---|
| `x86_64-unknown-linux-gnu` | Linux x86_64 with glibc 2.28 or later: RHEL/Rocky 8+, Debian 10+, Ubuntu 20.04+ |
| `aarch64-apple-darwin` | macOS 11+ on Apple silicon |
| `x86_64-apple-darwin` | macOS 11+ on Intel |
| `x86_64-pc-windows-msvc` | Windows 10+ x86_64 |

The binaries aren't code-signed. On macOS, clear the quarantine flag of a downloaded binary before the first run: `xattr -d com.apple.quarantine hdf5browsr`. On Windows, SmartScreen may ask for confirmation.

`hdf5browsr -v` prints the version.

## What counts as a table

HDF5 has no table type, so `hdf5browsr` decides what can be read as one:

| Icon | Kind | Rows × columns |
|---|---|---|
| ▦ | **Compound dataset** (PyTables, h5py structured arrays, pandas `format="table"`) | one column per leaf field. Nested compounds become `pos.x`, `pos.y`; fixed arrays up to 16 elements become `cov[0]`…`cov[n]`; larger ones become one JSON-text cell |
| ≡ | **1-D dataset** | one column named after the dataset |
| ▤ | **2-D dataset** | columns are named from a string attribute (`columns`, `column_names`, `colnames`, `field_names`, `names`, `header`, `labels`, …) when its length matches, else `name[0]`, `name[1]`, … |
| ▩ | **N-D dataset** | the last axis gives the columns; earlier axes become index columns `i0`, `i1`, … |
| ▥ | **Column group**: a group of equal-length 1-D datasets of plain types | one column per dataset, in creation order. Applies when such datasets are at least half of the group's datasets |
| ▥ | **pandas `to_hdf(format="fixed")`** frame | index plus every block; pickled `object` blocks can't be read, so they are skipped with a note |
| • | **Scalar** | one row |

PyTables index tables are hidden from `--all`, and so are datasets that already belong to a column group.

Cell types: integers, floats, booleans (h5py's `FALSE/TRUE` enum), enums (exported by name), fixed and variable-length strings (ASCII/UTF-8, null or space padded), variable-length sequences, arrays, opaque and bitfield data (hex), and object references (exported as `→/target/path`).

## Output formats

| `-f` | Output |
|---|---|
| `csv` | RFC 4180, one header line (`--no-header` drops it) |
| `tsv` | tab separated, same quoting rules |
| `json` | `[{"col": value, …}, …]` |
| `json-columns` (`jsonc`) | `{"col": [values…], …}` |
| `ndjson` (`jsonl`) | one record per line |

- CSV/TSV use the flattened column names (`pos.x`). The JSON formats keep nesting: `"pos": {"x": 1.5, "y": -1.0}`, `"cov": [1.0, 0.5, 2.0]`.
- Floats are written with the shortest text that reads back to the same bits, so nothing is lost. In JSON, NaN and ±inf become `null`; in CSV they become `NaN`, `inf` and `-inf`.
- `json-columns` builds every column in memory before writing. The other formats stream in 8 MiB chunks: memory stays flat whatever the table size, and a 2-million-row gzip table exports in about a second.
- When no `-f` is given, the format comes from the `-o` extension, else CSV.
- Files are written to `name.partial` and renamed when complete. A cancelled or failed export leaves nothing behind.
- `-c time,ax,label` picks and orders columns, and `-r 1000:2000` picks a row range (end excluded).

## Interactive browser

Run it with a file, optionally followed by an object path to open at.

![Export dialog](docs/export.png)

| Keys | Action |
|---|---|
| `⇥` / `shift-⇥` | switch focus between tree and data |
| `1` `2` `3` | Data · Schema · Attributes tab |
| `e` | export the selected table |
| `E` | export every table below the selection into a folder |
| `/` | filter the tree by name |
| `y` | copy the object path to the clipboard (OSC 52) |
| `ctrl-r` | reload the file |
| `?` | help |
| `q` / `ctrl-c` | quit |
| **Tree** | |
| `↑↓` `j k`, `PgUp PgDn`, `g G` | move |
| `→ ←` `l h` | expand / collapse, go to parent |
| `⏎` | open table · follow link · toggle group |
| `+` `-` | expand / collapse everything |
| **Data** | |
| `↑↓←→` `hjkl` | move between cells |
| `g G` `0 $` | first / last row · first / last column |
| `:` | go to row |
| `esc` | back to the tree |

The footer shows the selected cell's full value; the grid rounds floats to 10 significant digits. Large exports run in the background with a progress bar, and `esc` cancels them. The mouse works for selection and scrolling; `--no-mouse` gives the terminal its own text selection back.

### Icons and colours

- `--icons unicode` (default) uses symbols that common monospace fonts include. `--icons nerd` uses Nerd Font icons, and `--icons ascii` suits limited terminals. `HDF5BROWSR_ICONS` sets the default.
- 24-bit colour is used when `COLORTERM` says the terminal supports it, else the 16 ANSI colours.
- The subcommands colour their output only on a terminal. Use `--color always|never` to override, and `NO_COLOR` is respected.

## Building

It needs the HDF5 C library, version 1.10 or later.

```sh
# Debian/Ubuntu
sudo apt install libhdf5-dev
# macOS
brew install hdf5

cargo build --release          # → target/release/hdf5browsr
```

If the build can't find HDF5, set `HDF5_DIR` to its prefix. With Homebrew that is `HDF5_DIR=$(brew --prefix hdf5)`.

| Cargo feature | Default | What it does |
|---|---|---|
| `lzf` | on | built-in LZF filter, used by h5py's `compression="lzf"` |
| `blosc` | on | built-in Blosc filter, used by PyTables and pandas `complib="blosc:*"` |
| `static` | off | builds HDF5 and zlib from source and links them statically: one self-contained binary |

Files compressed with other plugin filters, such as bitshuffle, zstd or zfp, need the filter plugins at run time. Point `HDF5_PLUGIN_PATH` at them; the `hdf5plugin` Python package ships a full set. `info` and the Data tab flag datasets whose filter is missing.

## Limitations

- Read-only.
- pandas columns of `object` dtype are pickled Python objects and can't be decoded outside Python.
- Region references show the referenced dataset (`→/path (region)`), without the selected points.
- External links are listed but not followed.

## Development

```sh
python examples/make_samples.py samples      # demo files covering every table layout (needs h5py)
cargo run -- samples/demo.h5
cargo test
python tests/verify_exports.py               # checks every export format against h5py
```

### Releasing

Push a tag named `vMAJOR.MINOR.PATCH`:

```sh
git tag v1.2.3
git push origin v1.2.3
```

Creating a release with a new `v1.2.3` tag on GitHub's Releases page works too: the workflow adds the zips to that release.

The CI workflow (`.github/workflows/ci.yml`) builds with `--features static`, runs the tests and the h5py comparison on Linux, macOS (arm64 and x86_64) and Windows, then publishes a GitHub release with one zip per platform and a `SHA256SUMS.txt`. Pushes without a tag run the same build and keep the zips as artifacts of the workflow run.

The tag sets the version that `--version` prints: the workflow passes it to `build.rs` in `HDF5BROWSR_VERSION`. Local builds take the version from `git describe`: `1.2.3` on the tag, `1.2.3-4-gabc1234` four commits later, or `0.1.0-dev+abc1234` before the first tag, using the version in `Cargo.toml`.

## License

Copyright 2026 Paolo Bosetti. Licensed under the [Apache License, Version 2.0](LICENSE).
