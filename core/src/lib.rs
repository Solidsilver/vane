//! Pure-Rust weather engine for Vane: NWS observations & alerts, Open-Meteo ensemble & AQI,
//! SQLite WAL cache, bundled offline vector basemap, and IEM/NOAA map layers.
pub mod basemap;
pub mod cache;
pub mod grid;
pub mod imagery;
pub mod map;
pub mod model;
pub mod nws;
pub mod open_meteo;
pub mod overlays;
pub mod sample;
pub mod time;

use cache::Cache;
use model::{Alert, AlertSeverity, Place, WeatherBundle};
use time::now_unix;

/// Fetches fresh weather for `place`. NWS alerts are independent of the forecast: `on_alerts` gets them,
/// with the time of the check, as soon as they arrive, and they are cached even if the forecast fails.
/// When NWS fails instead, unexpired cached alerts are carried forward and the bundle says so.
pub fn fetch_weather(
    place: &Place,
    cache: Option<&Cache>,
    on_alerts: impl Fn(&[Alert], i64) + Sync,
) -> Result<WeatherBundle, String> {
    let (om_res, alerts_res) = std::thread::scope(|s| {
        let om_h = s.spawn(|| open_meteo::fetch_all(place));
        let al_h = s.spawn(|| {
            let list = nws::fetch_active_alerts(place)?;
            let at = now_unix();
            on_alerts(&list, at);
            Ok::<_, String>((list, at))
        });
        (
            om_h.join()
                .unwrap_or_else(|_| Err("open-meteo thread failed".into())),
            al_h.join()
                .unwrap_or_else(|_| Err("nws alerts thread failed".into())),
        )
    });
    if let (Some(c), Ok((list, at))) = (cache, &alerts_res) {
        c.put_place_alerts(place, list, *at);
    }

    let om = om_res?;
    let now = now_unix();
    let prev = cache.and_then(|c| c.get_bundle_for(place).ok().flatten());
    let (observation, obs_ok) = match nws::fetch_observation(place, cache) {
        Ok(obs) => (obs, true),
        Err(_) => {
            let carried = prev
                .as_ref()
                .and_then(|b| b.observation.clone())
                .filter(|o| o.is_fresh(now));
            (carried, false)
        }
    };
    let (alerts, alerts_checked_at, alerts_ok) = match alerts_res {
        Ok((list, at)) => (list, Some(at), true),
        Err(_) => {
            let (mut list, at) = match prev {
                Some(b) => (b.alerts, b.alerts_checked_at),
                None => cache
                    .and_then(|c| c.get_place_alerts(place))
                    .map(|(l, at)| (l, Some(at)))
                    .unwrap_or_default(),
            };
            list.retain(|a| !a.is_expired(now));
            (list, at, false)
        }
    };

    let mut parts = Vec::new();
    if let Some(obs) = &observation {
        parts.push(format!("NWS {}", obs.station_id));
    }
    if om.has_ensemble {
        let guessed = om.hours.iter().any(|h| h.spread_estimated);
        parts.push(format!(
            "Open-Meteo GFS ({} runs, bias-centred{})",
            om.ensemble_members,
            if guessed { ", some hours estimated" } else { "" }
        ));
    } else {
        parts.push("Open-Meteo (estimated spread)".into());
    }
    if om.has_aqi {
        parts.push("AQI".into());
    }

    let bundle = WeatherBundle {
        place: place.clone(),
        utc_offset_sec: om.utc_offset_sec,
        fetched_at: now,
        model_summary: parts.join(" + "),
        has_ensemble: om.has_ensemble,
        ensemble_members: om.ensemble_members,
        alerts_checked_at,
        alerts_ok,
        obs_ok,
        observation,
        minutely_15: om.minutely_15,
        hours: om.hours,
        sun_events: om.sun_events,
        alerts,
    };

    if let Some(c) = cache {
        let _ = c.put_bundle(&bundle);
    }
    Ok(bundle)
}

/// The outcome of one background alert check.
#[derive(Debug, Default)]
pub struct AlertCheck {
    /// Not yet notified. Call `Cache::mark_alert_seen` only after delivery succeeds.
    pub unseen: Vec<(Place, Alert)>,
    /// Places NWS did not answer for. These are unknown, not clear.
    pub failed: Vec<(Place, String)>,
    /// Places outside the area NWS covers. Nobody checks these for alerts.
    pub uncovered: Vec<Place>,
}

/// Checks NWS alerts of at least `min_severity` for the US places, four at a time.
pub fn check_alerts(places: &[Place], cache: &Cache, min_severity: AlertSeverity) -> AlertCheck {
    check_alerts_with(places, cache, min_severity, nws::fetch_active_alerts)
}

fn check_alerts_with(
    places: &[Place],
    cache: &Cache,
    min_severity: AlertSeverity,
    fetch: impl Fn(&Place) -> Result<Vec<Alert>, String> + Sync,
) -> AlertCheck {
    let (us, other): (Vec<&Place>, Vec<&Place>) = places.iter().partition(|p| p.is_us());
    let mut check = AlertCheck {
        uncovered: other.into_iter().cloned().collect(),
        ..Default::default()
    };
    let mut this_pass = std::collections::HashSet::new();
    for group in us.chunks(4) {
        let results: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = group.iter().map(|p| s.spawn(|| fetch(p))).collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err("nws thread failed".into())))
                .collect()
        });
        for (place, result) in group.iter().copied().zip(results) {
            let alerts = match result {
                Ok(a) => a,
                Err(e) if e == nws::NOT_COVERED => {
                    check.uncovered.push(place.clone());
                    continue;
                }
                Err(e) => {
                    check.failed.push((place.clone(), e));
                    continue;
                }
            };
            cache.put_place_alerts(place, &alerts, now_unix());
            for alert in alerts {
                if alert.id.is_empty() || alert.severity < min_severity || !this_pass.insert(alert.id.clone())
                {
                    continue;
                }
                if cache.is_equivalent_alert_seen(&alert) {
                    // Later updates may refer to this one alone
                    cache.mark_alert_seen(&alert);
                } else {
                    check.unseen.push((place.clone(), alert));
                }
            }
        }
    }
    check
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_place_is_reported_and_does_not_hide_the_others() {
        let cache = Cache::open(std::path::Path::new(":memory:")).unwrap();
        let place = |id: &str| Place {
            id: id.into(),
            ..Place::spokane()
        };
        let mut places: Vec<Place> = ["a", "b", "c", "d", "down", "f", "border"].map(place).into();
        places.push(Place {
            country: Some("CA".into()),
            ..place("toronto")
        });
        let alert = sample::spokane_snow().alerts[0].clone();
        let run = || {
            check_alerts_with(&places, &cache, AlertSeverity::Moderate, |p| {
                match p.id.as_str() {
                    "down" => Err("offline".into()),
                    "border" => Err(nws::NOT_COVERED.into()),
                    "toronto" => panic!("not asked"),
                    _ => Ok(vec![alert.clone()]),
                }
            })
        };
        let first = run();
        assert_eq!(first.failed.len(), 1);
        let ids: Vec<&str> = first.uncovered.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["toronto", "border"], "no retry, and no all-clear");
        assert_eq!(first.failed[0].0.id, "down");
        assert_eq!(first.unseen.len(), 1, "one alert over five places notifies once");
        assert!(cache.get_place_alerts(&places[5]).is_some() && cache.get_place_alerts(&places[4]).is_none());

        // Offered again until delivery is confirmed
        assert_eq!(run().unseen.len(), 1);
        cache.mark_alert_seen(&alert);
        assert!(run().unseen.is_empty());
    }
    /// Same run command as the map's live test in `overlays`.
    #[test]
    #[ignore = "needs the network"]
    fn live_forecast_is_complete() {
        let cache = Cache::open(std::path::Path::new(":memory:")).unwrap();
        let early = std::sync::Mutex::new(None);
        let place = Place::spokane();
        let b = fetch_weather(&place, Some(&cache), |a, _| {
            *early.lock().unwrap() = Some(a.len())
        })
        .unwrap();
        println!(
            "{}; {}",
            b.model_summary,
            b.next_change_summary(now_unix(), Default::default())
        );
        println!("{:?}\n{:?}", b.observation, b.hours.last().unwrap());
        assert_eq!(*early.lock().unwrap(), Some(b.alerts.len()));
        assert!(b.alerts_ok && b.obs_ok && b.has_ensemble);
        let next10 = b.slice_for_span(now_unix(), model::Span::Days10);
        assert_eq!(next10.len(), 241);
        assert!(
            next10
                .iter()
                .all(|h| h.precip_known && h.wind_kmh.is_some() && h.feels_c.is_some())
        );
        assert!(!next10[0].spread_estimated && b.minutely_15.len() >= 20);
        assert!(cache.get_nws_stations(place.lat, place.lon).unwrap().len() == 3);
        assert!(
            check_alerts(&[place], &cache, AlertSeverity::Minor)
                .failed
                .is_empty()
        );
    }
}
