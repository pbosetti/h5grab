//! Decoding raw element bytes into display cells and JSON.

use std::borrow::Cow;
use std::ffi::CStr;
use std::fmt::Write as _;

use hdf5_sys::h5i::hid_t;

use super::htype::{HType, HVL_SIZE, RefKind, int_from_ne};
use super::{Id, get_name, locked};

/// A single decoded value, ready to be shown or written to CSV.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    F32(f32),
    F64(f64),
    Str(String),
    Enum(String),
    /// A composite or opaque value rendered as text (JSON for composites).
    Other(String),
}

impl Cell {
    /// Text used both on screen and in CSV (null is empty).
    pub fn text(&self) -> Cow<'_, str> {
        match self {
            Cell::Null => Cow::Borrowed(""),
            Cell::Bool(b) => Cow::Borrowed(if *b { "true" } else { "false" }),
            Cell::Int(v) => Cow::Owned(v.to_string()),
            Cell::UInt(v) => Cow::Owned(v.to_string()),
            Cell::F32(v) => Cow::Owned(fmt_f32(*v)),
            Cell::F64(v) => Cow::Owned(fmt_f64(*v)),
            Cell::Str(s) | Cell::Enum(s) | Cell::Other(s) => Cow::Borrowed(s),
        }
    }

    /// Text for the on-screen grid: like [`Cell::text`], but long doubles are
    /// shortened to 10 significant digits (exports always use full precision).
    pub fn display(&self) -> Cow<'_, str> {
        match self {
            Cell::F64(v) => Cow::Owned(compact_f64(*v, 10)),
            _ => self.text(),
        }
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Cell::Int(_) | Cell::UInt(_) | Cell::F32(_) | Cell::F64(_))
    }

    /// True for NaN/inf floats, which deserve a warning colour.
    pub fn is_non_finite(&self) -> bool {
        match self {
            Cell::F32(v) => !v.is_finite(),
            Cell::F64(v) => !v.is_finite(),
            _ => false,
        }
    }
}

pub fn fmt_f64(v: f64) -> String {
    if v.is_finite() {
        ryu::Buffer::new().format_finite(v).to_owned()
    } else if v.is_nan() {
        "NaN".into()
    } else if v > 0.0 {
        "inf".into()
    } else {
        "-inf".into()
    }
}

/// Shortest representation, or `sig` significant digits when that is longer.
pub fn compact_f64(v: f64, sig: usize) -> String {
    let full = fmt_f64(v);
    if !v.is_finite() || v == 0.0 || full.len() <= sig + 3 {
        return full;
    }
    let trim = |s: &str| -> String {
        if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_owned() } else { s.to_owned() }
    };
    let mag = v.abs().log10().floor() as i32;
    if (-4..15).contains(&mag) {
        let decimals = (sig as i32 - 1 - mag).max(0) as usize;
        trim(&format!("{v:.decimals$}"))
    } else {
        let s = format!("{v:.prec$e}", prec = sig - 1);
        match s.split_once('e') {
            Some((m, e)) => format!("{}e{e}", trim(m)),
            None => s,
        }
    }
}

pub fn fmt_f32(v: f32) -> String {
    if v.is_finite() { ryu::Buffer::new().format_finite(v).to_owned() } else { fmt_f64(v as f64) }
}

/// Context needed to resolve object references into paths.
#[derive(Clone, Copy, Debug)]
pub struct Ctx {
    /// Any identifier in the file (file, group or dataset).
    pub loc: hid_t,
}

/// Decodes one leaf value. Composite types become JSON text.
pub fn decode_cell(ty: &HType, b: &[u8], ctx: Ctx) -> Cell {
    match ty {
        HType::Int { size, signed: true } => Cell::Int(int_from_ne(&b[..*size], true)),
        HType::Int { size, signed: false } => Cell::UInt(uint_from_ne(&b[..*size])),
        HType::Float { size: 4 } => Cell::F32(f32::from_ne_bytes(b[..4].try_into().unwrap())),
        HType::Float { .. } => Cell::F64(f64::from_ne_bytes(b[..8].try_into().unwrap())),
        HType::Bool => Cell::Bool(b[0] != 0),
        HType::Enum { size, signed, members } => {
            let v = int_from_ne(&b[..*size], *signed);
            match members.iter().find(|(_, mv)| *mv == v) {
                Some((name, _)) => Cell::Enum(name.clone()),
                None => Cell::Int(v),
            }
        }
        HType::Str { fixed, spacepad, .. } => match decode_str(*fixed, *spacepad, b) {
            Some(s) => Cell::Str(s),
            None => Cell::Null,
        },
        HType::Reference { kind, .. } => Cell::Other(reference_text(*kind, b, ctx)),
        HType::Opaque { .. } | HType::Bitfield { .. } | HType::Raw { .. } => {
            Cell::Other(hex(&b[..ty.size()]))
        }
        HType::Compound { .. } | HType::Array { .. } | HType::VarLen(_) => {
            let mut out = Vec::new();
            write_json(ty, b, ctx, &mut out);
            Cell::Other(String::from_utf8_lossy(&out).into_owned())
        }
    }
}

fn uint_from_ne(b: &[u8]) -> u64 {
    match b.len() {
        8 => u64::from_ne_bytes(b.try_into().unwrap()),
        _ => int_from_ne(b, false) as u64,
    }
}

fn decode_str(fixed: Option<usize>, spacepad: bool, b: &[u8]) -> Option<String> {
    match fixed {
        Some(n) => {
            let raw = &b[..n];
            let end = raw.iter().position(|&c| c == 0).unwrap_or(n);
            let mut s = String::from_utf8_lossy(&raw[..end]).into_owned();
            if spacepad {
                s.truncate(s.trim_end_matches(' ').len());
            }
            Some(s)
        }
        None => {
            // SAFETY: variable-length strings are stored as `char *` (possibly unaligned).
            let p = unsafe { std::ptr::read_unaligned(b.as_ptr().cast::<*const libc::c_char>()) };
            if p.is_null() {
                None
            } else {
                Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
            }
        }
    }
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(2 + b.len() * 2);
    s.push_str("0x");
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

fn reference_text(kind: RefKind, b: &[u8], ctx: Ctx) -> String {
    let resolved = match kind {
        RefKind::Object | RefKind::Region => resolve_ref(kind, b, ctx),
        RefKind::Std => None,
    };
    match resolved {
        Some(path) if kind == RefKind::Region => format!("→{path} (region)"),
        Some(path) => format!("→{path}"),
        None if b.iter().all(|&x| x == 0) => String::new(),
        None => hex(b),
    }
}

fn resolve_ref(kind: RefKind, b: &[u8], ctx: Ctx) -> Option<String> {
    use hdf5_sys::h5r::{H5R_type_t, H5Rdereference2};
    #[cfg(h5_1_12)]
    let rt = if kind == RefKind::Object {
        H5R_type_t::H5R_OBJECT1
    } else {
        H5R_type_t::H5R_DATASET_REGION1
    };
    #[cfg(not(h5_1_12))]
    let rt = if kind == RefKind::Object {
        H5R_type_t::H5R_OBJECT
    } else {
        H5R_type_t::H5R_DATASET_REGION
    };
    if b.iter().all(|&x| x == 0) {
        return None;
    }
    // Copy to an aligned buffer: HDF5 reads the reference as a struct.
    let mut tmp = [0u64; 2];
    let n = b.len().min(16);
    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), tmp.as_mut_ptr().cast::<u8>(), n) };
    let obj = locked(|| unsafe {
        H5Rdereference2(ctx.loc, hdf5_sys::h5p::H5P_DEFAULT, rt, tmp.as_ptr().cast())
    });
    let obj = Id::new(obj).ok()?;
    get_name(|buf, size| locked(|| unsafe { hdf5_sys::h5i::H5Iget_name(obj.raw(), buf, size) }))
}

/// Appends `s` as a JSON string literal.
pub fn json_str(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &c) in bytes.iter().enumerate() {
        let esc: Option<&[u8]> = match c {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0..=0x1f => None,
            _ => continue,
        };
        out.extend_from_slice(&bytes[start..i]);
        match esc {
            Some(e) => out.extend_from_slice(e),
            None => out.extend_from_slice(format!("\\u{c:04x}").as_bytes()),
        }
        start = i + 1;
    }
    out.extend_from_slice(&bytes[start..]);
    out.push(b'"');
}

/// Writes a decoded leaf cell as JSON.
pub fn cell_json(cell: &Cell, out: &mut Vec<u8>) {
    match cell {
        Cell::Null => out.extend_from_slice(b"null"),
        Cell::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Cell::Int(v) => out.extend_from_slice(v.to_string().as_bytes()),
        Cell::UInt(v) => out.extend_from_slice(v.to_string().as_bytes()),
        Cell::F32(v) if v.is_finite() => {
            out.extend_from_slice(ryu::Buffer::new().format_finite(*v).as_bytes())
        }
        Cell::F64(v) if v.is_finite() => {
            out.extend_from_slice(ryu::Buffer::new().format_finite(*v).as_bytes())
        }
        Cell::F32(_) | Cell::F64(_) => out.extend_from_slice(b"null"),
        Cell::Str(s) | Cell::Enum(s) | Cell::Other(s) => json_str(s, out),
    }
}

/// Writes a full (possibly nested) value as JSON.
pub fn write_json(ty: &HType, b: &[u8], ctx: Ctx, out: &mut Vec<u8>) {
    match ty {
        HType::Compound { fields, .. } => {
            out.push(b'{');
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                json_str(&f.name, out);
                out.push(b':');
                write_json(&f.ty, &b[f.offset..], ctx, out);
            }
            out.push(b'}');
        }
        HType::Array { dims, base } => write_json_array(dims, base, b, ctx, out),
        HType::VarLen(base) => {
            // SAFETY: `hvl_t` is `{ size_t len; void *p; }`, possibly unaligned.
            let len = unsafe { std::ptr::read_unaligned(b.as_ptr().cast::<usize>()) };
            let p = unsafe {
                std::ptr::read_unaligned(b[HVL_SIZE / 2..].as_ptr().cast::<*const u8>())
            };
            out.push(b'[');
            if !p.is_null() && len > 0 {
                let es = base.size();
                let data = unsafe { std::slice::from_raw_parts(p, len * es) };
                for i in 0..len {
                    if i > 0 {
                        out.push(b',');
                    }
                    write_json(base, &data[i * es..], ctx, out);
                }
            }
            out.push(b']');
        }
        _ => cell_json(&decode_cell(ty, b, ctx), out),
    }
}

fn write_json_array(dims: &[usize], base: &HType, b: &[u8], ctx: Ctx, out: &mut Vec<u8>) {
    out.push(b'[');
    if let Some((&n, rest)) = dims.split_first() {
        let stride = rest.iter().product::<usize>() * base.size();
        for i in 0..n {
            if i > 0 {
                out.push(b',');
            }
            let sub = &b[i * stride..];
            if rest.is_empty() {
                write_json(base, sub, ctx, out);
            } else {
                write_json_array(rest, base, sub, ctx, out);
            }
        }
    }
    out.push(b']');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_keeps_short_values() {
        assert_eq!(compact_f64(0.001, 10), "0.001");
        assert_eq!(compact_f64(1.0, 10), "1.0");
        assert_eq!(compact_f64(-2.5e-300, 10), "-2.5e-300");
    }

    #[test]
    fn compact_shortens_long_values() {
        assert_eq!(compact_f64(0.009000000000000001, 10), "0.009");
        assert_eq!(compact_f64(0.0005002501250625312, 10), "0.0005002501251");
        assert_eq!(compact_f64(12345.678901234567, 10), "12345.6789");
        assert_eq!(compact_f64(1.2345678901234567e-7, 10), "1.23456789e-7");
    }

    #[test]
    fn floats_round_trip() {
        for v in [0.1, 1.0 / 3.0, 1e-310, 6.02214076e23, -0.0] {
            assert_eq!(fmt_f64(v).parse::<f64>().unwrap().to_bits(), v.to_bits());
        }
        assert_eq!(fmt_f64(f64::NAN), "NaN");
        assert_eq!(fmt_f64(f64::NEG_INFINITY), "-inf");
    }

    #[test]
    fn json_strings_are_escaped() {
        let mut out = Vec::new();
        json_str("a\"b\\c\n\u{1}✓", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), r#""a\"b\\c\n\u0001✓""#);
    }
}
