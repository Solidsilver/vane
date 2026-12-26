//! Atomic persistent settings in ~/.config/linux-weather/settings.json.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use weather_core::model::{BandWidth, Lane, Place, Span, Units};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub places: Vec<Place>,
    pub active_place_id: String,
    /// Opt-in GeoClue2 GPS location (#13).
    pub use_gps: bool,
    pub units: Units,
    pub band: BandWidth,
    pub span: Span,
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
            band: BandWidth::Wide80,
            span: Span::Hours12,
            lane: Lane::Precip,
            alert_notifications: true,
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME") {
            return PathBuf::from(cfg).join("linux-weather/settings.json");
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        home.join(".config/linux-weather/settings.json")
    }

    pub fn load() -> Self {
        let path = Self::path();
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<Settings>(&text) {
                Ok(mut parsed) => {
                    if parsed.places.is_empty() {
                        let sp = Place::spokane();
                        parsed.active_place_id = sp.id.clone();
                        parsed.places.push(sp);
                    }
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

    /// Atomic write (temp file + rename) so sudden suspend or crash never corrupts settings (#14).
    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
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
