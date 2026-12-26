//! Native Phosh / freedesktop desktop notification sender via D-Bus.
use gtk::gio;
use gtk::prelude::*;
use std::collections::HashMap;
use weather_core::model::{Alert, AlertSeverity, Place};

pub fn send_alert_notification(place: &Place, alert: &Alert) -> Result<(), String> {
    let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| format!("session bus: {e}"))?;

    let summary = format!("{} — {}", alert.event, place.display_title());
    let body = if !alert.headline.is_empty() {
        alert.headline.clone()
    } else {
        alert.description.chars().take(180).collect()
    };

    let urgency: u8 = match alert.severity {
        AlertSeverity::Extreme | AlertSeverity::Severe => 2, // Critical
        AlertSeverity::Moderate => 1,                        // Normal
        AlertSeverity::Minor => 0,                           // Low
    };
    let mut hints: HashMap<&str, gtk::glib::Variant> = HashMap::new();
    hints.insert("urgency", urgency.to_variant());
    hints.insert("desktop-entry", "mobi.wilson.Weather".to_variant());
    hints.insert("category", "weather.alert".to_variant());

    let actions: Vec<&str> = Vec::new();
    let args = (
        "Linux Weather",
        0u32,
        "mobi.wilson.Weather",
        summary.as_str(),
        body.as_str(),
        actions,
        hints,
        -1i32,
    )
        .to_variant();

    conn.call_sync(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        Some(&args),
        None,
        gio::DBusCallFlags::NONE,
        4000,
        gio::Cancellable::NONE,
    )
    .map_err(|e| format!("notify dbus: {e}"))?;
    Ok(())
}
