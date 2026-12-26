//! Local SQLite WAL cache for weather bundles, NWS point metadata, alerts, and radar tiles.
use crate::model::WeatherBundle;
use crate::time::now_unix;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};

pub struct Cache {
    conn: Connection,
}

#[derive(Debug, Clone)]
pub struct CachedNwsPoint {
    pub station_id: String,
    pub station_name: String,
}

impl Cache {
    pub fn open_default() -> Result<Self, String> {
        let path = default_db_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        Self::open(&path)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("sqlite open: {e}"))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| format!("sqlite wal: {e}"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS bundles (
                place_id TEXT PRIMARY KEY,
                fetched_at INTEGER NOT NULL,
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
                notified_at INTEGER NOT NULL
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
        Ok(Self { conn })
    }

    pub fn put_bundle(&self, bundle: &WeatherBundle) -> Result<(), String> {
        let json = serde_json::to_string(bundle).map_err(|e| format!("serialize bundle: {e}"))?;
        self.conn
            .execute(
                "INSERT INTO bundles (place_id, fetched_at, json) VALUES (?1, ?2, ?3)
                 ON CONFLICT(place_id) DO UPDATE SET fetched_at = excluded.fetched_at, json = excluded.json",
                params![bundle.place.id, bundle.fetched_at, json],
            )
            .map_err(|e| format!("put_bundle: {e}"))?;
        Ok(())
    }

    pub fn get_bundle(&self, place_id: &str) -> Result<Option<WeatherBundle>, String> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM bundles WHERE place_id = ?1",
                params![place_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("get_bundle: {e}"))?;
        match json {
            Some(s) => serde_json::from_str(&s)
                .map(Some)
                .map_err(|e| format!("parse cached bundle: {e}")),
            None => Ok(None),
        }
    }

    pub fn get_nws_point(&self, lat: f64, lon: f64) -> Option<CachedNwsPoint> {
        let key = format!("{lat:.2},{lon:.2}");
        let cutoff = now_unix() - 7 * 86_400;
        self.conn
            .query_row(
                "SELECT station_id, station_name FROM nws_points WHERE grid_key = ?1 AND updated_at > ?2",
                params![key, cutoff],
                |r| {
                    Ok(CachedNwsPoint {
                        station_id: r.get(0)?,
                        station_name: r.get(1)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn put_nws_point(&self, lat: f64, lon: f64, station_id: &str, station_name: &str) {
        let key = format!("{lat:.2},{lon:.2}");
        let _ = self.conn.execute(
            "INSERT INTO nws_points (grid_key, station_id, station_name, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(grid_key) DO UPDATE SET station_id = excluded.station_id, station_name = excluded.station_name, updated_at = excluded.updated_at",
            params![key, station_id, station_name, now_unix()],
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

    pub fn mark_alert_seen(&self, alert_id: &str) {
        let now = now_unix();
        let _ = self.conn.execute(
            "INSERT OR REPLACE INTO seen_alerts (alert_id, notified_at) VALUES (?1, ?2)",
            params![alert_id, now],
        );
        // Prune alert IDs older than 14 days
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

pub fn default_db_path() -> PathBuf {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(data_home).join("vane/cache.db");
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".local/share/vane/cache.db")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::spokane_snow;

    #[test]
    fn round_trip_bundle_and_alerts() {
        let cache = Cache::open(Path::new(":memory:")).unwrap();
        let b = spokane_snow();
        cache.put_bundle(&b).unwrap();
        let loaded = cache.get_bundle(&b.place.id).unwrap().unwrap();
        assert_eq!(loaded.place.name, "Spokane");
        assert_eq!(loaded.hours.len(), b.hours.len());

        assert!(!cache.is_alert_seen("alert-1"));
        cache.mark_alert_seen("alert-1");
        assert!(cache.is_alert_seen("alert-1"));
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
