//! IEM NEXRAD and GOES tile layers: addresses, valid times, and turning tile colours back into readings.
use crate::cache::Cache;
use crate::map::Bounds;
use crate::open_meteo::friendly_http_error;
use crate::time::{now_unix, parse_iso8601};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

const USER_AGENT: &str = "Vane/0.1 (+https://github.com/solidsilver/vane)";
const IEM: &str = "https://mesonet.agron.iastate.edu";
/// Radar loop: two hours in 10-minute steps, oldest first.
pub const RADAR_FRAMES: usize = 13;
pub const RADAR_STEP_SEC: i64 = 600;
/// Native resolution is about 0.5 km for radar and 2 km for infrared; deeper tiles only repeat pixels.
pub const RADAR_MAX_Z: u8 = 9;
pub const SATELLITE_MAX_Z: u8 = 7;
/// Weaker echoes are mostly clutter and clear-air returns.
pub const RADAR_MIN_DBZ: f64 = 5.0;

/// Why a request failed; `status` is set when the server answered.
#[derive(Debug, Clone)]
pub struct HttpError {
    pub status: Option<u16>,
    pub message: String,
}

impl From<HttpError> for String {
    fn from(e: HttpError) -> String {
        e.message
    }
}

/// One shared agent, so tiles reuse connections.
pub fn http_get(url: &str) -> Result<Vec<u8>, HttpError> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .timeout_connect(Some(Duration::from_secs(5)))
            .https_only(true)
            // Keep per-host concurrency modest so IEM does not drop mobile connections
            .max_idle_connections_per_host(3)
            .max_idle_age(Duration::from_secs(30))
            .user_agent(USER_AGENT)
            .build()
            .into()
    });
    let mut reply = agent.get(url).call();
    if matches!(
        reply,
        Err(ureq::Error::Timeout(ureq::Timeout::Connect)
            | ureq::Error::ConnectionFailed
            | ureq::Error::Io(_))
    ) {
        // Retry once after a short pause for dropped IPv4/mobile connections
        std::thread::sleep(Duration::from_millis(200));
        reply = agent.get(url).call();
    }
    let mut resp = reply.map_err(|e| HttpError {
        status: match e {
            ureq::Error::StatusCode(c) => Some(c),
            _ => None,
        },
        message: friendly_http_error(&e),
    })?;
    resp.body_mut().read_to_vec().map_err(|e| HttpError {
        status: None,
        message: format!("read error: {e}"),
    })
}

/// A payload and when it was fetched. `error` is set when the request failed and this is an older copy.
pub struct Fetched {
    pub bytes: Vec<u8>,
    pub fetched_at: i64,
    pub error: Option<String>,
}

/// From the cache if younger than `max_age_sec`, else from the network, else the older cached copy.
pub fn fetch_cached(
    cache: Option<&Cache>,
    key: &str,
    url: &str,
    max_age_sec: i64,
    valid: impl Fn(&[u8]) -> bool,
) -> Result<Fetched, HttpError> {
    let old = cache.and_then(|c| c.get_blob(key));
    if let Some((bytes, fetched_at)) = &old
        && now_unix() - fetched_at <= max_age_sec
    {
        return Ok(Fetched {
            bytes: bytes.clone(),
            fetched_at: *fetched_at,
            error: None,
        });
    }
    let fresh = http_get(url).and_then(|b| {
        if valid(&b) {
            Ok(b)
        } else {
            Err(HttpError {
                status: None,
                message: "Unexpected reply from server".into(),
            })
        }
    });
    match (fresh, old) {
        (Ok(bytes), _) => {
            if let Some(c) = cache {
                c.put_blob(key, &bytes);
            }
            Ok(Fetched {
                bytes,
                fetched_at: now_unix(),
                error: None,
            })
        }
        (Err(e), Some((bytes, fetched_at))) if e.status != Some(404) => Ok(Fetched {
            bytes,
            fetched_at,
            error: Some(e.message),
        }),
        (Err(e), _) => Err(e),
    }
}

/// A PNG no larger than a map tile should be, going by its header. A small file can unpack to gigabytes.
fn is_tile(b: &[u8]) -> bool {
    let side = |at: usize| {
        b.get(at..at + 4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_be_bytes)
    };
    b.starts_with(b"\x89PNG\r\n\x1a\n")
        && b.get(12..16) == Some(b"IHDR")
        && [16, 20]
            .into_iter()
            .all(|at| side(at).is_some_and(|n| (1..=1024).contains(&n)))
}

/// A tile address. Frames are absolute times, so a cached tile never changes meaning.
pub fn fetch_tile(cache: Option<&Cache>, key: &str, url: &str) -> Result<Vec<u8>, String> {
    let bytes = fetch_cached(cache, key, url, 30 * 86_400, is_tile)?.bytes;
    if is_tile(&bytes) {
        return Ok(bytes);
    }
    // Stored before tiles were checked
    if let Some(c) = cache {
        c.delete_blob(key);
    }
    Err("Unexpected reply from server".into())
}

/// Each NEXRAD mosaic and the area it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadarSector {
    Conus,
    Alaska,
    Hawaii,
    PuertoRico,
    Guam,
}

impl RadarSector {
    const ALL: [Self; 5] = [
        Self::Conus,
        Self::Alaska,
        Self::Hawaii,
        Self::PuertoRico,
        Self::Guam,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Conus => "USCOMP",
            Self::Alaska => "AKCOMP",
            Self::Hawaii => "HICOMP",
            Self::PuertoRico => "PRCOMP",
            Self::Guam => "GUCOMP",
        }
    }

    pub fn bounds(self) -> Bounds {
        let (w, s, e, n) = match self {
            Self::Conus => (-126.0, 23.0, -65.0, 50.0),
            Self::Alaska => (-170.5, 53.2, -130.5, 68.7),
            Self::Hawaii => (-162.4, 15.4, -152.4, 24.4),
            Self::PuertoRico => (-71.1, 13.1, -61.1, 23.1),
            Self::Guam => (140.0, 9.0, 150.0, 18.0),
        };
        Bounds { w, s, e, n }
    }

    /// The mosaic covering a point, or the contiguous US when none does.
    pub fn at(lat: f64, lon: f64) -> Self {
        Self::ALL
            .into_iter()
            .find(|s| s.bounds().contains(lat, lon))
            .unwrap_or(Self::Conus)
    }
}

/// GOES-West sees the Pacific and the West; GOES-East the rest of the country.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Goes {
    West,
    East,
}

impl Goes {
    pub fn at(lon: f64) -> Self {
        if lon < -103.0 || lon > 100.0 {
            Self::West
        } else {
            Self::East
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::West => "GOES-West",
            Self::East => "GOES-East",
        }
    }
}

fn utc_stamp(ts: i64) -> String {
    let c = crate::time::to_local(ts, 0);
    format!(
        "{:04}{:02}{:02}{:02}{:02}",
        c.year, c.month, c.day, c.hour, c.minute
    )
}

pub fn radar_url(sector: RadarSector, frame_ts: i64, z: u8, x: u32, y: u32) -> String {
    format!(
        "{IEM}/cache/tile.py/1.0.0/ridge::{}-N0Q-{}/{z}/{x}/{y}.png",
        sector.code(),
        utc_stamp(frame_ts)
    )
}

pub fn satellite_url(goes: Goes, z: u8, x: u32, y: u32) -> String {
    let layer = match goes {
        Goes::West => "goes_west_conus_ch13",
        Goes::East => "goes_east_conus_ch13",
    };
    format!("{IEM}/cache/tile.py/1.0.0/{layer}/{z}/{x}/{y}.png")
}

/// Loop frame times ending at the newest mosaic.
pub fn radar_frames(latest: i64) -> Vec<i64> {
    (0..RADAR_FRAMES)
        .rev()
        .map(|i| latest - i as i64 * RADAR_STEP_SEC)
        .collect()
}

/// When a layer's newest image was taken, and the error if this is a remembered time.
#[derive(Debug, Clone, PartialEq)]
pub struct Latest {
    pub ts: i64,
    pub error: Option<String>,
}

fn fetch_valid_time(cache: Option<&Cache>, key: &str, url: &str) -> Result<Latest, String> {
    let got = fetch_cached(cache, key, url, 60, |b| parse_valid_time(b).is_some())?;
    let ts = parse_valid_time(&got.bytes).ok_or("Unexpected reply from server")?;
    Ok(Latest { ts, error: got.error })
}

pub fn parse_valid_time(json: &[u8]) -> Option<i64> {
    let v: Value = serde_json::from_slice(json).ok()?;
    parse_iso8601(v["meta"]["valid"].as_str()?, 0)
}

pub fn fetch_radar_latest(cache: Option<&Cache>, sector: RadarSector) -> Result<Latest, String> {
    let code = sector.code();
    let url = format!("{IEM}/data/gis/images/4326/{code}/n0q_0.json");
    fetch_valid_time(cache, &format!("valid:{code}"), &url)
}

pub fn fetch_satellite_latest(cache: Option<&Cache>, goes: Goes) -> Result<Latest, String> {
    let bird = if goes == Goes::West { 18 } else { 19 };
    let url = format!("{IEM}/data/gis/images/GOES/conus/channel13/GOES-{bird}_C13.json");
    fetch_valid_time(cache, &format!("valid:goes{bird}"), &url)
}

// ---- Reading tile colours. Pixels are BGRA, 4 bytes each, premultiplied. ----

static N0Q: &[u8] = include_bytes!("../data/n0q.pal");

/// IEM answers a bad layer or time with "200 OK" and a solid red notice.
pub fn is_error_tile(bgra: &[u8]) -> bool {
    let red = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| **p == [0, 0, 255, 255])
        .count();
    red * 4 * 10 > bgra.len() * 6
}

/// N0Q palette index to dBZ: half-dB steps with 0 dBZ at 64.
pub fn dbz(index: u8) -> f64 {
    (f64::from(index) - 64.0) / 2.0
}

pub fn n0q_rgb(dbz: f64) -> (u8, u8, u8) {
    let i = (dbz * 2.0 + 64.0).round().clamp(0.0, 255.0) as usize * 3;
    (N0Q[i], N0Q[i + 1], N0Q[i + 2])
}

/// Clears echoes under [`RADAR_MIN_DBZ`] and returns each pixel's palette index (0 = no echo).
pub fn read_radar(bgra: &mut [u8]) -> Vec<u8> {
    static INDEX: OnceLock<HashMap<[u8; 3], u8>> = OnceLock::new();
    let index = INDEX.get_or_init(|| {
        (0..=255u8)
            .map(|i| {
                let p = &N0Q[usize::from(i) * 3..];
                ([p[2], p[1], p[0]], i)
            })
            .collect()
    });
    bgra.as_chunks_mut::<4>()
        .0
        .iter_mut()
        .map(|p| {
            let i = match p[3] {
                0 => 0,
                _ => index.get(&p[..3]).copied().unwrap_or(0),
            };
            if i == 0 || dbz(i) < RADAR_MIN_DBZ {
                p.fill(0);
                0
            } else {
                i
            }
        })
        .collect()
}

pub fn dbz_word(dbz: f64) -> &'static str {
    match dbz {
        d if d < 20.0 => "very light",
        d if d < 30.0 => "light",
        d if d < 40.0 => "moderate",
        d if d < 50.0 => "heavy",
        d if d < 60.0 => "very heavy",
        _ => "extreme, hail possible",
    }
}

/// Cloud-top colour: grey for low cloud, through blue to magenta for the highest, coldest tops.
/// Returns straight (r, g, b, alpha). Warm ground and low cloud are left clear.
pub fn cloud_rgba(celsius: f64, dark: bool) -> (f64, f64, f64, f64) {
    type Stop = (f64, [f64; 4]);
    const DARK: [Stop; 6] = [
        (-10.0, [0.62, 0.66, 0.70, 0.0]),
        (-22.0, [0.66, 0.70, 0.74, 0.42]),
        (-40.0, [0.88, 0.91, 0.94, 0.76]),
        (-52.0, [0.42, 0.74, 0.96, 0.82]),
        (-62.0, [0.30, 0.42, 0.95, 0.86]),
        (-75.0, [0.86, 0.36, 0.86, 0.90]),
    ];
    const LIGHT: [Stop; 6] = [
        (-10.0, [0.52, 0.58, 0.64, 0.0]),
        (-22.0, [0.50, 0.56, 0.62, 0.42]),
        (-40.0, [0.34, 0.41, 0.49, 0.70]),
        (-52.0, [0.10, 0.45, 0.72, 0.74]),
        (-62.0, [0.16, 0.22, 0.70, 0.78]),
        (-75.0, [0.62, 0.10, 0.60, 0.82]),
    ];
    let stops = if dark { &DARK } else { &LIGHT };
    if celsius >= stops[0].0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let i = stops
        .windows(2)
        .position(|w| celsius >= w[1].0)
        .unwrap_or(stops.len() - 2);
    let ((t0, a), (t1, b)) = (stops[i], stops[i + 1]);
    let f = ((celsius - t0) / (t1 - t0)).clamp(0.0, 1.0);
    let m = |k: usize| a[k] + (b[k] - a[k]) * f;
    (m(0), m(1), m(2), m(3))
}

/// Offset for storing a cloud-top temperature in a byte: `°C = byte - 150`, with 0 = clear or low.
pub const IR_OFFSET: f64 = 150.0;

/// Recolours a GOES channel 13 tile and returns each pixel's cloud-top temperature byte.
///
/// IEM's scale runs grey (warm), purple, blue, green, yellow, red, black, then grey again below
/// about -75 °C. A grey patch is taken as an icy storm core only if it touches dark red and no purple.
pub fn read_satellite(bgra: &mut [u8], width: usize, dark: bool) -> Vec<u8> {
    static WARM: OnceLock<HashMap<[u8; 3], f64>> = OnceLock::new();
    // Published mapping: kelvin = 330 - i/2 up to index 175, then 418 - i.
    let scale = WARM.get_or_init(|| {
        let pal = include_bytes!("../data/goes_ir.pal");
        let mut m = HashMap::new();
        for i in 146..220usize {
            let k = if i < 176 {
                330.0 - i as f64 / 2.0
            } else {
                418.0 - i as f64
            };
            m.entry([pal[i * 3 + 2], pal[i * 3 + 1], pal[i * 3]])
                .or_insert(k - 273.15);
        }
        m
    });
    let n = bgra.len() / 4;
    let px = |i: usize| [bgra[i * 4], bgra[i * 4 + 1], bgra[i * 4 + 2]];
    let grey = |i: usize| {
        let p = px(i);
        p[0] == p[1] && p[1] == p[2] && bgra[i * 4 + 3] != 0
    };
    let mut temp: Vec<Option<f64>> = (0..n)
        .map(|i| {
            (bgra[i * 4 + 3] != 0)
                .then(|| scale.get(&px(i)).copied())
                .flatten()
        })
        .collect();

    let mut seen = vec![false; n];
    for start in 0..n {
        if seen[start] || !grey(start) {
            continue;
        }
        let (mut patch, mut stack) = (Vec::new(), vec![start]);
        let (mut by_red, mut by_purple) = (false, false);
        seen[start] = true;
        while let Some(i) = stack.pop() {
            patch.push(i);
            let (x, y) = (i % width, i / width);
            let near = [
                (x > 0).then(|| i - 1),
                (x + 1 < width).then(|| i + 1),
                (y > 0).then(|| i - width),
                (i + width < n).then(|| i + width),
            ];
            for j in near.into_iter().flatten() {
                if grey(j) {
                    if !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                } else if let Some(t) = temp[j] {
                    by_red |= t < -64.0;
                    by_purple |= t > -30.0;
                }
            }
        }
        if by_red && !by_purple {
            for i in patch {
                // Index 221 is grey 20, rising about 10 per kelvin
                temp[i] = Some(418.0 - 273.15 - 221.0 - (f64::from(bgra[i * 4]) - 20.0).max(0.0) / 9.8);
            }
        }
    }

    temp.iter()
        .zip(bgra.as_chunks_mut::<4>().0.iter_mut())
        .map(|(t, p)| {
            let Some(t) = *t else {
                p.fill(0);
                return 0;
            };
            let (r, g, b, a) = cloud_rgba(t, dark);
            for (dst, v) in p.iter_mut().zip([b * a, g * a, r * a, a]) {
                *dst = (v * 255.0).round() as u8;
            }
            (t + IR_OFFSET).round().clamp(1.0, 255.0) as u8
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tile_sized_images_are_unpacked() {
        let png = |w: u32, h: u32| {
            let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            b.extend(w.to_be_bytes());
            b.extend(h.to_be_bytes());
            b
        };
        assert!(is_tile(&png(256, 256)));
        assert!(!is_tile(&png(32_768, 32_768)) && !is_tile(&png(0, 256)) && !is_tile(&png(256, 5000)));
        assert!(!is_tile(&png(256, 256)[..20]) && !is_tile(b"<html>"));
    }

    #[test]
    fn urls_match_live_iem_layers() {
        let ts = parse_iso8601("2026-12-26T14:25:00Z", 0).unwrap();
        assert_eq!(
            radar_url(RadarSector::Conus, ts, 7, 22, 44),
            "https://mesonet.agron.iastate.edu/cache/tile.py/1.0.0/ridge::USCOMP-N0Q-202612261425/7/22/44.png"
        );
        assert!(satellite_url(Goes::at(-117.4), 5, 5, 11).ends_with("goes_west_conus_ch13/5/5/11.png"));
        assert_eq!(Goes::at(-80.0), Goes::East);
        assert_eq!(RadarSector::at(61.2, -149.9), RadarSector::Alaska);
        assert_eq!(RadarSector::at(47.6, -117.4), RadarSector::Conus);
        let f = radar_frames(ts);
        assert_eq!((f.len(), f[0], f[12]), (13, ts - 7200, ts));
        let meta = br#"{"meta": {"site": "USCOMP", "valid": "2026-12-26T14:25:00Z"}}"#;
        assert_eq!(parse_valid_time(meta), Some(ts));
        assert_eq!(parse_valid_time(b"<html>"), None);
    }

    fn bgra((r, g, b): (u8, u8, u8)) -> [u8; 4] {
        [b, g, r, 255]
    }

    #[test]
    fn radar_colours_read_back_as_dbz() {
        let mut px = [
            bgra(n0q_rgb(35.0)),
            bgra(n0q_rgb(-10.0)),
            [0; 4],
            bgra(n0q_rgb(60.5)),
        ]
        .concat();
        let v = read_radar(&mut px);
        assert_eq!((dbz(v[0]), v[1], v[2], dbz(v[3])), (35.0, 0, 0, 60.5));
        assert_eq!(px[3], 255);
        assert_eq!(px[4..8], [0; 4], "clutter is cleared");
    }

    #[test]
    fn grey_is_clear_unless_ringed_by_the_coldest_reds() {
        let (red, grey, purple, green) = (
            bgra((102, 0, 0)),
            bgra((49, 49, 49)),
            bgra((204, 56, 254)),
            bgra((0, 255, 0)),
        );
        let mut storm = [red, grey, red].concat();
        let v = read_satellite(&mut storm, 3, true);
        assert!(f64::from(v[1]) - IR_OFFSET < -70.0);
        let mut clear = [purple, grey, grey].concat();
        assert_eq!(read_satellite(&mut clear, 3, true)[1..], [0, 0]);
        assert_eq!(clear[4..12], [0; 8]);
        // Index 186 = 232 K... green 0,255,0 is index 191 = 227 K
        let mut px = green;
        let t = f64::from(read_satellite(&mut px, 1, false)[0]) - IR_OFFSET;
        assert!((-48.0..=-44.0).contains(&t), "{t}");
    }

    #[test]
    fn every_colour_on_the_infrared_scale_has_a_temperature() {
        let pal = include_bytes!("../data/goes_ir.pal");
        let mut last = 0.0;
        for i in 0..256usize {
            let c = (pal[i * 3], pal[i * 3 + 1], pal[i * 3 + 2]);
            let is_grey = c.0 == c.1 && c.1 == c.2;
            assert_eq!(is_grey, !(146..220).contains(&i), "index {i}");
            if !is_grey {
                let t = f64::from(read_satellite(&mut bgra(c), 1, true)[0]) - IR_OFFSET;
                assert!((-75.0..-14.0).contains(&t) && t <= last, "index {i}: {t}");
                last = t;
            }
        }
    }

    #[test]
    fn red_notice_is_an_error_tile() {
        let red = [0, 0, 255, 255].repeat(100);
        assert!(is_error_tile(&red));
        assert!(!is_error_tile(&[0; 400]));
    }

    #[test]
    fn cloud_scale_is_clear_when_warm_and_solid_when_cold() {
        assert_eq!(cloud_rgba(5.0, true).3, 0.0);
        assert!(cloud_rgba(-55.0, true).3 > 0.7);
        assert_eq!(cloud_rgba(-90.0, false), cloud_rgba(-75.0, false));
    }
}
