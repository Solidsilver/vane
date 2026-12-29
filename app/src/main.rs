//! Vane — a tool-grade weather instrument for Linux phones and desktops.
mod alert_sheet;
mod credits;
mod glyph;
mod location;
mod map_canvas;
mod map_draw;
#[cfg(feature = "look")]
mod map_fixture;
mod map_view;
mod map_wind;
mod notify;
mod range;
mod settings;
mod strip;

use adw::prelude::*;
use glyph::{Icon, Sky};
use gtk::{gdk, gio, glib};
use range::{Ask, RangeSheet};
use settings::Settings;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use strip::{Show, StripState, Touched, WeatherStrip};
use weather_core::cache::Cache;
use weather_core::model::{
    Alert, AlertSeverity, BandWidth, Lane, Place, Reach, Units, WeatherBundle, aqi_category,
    format_honest_temp, length_words,
};
use weather_core::time::{
    format_age, format_clock, format_day_clock, format_day_short, honest_time_label, local_day_index,
    now_unix, set_twelve_hour,
};

const APP_ID: &str = "io.github.solidsilver.Vane";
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
    /// The hour picked, or `None` for now.
    selected: Cell<Option<i64>>,
    reach: Cell<Reach>,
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
    now_btn: gtk::Button,
    refresh_btn: gtk::Button,
    /// Refresh, a spinner, or Now, all in one place.
    side: gtk::Stack,
    sky: gtk::DrawingArea,
    sky_shown: Rc<Cell<Option<(Sky, bool)>>>,
    summary_label: gtk::Label,
    meta_label: gtk::Label,
    alert_btn: gtk::Button,
    alert_label: gtk::Label,
    alert_when: gtk::Label,
    alert_more: gtk::Label,
    offline_box: gtk::Box,
    offline_label: gtk::Label,
    retry_btn: gtk::Button,
    reading_btns: Vec<(Lane, gtk::ToggleButton, gtk::Label, gtk::Label)>,
    strip: WeatherStrip,
    range_sheet: RangeSheet,
    range_btn: gtk::Button,
    range_label: gtk::Label,
    place_name: gtk::Label,
    place_sub: gtk::Label,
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
                settings.range = match sp.as_str() {
                    "2d" => 48,
                    "10d" => 240,
                    h => h.parse().unwrap_or(12),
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
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["meta-label"])
            .build();

        let alert_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let alert_when = gtk::Label::new(None);
        let alert_more = gtk::Label::builder()
            .css_classes(["alert-more"])
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        let alert_row = gtk::Box::new(gtk::Orientation::Horizontal, 9);
        alert_row.append(&Icon::Warning.image(19));
        alert_row.append(&alert_label);
        alert_row.append(&alert_when);
        alert_row.append(&alert_more);
        let alert_btn = gtk::Button::builder()
            .child(&alert_row)
            .css_classes(["alert-pill"])
            .visible(false)
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(2)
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
                .label(lane.name())
                .css_classes(["reading-title"])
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

        let scrub_slot: Rc<RefCell<std::rc::Weak<Ui>>> = Rc::default();
        let strip = {
            let scrub_slot = scrub_slot.clone();
            WeatherStrip::new(move |touched| with(&scrub_slot.borrow(), |ui| ui.touched(touched)))
        };

        let range_sheet = {
            let ui_slot = scrub_slot.clone();
            RangeSheet::new(move |ask| with(&ui_slot.borrow(), |ui| ui.range_asked(ask)))
        };

        // Dock: the place and how old its weather is, the graph's range, and the map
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

        // One spot beside the place: refresh, a spinner while it runs, and the way back to now
        let refresh_btn = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Refresh")
            .css_classes(["dock-side"])
            .build();
        refresh_btn.update_property(&[gtk::accessible::Property::Label("Refresh")]);
        let spinner = adw::Spinner::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .width_request(20)
            .height_request(20)
            .build();
        let busy = gtk::Box::builder().css_classes(["dock-side"]).build();
        spinner.set_hexpand(true);
        busy.append(&spinner);
        let now_btn = gtk::Button::builder()
            .label("Now")
            .tooltip_text("Back to now")
            .css_classes(["dock-side", "now"])
            .build();
        let side = gtk::Stack::builder()
            .hexpand(false)
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(120)
            .build();
        side.add_named(&refresh_btn, Some("refresh"));
        side.add_named(&busy, Some("busy"));
        side.add_named(&now_btn, Some("now"));
        let place_box = gtk::Box::builder().hexpand(true).build();
        place_box.append(&place_btn);
        place_box.append(&side);

        let range_label = gtk::Label::new(Some(&length_words(settings.range)));
        let range_row = gtk::Box::builder().spacing(7).halign(gtk::Align::Center).build();
        range_row.append(&range_label);
        range_row.append(&Icon::Up.image(15));
        let range_btn = gtk::Button::builder()
            .child(&range_row)
            .tooltip_text("Choose how much time the graph shows")
            .css_classes(["range-btn"])
            .build();

        let map_btn = gtk::Button::builder()
            .child(&Icon::Map.image(21))
            .tooltip_text("Map")
            .css_classes(["map-btn"])
            .build();
        map_btn.update_property(&[gtk::accessible::Property::Label("Map")]);

        let dock = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .css_classes(["dock"])
            .build();
        dock.append(&place_box);
        dock.append(&range_btn);
        dock.append(&map_btn);

        let words = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(1)
            .valign(gtk::Align::Center)
            .build();
        words.append(&time_label);
        words.append(&summary_label);
        words.append(&meta_label);
        // Room for a two-line summary at all times, so picking an hour never resizes the graph
        let room = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(1)
            .hexpand(true)
            .build();
        for (class, text) in [
            ("time-label", "\u{a0}"),
            ("summary-label", "\u{a0}\n\u{a0}"),
            ("meta-label", "\u{a0}"),
        ] {
            room.append(&unseen(class, text));
        }
        let words_slot = gtk::Overlay::builder().child(&room).build();
        words_slot.add_overlay(&words);
        words_slot.set_clip_overlay(&words, true);
        // As wide as two digits, so the text beside it stays put from 9° to 10° and from 28° to 31°
        let hero_slot = gtk::Overlay::builder().child(&unseen("hero-temp", "88°")).build();
        hero_slot.add_overlay(&hero_temp);
        hero_slot.set_measure_overlay(&hero_temp, true);

        let sky_shown: Rc<Cell<Option<(Sky, bool)>>> = Rc::default();
        let sky = gtk::DrawingArea::builder()
            .content_width(46)
            .content_height(46)
            .valign(gtk::Align::Center)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        {
            let shown = sky_shown.clone();
            sky.set_draw_func(move |_, cr, w, h| {
                if let Some((sky, day)) = shown.get() {
                    let dark = adw::StyleManager::default().is_dark();
                    sky.draw(cr, f64::from(w) / 2.0, f64::from(h) / 2.0, 44.0, day, dark);
                }
            });
        }

        let header = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(14)
            .css_classes(["weather-header"])
            .build();
        header.append(&hero_slot);
        header.append(&words_slot);
        header.append(&sky);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&header);
        root.append(&alert_btn);
        root.append(&offline_box);
        // The range sheet covers the readings and the end of the graph, never the dock
        let graph = gtk::Box::new(gtk::Orientation::Vertical, 0);
        graph.append(&strip.widget);
        graph.append(&readings_bar);
        let graph = gtk::Overlay::builder().child(&graph).vexpand(true).build();
        graph.add_overlay(&range_sheet.widget);
        root.append(&graph);
        root.append(&dock);
        // The map slides up over this as a page of its own
        let pages = gtk::Stack::builder().transition_duration(260).build();
        pages.add_child(&root);
        window.set_content(Some(&pages));

        let ui = Rc::new(Self {
            window: window.clone(),
            pages,
            reach: Cell::new(Reach::from_now(settings.range)),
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
            now_btn,
            refresh_btn,
            side,
            sky,
            sky_shown,
            summary_label,
            meta_label,
            alert_btn,
            alert_label,
            alert_when,
            alert_more,
            offline_box,
            offline_label,
            retry_btn,
            reading_btns,
            strip,
            range_sheet,
            range_btn,
            range_label,
            place_name,
            place_sub,
            tx,
        });
        *scrub_slot.borrow_mut() = Rc::downgrade(&ui);

        // The window's own handlers hold `ui` weakly. This is the one strong reference, let go when the
        // window closes.

        // Wire interactive events
        {
            let ui_cb = Rc::downgrade(&ui);
            ui.now_btn
                .connect_clicked(move |_| with(&ui_cb, |ui| ui.touched(Touched::Picked(None))));
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            ui.refresh_btn
                .connect_clicked(move |_| with(&ui_cb, |ui| ui.trigger_fetch()));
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
            ui.range_btn.connect_clicked(move |_| {
                with(&ui_cb, |ui| {
                    let open = !ui.range_sheet.is_open();
                    ui.range_sheet.open(open);
                })
            });
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            ui.range_sheet.widget.connect_reveal_child_notify(move |r| {
                with(&ui_cb, |ui| {
                    if r.reveals_child() {
                        ui.range_btn.add_css_class("open");
                    } else {
                        ui.range_btn.remove_css_class("open");
                    }
                })
            });
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            let keys = gtk::EventControllerKey::new();
            keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            keys.connect_key_pressed(move |_, key, _, _| match ui_cb.upgrade() {
                Some(ui) if key == gdk::Key::Escape && ui.range_sheet.is_open() => {
                    ui.range_sheet.open(false);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            });
            root.add_controller(keys);
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            place_btn.connect_clicked(move |_| with(&ui_cb, |ui| ui.open_places_sheet()));
        }
        {
            let ui_cb = Rc::downgrade(&ui);
            map_btn.connect_clicked(move |_| with(&ui_cb, |ui| ui.open_map(map_draw::Fill::None)));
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
                            ui.refresh_btn.set_sensitive(true);
                            ui.retry_btn.set_sensitive(true);
                            ui.retry_btn.set_label("Retry");
                            match *result {
                                Ok(bundle) => {
                                    *ui.offline_error.borrow_mut() = None;
                                    *ui.bundle.borrow_mut() = Some(Rc::new(bundle));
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
                let hour = ui
                    .bundle
                    .borrow()
                    .as_ref()
                    .and_then(|b| b.hours.get(idx).map(|h| h.ts));
                ui.selected.set(hour);
            }
            #[cfg(feature = "look")]
            {
                if let Some(start) = std::env::var("WEATHER_LOOK_START")
                    .ok()
                    .and_then(|s| s.parse().ok())
                {
                    ui.reach.set(Reach {
                        start,
                        ..ui.reach.get()
                    });
                }
                ui.fetching.set(std::env::var_os("WEATHER_LOOK_BUSY").is_some());
            }
            ui.render();

            if let Ok(sheet) = std::env::var("WEATHER_LOOK_SHEET") {
                let ui_cb = ui.clone();
                glib::idle_add_local_once(move || match sheet.as_str() {
                    "places" => ui_cb.open_places_sheet(),
                    "alert" => ui_cb.open_alert_sheet(),
                    "credits" => credits::present(&ui_cb.window),
                    "range" => ui_cb.range_sheet.open(true),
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
        self.reach.set(Reach {
            start: 0.0,
            ..self.reach.get()
        });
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

    /// How old the weather is, or that new weather is on its way, and which button sits beside it.
    fn show_status(&self) {
        let now = self.effective_now();
        let age = self
            .bundle
            .borrow()
            .as_ref()
            .map(|b| format_age(b.fetched_at, now));
        let busy = self.fetching.get();
        self.place_sub.set_label(match &age {
            _ if busy => "Updating…",
            Some(age) => age,
            None if self.offline_error.borrow().is_some() => "Offline",
            None => "",
        });
        if busy {
            self.place_sub.add_css_class("busy");
        } else {
            self.place_sub.remove_css_class("busy");
        }
        let elsewhere = age.is_some() && (self.selected.get().is_some() || self.reach.get().start > 0.0);
        self.side.set_visible_child_name(if elsewhere {
            "now"
        } else if busy {
            "busy"
        } else {
            "refresh"
        });
    }

    fn touched(&self, touched: Touched) {
        match touched {
            Touched::Picked(hour) => {
                self.range_sheet.open(false);
                self.selected.set(hour);
                let reach = self.reach.get();
                self.reach.set(match hour {
                    Some(ts) => {
                        // The keyboard can go past the end of the graph
                        let first = self
                            .bundle
                            .borrow()
                            .as_ref()
                            .and_then(|b| b.next_hours(self.effective_now(), 0).first().map(|h| h.ts));
                        first.map_or(reach, |f| reach.showing((ts - f) as f64 / 3600.0))
                    }
                    None => Reach { start: 0.0, ..reach },
                });
            }
            Touched::Restored(hour) => self.selected.set(hour),
            Touched::Moved(reach) => self.reach.set(reach),
            Touched::Settled(reach) => {
                self.reach.set(reach);
                self.save_range(reach.hours.round() as u32);
            }
        }
        self.render();
    }

    fn save_range(&self, hours: u32) {
        let mut st = self.settings.borrow_mut();
        if st.range != hours {
            st.range = hours;
            st.save();
        }
    }

    fn range_asked(&self, ask: Ask) {
        match ask {
            Ask::Length(hours) => {
                let reach = Reach {
                    hours: f64::from(hours),
                    ..self.reach.get()
                };
                self.reach.set(reach.moved(0.0));
                self.save_range(hours);
            }
            Ask::Keep(keep) => {
                let hours = Reach::nearest(self.reach.get().hours);
                let mut st = self.settings.borrow_mut();
                st.keep_range(hours, keep);
                st.save();
            }
            Ask::Show(show) => {
                let mut st = self.settings.borrow_mut();
                (st.show_daylight, st.show_clouds, st.show_band) = (show.daylight, show.clouds, show.band);
                st.save();
            }
        }
        self.render();
    }

    fn trigger_fetch(&self) {
        let gen_id = self.fetch_gen.get().wrapping_add(1);
        self.fetch_gen.set(gen_id);
        self.fetching.set(true);
        self.refresh_btn.set_sensitive(false);
        self.retry_btn.set_sensitive(false);
        self.retry_btn.set_label("…");

        let place = self.settings.borrow().active_place();
        let was_gps = place.is_gps;
        let tx = self.tx.clone();
        self.show_status();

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
            self.sky_shown.set(None);
            self.sky.queue_draw();
            self.strip.clear();
            for (lane, btn, title, val) in &self.reading_btns {
                title.set_label(lane.name());
                btn.set_active(*lane == st.lane);
                val.set_label("—");
                val.remove_css_class("aqi-warn");
            }
            self.show_alert_pill(&self.current_alerts(now));
            if let Some(err) = self.offline_error.borrow().as_ref() {
                self.summary_label.set_label("Could not load forecast");
                self.meta_label.set_label(err);
                self.offline_label.set_label(err);
                self.offline_box.set_visible(true);
            } else {
                self.summary_label.set_label("Loading forecast…");
                self.meta_label.set_label("");
                self.offline_box.set_visible(false);
            }
            self.show_status();
            self.show_range(&st, None);
            return;
        };

        // A picked hour that has passed gives way to now
        let picked = self.selected.get().and_then(|ts| bundle.hour_at(ts, now));
        let is_scrubbed = picked.is_some();
        if !is_scrubbed {
            self.selected.set(None);
        }
        let Some(slot) = picked.or_else(|| bundle.next_hours(now, 0).first()) else {
            return;
        };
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

        // A picked hour has its range spelled out below, so the number keeps one shape while dragging
        let temp_text = if expired {
            "—".into()
        } else if is_scrubbed {
            format!("{:.0}°", st.units.temp(mid_c))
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
        let words = match fresh_obs {
            _ if is_scrubbed || expired => None,
            Some(o) if !stale => Sky::reported(&o.condition),
            _ => None,
        };
        let sky = words.or_else(|| Sky::over(std::slice::from_ref(slot)));
        self.sky_shown
            .set(sky.filter(|_| !expired).map(|s| (s, slot.is_day)));
        self.sky.queue_draw();

        if is_scrubbed {
            self.summary_label.set_label(slot.condition_word());
            let (lo, hi) = slot.temp_band_c(st.band);
            self.meta_label.set_label(&format!(
                "Feels {} · likely {:.0}–{:.0}°",
                degrees(slot.feels_c, st.units),
                st.units.temp(lo),
                st.units.temp(hi),
            ));
        } else {
            self.summary_label.set_label(&bundle.next_change_summary(now));
            let feels = match fresh_obs {
                Some(o) if !stale => Some(o.feels_like_c.unwrap_or(o.temp_c)),
                _ => slot.feels_c,
            };
            self.meta_label.set_label(&if expired {
                String::new()
            } else {
                format!("Feels {}", degrees(feels, st.units))
            });
        }

        self.show_alert_pill(&self.current_alerts(now));

        // Honest status / offline / alerts-unavailable bar (C1)
        if let Some(err) = self.offline_error.borrow().as_ref() {
            // The dock says how old the weather is
            self.offline_label.set_label(err);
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
            title.set_label(lane.name());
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

        self.place_name.set_label(&bundle.place.name);
        self.show_status();
        self.show_range(&st, Some(&bundle));

        // Update strip canvas with zero bundle cloning (Rc::clone) (#16)
        self.strip.update(StripState {
            bundle,
            now_ts: now,
            units: st.units,
            band: st.band,
            reach: self.reach.get(),
            lane: st.lane,
            show: shown(&st),
            dark,
            selected: self.selected.get(),
        });
    }

    /// The range button, and its sheet while that is open.
    fn show_range(&self, st: &Settings, bundle: Option<&WeatherBundle>) {
        let reach = self.reach.get();
        let hours = Reach::nearest(reach.hours);
        self.range_label.set_label(&length_words(hours));
        let until = bundle
            .and_then(|b| {
                let (slice, _) = b.hours_in(self.effective_now(), reach);
                let name = |ts| {
                    let off = b.utc_offset_sec;
                    if local_day_index(ts, off) == local_day_index(self.effective_now(), off) {
                        format_clock(ts, off)
                    } else {
                        format_day_clock(ts, off)
                    }
                };
                let from = if reach.start == 0.0 {
                    "Now".into()
                } else {
                    name(slice.first()?.ts)
                };
                Some(format!("{from} to {}", name(slice.last()?.ts)))
            })
            .unwrap_or_default();
        self.range_sheet.update(hours, &until, &st.ranges, shown(st));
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
            let off = self
                .bundle
                .borrow()
                .as_ref()
                .map_or_else(device_utc_offset, |b| b.utc_offset_sec);
            self.alert_label.set_label(&first.event);
            self.alert_when
                .set_label(&alert_when(first, self.effective_now(), off));
            self.alert_more.set_label(&alerts.len().to_string());
            self.alert_btn
                .set_tooltip_text(Some(&format!("{} weather alerts", alerts.len())));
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
                        let now = fixed_now.unwrap_or_else(now_unix);
                        alert_sheet::present(&w, alerts, offset, now);
                    }
                }),
            },
        );
    }

    fn open_alert_sheet(&self) {
        #[cfg(feature = "look")]
        if let Ok(path) = std::env::var("WEATHER_LOOK_ALERTS") {
            // Real alerts, saved from NWS
            let text = std::fs::read_to_string(path).unwrap();
            let now = 1_798_580_640;
            let all =
                weather_core::nws::parse_alerts_geojson(&serde_json::from_str(&text).unwrap(), now).unwrap();
            alert_sheet::present(&self.window, &all, -8 * 3600, now);
            return;
        }
        let alerts = self.current_alerts(self.effective_now());
        if alerts.is_empty() {
            return;
        }
        let offset = self.bundle.borrow().as_ref().map(|b| b.utc_offset_sec);
        let offset = offset.unwrap_or_else(device_utc_offset);
        alert_sheet::present(&self.window, &alerts, offset, self.effective_now());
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
            .content_width(alert_sheet::sheet_width(&self.window))
            .content_height(560)
            .build();

        let header = adw::HeaderBar::new();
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
        if let Some(b) = self.bundle.borrow().as_ref()
            && let Some(o) = &b.observation
        {
            src_group.add(
                &adw::ActionRow::builder()
                    .title(format!(
                        "Measured {}",
                        format_clock(o.observed_at, b.utc_offset_sec)
                    ))
                    .subtitle(glib::markup_escape_text(&format!(
                        "{} ({})",
                        o.station_name, o.station_id
                    )))
                    .build(),
            );
        }
        content.append(&src_group);
        content.append(&credits::group());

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

/// Takes up the room of `text` in the font of `class`, without showing or saying it.
fn unseen(class: &str, text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .opacity(0.0)
        .css_classes([class, "unseen"])
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build()
}

fn shown(st: &Settings) -> Show {
    Show {
        daylight: st.show_daylight,
        clouds: st.show_clouds,
        band: st.show_band,
    }
}

/// `to 10pm`, `to Mon 28`, or `from 2am`.
fn alert_when(a: &Alert, now: i64, off: i32) -> String {
    let near = |ts: i64| {
        if local_day_index(ts, off) == local_day_index(now, off) {
            format_clock(ts, off)
        } else {
            format_day_short(ts, off)
        }
    };
    match a.ends {
        _ if now < a.onset => format!("from {}", near(a.onset)),
        Some(end) => format!("to {}", near(end)),
        None => String::new(),
    }
}
