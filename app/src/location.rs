//! GeoClue2 D-Bus GPS/location client (Neighborhood accuracy, rounded to 2 decimals for privacy).
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use weather_core::cache::Cache;
use weather_core::model::Place;

const BUS: &str = "org.freedesktop.GeoClue2";
const MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const MANAGER_IFACE: &str = "org.freedesktop.GeoClue2.Manager";
const CLIENT_IFACE: &str = "org.freedesktop.GeoClue2.Client";
const LOC_IFACE: &str = "org.freedesktop.GeoClue2.Location";
const LAST_GPS_KV: &str = "last_gps_place";

pub fn load_cached_gps(cache: &Cache) -> Option<Place> {
    let raw = cache.get_kv(LAST_GPS_KV)?;
    serde_json::from_str(&raw).ok()
}

pub fn save_cached_gps(cache: &Cache, place: &Place) {
    if let Ok(json) = serde_json::to_string(place) {
        cache.set_kv(LAST_GPS_KV, &json);
    }
}

/// Attempts a single Neighborhood-level location fix from GeoClue2 on the system bus.
pub fn fetch_gps_place() -> Result<Place, String> {
    let conn = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE)
        .map_err(|e| format!("system bus: {e}"))?;

    let manager = gio::DBusProxy::new_sync(
        &conn,
        gio::DBusProxyFlags::NONE,
        None,
        Some(BUS),
        MANAGER_PATH,
        MANAGER_IFACE,
        gio::Cancellable::NONE,
    )
    .map_err(|e| format!("geoclue manager: {e}"))?;

    let client_path_val = manager
        .call_sync(
            "GetClient",
            None,
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        )
        .map_err(|e| format!("geoclue GetClient: {e}"))?;

    let client_path = client_path_val
        .child_value(0)
        .str()
        .ok_or("geoclue client path missing")?
        .to_string();

    let client = gio::DBusProxy::new_sync(
        &conn,
        gio::DBusProxyFlags::NONE,
        None,
        Some(BUS),
        &client_path,
        CLIENT_IFACE,
        gio::Cancellable::NONE,
    )
    .map_err(|e| format!("geoclue client: {e}"))?;

    // Accuracy level 5 = Neighborhood (avoid Street-level precision for weather, #13)
    set_prop(
        &conn,
        &client_path,
        "DesktopId",
        &"mobi.wilson.Weather".to_variant(),
    );
    set_prop(&conn, &client_path, "RequestedAccuracyLevel", &5u32.to_variant());
    set_prop(&conn, &client_path, "DistanceThreshold", &1000u32.to_variant());

    let _ = client.call_sync(
        "Start",
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    );

    let mut loc_path = String::new();
    for _ in 0..12 {
        if let Some(val) = get_prop(&conn, &client_path, CLIENT_IFACE, "Location")
            && let Some(path) = val.str()
            && path != "/"
            && !path.is_empty()
        {
            loc_path = path.to_string();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }

    let result = if !loc_path.is_empty() {
        let lat = get_prop(&conn, &loc_path, LOC_IFACE, "Latitude").and_then(|v| v.get::<f64>());
        let lon = get_prop(&conn, &loc_path, LOC_IFACE, "Longitude").and_then(|v| v.get::<f64>());
        let desc = get_prop(&conn, &loc_path, LOC_IFACE, "Description")
            .and_then(|v| v.str().map(str::to_string))
            .unwrap_or_default();

        match (lat, lon) {
            (Some(lat), Some(lon)) => {
                // Round to 2 decimals (~1.1 km) before storing or sending to weather APIs (#13)
                let lat = (lat * 100.0).round() / 100.0;
                let lon = (lon * 100.0).round() / 100.0;
                let place = Place {
                    id: "gps-current".into(),
                    name: if desc.is_empty() {
                        "Current location".into()
                    } else {
                        desc
                    },
                    region: format!("{lat:.2}°, {lon:.2}°"),
                    lat,
                    lon,
                    elevation_ft: None,
                    is_gps: true,
                };
                if let Ok(cache) = Cache::open_default() {
                    save_cached_gps(&cache, &place);
                }
                Ok(place)
            }
            _ => Err("GPS returned no coordinates".into()),
        }
    } else {
        Err("GPS fix timed out".into())
    };

    let _ = client.call_sync(
        "Stop",
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    );
    result
}

fn set_prop(conn: &gio::DBusConnection, path: &str, name: &str, val: &glib::Variant) {
    let args = (CLIENT_IFACE, name, val).to_variant();
    let _ = conn.call_sync(
        Some(BUS),
        path,
        "org.freedesktop.DBus.Properties",
        "Set",
        Some(&args),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        gio::Cancellable::NONE,
    );
}

fn get_prop(conn: &gio::DBusConnection, path: &str, iface: &str, name: &str) -> Option<glib::Variant> {
    let args = (iface, name).to_variant();
    let ret = conn
        .call_sync(
            Some(BUS),
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&args),
            None,
            gio::DBusCallFlags::NONE,
            3000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    ret.child_value(0).as_variant()
}
