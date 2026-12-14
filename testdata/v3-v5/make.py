"""Stores in the layout of format versions 3 to 5, made from the reference's.

    python -I make.py      (from this directory; h5py 3.16 made the files here)

Up to version 5 every id sequence - `S<c>` of both indexes (SPECIFICATIONS.md
§8.1) and the role lists `graphs`, `subjects` and `objects` (§7.8) - is one
width for all (§5.1). Version 6 cut them into blocks (§5.1a) and changed
nothing else: "the values and their order are those of v5". So each store here
is the reference's with its id sequences decoded and written again single-width,
at the widths a v5 writer gave them (§8.3, §7.8: byte-rounded MinBits of the id
space's size + 1, at least 8), their `_blocks` directories gone, and stamped
with the lowest version its features allow: 3, or 4 with base directions
(`langDirs`), or 5 with triple terms (`tripleTerms`). Every other dataset and
attribute is copied as it is.
"""

import os

import h5py
import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
TESTDATA = os.path.dirname(HERE)
SOURCES = {"gen": "gen/gen.h5", "appendixA": "appendix_a/appendixA.h5", "sq": "sparql/sq.h5"}
ROLE_LISTS = (".BG/dictionary/graphs", ".BG/dictionary/subjects", ".BG/dictionary/objects")
INDEX_SEQUENCES = tuple(f".BG/{index}/S{c}" for index in ("GSPO", "GPOS") for c in "spo")


def min_bits(x):
    return max(1, int(x).bit_length())


def byte_rounded(bits):
    return (bits + 7) // 8 * 8


def blocked(ds, directory):
    """The entries of a block-structured sequence (§5.1a)."""
    n, k = int(ds.attrs["numEntries"]), int(ds.attrs["blockEntries"])
    data, blocks = ds[()].tobytes(), directory[()].tobytes()
    out, offset = [], 0
    for b in range((n + k - 1) // k):
        base, width = int.from_bytes(blocks[9 * b : 9 * b + 8], "big"), blocks[9 * b + 8]
        count = min(k, n - b * k)
        size = 8 * ((count * width + 63) // 64)
        if width == 0:
            out += [base] * count
        elif width == 64:
            out += [int.from_bytes(data[offset + 8 * j : offset + 8 * j + 8], "big") for j in range(count)]
        else:
            bits = int.from_bytes(data[offset : offset + size], "big")
            total = size * 8
            out += [base + ((bits >> (total - (j + 1) * width)) & ((1 << width) - 1)) for j in range(count)]
        offset += size
    assert offset + 8 == len(data), f"{ds.name}: {len(data)} bytes, the blocks and the tail take {offset + 8}"
    return out


def packed(values, width):
    """A single-width sequence (§5.1): MSB first, the last byte padded in its low bits."""
    assert all(0 <= v < 1 << width for v in values), width
    bits = "".join(format(v, f"0{width}b") for v in values)
    bits += "0" * (-len(bits) % 8)
    return int(bits, 2).to_bytes(len(bits) // 8, "big") if bits else b""


def convert(src, dest):
    with h5py.File(src, "r") as s, h5py.File(dest, "w") as d:
        dictionary = s[".BG/dictionary"]
        entities = int(dictionary["entities/datatypes"].attrs["numEntries"])
        predicates = int(dictionary["predicates/datatypes"].attrs["numEntries"])
        literals = int(dictionary["literals/datatypes"].attrs["numEntries"]) if "literals" in dictionary else 0
        space = {"s": entities, "p": predicates, "o": entities + literals}
        widths = {name: max(8, byte_rounded(min_bits(space[name[-1]] + 1))) for name in INDEX_SEQUENCES}
        widths[ROLE_LISTS[0]] = widths[ROLE_LISTS[1]] = byte_rounded(min_bits(entities + 1))
        widths[ROLE_LISTS[2]] = byte_rounded(min_bits(entities + literals + 1))
        sequences = {name: s[name] for name in ROLE_LISTS + INDEX_SEQUENCES if name in s}
        directories = {name + "_blocks" for name in sequences}

        for name, value in s.attrs.items():
            d.attrs.create(name, value, dtype=value.dtype)

        def visit(name, obj):
            if name in directories:
                return
            if isinstance(obj, h5py.Group):
                target = d.create_group(name)
            elif name in sequences:
                values = blocked(obj, s[name + "_blocks"])
                width = widths[name]
                data = np.frombuffer(packed(values, width), dtype=np.int8)
                target = d.create_dataset(name, shape=data.shape, dtype=np.int8, data=data if data.size else None)
                target.attrs.create("numEntries", len(values), dtype=np.int64)
                target.attrs.create("width", width, dtype=np.int32)
                return
            else:
                data = obj[()]
                target = d.create_dataset(name, shape=obj.shape, dtype=obj.dtype, data=data if data.size else None)
            for key, value in obj.attrs.items():
                target.attrs.create(key, value, dtype=value.dtype)

        s.visititems(visit)
        has = lambda path: path in s
        version = 5 if has(".BG/dictionary/literals/tripleTerms") else 4 if has(".BG/dictionary/literals/langDirs") else 3
        assert not has(".BG/dictionary/literals/sequenceStarts"), f"{src}: sequences are of version 7"
        d[".BG"].attrs.create("formatVersion", version, dtype=np.int32)
        return version


for stem, source in SOURCES.items():
    version = None
    tmp = os.path.join(HERE, f"{stem}.tmp")
    version = convert(os.path.join(TESTDATA, source), tmp)
    dest = os.path.join(HERE, f"{stem}-v{version}.h5")
    os.replace(tmp, dest)
    print(dest, os.path.getsize(dest))
