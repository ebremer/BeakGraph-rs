"""The `readers` step of `cargo ci`: libhdf5 (through h5py) and zarr-python read
our stores, every object and every byte, and find in them what they find in
the reference's store of the same source.

    python xtask/readers.py <beakgraph binary> <testdata dir> <work dir>

For each fixture, our store is built from the reference's own source and both
are walked: the same objects, each group's attributes, each array's type,
shape, chunks, filters, attributes and bytes. The one thing that may differ is
a dictionary's string buffer and its offsets, whose zstd frames are ours
(SPEC §5.4 allows any encoder's): their type, chunks, filters and attributes
are still compared (a Zarr array of one chunk: that chunk is as long as they
are). Exit status 1 if any store differs, 2 if one cannot be
built or read.
"""

import os
import subprocess
import sys

import h5py
import numpy as np
import zarr

# (source, the reference's store of it), under testdata.
FIXTURES = [
    ("appendix_a/appendixA.trig", "appendix_a/appendixA.h5"),
    ("appendix_a/appendixA.trig", "appendix_a/appendixA.zarr"),
    ("rich/rich.trig", "rich/rich.h5"),
    ("rich/rich.trig", "rich/rich.zarr"),
    ("gen/gen.src.nq.gz", "gen/gen.h5"),
    ("gen/gen.src.nq.gz", "gen/gen.zarr"),
    ("stress/stress.nt.gz", "stress/stress.h5"),
    ("stress/stress_tz.nt.gz", "stress/stress_tz.h5"),
]

# Arrays that hold zstd frames, and where they end: ours differ from the reference's.
FRAMES = ("/stringbuffer", "/offsets")


def plain(value):
    """An attribute as a value that compares: numbers, strings, lists."""
    if isinstance(value, bytes):
        return value.decode("utf-8", "replace")
    if hasattr(value, "tolist"):
        return value.tolist()
    return value


def kind(value):
    """An attribute's type as the reader sees it."""
    return str(value.dtype) if hasattr(value, "dtype") else type(value).__name__


def hdf5_objects(path):
    """Each object of an HDF5 file: its kind, attributes, and for a dataset its layout and bytes."""
    out = {}
    with h5py.File(path, "r") as f:

        def visit(name, obj):
            attrs = {k: (kind(v), plain(v)) for k, v in obj.attrs.items()}
            if isinstance(obj, h5py.Dataset):
                data = np.asarray(obj[()])
                out[name] = {"kind": "dataset", "attrs": attrs, "dtype": str(obj.dtype), "shape": obj.shape,
                             "chunks": obj.chunks, "filters": (obj.compression, obj.compression_opts, obj.shuffle),
                             "bytes": data.tobytes()}
            else:
                out[name] = {"kind": "group", "attrs": attrs}

        visit("/", f)
        f.visititems(visit)
    return out


def zarr_objects(path):
    """Each member of a Zarr store, as above."""
    out = {}
    root = zarr.open_group(path, mode="r")
    members = [("/", root)] + list(root.members(max_depth=None))
    for name, obj in members:
        attrs = {k: (type(v).__name__, plain(v)) for k, v in obj.attrs.items()}
        if isinstance(obj, zarr.Array):
            data = np.asarray(obj[...])
            out[name] = {"kind": "array", "attrs": attrs, "dtype": str(obj.dtype), "shape": obj.shape,
                         "chunks": obj.chunks, "filters": repr(obj.metadata.codecs if hasattr(obj.metadata, "codecs") else None),
                         "bytes": data.tobytes()}
        else:
            out[name] = {"kind": "group", "attrs": attrs}
    return out


def differences(ours, theirs):
    """What a reader finds different between two stores."""
    found = []
    for name in sorted(set(ours) | set(theirs)):
        if name not in ours or name not in theirs:
            found.append(f"{name}: only in {'ours' if name in ours else 'the reference'}")
            continue
        a, b = ours[name], theirs[name]
        framed = name.endswith(FRAMES)
        for key in a:
            if framed and key in ("shape", "bytes"):
                continue
            if framed and key == "chunks" and a["chunks"] == a["shape"] and b["chunks"] == b["shape"]:
                continue  # one chunk, as long as the frames
            if a[key] != b.get(key):
                shown = (f"{len(a[key])} bytes", f"{len(b[key])} bytes") if key == "bytes" else (a[key], b.get(key))
                found.append(f"{name}: {key} {shown[0]!r}, the reference's {shown[1]!r}")
    return found


def main():
    binary, testdata, work = (os.path.abspath(p) for p in sys.argv[1:4])
    os.makedirs(work, exist_ok=True)
    failed = False
    for source, reference in FIXTURES:
        dest = os.path.join(work, reference.replace("/", "-"))
        if os.path.isdir(dest):
            import shutil
            shutil.rmtree(dest)
        elif os.path.exists(dest):
            os.remove(dest)
        built = subprocess.run([binary, "-rdfarray", "true", "-src", os.path.join(testdata, source), "-dest", dest],
                               capture_output=True, text=True)
        if built.returncode != 0 or not os.path.exists(dest):
            print(f"readers: {source}: our build failed\n{built.stdout}{built.stderr}")
            return 2
        read = zarr_objects if reference.endswith(".zarr") else hdf5_objects
        try:
            found = differences(read(dest), read(os.path.join(testdata, reference)))
        except Exception as e:  # a reader that cannot read the store
            print(f"readers: {reference}: {type(e).__name__}: {e}")
            return 2
        reader = "zarr-python" if reference.endswith(".zarr") else "h5py"
        if found:
            failed = True
            print(f"readers: {reference}: {reader} finds {len(found)} differences:")
            for line in found[:20]:
                print(f"  {line}")
        else:
            print(f"readers: {reference}: {reader} reads ours as the reference's")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
