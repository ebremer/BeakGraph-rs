# A stress set for the term order (SPEC §6, §11 item 2): literals chosen to sit
# on every edge of every value space. The reference sorts them; its dictionary
# is the oracle. Usage: gen_stress.py <out.nt> [fixed timezone for xsd:time and the g* kinds that wrap]
#
# xsd:time, gMonth, gMonthDay and gDay literals get no timezone, or Z, in the
# main set: the reference's order is not transitive for them once different
# timezones meet (see TODO.md, "Defects found in the reference"), and it cannot
# build a store from such a mix.
import random, sys
out_path = sys.argv[1]
fixed_tz = sys.argv[2] if len(sys.argv) > 2 else None
r = random.Random(606)
X = "http://www.w3.org/2001/XMLSchema#"
lits = set()
def add(lex, dt=None, lang=None):
    lits.add((lex, dt, lang))

ws = ["", " ", "  ", "\t", "\n", "\r"]
def wrap(s):
    return r.choice(ws) + s + r.choice(ws) if r.random() < 0.15 else s

ints = ["integer","nonPositiveInteger","nonNegativeInteger","positiveInteger","negativeInteger","byte","short","int","long",
        "unsignedByte","unsignedShort","unsignedInt","unsignedLong"]
edges = [0,1,-1,2,7,10,42,100,127,128,-128,-129,255,256,32767,32768,-32768,-32769,65535,65536,2147483647,2147483648,-2147483648,-2147483649,
         4294967295,4294967296,9223372036854775807,9223372036854775808,-9223372036854775808,-9223372036854775809,18446744073709551615,
         18446744073709551616,10**30,-10**30, 16777216, 16777217, 9007199254740992, 9007199254740993]
if not fixed_tz:
  for t in ints:
    for v in edges:
        add(str(v), X+t)
    for _ in range(40):
        v = r.choice(edges) + r.randrange(-3, 4)
        s = str(abs(v))
        if r.random() < 0.3: s = "0"*r.randrange(1,4) + s
        s = ("-" if v < 0 else ("+" if r.random() < 0.2 else "")) + s
        add(wrap(s), X+t)
    for bad in ["", "+", "-", "1.0", "1e3", "abc", "1 2", "0x10", "--1", "1-", "１２", "1,000", "٣"]:
        add(bad, X+t)

  for _ in range(500):
    i = str(r.randrange(0, 10**r.randrange(1, 25))) if r.random() < 0.9 else ""
    f = "".join(r.choice("0123456789") for _ in range(r.randrange(0, 12)))
    if r.random() < 0.3: i = "0"*r.randrange(1,3) + i
    if r.random() < 0.3: f = f + "0"*r.randrange(1,4)
    s = i + ("." + f if (f or r.random() < 0.1) else "")
    if not s: s = "0"
    s = r.choice(["", "", "-", "+"]) + s
    add(wrap(s), X+"decimal")
  for s in ["0","-0","0.0","-0.0","+0",".0","0.","1.","1.0","1.00","01.0","1.50","1.5",".5","-.5","0.1","0.10","0.100000000099","0.10000000010","0.10000000005",
          "3.14","100.000","1e3","1E3",".","+","-","1.2.3","INF","NaN","1,5","0.30000000000000004","0.1000000000000000055511151231257827021181583404541015625",
          "0.100000001490116119384765625","16777216","16777217","9007199254740993","4.9E-324","0.000000000000000000000000000000000001"]:
    add(s, X+"decimal")

  fl = ["0","-0","0.0","-0.0","1","1.0","1e0","1E0","1.5","2.5","0.1","0.10000000005","0.30000000000000004","1e23","1E22","4.9E-324","5e-324","1.7976931348623157E308",
      "1.7976931348623159E308","1e400","-1e400","1e-400","3.4028235E38","3.4028236E38","1e39","1.4E-45","7e-46","16777216","16777217","9007199254740993",
      "INF","-INF","+INF","NaN","inf","Infinity","-Infinity","nan","NAN","1e","e5",".","5.",".5","1.e5","+1e+5","0x1p3","1.0f","1d","--1","1 e5","+-1","", "abc",
      "1.0E", "1.0E+", "1__0", "１", "1.0e0.5", "123456789012345678901234567890", "0.000001", "1234567.0", "12345678", "0.001", "0.0001", "100", "1e7", "9999999"]
  for s in fl:
    add(wrap(s), X+"double"); add(wrap(s), X+"float")
  for _ in range(400):
    v = r.uniform(-1, 1) * 10 ** r.randrange(-30, 30)
    s = repr(v) if r.random() < 0.5 else f"{v:.{r.randrange(0,12)}f}"
    add(s, X+r.choice(["double","float"]))

  for s in ["true","false","1","0","TRUE","False"," true ","true ","\ttrue","T","yes","","01","10", "tru"]:
    add(s, X+"boolean")

def tz():
    k = r.random()
    if k < 0.35: return ""
    if k < 0.55: return "Z"
    h = r.choice([0,0,1,2,5,5,8,11,12,13,14,14,15]); m = r.choice([0,0,0,30,45,59,60]) 
    return f"{r.choice('+-')}{h:02d}:{m:02d}"
def wtz():
    # for the kinds that wrap around: one effective timezone in a set
    if fixed_tz: return fixed_tz
    return r.choice(["", "", "Z", "+00:00", "-00:00"])
def frac():
    k = r.random()
    if k < 0.6: return ""
    if k < 0.65: return "."
    # At most 9 digits: the reference cannot build a store from a fraction an int does not hold (TODO.md).
    return "." + "".join(r.choice("0123456789") for _ in range(r.randrange(1, 10)))
def year():
    k = r.random()
    if k < 0.75: return f"{r.choice([1999,2000,2001,2019,2020,2020,2021,2024,1,9999,1600,1900]):04d}"
    if k < 0.80: return "0000"
    if k < 0.87: return f"-{r.choice([1,44,2020]):04d}"
    if k < 0.93: return str(r.choice([10000,12024,123456789012,2147483647,2147483648]))
    if k < 0.96: return f"0{r.randrange(1000,9999)}"
    return str(r.randrange(0, 999))
def md():
    k = r.random()
    if k < 0.85:
        m = r.randrange(1, 13); d = r.choice([1,1,2,15,28,29,30,31])
    else:
        m = r.choice([0,2,13,4]); d = r.choice([0,29,30,31,32])
    return m, d
def hms():
    k = r.random()
    if k < 0.8: return f"{r.choice([0,0,3,12,20,23]):02d}:{r.choice([0,4,30,59]):02d}:{r.choice([0,5,30,59]):02d}"
    if k < 0.87: return "24:00:00"
    if k < 0.9: return f"24:{r.choice([0,1]):02d}:{r.choice([0,1]):02d}"
    if k < 0.94: return f"{r.choice([23,25]):02d}:{r.choice([59,60]):02d}:{r.choice([59,60,61]):02d}"
    return r.choice(["3:04:05","03:4:05","03:04","03:04:5","030405"])
if not fixed_tz:
  for _ in range(900):
    m, d = md()
    s = f"{year()}-{m:02d}-{d:02d}T{hms()}{frac()}{tz()}"
    add(wrap(s), X+r.choice(["dateTime","dateTime","dateTime","dateTimeStamp"]))
  for _ in range(350):
    m, d = md()
    add(wrap(f"{year()}-{m:02d}-{d:02d}{tz()}"), X+"date")
for _ in range(350):
    add(wrap(f"{hms()}{frac()}{wtz()}"), X+"time")
for _ in range(200):
    m, d = md()
    if not fixed_tz:
        add(wrap(f"{year()}{tz()}"), X+"gYear")
        add(wrap(f"{year()}-{m:02d}{tz()}"), X+"gYearMonth")
    add(wrap(f"--{m:02d}{wtz()}"), X+"gMonth")
    add(wrap(f"--{m:02d}-{d:02d}{wtz()}"), X+"gMonthDay")
    add(wrap(f"---{d:02d}{wtz()}"), X+"gDay")
if not fixed_tz:
  for s, t in [("--01--","gMonth"),("--01-02Z","gMonth"),("2024","dateTime"),("2024-01-02","dateTime"),("2024-01-02T03:04:05","date"),("03:04:05","dateTime"),
             ("2024-01-02T03:04:05","time"),("2024-01","gYear"),("2024","gYearMonth"),("--01","gDay"),("---01","gMonth"),("2024-01-02T03:04:05","dateTimeStamp"),
             ("2024-01-02T03:04:05Z","dateTimeStamp"),("2024-01-02t03:04:05","dateTime"),("2024-01-02T03:04:05z","dateTime"),("20240102","date"),
             ("2020-01-02T00:00:00","dateTime"),("2020-01-02T08:00:00+14:00","dateTime"),("2020-01-01T20:00:00Z","dateTime"),("2020Z","gYear"),
             ("2020-12-31T20:00:00Z","dateTime"),("2021","gYear"),("2020-12Z","gYearMonth"),("2020-12-31T23:59:59Z","dateTime"),
             ("2023-02-29","date"),("2024-02-29","date"),("1900-02-29","date"),("2000-02-29","date"),("--02-29","gMonthDay"),("--02-30","gMonthDay"),
             ("2024-01-02T03:04:05.1230Z","dateTime"),("2024-01-02T03:04:05.123Z","dateTime"),
             ("2024-01-02T03:04:05.2147483647Z","dateTime"),
             ("2024-01-02T24:00:00.5","dateTime"),("2024-01-02T24:00:00.0","dateTime"),
             ("2024-12-31T24:00:00","dateTime"),("-0001-12-31T24:00:00","dateTime")]:
    add(s, X+t)

  def dur():
    parts = ""
    if r.random() < 0.5: parts += f"{r.choice([0,1,1,2,12,400])}Y"
    if r.random() < 0.5: parts += f"{r.choice([0,1,2,12,13,35])}M"
    if r.random() < 0.5: parts += f"{r.choice([0,1,2,30,31,35,365,400])}D"
    t = ""
    if r.random() < 0.4: t += f"{r.choice([0,1,23,24,25,48])}H"
    if r.random() < 0.4: t += f"{r.choice([0,1,59,60,1440])}M"
    if r.random() < 0.4: t += f"{r.choice(['0','1','1.5','1.50','59','60','86400','0.001','5.','3600','0.999999999','2147483647'])}S"
    if t or r.random() < 0.05: parts += "T" + t
    return ("-" if r.random() < 0.25 else "") + "P" + parts
  for _ in range(700):
    add(wrap(dur()), X+r.choice(["duration","duration","dayTimeDuration","yearMonthDuration"]))
  for s in ["P","PT","P1","1D","P1DT","P1.5Y","P1S","PT1D","P1M1Y","P-1D","PT1.2.3S","PT.S","p1d","P1D","PT24H","P1M","P1M35D","P2M1D","P400D","P1Y","P12M","-P1Y",
          "PT60S","PT1M","P0D","-P0D","PT0S","P0Y","P99999999999999999999Y","PT0.000000000000000000001S","+P1D","P1YT","P1Y2M3DT4H5M6S","P1Y2M3DT4H5M6.7S",
          "P2147483647D","P2147483648D","PT2147483647S"]:
    for t in ["duration","dayTimeDuration","yearMonthDuration"]:
        add(s, X+t)

  strs = ["", " ", "a", "A", "b", "ab", "a b", "é", "é", "z", "！", "", "퟿", "�", "😀", "😁", "\U00010000", "\U0010FFFF", "a😀", "a",
        "a퟿", "😀a", "a", "日本語", "日本", "1", "01", "10", "2", "true", "2024-01-02", "P1D", "tab\there", "line\nbreak", 'quote"d', "back\\slash",
        "\u0001", "\u007f", "\u0080", "ß", "SS", "ss", "ǆ", "ﬁ"]
  for s in strs:
    add(s, None)
    add(s, X+"string")
    for t in ["normalizedString","token","anyURI","hexBinary","base64Binary","language","Name","NCName","QName","NOTATION","ID","anySimpleType"]:
        if r.random() < 0.35: add(s, X+t)
    for t in ["http://ex/type/A","http://ex/type/B","urn:t:z","http://www.w3.org/1999/02/22-rdf-syntax-ns#XMLLiteral","http://www.w3.org/1999/02/22-rdf-syntax-ns#HTML",
              "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON","http://www.opengis.net/ont/geosparql#wktLiteral"]:
        if r.random() < 0.35: add(s, t)
    for tag in ["en","en-US","en-GB","de","fr","ja","zh-Hans","zh-Hant-TW","de-Latn-DE","x-private","en--ltr","en--rtl","ar--rtl","en-US--ltr","de--ltr"]:
        if r.random() < 0.4: add(s, None, tag)
  for s in ["1","1.0","0","abc"]:
    for t in ["hexBinary","anyURI","token","normalizedString","http://ex/type/A"]:
        add(s, X+t if not t.startswith("http") else t)
  C = "http://w3id.org/awslabs/neptune/SPARQL-CDTs/"
  for s in ["[]","[1]","[1, 2]","[1,2]","[10]","[9]","[ 9 ]",'["a"]','["b", 1]',"[[1], [2]]","[true]","[1.5e0]"]:
    add(s, C+"List")
  for s in ["{}",'{"a": 1}','{"a":1}','{"b": [1, 2]}','{1: 2}','{"a": 1, "b": 2}']:
    add(s, C+"Map")

def esc(s):
    out = []
    for ch in s:
        o = ord(ch)
        if ch == '"': out.append('\\"')
        elif ch == '\\': out.append('\\\\')
        elif ch == '\n': out.append('\\n')
        elif ch == '\r': out.append('\\r')
        elif ch == '\t': out.append('\\t')
        elif o < 0x20 or o == 0x7f: out.append('\\u%04X' % o)
        else: out.append(ch)
    return "".join(out)
lines = []
for i, (lex, dt, lang) in enumerate(sorted(lits, key=lambda t: (t[0], t[1] or "", t[2] or ""))):
    o = '"' + esc(lex) + '"'
    if lang: o += "@" + lang
    elif dt: o += "^^<" + dt + ">"
    lines.append(f"<http://ex/s{i % 50}> <http://ex/p{i % 7}> {o} .")
r.shuffle(lines)
open(out_path, "w", encoding="utf-8", newline="\n").write("VERSION \"1.2\"\n" + "\n".join(lines) + "\n")
print(len(lines), "literals ->", out_path)
