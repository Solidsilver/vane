//! Native Phosh / freedesktop desktop notification sender via D-Bus.
use gtk::gio;
use gtk::prelude::*;
use std::collections::HashMap;
use weather_core::model::{Alert, AlertSeverity, Place};

pub fn send_alert_notification(place: &Place, alert: &Alert) -> Result<(), String> {
    let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| format!("session bus: {e}"))?;

    let summary = format!("{} — {}", alert.event, place.display_title());
    let text = if alert.headline.is_empty() {
        &alert.description
    } else {
        &alert.headline
    };
    let mut body: String = text.chars().take(300).collect();
    // Servers that read markup would take "<" or "&" in the text for it
    let reads_markup = conn
        .call_sync(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "GetCapabilities",
            None,
            None,
            gio::DBusCallFlags::NONE,
            4000,
            gio::Cancellable::NONE,
        )
        .ok()
        .and_then(|v| v.child_value(0).get::<Vec<String>>())
        .is_some_and(|caps| caps.iter().any(|c| c == "body-markup"));
    if reads_markup {
        body = gtk::glib::markup_escape_text(&body).into();
    }

    let urgency: u8 = match alert.severity {
        AlertSeverity::Extreme | AlertSeverity::Severe => 2, // Critical
        AlertSeverity::Moderate => 1,                        // Normal
        AlertSeverity::Minor => 0,                           // Low
    };
    let mut hints: HashMap<&str, gtk::glib::Variant> = HashMap::new();
    hints.insert("urgency", urgency.to_variant());
    hints.insert("desktop-entry", crate::APP_ID.to_variant());
    hints.insert("category", "weather.alert".to_variant());

    let actions: Vec<&str> = Vec::new();
    let args = (
        "Vane",
        0u32,
        crate::APP_ID,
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
