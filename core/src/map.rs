//! Slippy-map viewport math: Web-Mercator projection, tile coverage, pan/zoom, and polygon hit-testing.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::f64::consts::PI;

pub const TILE: f64 = 256.0;
pub const MIN_ZOOM: f64 = 4.0;
pub const MAX_ZOOM: f64 = 10.0;
pub const DEFAULT_ZOOM: f64 = 7.0;
const MAX_LAT: f64 = 85.0511;

/// Latitude/longitude to Web-Mercator world coordinates in `0..1`.
pub fn project(lat: f64, lon: f64) -> (f64, f64) {
    let r = lat.clamp(-MAX_LAT, MAX_LAT).to_radians();
    (
        (lon + 180.0) / 360.0,
        (1.0 - (r.tan() + 1.0 / r.cos()).ln() / PI) / 2.0,
    )
}

/// World coordinates back to `(lat, lon)`.
pub fn unproject(x: f64, y: f64) -> (f64, f64) {
    (
        (PI * (1.0 - 2.0 * y)).sinh().atan().to_degrees(),
        x * 360.0 - 180.0,
    )
}

/// West, south, east, north in degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub w: f64,
    pub s: f64,
    pub e: f64,
    pub n: f64,
}

impl Bounds {
    pub fn contains_bounds(&self, o: &Bounds) -> bool {
        self.w <= o.w && self.s <= o.s && self.e >= o.e && self.n >= o.n
    }

    pub fn contains(&self, lat: f64, lon: f64) -> bool {
        (self.s..=self.n).contains(&lat) && (self.w..=self.e).contains(&lon)
    }

    pub fn intersects(&self, o: &Bounds) -> bool {
        self.w <= o.e && self.e >= o.w && self.s <= o.n && self.n >= o.s
    }

    /// Padded by a quarter of its size and snapped out to whole degrees, so small pans reuse one request.
    pub fn padded(&self) -> Bounds {
        let (px, py) = ((self.e - self.w) * 0.25, (self.n - self.s) * 0.25);
        Bounds {
            w: (self.w - px).floor().max(-180.0),
            s: (self.s - py).floor().max(-85.0),
            e: (self.e + px).ceil().min(180.0),
            n: (self.n + py).ceil().min(85.0),
        }
    }
}

/// One tile to draw: its address (`x` wrapped around the date line) and its place on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileSpot {
    pub z: u8,
    pub x: u32,
    pub y: u32,
    pub left: f64,
    pub top: f64,
    pub size: f64,
}

/// What the map shows: centre in world coordinates, fractional zoom, and size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub cx: f64,
    pub cy: f64,
    pub zoom: f64,
    pub w: f64,
    pub h: f64,
}

impl Viewport {
    pub fn new(lat: f64, lon: f64, zoom: f64, w: f64, h: f64) -> Self {
        let (cx, cy) = project(lat, lon);
        Self { cx, cy, zoom, w, h }.clamped()
    }

    /// Whole world's width in logical pixels at this zoom.
    pub fn world(&self) -> f64 {
        TILE * self.zoom.exp2()
    }

    pub fn clamped(mut self) -> Self {
        self.zoom = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.cx = self.cx.rem_euclid(1.0);
        let half = (self.h / self.world() / 2.0).min(0.5);
        self.cy = self.cy.clamp(half, 1.0 - half);
        self
    }

    pub fn to_screen_world(&self, x: f64, y: f64) -> (f64, f64) {
        // Take the copy of the world nearest the centre, so shapes stay put near the date line.
        let dx = x - self.cx;
        let dx = dx - dx.round();
        let n = self.world();
        (self.w / 2.0 + dx * n, self.h / 2.0 + (y - self.cy) * n)
    }

    pub fn to_screen(&self, lat: f64, lon: f64) -> (f64, f64) {
        let (x, y) = project(lat, lon);
        self.to_screen_world(x, y)
    }

    pub fn to_lat_lon(&self, sx: f64, sy: f64) -> (f64, f64) {
        let n = self.world();
        let x = (self.cx + (sx - self.w / 2.0) / n).rem_euclid(1.0);
        unproject(x, self.cy + (sy - self.h / 2.0) / n)
    }

    /// Content moves with the finger by `(dx, dy)` pixels.
    pub fn panned(mut self, dx: f64, dy: f64) -> Self {
        let n = self.world();
        self.cx -= dx / n;
        self.cy -= dy / n;
        self.clamped()
    }

    /// Zoom while the point under `(sx, sy)` stays under `(sx, sy)`.
    pub fn zoomed_about(self, sx: f64, sy: f64, zoom: f64) -> Self {
        let (ox, oy) = (sx - self.w / 2.0, sy - self.h / 2.0);
        let before = self.world();
        let mut v = self;
        v.zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let after = v.world();
        v.cx += ox / before - ox / after;
        v.cy += oy / before - oy / after;
        v.clamped()
    }

    pub fn bounds(&self) -> Bounds {
        let n = self.world();
        let (hw, hh) = (self.w / n / 2.0, self.h / n / 2.0);
        let (north, west) = unproject((self.cx - hw).max(0.0), (self.cy - hh).max(0.0));
        let (south, east) = unproject((self.cx + hw).min(1.0), (self.cy + hh).min(1.0));
        Bounds {
            w: west,
            s: south,
            e: east,
            n: north,
        }
    }

    /// Integer tile zoom that keeps tiles near their native size, at most `max`.
    pub fn tile_zoom(&self, max: u8) -> u8 {
        (self.zoom.round() as u8).min(max)
    }

    /// Every tile touching the viewport at tile zoom `z`, nearest the centre first.
    pub fn tiles(&self, z: u8) -> Vec<TileSpot> {
        let count = 1i64 << z;
        let size = self.world() / count as f64;
        let left0 = self.w / 2.0 - self.cx * self.world();
        let top0 = self.h / 2.0 - self.cy * self.world();
        let span = |origin: f64, len: f64| {
            let first = (-origin / size).floor() as i64;
            let last = ((len - origin) / size).ceil() as i64 - 1;
            first..=last
        };
        let mut out = Vec::new();
        for y in span(top0, self.h) {
            if !(0..count).contains(&y) {
                continue;
            }
            for x in span(left0, self.w) {
                out.push(TileSpot {
                    z,
                    x: x.rem_euclid(count) as u32,
                    y: y as u32,
                    left: left0 + x as f64 * size,
                    top: top0 + y as f64 * size,
                    size,
                });
            }
        }
        let far = |t: &TileSpot| {
            (t.left + size / 2.0 - self.w / 2.0).powi(2) + (t.top + size / 2.0 - self.h / 2.0).powi(2)
        };
        out.sort_by(|a, b| far(a).total_cmp(&far(b)));
        out
    }
}

/// A polygon as `(lon, lat)` rings: the outline first, then any holes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub rings: Vec<Vec<(f64, f64)>>,
    pub bounds: Bounds,
}

impl Shape {
    pub fn new(rings: Vec<Vec<(f64, f64)>>) -> Option<Self> {
        let outer = rings.first().filter(|r| r.len() >= 3)?;
        let mut b = Bounds {
            w: f64::MAX,
            s: f64::MAX,
            e: f64::MIN,
            n: f64::MIN,
        };
        for &(lon, lat) in outer {
            b.w = b.w.min(lon);
            b.e = b.e.max(lon);
            b.s = b.s.min(lat);
            b.n = b.n.max(lat);
        }
        Some(Self { rings, bounds: b })
    }

    /// Even-odd test, so points inside a hole are outside.
    pub fn contains(&self, lat: f64, lon: f64) -> bool {
        if !self.bounds.contains(lat, lon) {
            return false;
        }
        let mut inside = false;
        for ring in &self.rings {
            let mut j = ring.len().wrapping_sub(1);
            for i in 0..ring.len() {
                let ((xi, yi), (xj, yj)) = (ring[i], ring[j]);
                if (yi > lat) != (yj > lat) && lon < (xj - xi) * (lat - yi) / (yj - yi) + xi {
                    inside = !inside;
                }
                j = i;
            }
        }
        inside
    }
}

/// Polygons of a GeoJSON geometry (`Polygon`, `MultiPolygon`, or `GeometryCollection`). Null gives none.
pub fn parse_geometry(geom: &Value) -> Vec<Shape> {
    let ring = |v: &Value| -> Vec<(f64, f64)> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
            .collect()
    };
    let polygon = |v: &Value| Shape::new(v.as_array().into_iter().flatten().map(ring).collect());
    let coords = &geom["coordinates"];
    match geom["type"].as_str() {
        Some("Polygon") => polygon(coords).into_iter().collect(),
        Some("MultiPolygon") => coords
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(polygon)
            .collect(),
        Some("GeometryCollection") => geom["geometries"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(parse_geometry)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spokane(w: f64, h: f64, zoom: f64) -> Viewport {
        Viewport::new(47.6588, -117.4260, zoom, w, h)
    }

    #[test]
    fn projection_round_trips_and_matches_tile_numbers() {
        let (x, y) = project(47.6588, -117.4260);
        assert_eq!(((x * 128.0) as u32, (y * 128.0) as u32), (22, 44));
        let (lat, lon) = unproject(x, y);
        assert!((lat - 47.6588).abs() < 1e-9 && (lon + 117.4260).abs() < 1e-9);
    }

    #[test]
    fn tiles_cover_every_pixel_for_any_window_shape() {
        for (w, h) in [(360.0, 480.0), (780.0, 200.0), (1920.0, 1080.0), (300.0, 160.0)] {
            for zoom in [4.0, 5.49, 7.0, 7.5, 9.99, 10.0] {
                let v = spokane(w, h, zoom);
                let z = v.tile_zoom(10);
                let tiles = v.tiles(z);
                for (px, py) in [
                    (0.0, 0.0),
                    (w - 0.01, 0.0),
                    (0.0, h - 0.01),
                    (w - 0.01, h - 0.01),
                    (w / 2.0, h / 2.0),
                ] {
                    let hit = tiles
                        .iter()
                        .filter(|t| {
                            (t.left..t.left + t.size).contains(&px) && (t.top..t.top + t.size).contains(&py)
                        })
                        .count();
                    assert_eq!(hit, 1, "{w}x{h} z{zoom} at {px},{py}");
                }
                // None wasted off screen, and the middle one loads first
                assert!(
                    tiles
                        .iter()
                        .all(|t| t.left < w && t.top < h && t.left + t.size > 0.0 && t.top + t.size > 0.0)
                );
                assert!(tiles[0].left <= w / 2.0 && tiles[0].left + tiles[0].size >= w / 2.0);
            }
        }
    }

    #[test]
    fn tiles_wrap_at_the_date_line() {
        let v = Viewport::new(52.0, 179.9, 5.0, 360.0, 480.0);
        let xs: Vec<u32> = v.tiles(5).iter().map(|t| t.x).collect();
        assert!(xs.contains(&31) && xs.contains(&0));
        let (sx, _) = v.to_screen(52.0, -179.9);
        assert!((sx - 180.0).abs() < 20.0);
    }

    #[test]
    fn pan_and_zoom_keep_the_point_under_the_finger() {
        let v = spokane(360.0, 480.0, 7.0);
        let (lat, lon) = v.to_lat_lon(100.0, 300.0);
        let (x, y) = v.panned(30.0, -40.0).to_screen(lat, lon);
        assert!((x - 130.0).abs() < 1e-6 && (y - 260.0).abs() < 1e-6);
        let (x, y) = v.zoomed_about(100.0, 300.0, 8.3).to_screen(lat, lon);
        assert!((x - 100.0).abs() < 1e-6 && (y - 300.0).abs() < 1e-6);
        assert_eq!(v.zoomed_about(0.0, 0.0, 99.0).zoom, MAX_ZOOM);
        assert_eq!(v.zoomed_about(0.0, 0.0, 0.0).zoom, MIN_ZOOM);
    }

    #[test]
    fn hit_test_respects_holes_and_multipolygons() {
        let geom = serde_json::json!({"type": "MultiPolygon", "coordinates": [
            [[[-118.0, 47.0], [-117.0, 47.0], [-117.0, 48.0], [-118.0, 48.0], [-118.0, 47.0]],
             [[-117.6, 47.4], [-117.4, 47.4], [-117.4, 47.6], [-117.6, 47.6], [-117.6, 47.4]]],
            [[[-115.0, 47.0], [-114.0, 47.0], [-114.5, 48.0], [-115.0, 47.0]]]
        ]});
        let shapes = parse_geometry(&geom);
        assert_eq!(shapes.len(), 2);
        assert!(shapes[0].contains(47.1, -117.9));
        assert!(!shapes[0].contains(47.5, -117.5), "hole");
        assert!(!shapes[0].contains(47.5, -116.0));
        assert!(shapes[1].contains(47.3, -114.5));
        assert!(!shapes[1].contains(47.9, -114.9));
        assert!(parse_geometry(&Value::Null).is_empty());
        assert!(
            parse_geometry(&serde_json::json!({"type": "Polygon", "coordinates": [[[1.0, 2.0]]]})).is_empty()
        );
    }
}
