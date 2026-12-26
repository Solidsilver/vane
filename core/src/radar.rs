//! Slippy-map tile math and IEM NEXRAD + Carto base-map tile fetching with SQLite cache.
use crate::cache::Cache;
use crate::time::format_hhmm;
use std::f64::consts::PI;
use std::time::Duration;

const USER_AGENT: &str = "LinuxWeather/0.1 (+https://github.com/solidsilver/linux-weather)";

/// IEM NEXRAD past frames in 5-minute steps (index 0 = -50m, index 10 = Now).
pub const RADAR_MINUTES_AGO: [u32; 11] = [50, 45, 40, 35, 30, 25, 20, 15, 10, 5, 0];

pub fn lat_lon_to_tile_f(lat: f64, lon: f64, z: u8) -> (f64, f64) {
    let n = f64::from(1u32 << z);
    let lat_rad = lat.clamp(-85.0511, 85.0511).to_radians();
    let x = (lon + 180.0) / 360.0 * n;
    let y = (1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / PI) / 2.0 * n;
    (x, y)
}

pub fn base_tile_url(z: u8, x: u32, y: u32, dark: bool) -> String {
    let style = if dark { "dark_all" } else { "light_all" };
    let sub = ["a", "b", "c", "d"][((x + y) % 4) as usize];
    format!("https://{sub}.basemaps.cartocdn.com/{style}/{z}/{x}/{y}.png")
}

pub fn nexrad_tile_url(z: u8, x: u32, y: u32, minutes_ago: u32) -> String {
    let suffix = if minutes_ago == 0 {
        String::new()
    } else {
        format!("-m{minutes_ago:02}m")
    };
    format!("https://mesonet.agron.iastate.edu/cache/tile.py/1.0.0/nexrad-n0q-900913{suffix}/{z}/{x}/{y}.png")
}

/// Absolute 5-minute bucket timestamp for a radar frame so frames stay ordered in cache (#17).
pub fn radar_frame_ts(base_now_ts: i64, frame_idx: usize) -> i64 {
    let bucket = base_now_ts - base_now_ts.rem_euclid(300);
    let mins = i64::from(RADAR_MINUTES_AGO.get(frame_idx).copied().unwrap_or(0));
    bucket - mins * 60
}

pub fn nexrad_cache_key(frame_ts: i64, z: u8, x: u32, y: u32) -> String {
    format!("nexrad:{frame_ts}:{z}:{x}:{y}")
}

pub fn radar_frame_label(base_now_ts: i64, frame_idx: usize, utc_offset_sec: i32) -> String {
    let ts = radar_frame_ts(base_now_ts, frame_idx);
    format_hhmm(ts, utc_offset_sec)
}

pub fn fetch_tile_cached(
    cache: Option<&Cache>,
    key: &str,
    url: &str,
    max_age_sec: i64,
) -> Result<Vec<u8>, String> {
    if let Some(c) = cache
        && let Some(bytes) = c.get_radar_tile(key, max_age_sec)
    {
        return Ok(bytes);
    }

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent(USER_AGENT)
        .build();
    let agent: ureq::Agent = config.into();
    let mut resp = agent.get(url).call().map_err(|e| format!("tile fetch: {e}"))?;
    let bytes = resp
        .body_mut()
        .read_to_vec()
        .map_err(|e| format!("tile read: {e}"))?;
    if let Some(c) = cache {
        c.put_radar_tile(key, &bytes);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spokane_tile_coords_at_z7() {
        let (x, y) = lat_lon_to_tile_f(47.6588, -117.4260, 7);
        assert_eq!(x.floor() as u32, 22);
        assert_eq!(y.floor() as u32, 44);
    }

    #[test]
    fn nexrad_urls_match_iem_format() {
        assert!(nexrad_tile_url(7, 22, 44, 0).ends_with("nexrad-n0q-900913/7/22/44.png"));
        assert!(nexrad_tile_url(7, 22, 44, 15).ends_with("nexrad-n0q-900913-m15m/7/22/44.png"));
    }
}
