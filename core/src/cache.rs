//! Local SQLite WAL cache for weather bundles, independent alerts, NWS stations, and map blobs.
use crate::model::{Alert, Place, WeatherBundle};
use crate::time::now_unix;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};

pub struct Cache {
    conn: Connection,
}

impl Cache {
    pub fn open_default() -> Result<Self, String> {
        let path = default_db_path().ok_or("no home folder for the cache")?;
        if let Some(parent) = path.parent() {
            private_dir(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        Self::open(&path)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("sqlite open: {e}"))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| format!("sqlite wal: {e}"))?;
        // Deleted rows can hold places, so their bytes are cleared too
        conn.pragma_update(None, "secure_delete", "ON")
            .map_err(|e| format!("sqlite secure_delete: {e}"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS bundles (
                place_id TEXT PRIMARY KEY,
                fetched_at INTEGER NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS place_alerts (
                place_key TEXT PRIMARY KEY,
                checked_at INTEGER NOT NULL,
                json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS nws_points (
                grid_key TEXT PRIMARY KEY,
                station_id TEXT NOT NULL,
                station_name TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS seen_alerts (
                alert_id TEXT PRIMARY KEY,
                notified_at INTEGER NOT NULL,
                fingerprint TEXT NOT NULL DEFAULT '',
                severity INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS radar_tiles (
                tile_key TEXT PRIMARY KEY,
                fetched_at INTEGER NOT NULL,
                bytes BLOB NOT NULL
            );
            CREATE INDEX IF NOT EXISTS radar_tiles_age ON radar_tiles (fetched_at);
            CREATE TABLE IF NOT EXISTS kv (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );",
        )
        .map_err(|e| format!("sqlite schema: {e}"))?;
        // Databases from before fingerprints. This fails harmlessly once the columns exist.
        let _ = conn.execute(
            "ALTER TABLE seen_alerts ADD COLUMN fingerprint TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE seen_alerts ADD COLUMN severity INTEGER NOT NULL DEFAULT 0",
            [],
        );
        Ok(Self { conn })
    }

    /// Stores a bundle unless a newer one is already there. Only the latest GPS location is kept.
    pub fn put_bundle(&self, bundle: &WeatherBundle) -> Result<(), String> {
        let json = serde_json::to_string(bundle).map_err(|e| format!("serialize bundle: {e}"))?;
        let key = bundle.place.cache_key();
        self.conn
            .execute(
                "INSERT INTO bundles (place_id, fetched_at, json) VALUES (?1, ?2, ?3)
                 ON CONFLICT(place_id) DO UPDATE
                 SET fetched_at = excluded.fetched_at, json = excluded.json
                 WHERE excluded.fetched_at >= bundles.fetched_at",
                params![key, bundle.fetched_at, json],
            )
            .map_err(|e| format!("put_bundle: {e}"))?;
        if bundle.place.is_gps {
            let _ = self.conn.execute(
                "DELETE FROM bundles WHERE place_id LIKE 'gps:%' AND place_id <> ?1 AND fetched_at <= ?2",
                params![key, bundle.fetched_at],
            );
            let _ = self.conn.execute(
                "DELETE FROM place_alerts WHERE place_key LIKE 'gps:%' AND place_key <> ?1 AND checked_at <= ?2",
                params![key, bundle.fetched_at],
            );
        }
        Ok(())
    }

    /// The cached bundle for `place`, with any alerts checked since it was stored. A GPS place also
    /// accepts weather from within 10 km, so a fix that rounds differently still works offline.
    pub fn get_bundle_for(&self, place: &Place) -> Result<Option<WeatherBundle>, String> {
        let key = place.cache_key();
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM bundles WHERE place_id = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("get_bundle: {e}"))?;
        let mut bundle: WeatherBundle = match json {
            Some(s) => serde_json::from_str(&s).map_err(|e| format!("parse cached bundle: {e}"))?,
            None => match place.is_gps.then(|| self.nearby_gps_bundle(place)).flatten() {
                Some(b) => b,
                None => return Ok(None),
            },
        };
        bundle.place = place.clone();
        if let Some((alerts, at)) = self.get_place_alerts(place)
            && bundle.alerts_checked_at.is_none_or(|t| at > t)
        {
            bundle.set_alerts(alerts, at);
        }
        Ok(Some(bundle))
    }

    fn nearby_gps_bundle(&self, place: &Place) -> Option<WeatherBundle> {
        let mut rows = self
            .conn
            .prepare("SELECT json FROM bundles WHERE place_id LIKE 'gps:%' ORDER BY fetched_at DESC")
            .ok()?;
        rows.query_map([], |r| r.get::<_, String>(0))
            .ok()?
            .flatten()
            .filter_map(|s| serde_json::from_str::<WeatherBundle>(&s).ok())
            .find(|b| b.place.distance_km(place) <= 10.0)
    }

    /// Stored apart from the bundle, so warnings survive a failed forecast.
    pub fn put_place_alerts(&self, place: &Place, alerts: &[Alert], checked_at: i64) {
        if let Ok(json) = serde_json::to_string(alerts) {
            let key = place.cache_key();
            let _ = self.conn.execute(
                "INSERT INTO place_alerts (place_key, checked_at, json) VALUES (?1, ?2, ?3)
                 ON CONFLICT(place_key) DO UPDATE
                 SET checked_at = excluded.checked_at, json = excluded.json
                 WHERE excluded.checked_at >= place_alerts.checked_at",
                params![key, checked_at, json],
            );
        }
    }

    pub fn get_place_alerts(&self, place: &Place) -> Option<(Vec<Alert>, i64)> {
        let key = place.cache_key();
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT json, checked_at FROM place_alerts WHERE place_key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (json, ts) = row?;
        let alerts = serde_json::from_str(&json).ok()?;
        Some((alerts, ts))
    }

    /// Forgets where the phone has been. Called when GPS is turned off. Station lookups and map images are
    /// stored by position without saying where it came from, so all of them go.
    pub fn delete_gps_data(&self) {
        for table in ["nws_points", "radar_tiles"] {
            let _ = self.conn.execute(&format!("DELETE FROM {table}"), []);
        }
        let _ = self
            .conn
            .execute("DELETE FROM kv WHERE key = 'last_gps_place'", []);
        let _ = self.conn.execute(
            "DELETE FROM bundles WHERE place_id LIKE 'gps:%' OR place_id = 'gps-current'",
            [],
        );
        let _ = self.conn.execute(
            "DELETE FROM place_alerts WHERE place_key LIKE 'gps:%' OR place_key = 'gps-current'",
            [],
        );
        // The log still has the old rows until it is folded in
        let _ = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }

    /// The nearest NWS stations, nearest first. Rows from before the whole list was kept are ignored.
    pub fn get_nws_stations(&self, lat: f64, lon: f64) -> Option<Vec<(String, String)>> {
        let key = format!("{lat:.2},{lon:.2}");
        let cutoff = now_unix() - 7 * 86_400;
        let row: Option<String> = self
            .conn
            .query_row(
                "SELECT station_id FROM nws_points WHERE grid_key = ?1 AND updated_at > ?2",
                params![key, cutoff],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        serde_json::from_str::<Vec<(String, String)>>(&row?)
            .ok()
            .filter(|l| !l.is_empty())
    }

    pub fn put_nws_stations(&self, lat: f64, lon: f64, stations: &[(String, String)]) {
        if stations.is_empty() {
            return;
        }
        let key = format!("{lat:.2},{lon:.2}");
        let Ok(encoded) = serde_json::to_string(stations) else {
            return;
        };
        let _ = self.conn.execute(
            "INSERT INTO nws_points (grid_key, station_id, station_name, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(grid_key) DO UPDATE SET station_id = excluded.station_id, station_name = excluded.station_name, updated_at = excluded.updated_at",
            params![key, encoded, stations[0].1, now_unix()],
        );
    }

    pub fn is_alert_seen(&self, alert_id: &str) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM seen_alerts WHERE alert_id = ?1",
                params![alert_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// This alert was delivered, or it updates one that was without raising the severity or changing
    /// the event or instructions.
    pub fn is_equivalent_alert_seen(&self, alert: &Alert) -> bool {
        if self.is_alert_seen(&alert.id) {
            return true;
        }
        let fp = alert.fingerprint();
        let sev = alert.severity as i64;
        for ref_id in &alert.references {
            let prev: Option<(String, i64)> = self
                .conn
                .query_row(
                    "SELECT fingerprint, severity FROM seen_alerts WHERE alert_id = ?1",
                    params![ref_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .ok()
                .flatten();
            if let Some((prev_fp, prev_sev)) = prev
                && prev_fp == fp
                && prev_sev >= sev
            {
                return true;
            }
        }
        false
    }

    pub fn mark_alert_seen(&self, alert: &Alert) {
        let now = now_unix();
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO seen_alerts (alert_id, notified_at, fingerprint, severity) VALUES (?1, ?2, ?3, ?4)",
            params![alert.id, now, alert.fingerprint(), alert.severity as i64],
        );
        let _ = self.conn.execute(
            "DELETE FROM seen_alerts WHERE notified_at < ?1",
            params![now - 14 * 86_400],
        );
    }

    /// A cached map payload (tile or overlay) and when it was stored.
    pub fn get_blob(&self, key: &str) -> Option<(Vec<u8>, i64)> {
        self.conn
            .query_row(
                "SELECT bytes, fetched_at FROM radar_tiles WHERE tile_key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn put_blob(&self, key: &str, bytes: &[u8]) {
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO radar_tiles (tile_key, fetched_at, bytes) VALUES (?1, ?2, ?3)",
            params![key, now_unix(), bytes],
        );
    }

    pub fn delete_blob(&self, key: &str) {
        let _ = self
            .conn
            .execute("DELETE FROM radar_tiles WHERE tile_key = ?1", params![key]);
    }

    /// Keeps the newest `keep` map payloads (about 15 KB each).
    pub fn prune_blobs(&self, keep: u32) {
        let _ = self.conn.execute(
            "DELETE FROM radar_tiles WHERE fetched_at < (SELECT fetched_at FROM radar_tiles ORDER BY fetched_at DESC LIMIT 1 OFFSET ?1)",
            params![keep],
        );
    }

    pub fn set_kv(&self, key: &str, value: &str) {
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)",
            params![key, value],
        );
    }

    pub fn get_kv(&self, key: &str) -> Option<String> {
        self.conn
            .query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }
}

/// `None` without a home folder: a shared one such as /tmp would show others where you are.
fn default_db_path() -> Option<PathBuf> {
    home_path("XDG_DATA_HOME", ".local/share").map(|p| p.join("vane/cache.db"))
}

/// The folder in `var`, or `fallback` in the home folder.
pub fn home_path(var: &str, fallback: &str) -> Option<PathBuf> {
    let set = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    set(var).or_else(|| Some(set("HOME")?.join(fallback)))
}

/// Creates a folder only this user can open, or closes an existing one to others.
pub fn private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AlertSeverity;
    use crate::sample::spokane_snow;

    #[test]
    fn round_trip_bundle_rejects_older_write_and_purges_gps() {
        let cache = Cache::open(Path::new(":memory:")).unwrap();
        let mut b = spokane_snow();
        b.place.is_gps = true;
        b.place.id = "gps-current".into();
        cache.put_bundle(&b).unwrap();

        // A slow worker must not overwrite newer weather
        let mut stale = b.clone();
        stale.fetched_at -= 600;
        stale.model_summary = "stale".into();
        cache.put_bundle(&stale).unwrap();
        let loaded = cache.get_bundle_for(&b.place).unwrap().unwrap();
        assert_ne!(loaded.model_summary, "stale");

        // Turning GPS off forgets the location
        cache.set_kv("last_gps_place", "{}");
        cache.put_nws_stations(47.66, -117.43, &[("KGEG".into(), "Intl".into())]);
        cache.put_blob("model:(47.66, -117.43)", b"x");
        cache.delete_gps_data();
        assert!(cache.get_nws_stations(47.66, -117.43).is_none());
        assert!(cache.get_blob("model:(47.66, -117.43)").is_none());
        assert!(cache.get_bundle_for(&b.place).unwrap().is_none());
        assert!(cache.get_kv("last_gps_place").is_none());
    }

    #[test]
    fn the_cache_folder_is_closed_to_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("vane-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        // The address is gone from the files, not only from the table
        let cache = Cache::open(&dir.join("cache.db")).unwrap();
        cache.put_nws_stations(12.34, 56.78, &[("KGEG".into(), "Intl".into())]);
        cache.delete_gps_data();
        let left = std::fs::read_dir(&dir).unwrap().any(|f| {
            let bytes = std::fs::read(f.unwrap().path()).unwrap();
            bytes.windows(11).any(|w| w == b"12.34,56.78")
        });
        drop(cache);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(mode, 0o700);
        assert!(!left);
    }

    #[test]
    fn gps_weather_stays_with_its_town_and_newer_alerts_win() {
        let cache = Cache::open(Path::new(":memory:")).unwrap();
        let mut b = spokane_snow();
        b.place.is_gps = true;
        b.place.id = "gps-current".into();
        cache.put_bundle(&b).unwrap();

        let mut seattle = b.place.clone();
        (seattle.lat, seattle.lon) = (47.61, -122.33);
        assert!(cache.get_bundle_for(&seattle).unwrap().is_none());

        // The same town, one rounding step away, still has weather offline
        let mut near = b.place.clone();
        near.lat += 0.01;
        assert_eq!(cache.get_bundle_for(&near).unwrap().unwrap().place.lat, near.lat);

        // A background check newer than the forecast replaces the forecast's alerts
        let checked = b.alerts_checked_at.unwrap() + 60;
        cache.put_place_alerts(&b.place, &[], checked);
        let got = cache.get_bundle_for(&b.place).unwrap().unwrap();
        assert!(got.alerts.is_empty() && got.alerts_ok && got.alerts_checked_at == Some(checked));

        // Moving on leaves no trail of old locations
        let mut s = b.clone();
        s.place = seattle;
        s.fetched_at += 3600;
        cache.put_bundle(&s).unwrap();
        assert!(cache.get_bundle_for(&b.place).unwrap().is_none());
    }

    #[test]
    fn keeps_every_station_and_ignores_old_rows() {
        let cache = Cache::open(Path::new(":memory:")).unwrap();
        let list = vec![
            ("KGEG".to_string(), "Intl".to_string()),
            ("KSFF".into(), "Felts".into()),
        ];
        cache.put_nws_stations(47.66, -117.43, &list);
        assert_eq!(cache.get_nws_stations(47.66, -117.43), Some(list));
        cache
            .conn
            .execute("UPDATE nws_points SET station_id = 'KGEG'", [])
            .unwrap();
        assert_eq!(cache.get_nws_stations(47.66, -117.43), None);
    }

    #[test]
    fn alert_updates_suppress_equivalent_but_deliver_escalations() {
        let cache = Cache::open(Path::new(":memory:")).unwrap();
        let b = spokane_snow();
        let a1 = b.alerts[0].clone();
        assert!(!cache.is_equivalent_alert_seen(&a1));
        cache.mark_alert_seen(&a1);

        // A routine update, even with a revised end time, is a repeat
        let mut a2 = a1.clone();
        a2.id = "urn:oid:spokane.winter.2".into();
        a2.references = vec![a1.id.clone()];
        a2.ends = a1.ends.map(|e| e + 3600);
        assert!(cache.is_equivalent_alert_seen(&a2));

        // Higher severity, or new instructions, is news
        let mut a3 = a2.clone();
        a3.id = "urn:oid:spokane.winter.3".into();
        a3.event = "Winter Storm Warning".into();
        a3.severity = AlertSeverity::Severe;
        assert!(!cache.is_equivalent_alert_seen(&a3));
        let mut a4 = a2.clone();
        a4.id = "urn:oid:spokane.winter.4".into();
        a4.instruction = Some("Shelter in place.".into());
        assert!(!cache.is_equivalent_alert_seen(&a4));
    }

    #[test]
    fn blobs_store_replace_and_prune() {
        let cache = Cache::open(Path::new(":memory:")).unwrap();
        assert!(cache.get_blob("a").is_none());
        cache.put_blob("a", b"1");
        cache.put_blob("a", b"2");
        assert_eq!(cache.get_blob("a").unwrap().0, b"2");
        for i in 0..5 {
            cache
                .conn
                .execute(
                    "INSERT INTO radar_tiles (tile_key, fetched_at, bytes) VALUES (?1, ?2, x'00')",
                    params![format!("old{i}"), i],
                )
                .unwrap();
        }
        cache.prune_blobs(2);
        assert!(cache.get_blob("a").is_some() && cache.get_blob("old3").is_some());
        assert!(cache.get_blob("old1").is_none());
        cache.delete_blob("a");
        assert!(cache.get_blob("a").is_none());
    }
}
