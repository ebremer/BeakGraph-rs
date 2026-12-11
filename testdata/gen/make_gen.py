# A deterministic dataset large enough for several blocks of every id sequence
# and several superblocks of every bitmap: 40,000 quads in 12 graphs.
# Usage: make_gen.py <out.nq>
import random, sys
r = random.Random(20261211)
X = "http://www.w3.org/2001/XMLSchema#"
out = []
langs = ["en", "de", "fr", "en-GB", "ja"]
for i in range(40000):
    g = r.randrange(14)
    s = f"<http://example.org/item/{r.randrange(6000):05d}>" if r.random() < 0.97 else f"_:b{r.randrange(300)}"
    p = f"<http://example.org/prop/{r.choice(['name','value','link','score','when','note','tag','weight'])}{r.randrange(3)}>"
    k = r.random()
    if k < 0.30:
        o = f"<http://example.org/item/{r.randrange(6000):05d}>"
    elif k < 0.40:
        o = f'"{r.randrange(-50000, 50000)}"^^<{X}int>'
    elif k < 0.48:
        o = f'"{r.randrange(-10**12, 10**12)}"^^<{X}long>'
    elif k < 0.56:
        o = f'"{r.uniform(-1000, 1000):.6f}"^^<{X}double>'
    elif k < 0.62:
        o = f'"{r.uniform(-10, 10):.3f}"^^<{X}float>'
    elif k < 0.68:
        o = f'"{r.randrange(10**6)}"^^<{X}integer>'
    elif k < 0.74:
        o = f'"{r.randrange(10**5)}.{r.randrange(100):02d}"^^<{X}decimal>'
    elif k < 0.80:
        o = f'"20{r.randrange(10,30)}-{r.randrange(1,13):02d}-{r.randrange(1,29):02d}T{r.randrange(24):02d}:{r.randrange(60):02d}:{r.randrange(60):02d}Z"^^<{X}dateTime>'
    elif k < 0.90:
        w = " ".join(r.choice(["alpha","beta","gamma","delta","epsilon","zeta","eta","theta"]) for _ in range(r.randrange(1, 6)))
        o = f'"{w} {r.randrange(2000)}"' + (f"@{r.choice(langs)}" if r.random() < 0.4 else "")
    elif k < 0.95:
        o = '"' + " ".join(f"{r.randrange(1000)} {r.randrange(1000)}," for _ in range(r.randrange(8, 40))) + '"'
    else:
        o = f"_:b{r.randrange(300)}"
    gname = "" if g < 3 else f" <http://example.org/graph/{g}>"
    out.append(f"{s} {p} {o}{gname} .")
open(sys.argv[1], "w", newline="\n").write("\n".join(out) + "\n")
