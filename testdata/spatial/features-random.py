import math, random
r = random.Random(11)
def star(cx, cy, rad, n):
    angs = sorted(r.random() * 2 * math.pi for _ in range(n))
    pts = [(round(cx + rad * (0.4 + 0.6 * r.random()) * math.cos(a), r.choice([0, 1, 3])), round(cy + rad * (0.4 + 0.6 * r.random()) * math.sin(a), r.choice([0, 1, 3]))) for a in angs]
    return pts + [pts[0]]
def ring(pts): return "(" + ", ".join(f"{x} {y}" for x, y in pts) + ")"
with open("rand.nt", "w", newline="\n") as f:
    for i in range(300):
        scale = r.choice([5, 50, 500, 3000, 20000])
        cx, cy = r.uniform(-1e4, 1e5), r.uniform(-1e4, 1e5)
        kind = r.random()
        if kind < 0.5:
            wkt = "POLYGON (" + ring(star(cx, cy, scale, r.randint(3, 40))) + ")"
        elif kind < 0.75:
            hole = list(reversed(star(cx, cy, scale * 0.25, r.randint(3, 8))))
            wkt = "POLYGON (" + ring([(cx + scale * math.cos(a), cy + scale * math.sin(a)) for a in [k * math.pi / 8 for k in range(16)]] + [(cx + scale, cy)]) + ", " + ring(hole) + ")"
        else:
            wkt = "MULTIPOLYGON (" + ", ".join("(" + ring(star(cx + k * scale * 3, cy, scale, r.randint(3, 12))) + ")" for k in range(r.randint(2, 4))) + ")"
        f.write(f'<http://ex/g{i}> <http://www.opengis.net/ont/geosparql#asWKT> "{wkt}"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n')
