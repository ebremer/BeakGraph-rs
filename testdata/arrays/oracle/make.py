"""Builds the arrays oracle: the reference's own SequenceArrays, RecordArrays
and container writers (WritableHdfFile, ZarrStoreWriter), taken from a
checkout of its rdfarray branch, compiled on Falcon 0.3.0 with the stand-ins
in java/ for what they need of the rest of the reference and of its Jena fork
(Node: the terms of a sequence; the dictionary classes, unused here).

    python make.py <reference checkout> <out dir>

needs javac (Java 25) and Falcon 0.3.0 (com.ebremer:core, hdf5, zarr) and
slf4j-api 1.7.36 in the local Maven repository (~/.m2, or M2_REPOSITORY).
The oracle is run by crates/beakgraph/tests/arrays.rs (regenerate_oracle_fixtures,
with BEAKGRAPH_ARRAYS_ORACLE=<out dir>).
"""
import os, re, shutil, subprocess, sys

ref, out = sys.argv[1], os.path.abspath(sys.argv[2])
here = os.path.dirname(os.path.abspath(__file__))
m2 = os.environ.get("M2_REPOSITORY", os.path.join(os.path.expanduser("~"), ".m2", "repository"))
base = os.path.join(ref, "src", "main", "java", "com", "ebremer", "beakgraph")
src = os.path.join(out, "src")
shutil.rmtree(out, ignore_errors=True)
shutil.copytree(os.path.join(here, "java"), src)
taken = {
    "store": ["TypedArray", "TypedArrayWriter", "Container", "WritableStore", "ZarrStoreWriter"],
    "hdf5": ["WritableGroup", "WritableDataset", "WritableHdfFile"],
    "hdf5/writers": ["SequenceArrays", "RecordArrays"],
}
for package, names in taken.items():
    for name in names:
        with open(os.path.join(base, package, name + ".java"), encoding="utf-8") as f:
            text = f.read()
        if package == "hdf5/writers":
            # The stand-in Node is in the package; Params.ARRAYS is the group's name.
            text = text.replace("import org.apache.jena.graph.Node;\n", "")
            text = text.replace("import com.ebremer.beakgraph.Params;\n", "")
            text = text.replace("Params.ARRAYS", '"arrays"')
        dest = os.path.join(src, "com", "ebremer", "beakgraph", package)
        os.makedirs(dest, exist_ok=True)
        with open(os.path.join(dest, name + ".java"), "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
jars = [os.path.join(m2, *p) for p in (
    ("com", "ebremer", "hdf5", "0.3.0", "hdf5-0.3.0.jar"),
    ("com", "ebremer", "zarr", "0.3.0", "zarr-0.3.0.jar"),
    ("com", "ebremer", "core", "0.3.0", "core-0.3.0.jar"),
    ("org", "slf4j", "slf4j-api", "1.7.36", "slf4j-api-1.7.36.jar"),
)]
cp = os.pathsep.join(jars)
sources = [os.path.join(d, f) for d, _, fs in os.walk(src) for f in fs if f.endswith(".java")]
classes = os.path.join(out, "classes")
subprocess.run(["javac", "-nowarn", "-d", classes, "-cp", cp] + sources, check=True)
with open(os.path.join(out, "classpath.txt"), "w", encoding="utf-8", newline="\n") as f:
    f.write(classes + os.pathsep + cp)
print("oracle built in", out)
