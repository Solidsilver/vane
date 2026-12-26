//! Bundled vector base map (Natural Earth, US Census, GeoNames), built by `tools/build_basemap.py`.
//! Needs no network or key, and stays sharp at any display scale.
use std::sync::OnceLock;

static DATA: &[u8] = include_bytes!("../data/basemap.bin");
/// Coordinates are Web-Mercator units of 1/`UNIT` of the world.
pub const UNIT: f64 = (1u32 << 20) as f64;

/// A run of points with its bounding box `[x0, y0, x1, y1]`.
pub struct Feature {
    pub bbox: [i32; 4],
    pub points: Vec<(i32, i32)>,
}

pub struct City {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub pop_thousands: u32,
}

pub struct BaseMap {
    pub land: Vec<Feature>,
    pub lakes: Vec<Feature>,
    pub coast: Vec<Feature>,
    pub rivers: Vec<Feature>,
    pub countries: Vec<Feature>,
    pub states: Vec<Feature>,
    pub counties: Vec<Feature>,
    pub highways: Vec<Feature>,
    pub roads: Vec<Feature>,
    pub minor_roads: Vec<Feature>,
    /// Largest first.
    pub cities: Vec<City>,
}

pub fn get() -> &'static BaseMap {
    static MAP: OnceLock<BaseMap> = OnceLock::new();
    MAP.get_or_init(|| decode(DATA).expect("bundled base map is well formed"))
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn uint(&mut self) -> Option<u32> {
        let mut n = 0u32;
        for shift in (0..35).step_by(7) {
            let (&b, rest) = self.0.split_first()?;
            self.0 = rest;
            n |= u32::from(b & 127) << shift;
            if b < 128 {
                return Some(n);
            }
        }
        None
    }

    fn int(&mut self) -> Option<i32> {
        let n = self.uint()?;
        Some((n >> 1) as i32 ^ -((n & 1) as i32))
    }

    fn layer(&mut self) -> Option<Vec<Feature>> {
        (0..self.uint()?)
            .map(|_| {
                let (mut x, mut y) = (0, 0);
                let mut bbox = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
                let points = (0..self.uint()?)
                    .map(|_| {
                        x += self.int()?;
                        y += self.int()?;
                        bbox = [bbox[0].min(x), bbox[1].min(y), bbox[2].max(x), bbox[3].max(y)];
                        Some((x, y))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(Feature { bbox, points })
            })
            .collect()
    }

    fn city(&mut self) -> Option<City> {
        let (x, y, pop_thousands) = (self.uint()?, self.uint()?, self.uint()?);
        let len = self.uint()? as usize;
        let (name, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(City {
            name: String::from_utf8(name.to_vec()).ok()?,
            x: f64::from(x) / UNIT,
            y: f64::from(y) / UNIT,
            pop_thousands,
        })
    }
}

fn decode(data: &[u8]) -> Option<BaseMap> {
    let mut r = Reader(data.strip_prefix(b"LWB1")?);
    // Fields are read in the file's layer order
    Some(BaseMap {
        land: r.layer()?,
        lakes: r.layer()?,
        coast: r.layer()?,
        rivers: r.layer()?,
        countries: r.layer()?,
        states: r.layer()?,
        counties: r.layer()?,
        highways: r.layer()?,
        roads: r.layer()?,
        minor_roads: r.layer()?,
        cities: (0..r.uint()?).map(|_| r.city()).collect::<Option<_>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::project;

    #[test]
    fn bundled_map_decodes_with_spokane_on_land() {
        let m = get();
        let city = m.cities.iter().find(|c| c.name == "Spokane").unwrap();
        let (x, y) = project(47.6588, -117.4260);
        assert!((city.x - x).abs() < 1e-4 && (city.y - y).abs() < 1e-4);
        assert!(
            m.cities
                .windows(2)
                .all(|w| w[0].pop_thousands >= w[1].pop_thousands)
        );
        let (px, py) = ((x * UNIT) as i32, (y * UNIT) as i32);
        let covers = |f: &&Feature| f.bbox[0] <= px && f.bbox[2] >= px && f.bbox[1] <= py && f.bbox[3] >= py;
        assert!(m.land.iter().any(|f| covers(&f)));
        assert!(m.states.len() > 100 && m.counties.len() > 3000);
    }

    #[test]
    fn truncated_data_is_refused() {
        assert!(decode(&DATA[..DATA.len() / 2]).is_none());
        assert!(decode(b"nope").is_none());
    }
}
