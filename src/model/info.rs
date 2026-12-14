//! Storage details of datasets.

use anyhow::Result;
use hdf5::Dataset;
use hdf5_sys::h5d::H5D_layout_t;
use hdf5_sys::h5p::{H5Pget_chunk, H5Pget_filter2, H5Pget_layout, H5Pget_nfilters};
use hdf5_sys::h5z::H5Zfilter_avail;

use crate::h5::htype::MemType;
use crate::h5::raw::Extent;
use crate::h5::{Id, locked};

#[derive(Clone, Debug)]
pub struct FilterInfo {
    pub id: i32,
    pub name: String,
    pub params: Vec<u32>,
    pub available: bool,
}

impl FilterInfo {
    pub fn label(&self) -> String {
        
        match self.id {
            1 => format!("gzip({})", self.params.first().copied().unwrap_or(0)),
            2 => "shuffle".into(),
            3 => "fletcher32".into(),
            4 => "szip".into(),
            5 => "nbit".into(),
            6 => "scaleoffset".into(),
            32000 => "lzf".into(),
            32001 => "blosc".into(),
            32004 => "lz4".into(),
            32008 => "bitshuffle".into(),
            32013 => "zfp".into(),
            32015 => "zstd".into(),
            _ if !self.name.is_empty() => self.name.clone(),
            id => format!("filter#{id}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DatasetInfo {
    pub extent: Extent,
    pub type_long: String,
    pub type_short: String,
    pub layout: &'static str,
    pub chunks: Option<Vec<u64>>,
    pub filters: Vec<FilterInfo>,
    pub storage: u64,
    pub logical: u64,
}

impl DatasetInfo {
    pub fn read(ds: &Dataset) -> Result<Self> {
        let extent = Extent::of_dataset(ds.id())?;
        let (type_long, type_short, esize) = match MemType::for_dataset(ds.id()) {
            Ok(m) => (m.ty.describe(), m.ty.short(), file_type_size(ds)),
            Err(e) => (format!("unsupported: {e}"), "?".into(), file_type_size(ds)),
        };
        let dcpl = Id::new(locked(|| unsafe { hdf5_sys::h5d::H5Dget_create_plist(ds.id()) }))?;
        let (layout, chunks, filters) = locked(|| unsafe {
            let layout = H5Pget_layout(dcpl.raw());
            let name = match layout {
                H5D_layout_t::H5D_COMPACT => "compact",
                H5D_layout_t::H5D_CONTIGUOUS => "contiguous",
                H5D_layout_t::H5D_CHUNKED => "chunked",
                #[allow(unreachable_patterns)]
                _ => "virtual",
            };
            let chunks = if layout == H5D_layout_t::H5D_CHUNKED {
                let mut dims = [0u64; 32];
                let n = H5Pget_chunk(dcpl.raw(), 32, dims.as_mut_ptr());
                (n > 0).then(|| dims[..n as usize].to_vec())
            } else {
                None
            };
            let nf = H5Pget_nfilters(dcpl.raw()).max(0) as u32;
            let mut filters = Vec::new();
            for i in 0..nf {
                let mut flags = 0u32;
                let mut nelem: usize = 8;
                let mut cd = [0u32; 8];
                let mut name = [0 as libc::c_char; 128];
                let mut config = 0u32;
                let id = H5Pget_filter2(
                    dcpl.raw(),
                    i,
                    &mut flags,
                    &mut nelem,
                    cd.as_mut_ptr(),
                    name.len(),
                    name.as_mut_ptr(),
                    &mut config,
                );
                if id < 0 {
                    continue;
                }
                let name = std::ffi::CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned();
                filters.push(FilterInfo {
                    id,
                    name,
                    params: cd[..nelem.min(8)].to_vec(),
                    available: H5Zfilter_avail(id) > 0,
                });
            }
            (name, chunks, filters)
        });
        let storage = locked(|| unsafe { hdf5_sys::h5d::H5Dget_storage_size(ds.id()) });
        Ok(DatasetInfo {
            logical: extent.npoints() * esize as u64,
            extent,
            type_long,
            type_short,
            layout,
            chunks,
            filters,
            storage,
        })
    }

    /// Compression ratio (logical / stored), when meaningful.
    pub fn ratio(&self) -> Option<f64> {
        (self.storage > 0 && self.logical > 0 && !self.filters.is_empty())
            .then(|| self.logical as f64 / self.storage as f64)
    }

    pub fn missing_filters(&self) -> Vec<String> {
        self.filters.iter().filter(|f| !f.available).map(|f| f.label()).collect()
    }
}

fn file_type_size(ds: &Dataset) -> usize {
    locked(|| unsafe {
        let t = hdf5_sys::h5d::H5Dget_type(ds.id());
        if t < 0 {
            return 0;
        }
        let n = hdf5_sys::h5t::H5Tget_size(t);
        hdf5_sys::h5t::H5Tclose(t);
        n
    })
}

/// `1536` → `1.5 KiB`.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

/// Labels of the filters a dataset needs that this HDF5 build cannot apply.
pub fn missing_filters(ds: &Dataset) -> Vec<String> {
    let Ok(dcpl) = Id::new(locked(|| unsafe { hdf5_sys::h5d::H5Dget_create_plist(ds.id()) })) else {
        return Vec::new();
    };
    locked(|| unsafe {
        let n = H5Pget_nfilters(dcpl.raw()).max(0) as u32;
        let mut out = Vec::new();
        for i in 0..n {
            let mut flags = 0u32;
            let mut nelem: usize = 0;
            let mut config = 0u32;
            let id = H5Pget_filter2(
                dcpl.raw(),
                i,
                &mut flags,
                &mut nelem,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut config,
            );
            if id >= 0 && H5Zfilter_avail(id) <= 0 {
                let f = FilterInfo { id, name: String::new(), params: Vec::new(), available: false };
                out.push(format!("{} (id {id})", f.label()));
            }
        }
        out
    })
}

/// Explains how to get a missing filter.
pub fn missing_filter_hint(missing: &[String]) -> String {
    format!(
        "compression filter {} is not available in this build; rebuild with the \
         `lzf`/`blosc` features, or point HDF5_PLUGIN_PATH at HDF5 filter plugins \
         (e.g. the folder of `pip install hdf5plugin`)",
        missing.join(", ")
    )
}
