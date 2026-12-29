//! Atomic persistent settings in ~/.config/vane/settings.json.
use gtk::gio;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use weather_core::cache::{home_path, private_dir};
use weather_core::model::{BandWidth, Lane, Place, Reach, Units};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub places: Vec<Place>,
    pub active_place_id: String,
    /// Opt-in GeoClue2 GPS location (#13).
    pub use_gps: bool,
    pub units: Units,
    /// 12-hour times. Follows the system until the user picks.
    pub twelve_hour: Option<bool>,
    pub band: BandWidth,
    /// Hours on the graph.
    pub range: u32,
    /// Lengths kept as buttons, shortest first.
    pub ranges: Vec<u32>,
    pub show_daylight: bool,
    pub show_clouds: bool,
    pub show_band: bool,
    pub lane: Lane,
    pub alert_notifications: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let spokane = Place::spokane();
        Self {
            active_place_id: spokane.id.clone(),
            places: vec![spokane],
            use_gps: false,
            units: Units::default(),
            twelve_hour: None,
            band: BandWidth::Wide80,
            range: 48,
            ranges: vec![12, 48, 240],
            show_daylight: true,
            show_clouds: false,
            show_band: true,
            lane: Lane::Precip,
            alert_notifications: true,
        }
    }
}

impl Settings {
    /// `None` without a home folder, and then nothing is saved.
    fn path() -> Option<PathBuf> {
        home_path("XDG_CONFIG_HOME", ".config").map(|p| p.join("vane/settings.json"))
    }

    pub fn load() -> Self {
        if let Some(path) = Self::path()
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            match serde_json::from_str::<Settings>(&text) {
                Ok(mut parsed) => {
                    if parsed.places.is_empty() {
                        let sp = Place::spokane();
                        parsed.active_place_id = sp.id.clone();
                        parsed.places.push(sp);
                    }
                    parsed.range = Reach::nearest(f64::from(parsed.range));
                    parsed.ranges.retain(|h| Reach::LENGTHS.contains(h));
                    return parsed;
                }
                Err(e) => {
                    // Preserve corrupt settings file as .bak instead of silently wiping (#14)
                    eprintln!("settings parse error ({e}); backing up {}", path.display());
                    let bak = path.with_extension("json.bak");
                    let _ = std::fs::copy(&path, &bak);
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let saved = match Self::path() {
            Some(path) => self.write(&path),
            None => Err(std::io::Error::other("no home folder")),
        };
        if let Err(e) = saved {
            eprintln!("settings not saved: {e}");
        }
    }

    /// Atomic write (temp file + rename) so sudden suspend or crash never corrupts settings (#14). The file
    /// lists saved places, so only this user can read it.
    fn write(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            private_dir(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    }

    pub fn is_twelve_hour(&self) -> bool {
        const SCHEMA: &str = "org.gnome.desktop.interface";
        const KEY: &str = "clock-format";
        self.twelve_hour.unwrap_or_else(|| {
            // Asking for a missing schema or key would end the app
            gio::SettingsSchemaSource::default()
                .and_then(|s| s.lookup(SCHEMA, true))
                .is_some_and(|s| s.has_key(KEY) && gio::Settings::new(SCHEMA).string(KEY) == "12h")
        })
    }

    /// Keeps a length as a button, or removes it.
    pub fn keep_range(&mut self, hours: u32, keep: bool) {
        self.ranges.retain(|h| *h != hours);
        if keep {
            self.ranges.push(hours);
            self.ranges.sort_unstable();
        }
    }

    pub fn active_place(&self) -> Place {
        self.places
            .iter()
            .find(|p| p.id == self.active_place_id)
            .cloned()
            .or_else(|| self.places.first().cloned())
            .unwrap_or_else(Place::spokane)
    }

    pub fn upsert_place(&mut self, place: Place) {
        if let Some(existing) = self.places.iter_mut().find(|p| p.id == place.id) {
            *existing = place;
        } else if place.is_gps {
            self.places.retain(|p| !p.is_gps);
            self.places.insert(0, place);
        } else {
            self.places.push(place);
        }
    }

    pub fn remove_gps(&mut self) {
        self.places.retain(|p| !p.is_gps);
        if self.places.is_empty() {
            self.places.push(Place::spokane());
        }
        if !self.places.iter().any(|p| p.id == self.active_place_id) {
            self.active_place_id = self.places[0].id.clone();
        }
    }
}
