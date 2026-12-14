#!/usr/bin/env python3
"""Generate sample HDF5 files exercising the layouts hdf5browsr understands.

    python examples/make_samples.py [OUTDIR]

Needs numpy + h5py; PyTables and pandas are optional (extra files are skipped
when missing).
"""
import os
import sys

import h5py
import numpy as np

out = sys.argv[1] if len(sys.argv) > 1 else "samples"
os.makedirs(out, exist_ok=True)
rng = np.random.default_rng(42)
str_t = h5py.string_dtype("utf-8")

with h5py.File(os.path.join(out, "demo.h5"), "w", track_order=True) as f:
    f.attrs["title"] = "hdf5browsr demo file"
    f.attrs["version"] = 3
    f.attrs["created_by"] = np.array(["make_samples.py", "h5py " + h5py.__version__], dtype=str_t)

    # --- compound table with enum, bool, vlen strings
    n = 10_000
    status = h5py.enum_dtype({"IDLE": 0, "RUN": 1, "FAULT": 2}, basetype="i1")
    imu_t = np.dtype([("time", "f8"), ("ax", "f4"), ("ay", "f4"), ("az", "f4"),
                      ("status", status), ("ok", "?"), ("label", str_t)])
    imu = np.zeros(n, dtype=imu_t)
    imu["time"] = np.arange(n) * 0.001
    imu["ax"], imu["ay"], imu["az"] = rng.normal(0, 1, (3, n)).astype("f4")
    imu["status"] = rng.integers(0, 3, n)
    imu["ok"] = rng.random(n) > 0.1
    imu["label"] = [f"sample-{i}" for i in range(n)]
    sensors = f.create_group("sensors", track_order=True)
    d = sensors.create_dataset("imu", data=imu, chunks=(1024,), compression="gzip",
                               compression_opts=4, shuffle=True)
    d.attrs["units"] = np.array(["s", "m/s^2", "m/s^2", "m/s^2", "", "", ""], dtype=str_t)
    d.attrs["rate_hz"] = 1000.0
    temp = 20 + np.cumsum(rng.normal(0, 0.05, n))
    temp[[5, 6]] = [np.nan, np.inf]
    sensors.create_dataset("temperature", data=temp, compression="lzf")
    m = sensors.create_dataset("pose", data=rng.normal(size=(500, 4)))
    m.attrs["columns"] = np.array(["x", "y", "z", "yaw"], dtype=str_t)

    # --- nested compound, fixed strings, array and vlen fields
    vint = h5py.vlen_dtype(np.dtype("i4"))
    ev_t = np.dtype([("id", "u4"), ("code", "S8"), ("pos", [("x", "f4"), ("y", "f4")]),
                     ("cov", "f8", (3,)), ("hits", vint), ("note", str_t)])
    ev = np.zeros(6, dtype=ev_t)
    for i in range(6):
        ev[i] = (i, f"E{i:03d}".encode(), (i * 1.5, -i), (1.0, 0.5 * i, 2.0),
                 np.arange(i, dtype="i4"),
                 ['plain', 'comma, inside', 'quote "q"', 'line\nbreak', 'unicode ✓ àèì', ''][i])
    f.create_dataset("logs/events", data=ev)

    # --- group of equal-length 1D columns (read as one table)
    cols = f.create_group("acquisition", track_order=True)
    t = np.linspace(0, 1, 2000)
    cols["time"] = t
    cols["voltage"] = np.sin(2 * np.pi * 5 * t)
    cols["current"] = 0.1 * np.cos(2 * np.pi * 5 * t)
    cols["channel"] = np.array([f"ch{i % 4}" for i in range(2000)], dtype=str_t)
    cols["calibration"] = np.eye(3)  # different shape, not part of the table
    cols.attrs["operator"] = "Paolo"

    # --- misc arrays
    f["cube"] = np.arange(10 * 20 * 3, dtype="i2").reshape(10, 20, 3)
    f["answer"] = np.int64(42)
    f["motto"] = np.array("Data is a liability until it is a table", dtype=str_t)
    f["empty"] = np.zeros((0,), dtype="f4")
    f["complex"] = (rng.normal(size=8) + 1j * rng.normal(size=8)).astype("c16")
    f["flags"] = np.array([b"\x01\x02", b"\xff\x00"], dtype="V2")
    refs = f.create_dataset("refs", (2,), dtype=h5py.ref_dtype)
    refs[0] = f["sensors/imu"].ref
    refs[1] = f["cube"].ref

    # --- links
    f["shortcut"] = h5py.SoftLink("/sensors/imu")
    f["dangling"] = h5py.SoftLink("/does/not/exist")
    f["external"] = h5py.ExternalLink("other.h5", "/data")
    f["hardlink_to_sensors"] = f["sensors"]

with h5py.File(os.path.join(out, "big.h5"), "w") as f:
    n = 2_000_000
    big_t = np.dtype([("t", "f8"), ("x", "f4"), ("y", "f4"), ("z", "f4"), ("id", "u4")])
    a = np.zeros(n, dtype=big_t)
    a["t"] = np.arange(n) * 1e-3
    a["x"], a["y"], a["z"] = rng.normal(size=(3, n)).astype("f4")
    a["id"] = np.arange(n)
    f.create_dataset("stream", data=a, chunks=(65536,), compression="gzip", compression_opts=1)

try:
    import tables

    class Particle(tables.IsDescription):
        name = tables.StringCol(16, pos=0)
        idnumber = tables.Int64Col(pos=1)
        energy = tables.Float64Col(pos=2)
        momentum = tables.Float32Col(shape=(3,), pos=3)

    filters = tables.Filters(complevel=5, complib="blosc:lz4")
    with tables.open_file(os.path.join(out, "pytables.h5"), "w", filters=filters) as h:
        g = h.create_group("/", "detector", "Detector information")
        tb = h.create_table(g, "readout", Particle, "Readout example")
        row = tb.row
        for i in range(1000):
            row["name"] = f"Particle: {i:6d}"
            row["idnumber"] = i * (2 ** 34)
            row["energy"] = float(i * i)
            row["momentum"] = (i, i / 2, -i)
            row.append()
        tb.flush()
except ImportError:
    print("PyTables not installed: skipping pytables.h5")

try:
    import pandas as pd

    df = pd.DataFrame({"a": np.arange(5), "b": np.linspace(0, 1, 5), "c": list("vwxyz")})
    df.to_hdf(os.path.join(out, "pandas.h5"), key="fixed", format="fixed")
    df.to_hdf(os.path.join(out, "pandas.h5"), key="table", format="table", data_columns=True)
except Exception as e:  # pandas needs PyTables for HDF5
    print(f"pandas sample skipped: {e}")

print(f"samples written to {out}/")
