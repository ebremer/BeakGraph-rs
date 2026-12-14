"""Stores written by libhdf5 (through h5py), copied object for object from the
reference's: the same datasets, bytes and attributes, in the layouts libhdf5
writes and Falcon does not.

    python -I make.py      (from this directory; h5py 3.16, HDF5 2.0.0 made the files here)

- `*-earliest.h5`: libver earliest: superblock version 0, object headers
  version 1, groups as symbol tables (a v1 B-tree, a local heap, SNOD nodes).
- `*-latest.h5`: libver latest: superblock version 3, object headers version 2,
  groups as link messages, and as dense storage (a fractal heap and a v2 B-tree
  of names) past eight links.
- `*-odd.h5`: as `earliest`, but each integer attribute in the narrowest type
  its value fits, alternately big-endian and unsigned; and on `/.BG` a fixed-
  length string attribute and a variable-length one (in the global heap).
"""

import os
import h5py
import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
TESTDATA = os.path.dirname(HERE)
SOURCES = {"appendixA": "appendix_a/appendixA.h5", "rich": "rich/rich.h5"}


def narrow(value, k):
    """The narrowest integer type that holds `value`: big-endian for even `k`, unsigned where it can be for odd."""
    v = int(value)
    for bits in (8, 16, 32, 64):
        if k % 2 == 1 and 0 <= v < 2 ** bits:
            return np.dtype(f"<u{bits // 8}")
        if -(2 ** (bits - 1)) <= v < 2 ** (bits - 1):
            return np.dtype(f">i{bits // 8}" if k % 2 == 0 else f"<i{bits // 8}")
    raise ValueError(v)


def copy(src, dest, libver, odd):
    counter = [0]

    def attrs(source, target):
        for name, value in source.attrs.items():
            if odd:
                counter[0] += 1
                target.attrs.create(name, value, dtype=narrow(value, counter[0]))
            else:
                target.attrs.create(name, value, dtype=value.dtype)

    with h5py.File(src, "r") as s, h5py.File(dest, "w", libver=libver) as d:
        attrs(s, d)

        def visit(name, obj):
            if isinstance(obj, h5py.Dataset):
                data = obj[()]
                target = d.create_dataset(name, shape=obj.shape, dtype=obj.dtype, data=data if data.size else None)
            else:
                target = d.create_group(name)
            attrs(obj, target)

        s.visititems(visit)
        if odd:
            d[".BG"].attrs.create("note", np.bytes_("written by libhdf5"))
            d[".BG"].attrs.create("vnote", "a variable-length string", dtype=h5py.string_dtype("utf-8"))


for stem, source in SOURCES.items():
    for variant, libver, odd in [("earliest", "earliest", False), ("latest", "latest", False), ("odd", "earliest", True)]:
        dest = os.path.join(HERE, f"{stem}-{variant}.h5")
        copy(os.path.join(TESTDATA, source), dest, libver, odd)
        print(dest, os.path.getsize(dest))
