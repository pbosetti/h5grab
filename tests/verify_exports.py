#!/usr/bin/env python3
"""Compare hdf5browsr exports against h5py, value by value.

    python examples/make_samples.py samples
    cargo build
    python tests/verify_exports.py [BINARY] [SAMPLES_DIR]

Prints OK, or one MISMATCH line per difference (exit status 1).
On Windows, run Python in UTF-8 mode (`python -X utf8` or PYTHONUTF8=1).
"""
import csv, json, subprocess, sys, os, math, tempfile
import h5py, numpy as np

B = sys.argv[1] if len(sys.argv) > 1 else "target/debug/hdf5browsr"
S = sys.argv[2] if len(sys.argv) > 2 else "samples"
O = tempfile.mkdtemp(prefix="hdf5browsr-verify-")
fails = 0

def run(*args):
    r = subprocess.run([B, *args], capture_output=True, text=True)
    if r.returncode != 0:
        print("FAILED:", args, r.stderr)
        sys.exit(1)
    return r

def check(cond, msg):
    global fails
    if not cond:
        fails += 1
        print("MISMATCH:", msg)

def same(a, b):
    if isinstance(b, float) and math.isnan(b):
        return a is None or (isinstance(a, float) and math.isnan(a))
    return a == b

f = h5py.File(f"{S}/demo.h5")
imu = f["sensors/imu"][()]
emap = {v: k for k, v in h5py.check_enum_dtype(f["sensors/imu"].dtype["status"]).items()}

# CSV
run("export", f"{S}/demo.h5", "/sensors/imu", "-o", f"{O}/imu.csv", "-q")
rows = list(csv.DictReader(open(f"{O}/imu.csv", newline="")))
check(len(rows) == len(imu), "imu csv row count")
for i in (0, 9, 1234, 9999):
    r, e = rows[i], imu[i]
    check(float(r["time"]) == float(e["time"]), f"time {i}")
    check(np.float32(float(r["ax"])) == e["ax"], f"ax {i} {r['ax']} {e['ax']}")
    check(r["status"] == emap[e["status"]], f"status {i}")
    check(r["ok"] == ("true" if e["ok"] else "false"), f"ok {i}")
    check(r["label"] == e["label"].decode(), f"label {i}")

# JSON records / NDJSON / columns must agree
run("export", f"{S}/demo.h5", "/sensors/imu", "-o", f"{O}/imu.json", "-q")
run("export", f"{S}/demo.h5", "/sensors/imu", "-o", f"{O}/imu.ndjson", "-q")
run("export", f"{S}/demo.h5", "/sensors/imu", "-f", "json-columns", "-o", f"{O}/imu_cols.json", "-q")
rec = json.load(open(f"{O}/imu.json"))
nd = [json.loads(l) for l in open(f"{O}/imu.ndjson")]
cols = json.load(open(f"{O}/imu_cols.json"))
check(rec == nd, "json records == ndjson")
check(list(cols) == list(rec[0]), "column order")
check(all(cols[k][i] == rec[i][k] for k in cols for i in (0, 500, 9999)), "columns == records")
check(rec[42]["ax"] == float(np.float32(imu[42]["ax"])) or np.float32(rec[42]["ax"]) == imu[42]["ax"], "json f32")

# Nested compound, quoting, vlen
run("export", f"{S}/demo.h5", "/logs/events", "-o", f"{O}/events.csv", "-q")
run("export", f"{S}/demo.h5", "/logs/events", "-o", f"{O}/events.json", "-q")
ev = f["logs/events"][()]
er = list(csv.DictReader(open(f"{O}/events.csv", newline="")))
ej = json.load(open(f"{O}/events.json"))
for i in range(len(ev)):
    check(er[i]["note"] == ev[i]["note"].decode(), f"csv note {i}: {er[i]['note']!r}")
    check(ej[i]["note"] == ev[i]["note"].decode(), f"json note {i}")
    check(ej[i]["pos"] == {"x": float(ev[i]["pos"]["x"]), "y": float(ev[i]["pos"]["y"])}, f"pos {i}")
    check(ej[i]["cov"] == [float(x) for x in ev[i]["cov"]], f"cov {i}")
    check(ej[i]["hits"] == [int(x) for x in ev[i]["hits"]], f"hits {i}")
    check(ej[i]["code"] == ev[i]["code"].decode(), f"code {i}")
    check(er[i]["pos.x"] == str(float(ev[i]["pos"]["x"])) or float(er[i]["pos.x"]) == ev[i]["pos"]["x"], "pos.x")

# NaN / inf
run("export", f"{S}/demo.h5", "/sensors/temperature", "-f", "json", "-o", f"{O}/temp.json", "-q")
run("export", f"{S}/demo.h5", "/sensors/temperature", "-o", f"{O}/temp.csv", "-q")
tj = json.load(open(f"{O}/temp.json"))
tc = list(csv.reader(open(f"{O}/temp.csv")))
t = f["sensors/temperature"][()]
check(tj[5]["temperature"] is None and tj[6]["temperature"] is None, "json nan/inf -> null")
check(tc[6][0] == "NaN" and tc[7][0] == "inf", f"csv nan/inf {tc[6]} {tc[7]}")
check(all(same(tj[i]["temperature"], float(t[i])) for i in range(0, 10000, 97) if i not in (5, 6)), "temperature values")

# Column group, matrix header, N-D cube
run("export", f"{S}/demo.h5", "/acquisition", "-f", "json-columns", "-o", f"{O}/acq.json", "-q")
acq = json.load(open(f"{O}/acq.json"))
check(list(acq) == ["time", "voltage", "current", "channel"], f"acq columns {list(acq)}")
check(acq["voltage"] == [float(x) for x in f["acquisition/voltage"][()]], "acq voltage")
run("export", f"{S}/demo.h5", "/sensors/pose", "-o", f"{O}/pose.csv", "-q")
pr = list(csv.reader(open(f"{O}/pose.csv")))
check(pr[0] == ["x", "y", "z", "yaw"], f"pose header {pr[0]}")
check([float(x) for x in pr[1]] == list(f["sensors/pose"][0]), "pose row 0")
run("export", f"{S}/demo.h5", "/cube", "-o", f"{O}/cube.csv", "-q")
cr = list(csv.reader(open(f"{O}/cube.csv")))
cube = f["cube"][()]
check(cr[0] == ["i0", "i1", "cube[0]", "cube[1]", "cube[2]"], "cube header")
check(len(cr) == 201, "cube rows")
check(all([int(x) for x in cr[1 + a * 20 + b][2:]] == list(cube[a, b]) and cr[1 + a*20 + b][:2] == [str(a), str(b)] for a in range(10) for b in range(20)), "cube values")

# Row range + column selection, reordered
run("export", f"{S}/demo.h5", "/sensors/imu", "-c", "label,time", "-r", "100:105", "-o", f"{O}/sel.csv", "-q")
sr = list(csv.reader(open(f"{O}/sel.csv")))
check(sr[0] == ["label", "time"], f"selection header {sr[0]}")
check(len(sr) == 6 and sr[1][0] == "sample-100" and sr[5][0] == "sample-104", f"range {sr}")
run("export", f"{S}/demo.h5", "/logs/events", "-c", "pos", "-f", "ndjson", "-o", f"{O}/pos.ndjson", "-q")
pj = [json.loads(l) for l in open(f"{O}/pos.ndjson")]
check(list(pj[1]) == ["pos"] and pj[1]["pos"]["x"] == 1.5, f"select compound field {pj[1]}")

# stdout + TSV + no header
r = run("export", f"{S}/demo.h5", "/acquisition", "-f", "tsv", "--no-header", "-r", ":2", "-o", "-", "-q")
check(r.stdout.splitlines()[0].split("\t")[0] == "0.0" and len(r.stdout.splitlines()) == 2, f"tsv stdout {r.stdout!r}")

# Bulk export
run("export", f"{S}/demo.h5", "--all", "-f", "csv", "-d", f"{O}/all", "-q")
made = sorted(os.path.relpath(os.path.join(d, x), f"{O}/all").replace(os.sep, "/") for d, _, xs in os.walk(f"{O}/all") for x in xs)
print("bulk:", made)
check("sensors/imu.csv" in made and "acquisition.csv" in made and "acquisition/time.csv" not in made, "bulk set")

# PyTables blosc + pandas (only generated when those packages are installed)
if os.path.exists(f"{S}/pytables.h5"):
    run("export", f"{S}/pytables.h5", "/detector/readout", "-f", "json", "-o", f"{O}/pt.json", "-q")
    pt = json.load(open(f"{O}/pt.json"))
    check(pt[3] == {"name": "Particle:      3", "idnumber": 3 * 2**34, "energy": 9.0, "momentum": [3.0, 1.5, -3.0]}, f"pytables {pt[3]}")
if os.path.exists(f"{S}/pandas.h5"):
    run("export", f"{S}/pandas.h5", "/fixed", "-f", "json", "-o", f"{O}/pd.json", "-q")
    check(json.load(open(f"{O}/pd.json"))[2] == {"index": 2, "a": 2, "b": 0.5}, "pandas fixed")

print("OK" if fails == 0 else f"{fails} FAILURES")
sys.exit(1 if fails else 0)
