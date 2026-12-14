//! Raw reads of dataset slabs and attributes into byte buffers.

use anyhow::Result;
use hdf5_sys::h5::hsize_t;
use hdf5_sys::h5i::hid_t;
use hdf5_sys::h5p::H5P_DEFAULT;
use hdf5_sys::h5s::*;

use super::htype::MemType;
use super::{Id, check, locked};

/// A buffer of `n` elements read with a given memory type.
///
/// Variable-length data referenced by the buffer is reclaimed on drop.
pub struct Block {
    buf: Vec<u64>,
    nbytes: usize,
    pub n: usize,
    pub esize: usize,
    reclaim: Option<(Id, Id)>,
}

impl Block {
    fn empty(esize: usize) -> Self {
        Self { buf: Vec::new(), nbytes: 0, n: 0, esize, reclaim: None }
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `buf` holds at least `nbytes` initialised bytes.
        unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), self.nbytes) }
    }

    /// Bytes of element `i`.
    pub fn elem(&self, i: usize) -> &[u8] {
        &self.bytes()[i * self.esize..(i + 1) * self.esize]
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if let Some((mem, space)) = &self.reclaim {
            let buf = self.buf.as_mut_ptr().cast();
            locked(|| unsafe {
                #[cfg(h5_1_12)]
                hdf5_sys::h5t::H5Treclaim(mem.raw(), space.raw(), H5P_DEFAULT, buf);
                #[cfg(not(h5_1_12))]
                #[allow(deprecated)]
                hdf5_sys::h5d::H5Dvlen_reclaim(mem.raw(), space.raw(), H5P_DEFAULT, buf);
            });
        }
    }
}

/// The extent of a dataspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Extent {
    Null,
    Scalar,
    Simple { dims: Vec<u64>, maxdims: Vec<Option<u64>> },
}

impl Extent {
    pub fn of_space(space: hid_t) -> Result<Self> {
        locked(|| unsafe {
            match H5Sget_simple_extent_type(space) {
                H5S_class_t::H5S_SCALAR => Ok(Extent::Scalar),
                H5S_class_t::H5S_SIMPLE => {
                    let rank = check(H5Sget_simple_extent_ndims(space))? as usize;
                    let mut dims = vec![0 as hsize_t; rank];
                    let mut maxd = vec![0 as hsize_t; rank];
                    check(H5Sget_simple_extent_dims(space, dims.as_mut_ptr(), maxd.as_mut_ptr()))?;
                    Ok(Extent::Simple {
                        dims,
                        maxdims: maxd
                            .iter()
                            .map(|&d| if d == H5S_UNLIMITED { None } else { Some(d) })
                            .collect(),
                    })
                }
                _ => Ok(Extent::Null),
            }
        })
    }

    pub fn of_dataset(ds: hid_t) -> Result<Self> {
        let space = Id::new(locked(|| unsafe { hdf5_sys::h5d::H5Dget_space(ds) }))?;
        Self::of_space(space.raw())
    }

    pub fn of_attr(attr: hid_t) -> Result<Self> {
        let space = Id::new(locked(|| unsafe { hdf5_sys::h5a::H5Aget_space(attr) }))?;
        Self::of_space(space.raw())
    }

    /// Dimensions; empty for scalars and null spaces.
    pub fn dims(&self) -> &[u64] {
        match self {
            Extent::Simple { dims, .. } => dims,
            _ => &[],
        }
    }

    pub fn npoints(&self) -> u64 {
        match self {
            Extent::Null => 0,
            Extent::Scalar => 1,
            Extent::Simple { dims, .. } => dims.iter().product(),
        }
    }
}

/// Reads elements of a dataset.
///
/// With `range0 = Some((start, count))` only `count` indices of the first
/// dimension are read (all of the other dimensions), in row-major order.
pub fn read_dataset(ds: hid_t, mem: &MemType, range0: Option<(u64, u64)>) -> Result<Block> {
    let esize = mem.ty.size();
    let fspace = Id::new(locked(|| unsafe { hdf5_sys::h5d::H5Dget_space(ds) }))?;
    let extent = Extent::of_space(fspace.raw())?;
    let (n, mspace) = match &extent {
        Extent::Null => return Ok(Block::empty(esize)),
        Extent::Scalar => (1u64, Id::new(locked(|| unsafe { H5Screate(H5S_class_t::H5S_SCALAR) }))?),
        Extent::Simple { dims, .. } => {
            let n = match range0 {
                Some((start, count)) if !dims.is_empty() => {
                    let count = count.min(dims[0].saturating_sub(start));
                    let mut st = vec![0 as hsize_t; dims.len()];
                    let mut ct: Vec<hsize_t> = dims.iter().map(|&d| d as hsize_t).collect();
                    st[0] = start as hsize_t;
                    ct[0] = count as hsize_t;
                    if count > 0 {
                        locked(|| unsafe {
                            check(H5Sselect_hyperslab(
                                fspace.raw(),
                                H5S_seloper_t::H5S_SELECT_SET,
                                st.as_ptr(),
                                std::ptr::null(),
                                ct.as_ptr(),
                                std::ptr::null(),
                            ))
                        })?;
                    }
                    count * dims[1..].iter().product::<u64>()
                }
                _ => extent.npoints(),
            };
            let d = [n.max(1) as hsize_t];
            (n, Id::new(locked(|| unsafe { H5Screate_simple(1, d.as_ptr(), std::ptr::null()) }))?)
        }
    };
    if n == 0 {
        return Ok(Block::empty(esize));
    }
    let nbytes = n as usize * esize;
    let mut buf = vec![0u64; nbytes.div_ceil(8)];
    let scalar = matches!(extent, Extent::Scalar);
    locked(|| unsafe {
        check(hdf5_sys::h5d::H5Dread(
            ds,
            mem.id.raw(),
            if scalar { H5S_ALL } else { mspace.raw() },
            if scalar { H5S_ALL } else { fspace.raw() },
            H5P_DEFAULT,
            buf.as_mut_ptr().cast(),
        ))
    })?;
    let reclaim = mem.ty.needs_reclaim().then(|| (mem.id.clone(), mspace));
    Ok(Block { buf, nbytes, n: n as usize, esize, reclaim })
}

/// Reads all elements of an attribute.
pub fn read_attr(attr: hid_t, mem: &MemType) -> Result<(Extent, Block)> {
    let esize = mem.ty.size();
    let extent = Extent::of_attr(attr)?;
    let n = extent.npoints();
    if n == 0 {
        return Ok((extent, Block::empty(esize)));
    }
    let nbytes = n as usize * esize;
    let mut buf = vec![0u64; nbytes.div_ceil(8)];
    locked(|| unsafe {
        check(hdf5_sys::h5a::H5Aread(attr, mem.id.raw(), buf.as_mut_ptr().cast()))
    })?;
    let reclaim = if mem.ty.needs_reclaim() {
        let d = [n as hsize_t];
        let space = Id::new(locked(|| unsafe { H5Screate_simple(1, d.as_ptr(), std::ptr::null()) }))?;
        Some((mem.id.clone(), space))
    } else {
        None
    };
    Ok((extent, Block { buf, nbytes, n: n as usize, esize, reclaim }))
}
