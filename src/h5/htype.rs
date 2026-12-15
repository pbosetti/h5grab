//! Runtime description of HDF5 datatypes, and the packed native memory types
//! used to read them.

use anyhow::{Result, bail};
use hdf5_sys::h5i::hid_t;
use hdf5_sys::h5t::*;

use super::{GlobalId, Id, check, locked, take_h5_string};

/// An HDF5 element type, as laid out in memory after reading.
///
/// Compound members are packed (no padding) at the offsets stored here.
#[derive(Clone, Debug, PartialEq)]
pub enum HType {
    Int { size: usize, signed: bool },
    Float { size: usize },
    Bool,
    Enum { size: usize, signed: bool, members: Vec<(String, i64)> },
    Str { fixed: Option<usize>, utf8: bool, spacepad: bool },
    Compound { size: usize, fields: Vec<Field> },
    Array { dims: Vec<usize>, base: Box<HType> },
    VarLen(Box<HType>),
    Opaque { size: usize, tag: String },
    Bitfield { size: usize },
    Reference { size: usize, kind: RefKind },
    /// Anything else (time, complex in HDF5 2.x…): raw bytes, shown as hex.
    Raw { size: usize, class: &'static str },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub offset: usize,
    pub ty: HType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    Object,
    Region,
    Std,
}

/// Size in bytes of `hvl_t` (`{ size_t len; void *p; }`).
pub const HVL_SIZE: usize = std::mem::size_of::<usize>() * 2;

impl HType {
    pub fn size(&self) -> usize {
        match self {
            HType::Int { size, .. } | HType::Float { size } | HType::Enum { size, .. } => *size,
            HType::Bool => 1,
            HType::Str { fixed: Some(n), .. } => *n,
            HType::Str { fixed: None, .. } => std::mem::size_of::<*const u8>(),
            HType::Compound { size, .. } => *size,
            HType::Array { dims, base } => dims.iter().product::<usize>() * base.size(),
            HType::VarLen(_) => HVL_SIZE,
            HType::Opaque { size, .. }
            | HType::Bitfield { size }
            | HType::Reference { size, .. }
            | HType::Raw { size, .. } => *size,
        }
    }

    /// True if reading this type allocates memory that must be reclaimed.
    pub fn needs_reclaim(&self) -> bool {
        match self {
            HType::Str { fixed: None, .. } | HType::VarLen(_) => true,
            HType::Reference { kind: RefKind::Std, .. } => true,
            HType::Compound { fields, .. } => fields.iter().any(|f| f.ty.needs_reclaim()),
            HType::Array { base, .. } => base.needs_reclaim(),
            _ => false,
        }
    }

    pub fn is_compound(&self) -> bool {
        matches!(self, HType::Compound { .. })
    }

    pub fn is_string(&self) -> bool {
        matches!(self, HType::Str { .. })
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, HType::Int { .. } | HType::Float { .. })
    }

    /// Compact type label, e.g. `f64`, `str`, `i32[3]`, `struct{5}`.
    pub fn short(&self) -> String {
        match self {
            HType::Int { size, signed } => format!("{}{}", if *signed { "i" } else { "u" }, size * 8),
            HType::Float { size } => format!("f{}", size * 8),
            HType::Bool => "bool".into(),
            HType::Enum { .. } => "enum".into(),
            HType::Str { fixed: Some(n), .. } => format!("str{n}"),
            HType::Str { fixed: None, .. } => "str".into(),
            HType::Compound { fields, .. } => format!("struct{{{}}}", fields.len()),
            HType::Array { dims, base } => {
                let d: Vec<String> = dims.iter().map(|d| d.to_string()).collect();
                format!("{}[{}]", base.short(), d.join("×"))
            }
            HType::VarLen(base) => format!("vlen<{}>", base.short()),
            HType::Opaque { size, .. } => format!("opaque{size}"),
            HType::Bitfield { size } => format!("bits{}", size * 8),
            HType::Reference { kind: RefKind::Object, .. } => "objref".into(),
            HType::Reference { kind: RefKind::Region, .. } => "regref".into(),
            HType::Reference { kind: RefKind::Std, .. } => "ref".into(),
            HType::Raw { class, .. } => (*class).into(),
        }
    }

    /// Longer, human oriented description (single line).
    pub fn describe(&self) -> String {
        match self {
            HType::Int { size, signed } => {
                format!("{}-bit {} integer", size * 8, if *signed { "signed" } else { "unsigned" })
            }
            HType::Float { size } => format!("{}-bit float", size * 8),
            HType::Bool => "boolean (enum FALSE/TRUE)".into(),
            HType::Enum { members, .. } => {
                let m: Vec<String> =
                    members.iter().take(8).map(|(n, v)| format!("{n}={v}")).collect();
                let more = if members.len() > 8 { ", …" } else { "" };
                format!("enum {{{}{}}}", m.join(", "), more)
            }
            HType::Str { fixed, utf8, .. } => {
                let enc = if *utf8 { "UTF-8" } else { "ASCII" };
                match fixed {
                    Some(n) => format!("fixed-length {enc} string ({n} bytes)"),
                    None => format!("variable-length {enc} string"),
                }
            }
            HType::Compound { fields, .. } => {
                let f: Vec<String> =
                    fields.iter().map(|f| format!("{}: {}", f.name, f.ty.short())).collect();
                format!("compound {{ {} }}", f.join(", "))
            }
            HType::Array { .. } => format!("array {}", self.short()),
            HType::VarLen(base) => format!("variable-length sequence of {}", base.short()),
            HType::Opaque { size, tag } if tag.is_empty() => format!("opaque ({size} bytes)"),
            HType::Opaque { size, tag } => format!("opaque \"{tag}\" ({size} bytes)"),
            HType::Bitfield { size } => format!("{}-bit bitfield", size * 8),
            HType::Reference { kind, .. } => format!("{kind:?} reference"),
            HType::Raw { size, class } => format!("{class} ({size} bytes, shown raw)"),
        }
    }
}

/// An [`HType`] together with the HDF5 memory datatype that produces its layout.
#[derive(Clone, Debug)]
pub struct MemType {
    pub ty: HType,
    pub id: Id,
}

impl MemType {
    /// Derives the memory type for a file (or any) datatype identifier.
    pub fn for_type(file_type: hid_t) -> Result<Self> {
        locked(|| unsafe { build(file_type) })
    }

    /// Derives the memory type of a dataset's elements.
    pub fn for_dataset(ds: hid_t) -> Result<Self> {
        let tid = Id::new(locked(|| unsafe { hdf5_sys::h5d::H5Dget_type(ds) }))?;
        Self::for_type(tid.raw())
    }

    /// Derives the memory type of an attribute's elements.
    pub fn for_attr(attr: hid_t) -> Result<Self> {
        let tid = Id::new(locked(|| unsafe { hdf5_sys::h5a::H5Aget_type(attr) }))?;
        Self::for_type(tid.raw())
    }
}

fn copy_of(t: hid_t) -> Result<Id> {
    Id::new(unsafe { H5Tcopy(t) })
}

unsafe fn build(t: hid_t) -> Result<MemType> {
    unsafe {
        let class = H5Tget_class(t);
        let size = H5Tget_size(t);
        let raw = |class: &'static str| -> Result<MemType> {
            Ok(MemType { ty: HType::Raw { size, class }, id: copy_of(t)? })
        };
        match class {
            H5T_class_t::H5T_INTEGER => {
                let signed = H5Tget_sign(t) == H5T_sign_t::H5T_SGN_2;
                if size > 8 {
                    return raw("int");
                }
                let id = Id::new(H5Tget_native_type(t, H5T_direction_t::H5T_DIR_ASCEND))?;
                let size = H5Tget_size(id.raw());
                Ok(MemType { ty: HType::Int { size, signed }, id })
            }
            H5T_class_t::H5T_FLOAT => {
                let (native, size) =
                    if size <= 4 { (H5T_NATIVE_FLOAT.id(), 4) } else { (H5T_NATIVE_DOUBLE.id(), 8) };
                Ok(MemType { ty: HType::Float { size }, id: copy_of(native)? })
            }
            H5T_class_t::H5T_ENUM => build_enum(t),
            H5T_class_t::H5T_STRING => {
                let var = H5Tis_variable_str(t) > 0;
                let utf8 = H5Tget_cset(t) == H5T_cset_t::H5T_CSET_UTF8;
                let spacepad = H5Tget_strpad(t) == H5T_str_t::H5T_STR_SPACEPAD;
                let ty = HType::Str { fixed: if var { None } else { Some(size) }, utf8, spacepad };
                Ok(MemType { ty, id: copy_of(t)? })
            }
            H5T_class_t::H5T_COMPOUND => build_compound(t),
            H5T_class_t::H5T_ARRAY => {
                let nd = check(H5Tget_array_ndims(t))? as usize;
                let mut dims = vec![0 as hdf5_sys::h5::hsize_t; nd];
                check(H5Tget_array_dims2(t, dims.as_mut_ptr()))?;
                let sup = Id::new(H5Tget_super(t))?;
                let base = build(sup.raw())?;
                let id = Id::new(H5Tarray_create2(base.id.raw(), nd as _, dims.as_ptr()))?;
                let dims = dims.iter().map(|&d| d as usize).collect();
                Ok(MemType { ty: HType::Array { dims, base: Box::new(base.ty) }, id })
            }
            H5T_class_t::H5T_VLEN => {
                let sup = Id::new(H5Tget_super(t))?;
                let base = build(sup.raw())?;
                let id = Id::new(H5Tvlen_create(base.id.raw()))?;
                Ok(MemType { ty: HType::VarLen(Box::new(base.ty)), id })
            }
            H5T_class_t::H5T_OPAQUE => {
                let tag = take_h5_string(H5Tget_tag(t));
                Ok(MemType { ty: HType::Opaque { size, tag }, id: copy_of(t)? })
            }
            H5T_class_t::H5T_BITFIELD => {
                let id = match Id::new(H5Tget_native_type(t, H5T_direction_t::H5T_DIR_ASCEND)) {
                    Ok(id) => id,
                    Err(_) => copy_of(t)?,
                };
                let size = H5Tget_size(id.raw());
                Ok(MemType { ty: HType::Bitfield { size }, id })
            }
            H5T_class_t::H5T_REFERENCE => {
                let kind = if H5Tequal(t, H5T_STD_REF_OBJ.id()) > 0 {
                    RefKind::Object
                } else if H5Tequal(t, H5T_STD_REF_DSETREG.id()) > 0 {
                    RefKind::Region
                } else {
                    RefKind::Std
                };
                Ok(MemType { ty: HType::Reference { size, kind }, id: copy_of(t)? })
            }
            H5T_class_t::H5T_TIME => raw("time"),
            _ => raw("unknown"),
        }
    }
}

unsafe fn build_enum(t: hid_t) -> Result<MemType> {
    unsafe {
        let id = Id::new(H5Tget_native_type(t, H5T_direction_t::H5T_DIR_ASCEND))?;
        let size = H5Tget_size(id.raw());
        let sup = Id::new(H5Tget_super(id.raw()))?;
        let signed = H5Tget_sign(sup.raw()) == H5T_sign_t::H5T_SGN_2;
        let n = check(H5Tget_nmembers(id.raw()))? as u32;
        let mut members = Vec::with_capacity(n as usize);
        for i in 0..n {
            let name = take_h5_string(H5Tget_member_name(id.raw(), i));
            let mut buf = [0u8; 8];
            check(H5Tget_member_value(id.raw(), i, buf.as_mut_ptr().cast()))?;
            members.push((name, int_from_ne(&buf[..size.min(8)], signed)));
        }
        let is_bool = size == 1
            && members.len() == 2
            && members.iter().all(|(n, v)| (n == "FALSE" && *v == 0) || (n == "TRUE" && *v == 1));
        let ty = if is_bool { HType::Bool } else { HType::Enum { size, signed, members } };
        Ok(MemType { ty, id })
    }
}

unsafe fn build_compound(t: hid_t) -> Result<MemType> {
    unsafe {
        let n = check(H5Tget_nmembers(t))? as u32;
        let mut parts = Vec::with_capacity(n as usize);
        let mut offset = 0usize;
        for i in 0..n {
            let name = take_h5_string(H5Tget_member_name(t, i));
            let mt = Id::new(H5Tget_member_type(t, i))?;
            let member = build(mt.raw())?;
            let size = member.ty.size();
            parts.push((name, offset, member));
            offset += size;
        }
        if offset == 0 {
            bail!("empty compound datatype");
        }
        let id = Id::new(H5Tcreate(H5T_class_t::H5T_COMPOUND, offset))?;
        let mut fields = Vec::with_capacity(parts.len());
        for (name, off, member) in parts {
            let cname = std::ffi::CString::new(name.clone()).unwrap_or_default();
            check(H5Tinsert(id.raw(), cname.as_ptr(), off, member.id.raw()))?;
            fields.push(Field { name, offset: off, ty: member.ty });
        }
        Ok(MemType { ty: HType::Compound { size: offset, fields }, id })
    }
}

/// Reads a native-endian integer of 1, 2, 4 or 8 bytes.
pub fn int_from_ne(b: &[u8], signed: bool) -> i64 {
    match (b.len(), signed) {
        (1, true) => b[0] as i8 as i64,
        (1, false) => b[0] as i64,
        (2, true) => i16::from_ne_bytes([b[0], b[1]]) as i64,
        (2, false) => u16::from_ne_bytes([b[0], b[1]]) as i64,
        (4, true) => i32::from_ne_bytes(b[..4].try_into().unwrap()) as i64,
        (4, false) => u32::from_ne_bytes(b[..4].try_into().unwrap()) as i64,
        (8, _) => i64::from_ne_bytes(b[..8].try_into().unwrap()),
        _ => 0,
    }
}
