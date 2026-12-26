//! Vane — a tool-grade weather instrument for Linux phones and desktops.
mod location;
mod map_canvas;
mod map_draw;
#[cfg(feature = "look")]
mod map_fixture;
mod map_view;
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
use weather_core::time::{format_age, format_alert_window, format_hhmm, honest_time_label, now_unix};

const APP_ID: &str = "mobi.wilson.Vane";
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
        .resource_base_path("/mobi/wilson/Vane")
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
/// Marks each alert seen ONLY after desktop notification delivery succeeds (C3, #6, #13).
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
    let mut all_ok = true;
    for (place, alert) in weather_core::unseen_alerts(&places, &cache, AlertSeverity::Moderate) {
        match notify::send_alert_notification(&place, &alert) {
            Ok(()) => cache.mark_alert_seen(&alert.id),
            Err(e) => {
                eprintln!("vane notify failed for {}: {e}", alert.id);
                all_ok = false;
            }
        }
    }
    all_ok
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
    provider.load_from_resource("/mobi/wilson/Vane/style.css");
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

enum WorkerMsg {
    Fetched {
        gen_id: u64,
        place_id: String,
        result: Box<Result<WeatherBundle, String>>,
    },
    GpsFix {
        auto_select: bool,
        result: Result<Place, String>,
    },
}

struct Ui {
    window: adw::ApplicationWindow,
    settings: RefCell<Settings>,
    bundle: RefCell<Option<Rc<WeatherBundle>>>,
    selected: Cell<Option<usize>>,
    offline_error: RefCell<Option<String>>,
    gps_status: RefCell<Option<String>>,
    fetch_gen: Cell<u64>,
    fetching: Cell<bool>,
    fixed_now: Cell<Option<i64>>,

    hero_temp: gtk::Label,
    time_label: gtk::Label,
    now_pill: gtk::Button,
    summary_label: gtk::Label,
    meta_label: gtk::Label,
    alert_btn: gtk::Button,
    alert_label: gtk::Label,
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
            .css_classes(["time-label"])
            .build();
        let now_pill = gtk::Button::builder()
            .label("Now")
            .css_classes(["now-pill"])
            .visible(false)
            .build();
        let summary_label = gtk::Label::builder()
            .label("Loading forecast…")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["summary-label"])
            .build();
        let meta_label = gtk::Label::builder()
            .label("")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["meta-label"])
            .build();

        let alert_label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let alert_btn = gtk::Button::builder()
            .child(&alert_label)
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

        let scrub_slot: Rc<RefCell<Option<Rc<Ui>>>> = Rc::new(RefCell::new(None));
        let strip = {
            let scrub_slot = scrub_slot.clone();
            WeatherStrip::new(move |idx| {
                if let Some(ui) = scrub_slot.borrow().as_ref() {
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
            .tooltip_text("Radar, satellite, smoke, and wind map")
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

        let time_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        time_row.append(&time_label);
        time_row.append(&now_pill);

        let header_right = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        header_right.append(&time_row);
        header_right.append(&summary_label);
        header_right.append(&meta_label);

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
        window.set_content(Some(&root));

        let ui = Rc::new(Self {
            window: window.clone(),
            settings: RefCell::new(settings),
            bundle: RefCell::new(None),
            selected: Cell::new(None),
            offline_error: RefCell::new(None),
            gps_status: RefCell::new(None),
            fetch_gen: Cell::new(0),
            fetching: Cell::new(false),
            fixed_now: Cell::new(None),
            hero_temp,
            time_label,
            now_pill,
            summary_label,
            meta_label,
            alert_btn,
            alert_label,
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
        *scrub_slot.borrow_mut() = Some(ui.clone());

        // Wire interactive events
        {
            let ui_cb = ui.clone();
            ui.now_pill.connect_clicked(move |_| {
                ui_cb.selected.set(None);
                ui_cb.render();
            });
        }
        {
            let ui_cb = ui.clone();
            ui.retry_btn.connect_clicked(move |_| ui_cb.trigger_fetch());
        }
        for (lane, btn, _, _) in &ui.reading_btns {
            let lane = *lane;
            let ui_cb = ui.clone();
            btn.connect_toggled(move |b| {
                if b.is_active() {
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
            let ui_cb = ui.clone();
            ui.span_group.connect_active_notify(move |tg| {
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
            let ui_cb = ui.clone();
            place_btn.connect_clicked(move |_| ui_cb.open_places_sheet());
        }
        {
            let ui_cb = ui.clone();
            radar_btn.connect_clicked(move |_| {
                ui_cb.open_map(map_draw::Layer::Radar);
            });
        }
        {
            let ui_cb = ui.clone();
            ui.alert_btn.connect_clicked(move |_| ui_cb.open_alert_sheet());
        }

        // Theme listener
        ui.apply_theme_class();
        {
            let ui_cb = ui.clone();
            adw::StyleManager::default().connect_dark_notify(move |_| {
                ui_cb.apply_theme_class();
                ui_cb.render();
            });
        }

        // Auto-refresh on window focus if data is > 10 minutes old (C5)
        {
            let ui_cb = ui.clone();
            window.connect_is_active_notify(move |win| {
                if win.is_active() && ui_cb.fixed_now.get().is_none() {
                    ui_cb.maybe_refresh_if_aging(600);
                }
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

        // Receive worker results (generation-checked so switching places never races — C4)
        {
            let ui_cb = ui.clone();
            glib::spawn_future_local(async move {
                while let Ok(msg) = rx.recv().await {
                    match msg {
                        WorkerMsg::Fetched {
                            gen_id,
                            place_id,
                            result,
                        } => {
                            if gen_id != ui_cb.fetch_gen.get()
                                || place_id != ui_cb.settings.borrow().active_place().id
                            {
                                continue;
                            }
                            ui_cb.fetching.set(false);
                            ui_cb.retry_btn.set_sensitive(true);
                            ui_cb.retry_btn.set_label("Retry");
                            match *result {
                                Ok(bundle) => {
                                    *ui_cb.offline_error.borrow_mut() = None;
                                    *ui_cb.bundle.borrow_mut() = Some(Rc::new(bundle));
                                    ui_cb.selected.set(None);
                                    ui_cb.render();
                                }
                                Err(err) => {
                                    *ui_cb.offline_error.borrow_mut() = Some(err);
                                    ui_cb.render();
                                }
                            }
                        }
                        WorkerMsg::GpsFix { auto_select, result } => match result {
                            Ok(place) => {
                                *ui_cb.gps_status.borrow_mut() = None;
                                let should_load = {
                                    let mut st = ui_cb.settings.borrow_mut();
                                    if !st.use_gps {
                                        false
                                    } else {
                                        st.upsert_place(place.clone());
                                        // Only switch active city if user explicitly turned GPS on or already selected GPS (#12)
                                        let switch = auto_select || st.active_place_id == place.id;
                                        if switch {
                                            st.active_place_id = place.id.clone();
                                        }
                                        st.save();
                                        switch
                                    }
                                };
                                if should_load {
                                    ui_cb.load_cached_then_fetch();
                                }
                            }
                            Err(e) => {
                                *ui_cb.gps_status.borrow_mut() = Some(e);
                            }
                        },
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
                        ui_cb.open_map(map_view::look::layer(&layer));
                    }
                    _ => {}
                });
            }
        } else {
            ui.load_cached_then_fetch();
            if ui.settings.borrow().use_gps {
                ui.trigger_gps(false);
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
        if let Ok(cache) = Cache::open_default()
            && let Ok(Some(cached)) = cache.get_bundle(&place.id)
        {
            *self.bundle.borrow_mut() = Some(Rc::new(cached));
        } else {
            // Clear old city's bundle so switching places never leaves the wrong city on screen (C4)
            *self.bundle.borrow_mut() = None;
        }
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
        let place_id = place.id.clone();
        let tx = self.tx.clone();
        self.place_sub.set_label("Updating…");

        std::thread::spawn(move || {
            let cache = Cache::open_default().ok();
            let res = weather_core::fetch_weather(&place, cache.as_ref());
            let _ = tx.send_blocking(WorkerMsg::Fetched {
                gen_id,
                place_id,
                result: Box::new(res),
            });
        });
    }

    fn trigger_gps(&self, auto_select: bool) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = location::fetch_gps_place();
            let _ = tx.send_blocking(WorkerMsg::GpsFix { auto_select, result });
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
            self.alert_btn.set_visible(false);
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
                let (lo, hi) = slot.temp_band_c(st.band);
                (slot.temp_c, lo, hi, stale)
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
        self.now_pill.set_visible(is_scrubbed);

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
                    format_hhmm(obs.observed_at, bundle.utc_offset_sec),
                    obs.station_id
                )
            } else {
                format!(
                    "{}, feels {:.0}°  Dew point {:.0}°",
                    slot.condition_word(),
                    st.units.temp(slot.feels_c),
                    st.units.temp(slot.dew_point_c)
                )
            };
            self.meta_label.set_label(&meta);
        } else {
            let cond = slot.condition_word();
            let p_str = if slot.precip_mm >= 0.05 {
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
                "Feels {:.0}°  Range {:.0}–{:.0}°  Dew {:.0}°",
                st.units.temp(slot.feels_c),
                st.units.temp(b_lo),
                st.units.temp(b_hi),
                st.units.temp(slot.dew_point_c)
            ));
        }

        // Unexpired alerts only, sorted by active-now / severity / onset, with "+N more" (C6)
        let valid_alerts = bundle.valid_alerts(now);
        if let Some(primary) = valid_alerts.first() {
            let extra = valid_alerts.len().saturating_sub(1);
            let pill_text = if extra > 0 {
                format!("{} (+{extra} more)", primary.headline)
            } else {
                primary.headline.clone()
            };
            self.alert_label.set_label(&pill_text);
            self.alert_btn.set_visible(true);
        } else {
            self.alert_btn.set_visible(false);
        }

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
                .map(|t| format_hhmm(t, bundle.utc_offset_sec))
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
                Lane::Precip => val.set_label(&st.units.format_precip_rate(slot.precip_mm)),
                Lane::Wind => val.set_label(&format!(
                    "{} {:.0}",
                    slot.wind_cardinal(),
                    st.units.wind(slot.wind_kmh)
                )),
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

        // Conditional 90-min precip micro-bar (suppressed when scrubbed or stale)
        self.imminent_bar.update(
            if !is_scrubbed {
                bundle.imminent_precip(now)
            } else {
                None
            },
            dark,
        );

        // Bottom dock city + clear status
        self.place_name.set_label(&bundle.place.name);
        self.place_sub.set_label(&if stale {
            format!("Stale {}", format_age(bundle.fetched_at, now))
        } else {
            format!(
                "Updated {}",
                format_hhmm(bundle.fetched_at, bundle.utc_offset_sec)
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

    fn open_map(&self, layer: map_draw::Layer) {
        let offset = self
            .bundle
            .borrow()
            .as_ref()
            .map(|b| b.utc_offset_sec)
            .unwrap_or(-8 * 3600);
        let window = self.window.downgrade();
        let fixed_now = self.fixed_now.get();
        // A look build can also show the map with live data, for checking the real services
        #[cfg(feature = "look")]
        let fixed_now = fixed_now.filter(|_| std::env::var_os("WEATHER_LOOK_LIVE").is_none());
        map_view::present_map_dialog(
            &self.window,
            map_view::MapOptions {
                place: self.settings.borrow().active_place(),
                utc_offset_sec: offset,
                units: self.settings.borrow().units,
                fixed_now,
                layer,
                show_alerts: Box::new(move |alerts| {
                    if let Some(w) = window.upgrade() {
                        present_alerts_dialog(&w, alerts, offset);
                    }
                }),
            },
        );
    }

    fn open_alert_sheet(&self) {
        let borrow = self.bundle.borrow();
        let Some(bundle) = borrow.as_ref() else { return };
        let now = self.effective_now();
        let alerts: Vec<Alert> = bundle.valid_alerts(now).into_iter().cloned().collect();
        if alerts.is_empty() {
            return;
        }
        present_alerts_dialog(&self.window, &alerts, bundle.utc_offset_sec);
    }

    fn open_places_sheet(self: &Rc<Self>) {
        let dialog = adw::Dialog::builder()
            .title("Places & settings")
            .content_width(360)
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

        let gps_subtitle = self
            .gps_status
            .borrow()
            .as_ref()
            .map(|e| format!("Neighborhood accuracy (rounded) — {e}"))
            .unwrap_or_else(|| "Neighborhood accuracy (rounded to ~1 km)".into());
        let gps_row = adw::SwitchRow::builder()
            .title("Current location (GPS)")
            .subtitle(gps_subtitle)
            .active(self.settings.borrow().use_gps)
            .build();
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
                    ui.trigger_gps(true);
                } else if switched_away {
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
                {
                    let mut st = ui.settings.borrow_mut();
                    st.active_place_id = pid.clone();
                    st.save();
                }
                if let Some(d) = dlg_weak.upgrade() {
                    d.close();
                }
                ui.load_cached_then_fetch();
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

        let (stx, srx) = async_channel::unbounded::<Result<Vec<Place>, String>>();
        {
            let results_weak = results_list.downgrade();
            let status_weak = search_status.downgrade();
            let ui = self.clone();
            let dlg_weak = dialog.downgrade();
            glib::spawn_future_local(async move {
                while let Ok(res) = srx.recv().await {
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
                                    {
                                        let mut st = ui.settings.borrow_mut();
                                        st.active_place_id = place.id.clone();
                                        st.upsert_place(place.clone());
                                        st.save();
                                    }
                                    if let Some(d) = dlg_weak.upgrade() {
                                        d.close();
                                    }
                                    ui.load_cached_then_fetch();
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
                let stx = stx.clone();
                std::thread::spawn(move || {
                    let res = weather_core::open_meteo::search_places(&q);
                    let _ = stx.send_blocking(res);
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
            .subtitle("Checked every 15 min; best-effort during suspend, catches up on wake")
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
            .subtitle(source_text)
            .build();
        src_group.add(&src_row);
        content.append(&src_group);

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

/// Lists ALL active/upcoming NWS alerts (not just the first one — C6), with proper multi-day dates and no pre-selection.
fn present_alerts_dialog(parent: &impl IsA<gtk::Widget>, alerts: &[Alert], offset: i32) {
    let title = if alerts.len() == 1 {
        alerts[0].event.clone()
    } else {
        format!("Weather alerts ({})", alerts.len())
    };
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(360)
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
