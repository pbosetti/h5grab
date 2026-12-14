// Expose the linked HDF5 version as cfg flags (`h5_1_12` …), as reported by hdf5-sys.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(h5_1_12)");
    println!("cargo::rustc-check-cfg=cfg(h5_1_14)");
    let has = |v: &str| {
        std::env::vars().any(|(k, _)| k.starts_with(&format!("DEP_HDF5_VERSION_{v}")))
    };
    if has("1_12") || has("1_14") || has("2_") {
        println!("cargo::rustc-cfg=h5_1_12");
    }
    if has("1_14") || has("2_") {
        println!("cargo::rustc-cfg=h5_1_14");
    }
}
