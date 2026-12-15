//! A thin layer over the raw HDF5 C API for runtime-typed access.
//!
//! The `hdf5` crate is great when the element type is known at compile time; a
//! browser has to cope with whatever a file contains, so types are introspected
//! at runtime ([`htype`]), read as raw bytes ([`raw`]) and decoded ([`value`]).
//! Every raw call holds the same global lock the `hdf5` crate uses.

pub mod htype;
pub mod raw;
pub mod value;

use anyhow::{Result, bail};
use hdf5_sys::h5i::{H5Idec_ref, H5Iinc_ref, hid_t};

/// Value of one of HDF5's global ids (`H5T_NATIVE_DOUBLE`, …).
///
/// hdf5-sys declares them as `hid_t`, except for MSVC builds linked to the HDF5
/// DLL, where the declared value is the address of the id in the import table.
pub trait GlobalId {
    fn id(&self) -> hid_t;
}

impl GlobalId for hid_t {
    fn id(&self) -> hid_t {
        *self
    }
}

impl GlobalId for usize {
    fn id(&self) -> hid_t {
        // SAFETY: the import-table entry holds the address of the DLL's hid_t global.
        unsafe { *(*self as *const hid_t) }
    }
}

/// Runs `f` while holding the global HDF5 lock shared with the `hdf5` crate.
pub fn locked<T>(f: impl FnOnce() -> T) -> T {
    let _guard = hdf5_sys::LOCK.lock();
    f()
}

/// Turns a negative HDF5 return value into an error carrying the HDF5 error stack.
pub fn check<T>(value: T) -> Result<T>
where
    T: Copy + PartialOrd + Default,
{
    if value < T::default() {
        bail!("{}", last_error());
    }
    Ok(value)
}

/// Best-effort description of the most recent HDF5 error on this thread.
pub fn last_error() -> String {
    match hdf5::h5check(-1 as hid_t) {
        Err(e) => e.to_string(),
        Ok(_) => "unknown HDF5 error".to_owned(),
    }
}

/// An owned HDF5 identifier, released when dropped.
pub struct Id(hid_t);

impl Id {
    /// Wraps a freshly created identifier, failing on an invalid (negative) one.
    pub fn new(id: hid_t) -> Result<Self> {
        if id < 0 {
            bail!("{}", last_error());
        }
        Ok(Self(id))
    }

    pub fn raw(&self) -> hid_t {
        self.0
    }
}

impl Clone for Id {
    fn clone(&self) -> Self {
        locked(|| unsafe { H5Iinc_ref(self.0) });
        Self(self.0)
    }
}

impl Drop for Id {
    fn drop(&mut self) {
        locked(|| unsafe { H5Idec_ref(self.0) });
    }
}

impl std::fmt::Debug for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Id({})", self.0)
    }
}

/// Reads a C string returned by HDF5 and frees it with the library allocator.
///
/// # Safety
/// `ptr` must be null or a NUL-terminated string allocated by the HDF5 library.
pub unsafe fn take_h5_string(ptr: *mut libc::c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let s = unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { hdf5_sys::h5::H5free_memory(ptr.cast()) };
    s
}

/// Calls an HDF5 "get name" style function twice (size query, then fill).
pub fn get_name(f: impl Fn(*mut libc::c_char, usize) -> isize) -> Option<String> {
    let len = f(std::ptr::null_mut(), 0);
    if len < 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize + 1];
    if f(buf.as_mut_ptr().cast(), buf.len()) < 0 {
        return None;
    }
    buf.truncate(len as usize);
    Some(String::from_utf8_lossy(&buf).into_owned())
}
