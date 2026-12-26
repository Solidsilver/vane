"""Builds core/data/basemap.bin, the vector base map bundled with the app.

Run only to refresh the data; the result is checked in.
  python3 -m venv v && v/bin/pip install shapely pyshp && v/bin/python tools/build_basemap.py <dir>

<dir> holds one unzipped folder per dataset:
  ne_10m_* / ne_50m_*   https://naciscdn.org/naturalearth (public domain)
  county                https://www2.census.gov/geo/tiger/GENZ2023/shp/cb_2023_us_county_5m.zip (public domain)
  cities                https://download.geonames.org/export/dump/cities5000.zip (CC BY 4.0, GeoNames)

Format (all integers are LEB128 varints, signed ones zigzag): magic "LWB1", then for each
layer in LAYERS a feature count and per feature a point count and delta-coded points in
Web-Mercator units of 1/2^20 of the world. Then the cities: count, then per city x, y,
population in thousands, name length, UTF-8 name. Cities are sorted by population, largest first.
"""
import glob, math, pathlib, sys, warnings
import shapefile
from shapely.geometry import box, shape
from shapely.ops import linemerge, unary_union

warnings.simplefilter("ignore")
SRC = pathlib.Path(sys.argv[1])
OUT = pathlib.Path(__file__).parent.parent / "core/data/basemap.bin"
LAYERS = ["land", "lakes", "coast", "rivers", "countries", "states", "counties", "highways", "roads", "minor_roads"]
UNIT = 1 << 20
# Full detail where US users pan; coarse 1:50m data elsewhere.
FINE = unary_union([box(-180, 14, -50, 60), box(-180, 50, -129, 72)])
TOL = 0.004


def read(name):
    r = shapefile.Reader(glob.glob(str(SRC / name / "*.shp"))[0])
    for sr in r.iterShapeRecords():
        if sr.shape.points:
            yield sr.record.as_dict(), shape(sr.shape.__geo_interface__)


def merc(p):
    lon, lat = p[0], max(-85.0511, min(85.0511, p[1]))
    r = math.radians(lat)
    return (round((lon + 180) / 360 * UNIT),
            round((1 - math.log(math.tan(r) + 1 / math.cos(r)) / math.pi) / 2 * UNIT))


def lines(g):
    if g.is_empty: return
    if g.geom_type in ("LineString", "LinearRing"): yield list(g.coords)
    elif hasattr(g, "geoms"):
        for x in g.geoms: yield from lines(x)


def polys(g):
    if g.is_empty: return
    if g.geom_type == "Polygon": yield g
    elif hasattr(g, "geoms"):
        for x in g.geoms: yield from polys(x)


def cut(geoms, zone, step):
    """Polygons cut to slightly overlapping cells, so one tile never fills a whole continent."""
    out = []
    geoms = [g for g in geoms if g.intersects(zone)]
    for lon in range(-180, 180, step):
        for lat in range(-90, 90, step):
            cell = box(lon - .03, lat - .03, lon + step + .03, lat + step + .03)
            if not cell.intersects(zone): continue
            for g in geoms:
                if g.intersects(cell):
                    # Holes are bridged by splitting, so every feature is one simple ring.
                    for p in polys(g.intersection(cell).intersection(zone.buffer(.03))):
                        out += solid(p)
    return out


def solid(p):
    holes = [h for h in p.interiors if box(*h.bounds).area > .0004]  # islands under ~2 km are dropped
    p = type(p)(p.exterior, holes)
    if not holes: return [list(p.exterior.coords)]
    x0, y0, x1, y1 = p.bounds
    mx = p.interiors[0].centroid.x
    parts = []
    for b in (box(x0 - 1, y0 - 1, mx + .0005, y1 + 1), box(mx - .0005, y0 - 1, x1 + 1, y1 + 1)):
        for q in polys(p.intersection(b)): parts += solid(q)
    return parts


def chop(ls, n=48):
    """Short runs, so features off the tile can be skipped by bounding box."""
    for l in ls:
        for i in range(0, max(1, len(l) - 1), n):
            yield l[i:i + n + 1]


def merged(gs, tol=TOL):
    m = unary_union([g.simplify(tol) for g in gs])
    m = linemerge(m) if m.geom_type == "MultiLineString" else m
    return list(chop(lines(m.simplify(tol))))


def varint(n):
    b = bytearray()
    while n > 127:
        b.append(n & 127 | 128); n >>= 7
    b.append(n)
    return bytes(b)


def zig(n): return varint(n * 2 if n >= 0 else -n * 2 - 1)


def encode(feats, minpts):
    body, n = bytearray(), 0
    for f in feats:
        pts = []
        for p in map(merc, f):
            if not pts or pts[-1] != p: pts.append(p)
        if len(pts) < minpts: continue
        n += 1
        body += varint(len(pts))
        px = py = 0
        for x, y in pts:
            body += zig(x - px) + zig(y - py); px, py = x, y
    return varint(n) + bytes(body), n


coarse = box(-180, -85, 180, 85).difference(FINE)
fix = lambda g, t: g.simplify(t).buffer(0)
data = {}
land10 = [fix(g, TOL) for _, g in read("ne_10m_land")]
land50 = [fix(g, .03) for _, g in read("ne_50m_land")]
data["land"] = cut([p for g in land10 for p in polys(g)], FINE, 4) + cut([p for g in land50 for p in polys(g)], coarse, 10)
lakes = [fix(g, TOL) for n in ("ne_10m_lakes", "ne_10m_lakes_north_america") for _, g in read(n) if g.area > .002 and g.intersects(FINE)]
data["lakes"] = [r for g in polys(unary_union(lakes)) for r in solid(g)] + \
    [list(p.exterior.coords) for _, g in read("ne_50m_lakes") if not g.intersects(FINE) for p in polys(g.simplify(.03))]
data["coast"] = merged([g.intersection(FINE) for _, g in read("ne_10m_coastline") if g.intersects(FINE)]) + \
    merged([g.intersection(coarse) for _, g in read("ne_50m_coastline") if g.intersects(coarse)], .03)
data["rivers"] = merged([g for r, g in read("ne_10m_rivers_lake_centerlines") if g.intersects(FINE) and r["scalerank"] <= 8])
data["countries"] = merged([g.intersection(FINE) for _, g in read("ne_10m_admin_0_boundary_lines_land") if g.intersects(FINE)]) + \
    merged([g.intersection(coarse) for _, g in read("ne_10m_admin_0_boundary_lines_land") if g.intersects(coarse)], .03)
data["states"] = merged([g for r, g in read("ne_10m_admin_1_states_provinces_lines") if r["ADM0_A3"] in ("USA", "CAN", "MEX")])
data["counties"] = merged([g.boundary for _, g in read("county")])
roads = [(r, g) for r, g in read("ne_10m_roads_north_america") if r["type"] not in ("Ferry", "Winter", "Unpaved")]
hw = [g for r, g in roads if r["class"] == "Interstate" or r["type"] == "Freeway"]
fed = [g for r, g in roads if not (r["class"] == "Interstate" or r["type"] == "Freeway") and (r["class"] == "Federal" or r["type"] == "Primary")]
minor = [g for r, g in roads if r["class"] == "State" and r["type"] == "Secondary"]
data["highways"], data["roads"], data["minor_roads"] = merged(hw, .003), merged(fed), merged(minor, .006)

out = bytearray(b"LWB1")
for l in LAYERS:
    b, n = encode(data[l], 3 if l in ("land", "lakes") else 2)
    out += b
    print(l, n, len(b))

cities = []
for row in open(SRC / "cities/cities5000.txt", encoding="utf-8"):
    c = row.rstrip("\n").split("\t")
    pop, near = int(c[14] or 0), c[8] in ("US", "CA", "MX")
    if c[7] in ("PPLX", "PPLH", "PPLQ", "PPLW") or pop < (5000 if near else 200000): continue
    cities.append((pop, c[1], merc((float(c[5]), float(c[4])))))
cities.sort(key=lambda c: (-c[0], c[1]))
start = len(out)
out += varint(len(cities))
for pop, name, (x, y) in cities:
    n = name.encode()
    out += varint(x) + varint(y) + varint(pop // 1000) + varint(len(n)) + n
print("cities", len(cities), len(out) - start)
OUT.write_bytes(out)
print(OUT, len(out))
