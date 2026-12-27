//! Vane — a tool-grade weather instrument for Linux phones and desktops.
mod location;
mod map_canvas;
mod map_draw;
#[cfg(feature = "look")]
mod map_fixture;
mod map_view;
mod map_wind;
mod notify;
mod settings;
mod strip;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use settings::Settings;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use strip::{ImminentBar, StripState, WeatherStrip};
use weather_core::cache::Cache;
use weather_core::model::{
    Alert, AlertSeverity, BandWidth, Lane, Place, Span, Units, WeatherBundle, aqi_category,
    format_honest_temp,
};
use weather_core::time::{
    format_age, format_alert_window, format_clock, honest_time_label, now_unix, set_twelve_hour,
};

const APP_ID: &str = "io.github.solidsilver.Vane";
/// Where the data comes from, with the links its licenses ask for.
const CREDITS: &str = concat!(
    "Forecast and air quality: <a href=\"https://open-meteo.com/\">Open-Meteo.com</a> ",
    "(<a href=\"https://creativecommons.org/licenses/by/4.0/\">CC BY 4.0</a>), with air quality from ",
    "<a href=\"https://ads.atmosphere.copernicus.eu/\">CAMS</a>. Vane works out the ranges and averages ",
    "between points.\n",
    "Alerts and measurements: <a href=\"https://www.weather.gov/\">National Weather Service</a>\n",
    "Radar and satellite: NOAA, via <a href=\"https://mesonet.agron.iastate.edu/\">Iowa Environmental Mesonet</a>\n",
    "Smoke: <a href=\"https://www.ospo.noaa.gov/products/land/hms.html\">NOAA Hazard Mapping System</a>\n",
    "Map: <a href=\"https://www.naturalearthdata.com/\">Natural Earth</a>, US Census Bureau, and ",
    "<a href=\"https://www.geonames.org/\">GeoNames</a> ",
    "(<a href=\"https://creativecommons.org/licenses/by/4.0/\">CC BY 4.0</a>, simplified)"
);
/// When every place was last checked for alerts in the background.
const LAST_CHECK_KV: &str = "last_alert_check";
const FONT_FILE: &str = "SofiaSansExtraCondensed.ttf";

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check-alerts") {
        return if run_alert_check() {
            glib::ExitCode::SUCCESS
        } else {
            glib::ExitCode::FAILURE
        };
    }

    gio::resources_register_include!("weather.gresource").expect("gresource compiled in");
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .resource_base_path("/io/github/solidsilver/Vane")
        .build();

    app.connect_startup(|_| {
        load_font();
        load_css();
    });
    app.connect_activate(|app| match app.active_window() {
        Some(win) => win.present(),
        None => Ui::build_and_show(app),
    });
    app.run_with_args(&args[..1])
}

/// Checks NWS Moderate/Severe/Extreme alerts for saved places + last cached GPS fix (no GPS wake!).
/// Marks each alert seen only after its notification is delivered. Places NWS does not answer for are tried
/// twice more, since the network is often still coming up after a resume. Returns false if any stay unknown.
fn run_alert_check() -> bool {
    let settings = Settings::load();
    if !settings.alert_notifications {
        return true;
    }
    let cache = match Cache::open_default() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("vane --check-alerts: {e}");
            return false;
        }
    };
    let mut places = settings.places.clone();
    if settings.use_gps
        && !places.iter().any(|p| p.is_gps)
        && let Some(gps) = location::load_cached_gps(&cache)
    {
        places.push(gps);
    }
    let mut delivered = true;
    for attempt in 1..=3 {
        let check = weather_core::check_alerts(&places, &cache, AlertSeverity::Moderate);
        for (place, alert) in check.unseen {
            match notify::send_alert_notification(&place, &alert) {
                Ok(()) => cache.mark_alert_seen(&alert),
                Err(e) => {
                    eprintln!("vane notify failed for {}: {e}", alert.id);
                    delivered = false;
                }
            }
        }
        if check.failed.is_empty() {
            if delivered {
                cache.set_kv(LAST_CHECK_KV, &now_unix().to_string());
            }
            return delivered;
        }
        for (place, e) in &check.failed {
            eprintln!("vane --check-alerts: {} (attempt {attempt}): {e}", place.name);
        }
        places = check.failed.into_iter().map(|(p, _)| p).collect();
        if attempt < 3 {
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    }
    false
}

/// The phone's own UTC offset, for times shown without a forecast to give the place's.
fn device_utc_offset() -> i32 {
    glib::DateTime::now_local().map_or(0, |t| t.utc_offset().as_seconds() as i32)
}

fn load_font() {
    let data = [glib::user_data_dir()]
        .into_iter()
        .chain(glib::system_data_dirs())
        .map(|d| d.join("vane/fonts"));
    let given = std::env::var_os("WEATHER_FONTS").map(std::path::PathBuf::from);
    if let Some(font) = given
        .into_iter()
        .chain(data)
        .map(|d| d.join(FONT_FILE))
        .find(|p| p.exists())
        && let Err(e) = pangocairo::FontMap::default().add_font_file(&font)
    {
        eprintln!("{}: {e}", font.display());
    }
}

fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_resource("/io/github/solidsilver/Vane/style.css");
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

enum WorkerMsg {
    /// NWS alerts and when they were checked, sent ahead of the forecast.
    Alerts {
        gen_id: u64,
        alerts: Vec<Alert>,
        at: i64,
    },
    Fetched {
        gen_id: u64,
        was_gps: bool,
        result: Box<Result<WeatherBundle, String>>,
    },
    GpsFix {
        gen_id: u64,
        /// `Ui::choice` when GPS was switched on, to select the fix unless a place was chosen since.
        select: Option<u64>,
        result: Result<Place, String>,
    },
}

struct Ui {
    window: adw::ApplicationWindow,
    pages: gtk::Stack,
    settings: RefCell<Settings>,
    bundle: RefCell<Option<Rc<WeatherBundle>>>,
    selected: Cell<Option<usize>>,
    offline_error: RefCell<Option<String>>,
    gps_status: RefCell<Option<String>>,
    /// Alerts for the active place while it has no forecast, and when they were checked.
    early_alerts: RefCell<Option<(Vec<Alert>, i64)>>,
    fetch_gen: Cell<u64>,
    gps_gen: Cell<u64>,
    /// Counts the user's place choices.
    choice: Cell<u64>,
    gps_row: glib::WeakRef<adw::SwitchRow>,
    fetching: Cell<bool>,
    fixed_now: Cell<Option<i64>>,

    hero_temp: gtk::Label,
    time_label: gtk::Label,
    now_pill: gtk::Button,
    now_slot: gtk::Stack,
    summary_label: gtk::Label,
    meta_label: gtk::Label,
    alert_btn: gtk::Button,
    alert_label: gtk::Label,
    alert_more: gtk::Label,
    offline_box: gtk::Box,
    offline_label: gtk::Label,
    retry_btn: gtk::Button,
    reading_btns: Vec<(Lane, gtk::ToggleButton, gtk::Label, gtk::Label)>,
    imminent_bar: ImminentBar,
    strip: WeatherStrip,
    place_name: gtk::Label,
    place_sub: gtk::Label,
    span_group: adw::ToggleGroup,
    tx: async_channel::Sender<WorkerMsg>,
}

impl Ui {
    fn build_and_show(app: &adw::Application) {
        #[allow(unused_mut)]
        let mut settings = Settings::load();
        #[cfg(feature = "look")]
        if let Ok(v) = std::env::var("WEATHER_LOOK_CLOCK") {
            settings.twelve_hour = Some(v == "12");
        }
        set_twelve_hour(settings.is_twelve_hour());

        #[cfg(feature = "look")]
        let (look_scene, default_w, default_h) = {
            if let Ok(sp) = std::env::var("WEATHER_LOOK_SPAN") {
                settings.span = match sp.as_str() {
                    "2d" => Span::Days2,
                    "10d" => Span::Days10,
                    _ => Span::Hours12,
                };
            }
            if let Ok(ln) = std::env::var("WEATHER_LOOK_LANE") {
                settings.lane = match ln.as_str() {
                    "wind" => Lane::Wind,
                    "aqi" => Lane::Aqi,
                    "uv" => Lane::Uv,
                    "pressure" => Lane::Pressure,
                    _ => Lane::Precip,
                };
            }
            let w = std::env::var("WEATHER_LOOK_WIDTH")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(360);
            let h = std::env::var("WEATHER_LOOK_HEIGHT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(732);
            (std::env::var("WEATHER_LOOK_SCENE").ok(), w, h)
        };
        #[cfg(not(feature = "look"))]
        let (look_scene, default_w, default_h): (Option<String>, i32, i32) = (None, 360, 732);

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Vane")
            .default_width(default_w)
            .default_height(default_h)
            .build();
        window.set_width_request(300);
        window.set_height_request(420);

        let (tx, rx) = async_channel::unbounded::<WorkerMsg>();

        // Header
        let hero_temp = gtk::Label::builder()
            .label("—")
            .xalign(0.0)
            .valign(gtk::Align::Center)
            .css_classes(["hero-temp"])
            .build();
        let time_label = gtk::Label::builder()
            .label("Now")
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["time-label"])
            .build();
        let now_pill = gtk::Button::builder()
            .label("Now")
            .css_classes(["now-pill"])
            .build();
        let now_slot = gtk::Stack::builder()
            .hhomogeneous(false)
            .valign(gtk::Align::Start)
            .build();
        now_slot.add_named(&gtk::Box::new(gtk::Orientation::Horizontal, 0), Some("empty"));
        now_slot.add_named(&now_pill, Some("now"));
        let summary_label = gtk::Label::builder()
            .label("Loading forecast…")
            .xalign(0.0)
            .wrap(true)
            .lines(2)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["summary-label"])
            .build();
        let meta_label = gtk::Label::builder()
            .label("")
            .xalign(0.0)
            .wrap(true)
            .lines(2)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["meta-label"])
            .build();

        let alert_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        // Its own label, so a long headline never cuts off the count
        let alert_more = gtk::Label::builder()
            .css_classes(["alert-more"])
            .visible(false)
            .build();
        let alert_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        alert_row.append(&alert_label);
        alert_row.append(&alert_more);
        let alert_btn = gtk::Button::builder()
            .child(&alert_row)
            .css_classes(["alert-pill"])
            .visible(false)
            .margin_start(14)
            .margin_end(14)
            .margin_bottom(4)
            .build();

        // Status / offline banner
        let offline_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .css_classes(["offline-bar"])
            .visible(false)
            .build();
        let offline_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let retry_btn = gtk::Button::builder()
            .label("Retry")
            .css_classes(["now-pill"])
            .build();
        offline_box.append(&offline_label);
        offline_box.append(&retry_btn);

        // 5-lane reading switcher using grouped ToggleButtons for real a11y state (#26)
        let readings_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .homogeneous(true)
            .spacing(3)
            .css_classes(["readings-bar"])
            .build();
        let mut reading_btns: Vec<(Lane, gtk::ToggleButton, gtk::Label, gtk::Label)> = Vec::new();
        let mut first_toggle: Option<gtk::ToggleButton> = None;
        for lane in Lane::ALL {
            let vbox = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(1)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build();
            let title = gtk::Label::builder()
                .label(lane.short_title(settings.units))
                .css_classes(["reading-title"])
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            let val = gtk::Label::builder()
                .label("—")
                .css_classes(["reading-value"])
                .build();
            vbox.append(&title);
            vbox.append(&val);
            let btn = gtk::ToggleButton::builder()
                .child(&vbox)
                .active(lane == settings.lane)
                .css_classes(["reading-btn"])
                .build();
            if let Some(group_leader) = &first_toggle {
                btn.set_group(Some(group_leader));
            } else {
                first_toggle = Some(btn.clone());
            }
            readings_bar.append(&btn);
            reading_btns.push((lane, btn, title, val));
        }

        let imminent_bar = ImminentBar::new();

        let scrub_slot: Rc<RefCell<std::rc::Weak<Ui>>> = Rc::default();
        let strip = {
            let scrub_slot = scrub_slot.clone();
            WeatherStrip::new(move |idx| {
                let ui = scrub_slot.borrow().upgrade();
                if let Some(ui) = ui {
                    ui.selected.set(idx);
                    ui.render();
                }
            })
        };

        // Bottom dock: centered city/time + 12h/2d/10d + explicit "Radar" button (#25)
        let place_name = gtk::Label::builder()
            .label(&settings.active_place().name)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["place-name"])
            .build();
        let place_sub = gtk::Label::builder()
            .label("Updating…")
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["place-sub"])
            .build();
        let place_vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(1)
            .valign(gtk::Align::Center)
            .build();
        place_vbox.append(&place_name);
        place_vbox.append(&place_sub);
        let place_btn = gtk::Button::builder()
            .child(&place_vbox)
            .hexpand(true)
            .css_classes(["place-btn"])
            .build();

        let span_group = adw::ToggleGroup::new();
        span_group.set_homogeneous(false);
        for sp in [Span::Hours12, Span::Days2, Span::Days10] {
            let t = adw::Toggle::builder().label(sp.label()).name(sp.label()).build();
            span_group.add(t);
        }
        span_group.set_active(match settings.span {
            Span::Hours12 => 0,
            Span::Days2 => 1,
            Span::Days10 => 2,
        });

        let radar_btn = gtk::Button::builder()
            .label("Map")
            .tooltip_text("Wind, precipitation, clouds, smoke, and temperature map")
            .css_classes(["radar-btn"])
            .build();

        let dock = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .css_classes(["dock"])
            .build();
        dock.append(&place_btn);
        dock.append(&span_group);
        dock.append(&radar_btn);

        let time_and_summary = gtk::Box::new(gtk::Orientation::Vertical, 2);
        time_and_summary.set_hexpand(true);
        time_and_summary.append(&time_label);
        time_and_summary.append(&header_text_slot(&summary_label, "summary-label"));

        let time_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        time_row.append(&time_and_summary);
        time_row.append(&now_slot);

        let header_right = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        header_right.append(&time_row);
        header_right.append(&header_text_slot(&meta_label, "meta-label"));

        let header = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .css_classes(["weather-header"])
            .build();
        header.append(&hero_temp);
        header.append(&header_right);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&header);
        root.append(&alert_btn);
        root.append(&offline_box);
        root.append(&readings_bar);
        root.append(&imminent_bar.container);
        root.append(&strip.widget);
        root.append(&dock);
        // The map slides up over this as a page of its own
        let pages = gtk::Stack::builder().transition_duration(260).build();
        pages.add_child(&root);
        window.set_content(Some(&pages));

        let ui = Rc::new(Self {
            window: window.clone(),
            pages,
            settings: RefCell::new(settings),
            bundle: RefCell::new(None),
            selected: Cell::new(None),
            offline_error: RefCell::new(None),
            gps_status: RefCell::new(None),
            early_alerts: RefCell::new(None),
            fetch_gen: Cell::new(0),
            gps_gen: Cell::new(0),
            choice: Cell::new(0),
            gps_row: glib::WeakRef::new(),
            fetching: Cell::new(false),
            fixed_now: Cell::new(None),
            hero_temp,
            time_label,
            now_pill,
            now_slot,
            summary_label,
            meta_label,
            alert_btn,
            alert_label,
            alert_more,
            offline_box,
            offline_label,
            retry_btn,
            reading_btns,
            imminent_bar,
            strip,
            place_name,
            place_sub,
            span_group,
            tx,
        });
        *scrub_slot.borrow_mut() = Rc::downgrade(&ui);

        // The window's own handlers hold `ui` weakly. This is the one strong reference, let go when the
        // window closes.

        // Wire interactive events
        {
            let ui_cb = Rc::downgrade(&ui);
            ui.now_pill.connect_clicked(move |_| {
                with(&ui_cb, |ui| {
                    ui.selected.set(None);
                    ui.render();
                })
            });
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            ui.retry_btn
                .connect_clicked(move |_| with(&ui_cb, |ui| ui.trigger_fetch()));
        }
        for (lane, btn, _, _) in &ui.reading_btns {
            let lane = *lane;
            let ui_cb = Rc::downgrade(&ui);
            btn.connect_toggled(move |b| {
                if let Some(ui_cb) = ui_cb.upgrade()
                    && b.is_active()
                {
                    {
                        let mut st = ui_cb.settings.borrow_mut();
                        if st.lane != lane {
                            st.lane = lane;
                            st.save();
                        }
                    }
                    ui_cb.render();
                }
            });
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            ui.span_group.connect_active_notify(move |tg| {
                let Some(ui_cb) = ui_cb.upgrade() else { return };
                let sp = match tg.active() {
                    1 => Span::Days2,
                    2 => Span::Days10,
                    _ => Span::Hours12,
                };
                {
                    let mut st = ui_cb.settings.borrow_mut();
                    st.span = sp;
                    st.save();
                }
                ui_cb.selected.set(None);
                ui_cb.render();
            });
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            place_btn.connect_clicked(move |_| with(&ui_cb, |ui| ui.open_places_sheet()));
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            radar_btn.connect_clicked(move |_| with(&ui_cb, |ui| ui.open_map(map_draw::Fill::None)));
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            ui.alert_btn
                .connect_clicked(move |_| with(&ui_cb, |ui| ui.open_alert_sheet()));
        }

        // Theme listener
        ui.apply_theme_class();
        {
            let ui_cb = Rc::downgrade(&ui);
            let theme = adw::StyleManager::default().connect_dark_notify(move |_| {
                with(&ui_cb, |ui| {
                    ui.apply_theme_class();
                    ui.render();
                })
            });
            let held = RefCell::new(Some((ui.clone(), theme)));
            // Not `destroy`, which GTK only sends once `ui` has already let go of the window
            window.connect_close_request(move |_| {
                if let Some((_ui, theme)) = held.take() {
                    adw::StyleManager::default().disconnect(theme);
                }
                glib::Propagation::Proceed
            });
        }

        // Auto-refresh on window focus if data is > 10 minutes old (C5)
        {
            let ui_cb = Rc::downgrade(&ui);
            window.connect_is_active_notify(move |win| {
                with(&ui_cb, |ui| {
                    if win.is_active() && ui.fixed_now.get().is_none() {
                        ui.maybe_refresh_if_aging(600);
                    }
                })
            });
        }

        // Periodic 60-second clock tick + 15-minute background refresh while visible (C5)
        {
            let ui_weak = Rc::downgrade(&ui);
            glib::timeout_add_seconds_local(60, move || {
                let Some(ui) = ui_weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if ui.fixed_now.get().is_none() {
                    ui.render();
                    if !ui.window.is_suspended() {
                        ui.maybe_refresh_if_aging(900);
                    }
                }
                glib::ControlFlow::Continue
            });
        }

        // Receive worker results. Each is checked against the newest request of its kind, so a slow answer
        // never replaces a later choice. Ends when `ui` and the last worker drop their senders.
        {
            let ui_cb = Rc::downgrade(&ui);
            glib::spawn_future_local(async move {
                while let Ok(msg) = rx.recv().await {
                    let Some(ui) = ui_cb.upgrade() else { break };
                    match msg {
                        WorkerMsg::Alerts { gen_id, alerts, at } => {
                            if gen_id == ui.fetch_gen.get() {
                                ui.accept_alerts(alerts, at);
                            }
                        }
                        WorkerMsg::Fetched {
                            gen_id,
                            was_gps,
                            result,
                        } => {
                            // The worker stored its result, perhaps after GPS was turned off
                            if was_gps
                                && !ui.settings.borrow().use_gps
                                && let Ok(cache) = Cache::open_default()
                            {
                                cache.delete_gps_data();
                            }
                            if gen_id != ui.fetch_gen.get() {
                                continue;
                            }
                            ui.fetching.set(false);
                            ui.retry_btn.set_sensitive(true);
                            ui.retry_btn.set_label("Retry");
                            match *result {
                                Ok(bundle) => {
                                    *ui.offline_error.borrow_mut() = None;
                                    *ui.bundle.borrow_mut() = Some(Rc::new(bundle));
                                    ui.selected.set(None);
                                }
                                Err(err) => *ui.offline_error.borrow_mut() = Some(err),
                            }
                            ui.render();
                        }
                        WorkerMsg::GpsFix {
                            gen_id,
                            select,
                            result,
                        } => ui.on_gps_fix(gen_id, select, result),
                    }
                }
            });
        }

        // Fixture mode (only compiled with `--features look`) vs live mode
        if let Some(scene_name) = look_scene {
            let b = weather_core::sample::by_name(&scene_name);
            ui.fixed_now.set(Some(weather_core::sample::sample_now()));
            if scene_name == "offline" {
                *ui.offline_error.borrow_mut() = Some("No internet connection".into());
            }
            *ui.bundle.borrow_mut() = Some(Rc::new(b));
            #[cfg(feature = "look")]
            if scene_name == "uncached" {
                // Show Spokane, then switch offline to a city never loaded, with only its alerts arriving
                ui.render();
                let alerts = ui.bundle.take().map(|b| b.alerts.clone()).unwrap_or_default();
                let missoula = Place {
                    id: "missoula".into(),
                    name: "Missoula".into(),
                    region: "MT".into(),
                    lat: 46.87,
                    lon: -113.99,
                    ..Place::spokane()
                };
                {
                    let mut st = ui.settings.borrow_mut();
                    st.active_place_id = missoula.id.clone();
                    st.upsert_place(missoula);
                }
                *ui.early_alerts.borrow_mut() = Some((alerts, ui.effective_now()));
                *ui.offline_error.borrow_mut() = Some("No internet connection".into());
            }
            #[cfg(feature = "look")]
            if std::env::var_os("WEATHER_LOOK_CLOSE").is_some() {
                let w = window.downgrade();
                glib::timeout_add_local_once(std::time::Duration::from_millis(700), move || {
                    if let Some(w) = w.upgrade() {
                        w.close();
                    }
                });
            }
            if let Ok(scrub_s) = std::env::var("WEATHER_LOOK_SCRUB")
                && let Ok(idx) = scrub_s.parse::<usize>()
            {
                ui.selected.set(Some(idx));
            }
            ui.render();

            if let Ok(sheet) = std::env::var("WEATHER_LOOK_SHEET") {
                let ui_cb = ui.clone();
                glib::idle_add_local_once(move || match sheet.as_str() {
                    "places" => ui_cb.open_places_sheet(),
                    "alert" => ui_cb.open_alert_sheet(),
                    #[cfg(feature = "look")]
                    "map" => {
                        let layer = std::env::var("WEATHER_LOOK_LAYER").unwrap_or_default();
                        ui_cb.open_map(map_view::look::fill(&layer));
                    }
                    _ => {}
                });
            }
        } else {
            ui.load_cached_then_fetch();
            if ui.settings.borrow().use_gps {
                ui.trigger_gps(None);
            }
        }

        window.present();
    }

    fn is_dark(&self) -> bool {
        adw::StyleManager::default().is_dark()
    }

    fn apply_theme_class(&self) {
        if self.is_dark() {
            self.window.remove_css_class("paper");
            self.window.add_css_class("black");
        } else {
            self.window.remove_css_class("black");
            self.window.add_css_class("paper");
        }
    }

    fn effective_now(&self) -> i64 {
        self.fixed_now.get().unwrap_or_else(now_unix)
    }

    fn maybe_refresh_if_aging(&self, max_age_sec: i64) {
        if self.fetching.get() {
            return;
        }
        let now = self.effective_now();
        let needs = self
            .bundle
            .borrow()
            .as_ref()
            .is_none_or(|b| now - b.fetched_at >= max_age_sec);
        if needs {
            self.trigger_fetch();
        }
    }

    fn load_cached_then_fetch(&self) {
        let place = self.settings.borrow().active_place();
        *self.offline_error.borrow_mut() = None;
        self.selected.set(None);
        // Replaces the old city's weather even when there is nothing for the new one
        let cache = Cache::open_default().ok();
        let cached = cache
            .as_ref()
            .and_then(|c| c.get_bundle_for(&place).ok().flatten());
        *self.early_alerts.borrow_mut() = cache.as_ref().and_then(|c| c.get_place_alerts(&place));
        *self.bundle.borrow_mut() = cached.map(Rc::new);
        self.render();
        self.trigger_fetch();
    }

    fn trigger_fetch(&self) {
        let gen_id = self.fetch_gen.get().wrapping_add(1);
        self.fetch_gen.set(gen_id);
        self.fetching.set(true);
        self.retry_btn.set_sensitive(false);
        self.retry_btn.set_label("…");

        let place = self.settings.borrow().active_place();
        let was_gps = place.is_gps;
        let tx = self.tx.clone();
        self.place_sub.set_label("Updating…");

        std::thread::spawn(move || {
            let cache = Cache::open_default().ok();
            let res = weather_core::fetch_weather(&place, cache.as_ref(), |alerts, at| {
                let _ = tx.send_blocking(WorkerMsg::Alerts {
                    gen_id,
                    alerts: alerts.to_vec(),
                    at,
                });
            });
            let _ = tx.send_blocking(WorkerMsg::Fetched {
                gen_id,
                was_gps,
                result: Box::new(res),
            });
        });
    }

    /// Asks for a location, replacing any request still under way.
    fn trigger_gps(&self, select: Option<u64>) {
        let gen_id = self.gps_gen.get().wrapping_add(1);
        self.gps_gen.set(gen_id);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = location::fetch_gps_place();
            let _ = tx.send_blocking(WorkerMsg::GpsFix {
                gen_id,
                select,
                result,
            });
        });
    }

    fn render(&self) {
        let st = self.settings.borrow().clone();
        let dark = self.is_dark();
        let now = self.effective_now();

        let bundle_opt = self.bundle.borrow().clone();
        let Some(bundle) = bundle_opt else {
            self.place_name.set_label(&st.active_place().name);
            self.hero_temp.set_label("—");
            self.hero_temp.remove_css_class("range");
            self.time_label.set_label("Now");
            self.now_slot.set_visible_child_name("empty");
            self.strip.clear();
            for (lane, btn, title, val) in &self.reading_btns {
                title.set_label(lane.short_title(st.units));
                btn.set_active(*lane == st.lane);
                val.set_label("—");
                val.remove_css_class("aqi-warn");
            }
            self.show_alert_pill(&self.current_alerts(now));
            self.imminent_bar.update(None, dark);
            if let Some(err) = self.offline_error.borrow().as_ref() {
                self.summary_label.set_label("Could not load forecast");
                self.meta_label.set_label(err);
                self.place_sub.set_label("Offline");
                self.offline_label.set_label(err);
                self.offline_box.set_visible(true);
            } else {
                self.summary_label.set_label("Loading forecast…");
                self.meta_label.set_label("");
                self.place_sub.set_label("Updating…");
                self.offline_box.set_visible(false);
            }
            return;
        };

        let slice = bundle.slice_for_span(now, st.span);
        if slice.is_empty() {
            return;
        }
        let idx = self.selected.get().unwrap_or(0).min(slice.len() - 1);
        let is_scrubbed = self.selected.get().is_some();
        let slot = &slice[idx];
        let stale = bundle.is_stale(now);
        let expired = bundle.is_expired(now);

        // Fresh NWS observation (<90m) vs honest ensemble range (#5, C7)
        let fresh_obs = bundle.observation.as_ref().filter(|o| o.is_fresh(now));

        let (mid_c, lo_c, hi_c, force_range) = if !is_scrubbed {
            if let Some(obs) = fresh_obs
                && !stale
            {
                (obs.temp_c, obs.temp_c - 0.3, obs.temp_c + 0.3, false)
            } else {
                let (t, lo, hi) = bundle.temp_at(now, st.band).unwrap_or_else(|| {
                    let (lo, hi) = slot.temp_band_c(st.band);
                    (slot.temp_c, lo, hi)
                });
                (t, lo, hi, stale)
            }
        } else {
            let (lo, hi) = slot.temp_band_c(st.band);
            (slot.temp_c, lo, hi, false)
        };

        let temp_text = if expired {
            "—".into()
        } else {
            format_honest_temp(mid_c, lo_c, hi_c, st.units, force_range)
        };
        self.hero_temp.set_label(&temp_text);
        if temp_text.contains('–') {
            self.hero_temp.add_css_class("range");
        } else {
            self.hero_temp.remove_css_class("range");
        }

        // Honest timestamp: real clock when Now, exact time <=72h, part-of-day >72h (#7)
        let time_str = if expired && !is_scrubbed {
            "Forecast expired".into()
        } else {
            honest_time_label(slot.ts, now, bundle.utc_offset_sec, !is_scrubbed)
        };
        self.time_label.set_label(&time_str);
        self.now_slot
            .set_visible_child_name(if is_scrubbed { "now" } else { "empty" });

        if !is_scrubbed {
            self.summary_label
                .set_label(&bundle.next_change_summary(now, st.units));
            let meta = if let Some(obs) = fresh_obs
                && !stale
            {
                let feels = st.units.temp(obs.feels_like_c.unwrap_or(obs.temp_c));
                format!(
                    "{}, feels {:.0}°  Measured {} at {}",
                    obs.condition,
                    feels,
                    format_clock(obs.observed_at, bundle.utc_offset_sec),
                    obs.station_id
                )
            } else {
                format!(
                    "{}, feels {}  Dew point {}",
                    slot.condition_word(),
                    degrees(slot.feels_c, st.units),
                    degrees(slot.dew_point_c, st.units)
                )
            };
            self.meta_label.set_label(&meta);
        } else {
            let cond = slot.condition_word();
            let p_str = if !slot.precip_known {
                ", precipitation not reported".into()
            } else if slot.precip_mm >= 0.05 {
                format!(
                    ", {} {}",
                    st.units.format_precip_rate(slot.precip_mm),
                    st.units.precip_unit()
                )
            } else if slot.precip_p90_mm >= 0.25 {
                format!(
                    ", up to {} {}",
                    st.units.format_precip_rate(slot.precip_p90_mm),
                    st.units.precip_unit()
                )
            } else {
                String::new()
            };
            self.summary_label.set_label(&format!("{cond}{p_str}"));
            let (b_lo, b_hi) = slot.temp_band_c(st.band);
            self.meta_label.set_label(&format!(
                "Feels {}  {} {:.0}–{:.0}°  Dew {}",
                degrees(slot.feels_c, st.units),
                if slot.spread_estimated { "About" } else { "Range" },
                st.units.temp(b_lo),
                st.units.temp(b_hi),
                degrees(slot.dew_point_c, st.units)
            ));
        }

        self.show_alert_pill(&self.current_alerts(now));

        // Honest status / offline / alerts-unavailable bar (C1)
        if let Some(err) = self.offline_error.borrow().as_ref() {
            self.offline_label
                .set_label(&format!("Cached {} — {err}", format_age(bundle.fetched_at, now)));
            self.offline_box.set_visible(true);
        } else if stale {
            self.offline_label.set_label(&format!(
                "Offline estimate, updated {}",
                format_age(bundle.fetched_at, now)
            ));
            self.offline_box.set_visible(true);
        } else if !bundle.alerts_ok && bundle.place.is_us() {
            let checked = bundle
                .alerts_checked_at
                .map(|t| format_clock(t, bundle.utc_offset_sec))
                .unwrap_or_else(|| "never".into());
            self.offline_label
                .set_label(&format!("Alerts unavailable, last checked {checked}"));
            self.offline_box.set_visible(true);
        } else {
            self.offline_box.set_visible(false);
        }

        // Update 5 reading ToggleButtons
        for (lane, btn, title, val) in &self.reading_btns {
            title.set_label(lane.short_title(st.units));
            if btn.is_active() != (*lane == st.lane) {
                btn.set_active(*lane == st.lane);
            }
            val.remove_css_class("aqi-warn");
            match lane {
                Lane::Precip if !slot.precip_known => val.set_label("—"),
                Lane::Precip => val.set_label(&st.units.format_precip_rate(slot.precip_mm)),
                Lane::Wind => match (slot.wind_cardinal(), slot.wind_kmh) {
                    (Some(from), Some(w)) => val.set_label(&format!("{from} {:.0}", st.units.wind(w))),
                    (None, Some(w)) => val.set_label(&format!("{:.0}", st.units.wind(w))),
                    (_, None) => val.set_label("—"),
                },
                Lane::Aqi => match slot.aqi_us {
                    Some(aqi) => {
                        val.set_label(&aqi.to_string());
                        if aqi >= 100 {
                            val.add_css_class("aqi-warn");
                        }
                    }
                    None => val.set_label("—"),
                },
                Lane::Uv => match slot.uv_index {
                    Some(uv) => val.set_label(&format!("{uv:.0}")),
                    None => val.set_label("—"),
                },
                Lane::Pressure => match slot.pressure_hpa {
                    Some(p) => val.set_label(&format!("{p:.0}")),
                    None => val.set_label("—"),
                },
            }
        }

        // The short-range card describes the live forecast while the graph is being explored.
        self.imminent_bar.update(bundle.imminent_precip(now), dark);

        // Bottom dock city + clear status
        self.place_name.set_label(&bundle.place.name);
        self.place_sub.set_label(&if stale {
            format!("Stale {}", format_age(bundle.fetched_at, now))
        } else {
            format!(
                "Updated {}",
                format_clock(bundle.fetched_at, bundle.utc_offset_sec)
            )
        });

        // Update strip canvas with zero bundle cloning (Rc::clone) (#16)
        self.strip.update(StripState {
            bundle,
            now_ts: now,
            units: st.units,
            band: st.band,
            span: st.span,
            lane: st.lane,
            dark,
            selected: self.selected.get(),
        });
    }

    /// Unexpired alerts for the active place, most pressing first, with or without a forecast.
    fn current_alerts(&self, now: i64) -> Vec<Alert> {
        if let Some(b) = self.bundle.borrow().as_ref() {
            return b.valid_alerts(now).into_iter().cloned().collect();
        }
        let early = self.early_alerts.borrow();
        let mut list: Vec<Alert> = early
            .iter()
            .flat_map(|(l, _)| l)
            .filter(|a| !a.is_expired(now))
            .cloned()
            .collect();
        list.sort_by_key(|a| (!a.is_active_at(now), std::cmp::Reverse(a.severity), a.onset));
        list
    }

    fn show_alert_pill(&self, alerts: &[Alert]) {
        self.alert_btn.set_visible(!alerts.is_empty());
        if let Some(first) = alerts.first() {
            self.alert_label.set_label(&first.headline);
            self.alert_more.set_label(&format!("+{} more", alerts.len() - 1));
            self.alert_more.set_visible(alerts.len() > 1);
        }
    }

    /// Takes alerts that arrived ahead of, or without, their forecast.
    fn accept_alerts(&self, alerts: Vec<Alert>, at: i64) {
        let updated = self.bundle.borrow().as_ref().map(|b| {
            let mut b = (**b).clone();
            b.set_alerts(alerts.clone(), at);
            Rc::new(b)
        });
        if updated.is_some() {
            *self.bundle.borrow_mut() = updated;
        }
        *self.early_alerts.borrow_mut() = Some((alerts, at));
        self.render();
    }

    fn gps_subtitle(&self) -> String {
        match self.gps_status.borrow().as_ref() {
            Some(e) => format!("Neighborhood accuracy (rounded) — {e}"),
            None => "Neighborhood accuracy (rounded to ~1 km)".into(),
        }
    }

    fn on_gps_fix(&self, gen_id: u64, select: Option<u64>, result: Result<Place, String>) {
        // Turning GPS off, or asking again, makes an older answer void
        if gen_id != self.gps_gen.get() || !self.settings.borrow().use_gps {
            return;
        }
        let place = match result {
            Ok(p) => p,
            Err(e) => {
                *self.gps_status.borrow_mut() = Some(e);
                self.update_gps_row();
                return;
            }
        };
        *self.gps_status.borrow_mut() = None;
        self.update_gps_row();
        if let Ok(cache) = Cache::open_default() {
            location::save_cached_gps(&cache, &place);
        }
        let show = {
            let mut st = self.settings.borrow_mut();
            let show = select == Some(self.choice.get()) || st.active_place_id == place.id;
            if show {
                st.active_place_id = place.id.clone();
            }
            st.upsert_place(place);
            st.save();
            show
        };
        if show {
            self.load_cached_then_fetch();
        }
    }

    fn update_gps_row(&self) {
        if let Some(row) = self.gps_row.upgrade() {
            row.set_subtitle(&self.gps_subtitle());
        }
    }

    /// Makes `id` the shown place, as the user's own choice.
    fn choose_place(&self, id: &str) {
        self.choice.set(self.choice.get().wrapping_add(1));
        {
            let mut st = self.settings.borrow_mut();
            st.active_place_id = id.to_string();
            st.save();
        }
        self.load_cached_then_fetch();
    }

    fn open_map(&self, fill: map_draw::Fill) {
        let offset = self
            .bundle
            .borrow()
            .as_ref()
            .map(|b| b.utc_offset_sec)
            .unwrap_or_else(device_utc_offset);
        let window = self.window.downgrade();
        let fixed_now = self.fixed_now.get();
        // A look build can also show the map with live data, for checking the real services
        #[cfg(feature = "look")]
        let fixed_now = fixed_now.filter(|_| std::env::var_os("WEATHER_LOOK_LIVE").is_none());
        map_view::open_map_page(
            &self.pages,
            map_view::MapOptions {
                place: self.settings.borrow().active_place(),
                utc_offset_sec: offset,
                units: self.settings.borrow().units,
                fixed_now,
                fill,
                show_alerts: Box::new(move |alerts| {
                    if let Some(w) = window.upgrade() {
                        present_alerts_dialog(&w, alerts, offset);
                    }
                }),
            },
        );
    }

    fn open_alert_sheet(&self) {
        let alerts = self.current_alerts(self.effective_now());
        if alerts.is_empty() {
            return;
        }
        let offset = self.bundle.borrow().as_ref().map(|b| b.utc_offset_sec);
        present_alerts_dialog(&self.window, &alerts, offset.unwrap_or_else(device_utc_offset));
    }

    /// How long ago every place was checked in the background, if ever.
    fn last_alert_check(&self) -> Option<String> {
        if self.fixed_now.get().is_some() {
            return Some("5 min ago".into());
        }
        let at = Cache::open_default().ok()?.get_kv(LAST_CHECK_KV)?.parse().ok()?;
        Some(format_age(at, now_unix()))
    }

    /// What the background check does, and what it misses.
    fn alert_check_note(&self) -> String {
        let mut note = match self.last_alert_check() {
            Some(age) => format!("Checked every 15 min, and on wake. Last checked {age}"),
            // The app itself cannot check while closed
            None => "Not checked in the background yet. This needs the vane-alerts timer".into(),
        };
        let settings = self.settings.borrow();
        let missed: Vec<&str> = settings
            .places
            .iter()
            .filter(|p| !p.is_us())
            .map(|p| p.name.as_str())
            .collect();
        if !missed.is_empty() {
            note += &format!(". US only, so not for {}", missed.join(", "));
        }
        glib::markup_escape_text(&note).into()
    }

    fn open_places_sheet(self: &Rc<Self>) {
        let dialog = adw::Dialog::builder()
            .title("Places & settings")
            .content_width(sheet_width(&self.window))
            .content_height(560)
            .build();

        let header = adw::HeaderBar::new();
        let refresh_btn = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Refresh now")
            .css_classes(["touch-icon"])
            .build();
        header.pack_end(&refresh_btn);
        {
            let ui = self.clone();
            let dlg_weak = dialog.downgrade();
            refresh_btn.connect_clicked(move |_| {
                ui.trigger_fetch();
                if let Some(d) = dlg_weak.upgrade() {
                    d.close();
                }
            });
        }

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(14)
            .css_classes(["sheet-content"])
            .build();

        let places_group = adw::PreferencesGroup::builder().title("Places").build();

        let gps_row = adw::SwitchRow::builder()
            .title("Current location (GPS)")
            .subtitle(self.gps_subtitle())
            .active(self.settings.borrow().use_gps)
            .build();
        self.gps_row.set(Some(&gps_row));
        {
            let ui = self.clone();
            gps_row.connect_active_notify(move |row| {
                let active = row.is_active();
                let switched_away = {
                    let mut st = ui.settings.borrow_mut();
                    st.use_gps = active;
                    let was_gps = st.active_place_id == "gps-current";
                    if !active {
                        st.remove_gps();
                    }
                    st.save();
                    !active && was_gps
                };
                if active {
                    ui.trigger_gps(Some(ui.choice.get()));
                    return;
                }
                // Voids a request still under way
                ui.gps_gen.set(ui.gps_gen.get().wrapping_add(1));
                if let Ok(cache) = Cache::open_default() {
                    cache.delete_gps_data();
                }
                if switched_away {
                    ui.load_cached_then_fetch();
                }
            });
        }
        places_group.add(&gps_row);

        let st_snap = self.settings.borrow().clone();
        for p in &st_snap.places {
            let is_active = p.id == st_snap.active_place_id;
            let row = adw::ActionRow::builder()
                .title(p.display_title())
                .subtitle(if p.is_gps {
                    "GPS location".to_string()
                } else {
                    format!("{:.2}°, {:.2}°", p.lat, p.lon)
                })
                .activatable(true)
                .build();
            if is_active {
                let check = gtk::Image::from_icon_name("object-select-symbolic");
                row.add_suffix(&check);
            } else if st_snap.places.len() > 1 {
                let del = gtk::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .valign(gtk::Align::Center)
                    .css_classes(["flat", "touch-icon"])
                    .build();
                let pid = p.id.clone();
                let ui = self.clone();
                let dlg_weak = dialog.downgrade();
                del.connect_clicked(move |_| {
                    {
                        let mut st = ui.settings.borrow_mut();
                        st.places.retain(|x| x.id != pid);
                        st.save();
                    }
                    if let Some(d) = dlg_weak.upgrade() {
                        d.close();
                    }
                    ui.open_places_sheet();
                });
                row.add_suffix(&del);
            }
            let pid = p.id.clone();
            let ui = self.clone();
            let dlg_weak = dialog.downgrade();
            row.connect_activated(move |_| {
                if let Some(d) = dlg_weak.upgrade() {
                    d.close();
                }
                ui.choose_place(&pid);
            });
            places_group.add(&row);
        }

        // City search with loading, empty, and error states (no reference cycles — #15)
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Add city (press Enter)…")
            .build();
        let search_status = gtk::Label::builder()
            .xalign(0.0)
            .css_classes(["meta-label"])
            .visible(false)
            .build();
        let results_list = gtk::ListBox::builder()
            .css_classes(["boxed-list"])
            .visible(false)
            .build();

        let (stx, srx) = async_channel::unbounded::<(u64, Result<Vec<Place>, String>)>();
        // Counts searches, so a slow answer never replaces a newer one
        let search_gen = Rc::new(Cell::new(0u64));
        {
            let results_weak = results_list.downgrade();
            let status_weak = search_status.downgrade();
            let ui = Rc::downgrade(self);
            let dlg_weak = dialog.downgrade();
            let search_gen = search_gen.clone();
            glib::spawn_future_local(async move {
                while let Ok((gen_id, res)) = srx.recv().await {
                    if gen_id != search_gen.get() {
                        continue;
                    }
                    let Some(ui) = ui.upgrade() else { break };
                    let Some(list) = results_weak.upgrade() else { break };
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    match res {
                        Ok(places) if places.is_empty() => {
                            list.set_visible(false);
                            if let Some(s) = status_weak.upgrade() {
                                s.set_label("No matching places found.");
                                s.set_visible(true);
                            }
                        }
                        Ok(places) => {
                            if let Some(s) = status_weak.upgrade() {
                                s.set_visible(false);
                            }
                            for place in places {
                                let row = adw::ActionRow::builder()
                                    .title(place.display_title())
                                    .subtitle(format!("{:.2}°, {:.2}°", place.lat, place.lon))
                                    .activatable(true)
                                    .build();
                                let ui = ui.clone();
                                let dlg_weak = dlg_weak.clone();
                                row.connect_activated(move |_| {
                                    ui.settings.borrow_mut().upsert_place(place.clone());
                                    if let Some(d) = dlg_weak.upgrade() {
                                        d.close();
                                    }
                                    ui.choose_place(&place.id);
                                });
                                list.append(&row);
                            }
                            list.set_visible(true);
                        }
                        Err(e) => {
                            list.set_visible(false);
                            if let Some(s) = status_weak.upgrade() {
                                s.set_label(&format!("Search failed: {e}"));
                                s.set_visible(true);
                            }
                        }
                    }
                }
            });
        }
        {
            let stx = stx.clone();
            let status_weak = search_status.downgrade();
            search_entry.connect_activate(move |entry| {
                let q = entry.text().to_string();
                if q.trim().len() < 2 {
                    return;
                }
                if let Some(s) = status_weak.upgrade() {
                    s.set_label("Searching…");
                    s.set_visible(true);
                }
                let gen_id = search_gen.get().wrapping_add(1);
                search_gen.set(gen_id);
                let stx = stx.clone();
                std::thread::spawn(move || {
                    let res = weather_core::open_meteo::search_places(&q);
                    let _ = stx.send_blocking((gen_id, res));
                });
            });
        }
        dialog.connect_closed(move |_| {
            stx.close();
        });

        content.append(&places_group);
        content.append(&search_entry);
        content.append(&search_status);
        content.append(&results_list);

        // Instrument preferences
        let pref_group = adw::PreferencesGroup::builder().title("Instrument").build();

        let units_row = adw::SwitchRow::builder()
            .title("Metric units")
            .subtitle("°C, km/h, mm/h (off uses °F, mph, in/h)")
            .active(st_snap.units.metric)
            .build();
        {
            let ui = self.clone();
            units_row.connect_active_notify(move |r| {
                {
                    let mut st = ui.settings.borrow_mut();
                    st.units = Units {
                        metric: r.is_active(),
                    };
                    st.save();
                }
                ui.render();
            });
        }
        pref_group.add(&units_row);

        let clock_row = adw::SwitchRow::builder()
            .title("24-hour time")
            .subtitle("15:30 (off uses 3:30pm)")
            .active(!st_snap.is_twelve_hour())
            .build();
        {
            let ui = self.clone();
            clock_row.connect_active_notify(move |r| {
                {
                    let mut st = ui.settings.borrow_mut();
                    st.twelve_hour = Some(!r.is_active());
                    st.save();
                }
                set_twelve_hour(!r.is_active());
                ui.render();
            });
        }
        pref_group.add(&clock_row);

        let band_row = adw::SwitchRow::builder()
            .title("Wide uncertainty band (80%)")
            .subtitle("On: 8 in 10 runs (p10–p90). Off: 5 in 10 runs (p25–p75)")
            .active(st_snap.band == BandWidth::Wide80)
            .build();
        {
            let ui = self.clone();
            band_row.connect_active_notify(move |r| {
                {
                    let mut st = ui.settings.borrow_mut();
                    st.band = if r.is_active() {
                        BandWidth::Wide80
                    } else {
                        BandWidth::Narrow50
                    };
                    st.save();
                }
                ui.render();
            });
        }
        pref_group.add(&band_row);

        let notif_row = adw::SwitchRow::builder()
            .title("Moderate and severe alerts")
            .subtitle(self.alert_check_note())
            .active(st_snap.alert_notifications)
            .build();
        {
            let ui = self.clone();
            notif_row.connect_active_notify(move |r| {
                let mut st = ui.settings.borrow_mut();
                st.alert_notifications = r.is_active();
                st.save();
            });
        }
        pref_group.add(&notif_row);
        content.append(&pref_group);

        // Provenance
        let source_text = self
            .bundle
            .borrow()
            .as_ref()
            .map(|b| {
                let aqi_note = b
                    .hours
                    .first()
                    .and_then(|h| h.aqi_us)
                    .map(|a| format!("  Current AQI {a} ({})", aqi_category(a)))
                    .unwrap_or_default();
                format!("{}{aqi_note}", b.model_summary)
            })
            .unwrap_or_else(|| "NWS + Open-Meteo Ensemble + IEM NEXRAD".into());
        let src_group = adw::PreferencesGroup::builder().title("Sources").build();
        let src_row = adw::ActionRow::builder()
            .title("Forecast and observations")
            .subtitle(glib::markup_escape_text(&source_text))
            .build();
        src_group.add(&src_row);
        content.append(&src_group);
        content.append(
            &gtk::Label::builder()
                .label(CREDITS)
                .use_markup(true)
                .wrap(true)
                .xalign(0.0)
                .css_classes(["credits"])
                .build(),
        );

        let scroll = gtk::ScrolledWindow::builder()
            .child(&content)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&scroll));
        dialog.set_child(Some(&toolbar));
        dialog.present(Some(&self.window));
    }
}

/// Runs `f` with the window's state if the window is still open.
fn with(weak: &std::rc::Weak<Ui>, f: impl FnOnce(&Rc<Ui>)) {
    if let Some(ui) = weak.upgrade() {
        f(&ui);
    }
}

/// A temperature reading, or a dash when the provider left it out.
fn degrees(celsius: Option<f64>, units: Units) -> String {
    celsius.map_or("—".into(), |c| format!("{:.0}°", units.temp(c)))
}

/// Proves that closing the window frees it.
#[cfg(feature = "look")]
impl Drop for Ui {
    fn drop(&mut self) {
        if std::env::var_os("WEATHER_LOOK_CLOSE").is_some() {
            println!("window freed");
        }
    }
}

/// Lists ALL active/upcoming NWS alerts (not just the first one — C6), with proper multi-day dates and no pre-selection.
/// Reserve two lines in the label's font so selecting an hour cannot resize the graph.
fn header_text_slot(label: &gtk::Label, class: &str) -> gtk::Overlay {
    let measure = gtk::Label::builder()
        .label("\u{a0}\n\u{a0}")
        .css_classes([class])
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    let slot = gtk::Overlay::builder().child(&measure).build();
    slot.add_overlay(label);
    slot.set_clip_overlay(label, true);
    slot
}

/// Give portrait phone sheets the full window width while keeping desktop dialogs compact.
fn sheet_width(parent: &impl IsA<gtk::Widget>) -> i32 {
    let (width, height) = (parent.width(), parent.height());
    if (1..600).contains(&width) && width < height {
        width
    } else {
        360
    }
}

fn present_alerts_dialog(parent: &impl IsA<gtk::Widget>, alerts: &[Alert], offset: i32) {
    let title = if alerts.len() == 1 {
        alerts[0].event.clone()
    } else {
        format!("Weather alerts ({})", alerts.len())
    };
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(sheet_width(parent))
        .content_height(500)
        .build();

    let header = adw::HeaderBar::new();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .css_classes(["sheet-content"])
        .build();

    for alert in alerts {
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .css_classes(["alert-card"])
            .build();

        let headline = gtk::Label::builder()
            .label(&alert.headline)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["summary-label"])
            .build();
        let window_lbl = gtk::Label::builder()
            .label(format!(
                "{}  {}",
                format_alert_window(alert.onset, alert.ends, offset),
                alert.area
            ))
            .xalign(0.0)
            .wrap(true)
            .css_classes(["meta-label"])
            .build();
        let desc = gtk::Label::builder()
            .label(&alert.description)
            .xalign(0.0)
            .wrap(true)
            .build();

        card.append(&headline);
        card.append(&window_lbl);
        card.append(&desc);

        if let Some(inst) = &alert.instruction {
            let inst_hdr = gtk::Label::builder()
                .label("Precautionary actions")
                .xalign(0.0)
                .css_classes(["time-label"])
                .margin_top(4)
                .build();
            let inst_lbl = gtk::Label::builder().label(inst).xalign(0.0).wrap(true).build();
            card.append(&inst_hdr);
            card.append(&inst_lbl);
        }
        content.append(&card);
    }

    let scroll = gtk::ScrolledWindow::builder()
        .child(&content)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scroll));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}
