//! The Map dialog: pan, zoom, and tap over radar, satellite, smoke, and wind, with NWS hazard areas on top.
//!
//! Ownership: the receive loop holds the only lasting `Rc<MapView>`. Closing the dialog closes the
//! channels, which ends the loop and frees the view, its workers, and every texture. All signal
//! handlers and timers hold weak references.
use crate::map_canvas::MapCanvas;
use crate::map_draw::{self as draw, Layer, Scene};
use adw::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use weather_core::cache::Cache;
use weather_core::imagery::{self, Goes, Latest, RADAR_FRAMES, RadarSector};
use weather_core::map::{Bounds, DEFAULT_ZOOM, TileSpot, Viewport};
use weather_core::model::{Alert, Place, Units, deg_to_cardinal};
use weather_core::overlays::{self, MapAlert, MapAlerts, Smoke, WindGrid};
use weather_core::time::{format_age, format_day_short, format_hhmm, now_unix};

const WORKERS: usize = 3;
/// The overlay is drawn this much larger than the map, so short pans need no redraw.
const MARGIN: f64 = 64.0;
const RADAR_ALPHA: u32 = 220;

/// Opens the alert details dialog.
pub type ShowAlerts = Box<dyn Fn(&[Alert])>;

pub struct MapOptions {
    pub place: Place,
    pub utc_offset_sec: i32,
    pub units: Units,
    /// Set for screenshot checks, which also replaces every request with fixtures.
    pub fixed_now: Option<i64>,
    pub layer: Layer,
    pub show_alerts: ShowAlerts,
}

/// Work for a background thread. Everything that waits on disk, network, or decoding goes through here.
#[derive(Clone)]
enum Job {
    Base {
        z: u8,
        x: u32,
        y: u32,
        dark: bool,
        scale: i32,
    },
    Tile {
        key: String,
        cache_key: String,
        url: String,
        #[cfg_attr(not(feature = "look"), allow(dead_code))]
        spot: (u8, u32, u32),
        kind: TileKind,
    },
    RadarTime(RadarSector),
    SatelliteTime(Goes),
    Alerts(Bounds, f64),
    Smoke,
    Wind(Viewport),
    Details(Vec<MapAlert>),
}

#[derive(Clone, Copy)]
enum TileKind {
    /// Fixture tiles need the frame time.
    #[cfg_attr(not(feature = "look"), allow(dead_code))]
    Radar {
        ts: i64,
    },
    Satellite {
        dark: bool,
    },
}

impl Job {
    fn key(&self) -> String {
        match self {
            Self::Base { z, x, y, dark, scale } => base_key(*z, *x, *y, *dark, *scale),
            Self::Tile { key, .. } => key.clone(),
            Self::RadarTime(_) => "radar-time".into(),
            Self::SatelliteTime(_) => "satellite-time".into(),
            Self::Alerts(..) => "alerts".into(),
            Self::Smoke => "smoke".into(),
            Self::Wind(_) => "wind".into(),
            Self::Details(_) => "details".into(),
        }
    }
}

struct Pixels {
    data: Vec<u8>,
    w: i32,
    h: i32,
    stride: usize,
    /// One reading per pixel, for tap readouts.
    values: Option<Vec<u8>>,
}

enum Done {
    Pixels(Pixels),
    RadarTime(RadarSector, Latest),
    SatelliteTime(Goes, Latest),
    Alerts(MapAlerts),
    Smoke(Smoke),
    Wind(Viewport, WindGrid),
    Details(Vec<Alert>),
}

struct Tile {
    texture: gdk::MemoryTexture,
    values: Option<Vec<u8>>,
    used: Cell<u64>,
}

/// A data feed: its newest value, the last error, and when it was last asked.
struct Feed<T> {
    value: Option<T>,
    error: Option<String>,
    asked: Option<Instant>,
}

impl<T> Default for Feed<T> {
    fn default() -> Self {
        Self {
            value: None,
            error: None,
            asked: None,
        }
    }
}

impl<T> Feed<T> {
    /// Due when never asked, older than `fresh` seconds, or 10 s after a failure.
    fn due(&self, fresh: u64) -> bool {
        let wait = if self.error.is_some() { 10 } else { fresh };
        self.asked.is_none_or(|t| t.elapsed().as_secs() >= wait)
    }

    /// Drops a value for another region, so its imagery is never shown under this region's name, and
    /// makes the feed due at once.
    fn keep_if(&mut self, right: impl Fn(&T) -> bool) {
        if self.value.as_ref().is_some_and(|v| !right(v)) {
            *self = Self::default();
        }
    }

    fn set(&mut self, value: T, error: Option<String>) {
        self.value = Some(value);
        self.error = error;
    }
}

struct Overlay {
    texture: gdk::MemoryTexture,
    view: Viewport,
    /// When the next drawn alert expires, so its outline goes even if the map stays still.
    until: Option<i64>,
}

struct Widgets {
    canvas: MapCanvas,
    side: gtk::Box,
    layers: adw::ToggleGroup,
    alerts_btn: gtk::ToggleButton,
    play: gtk::Button,
    slider: gtk::Scale,
    caption: gtk::Label,
    time: gtk::Label,
    legend: gtk::DrawingArea,
    credit: gtk::Label,
    status: gtk::Box,
    status_text: gtk::Label,
    retry: gtk::Button,
    card: gtk::Box,
    card_place: gtk::Label,
    card_reading: gtk::Label,
}

struct MapView {
    opts: MapOptions,
    ui: Widgets,
    jobs: async_channel::Sender<Job>,
    view: Cell<Viewport>,
    layer: Cell<Layer>,
    dark: Cell<bool>,
    /// A finger, fling, or zoom animation is in progress.
    moving: Cell<bool>,
    animation: RefCell<Option<adw::TimedAnimation>>,
    pin: Cell<Option<(f64, f64)>>,

    tiles: RefCell<HashMap<String, Tile>>,
    clock: Cell<u64>,
    queue: RefCell<VecDeque<Job>>,
    in_flight: RefCell<HashSet<String>>,
    /// Attempts so far and when to try again.
    failed: RefCell<HashMap<String, (u32, Instant)>>,
    overlay: RefCell<Option<Overlay>>,
    overlay_dirty: Cell<bool>,

    radar: RefCell<Feed<(RadarSector, Latest)>>,
    satellite: RefCell<Feed<(Goes, Latest)>>,
    alerts: RefCell<Feed<MapAlerts>>,
    smoke: RefCell<Feed<Smoke>>,
    wind: RefCell<Feed<(Viewport, WindGrid)>>,

    frame: Cell<usize>,
    /// The user is scrubbing or playing, so neighbouring frames are worth fetching.
    looping: Cell<bool>,
    playing: RefCell<Option<glib::SourceId>>,
    hold: Cell<u32>,
    ticker: RefCell<Option<glib::SourceId>>,
    theme: RefCell<Option<glib::SignalHandlerId>>,
}

fn base_key(z: u8, x: u32, y: u32, dark: bool, scale: i32) -> String {
    format!("base:{dark}:{scale}:{z}:{x}:{y}")
}

fn icon_button(icon: &str, label: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(label)
        .css_classes(["touch-icon"])
        .build();
    b.update_property(&[gtk::accessible::Property::Label(label)]);
    b
}

fn label(css: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .xalign(0.0)
        .css_classes(css.to_vec())
        .build()
}

pub fn present_map_dialog(parent: &impl IsA<gtk::Widget>, opts: MapOptions) {
    let (pw, ph) = (parent.as_ref().width(), parent.as_ref().height());
    let dialog = adw::Dialog::builder()
        .title(opts.place.display_title())
        .content_width((pw - 48).clamp(360, 1100))
        .content_height((ph - 40).clamp(420, 900))
        .build();

    let alerts_btn = gtk::ToggleButton::builder()
        .label("Alerts")
        .active(true)
        .tooltip_text("Show NWS warnings, watches, and advisories")
        .css_classes(["map-alerts"])
        .build();
    let header = adw::HeaderBar::new();
    header.pack_start(&alerts_btn);

    let canvas = MapCanvas::new();
    canvas.update_property(&[gtk::accessible::Property::Label("Weather map")]);
    let zoom_in = icon_button("list-add-symbolic", "Zoom in");
    let zoom_out = icon_button("list-remove-symbolic", "Zoom out");
    let recenter = icon_button("find-location-symbolic", &format!("Back to {}", opts.place.name));
    let side = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .halign(gtk::Align::End)
        .valign(gtk::Align::Start)
        .margin_top(10)
        .margin_end(10)
        .css_classes(["map-side"])
        .build();
    for b in [&zoom_in, &zoom_out, &recenter] {
        side.append(b);
    }

    let status_text = label(&[]);
    status_text.set_wrap(true);
    status_text.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
    let retry = gtk::Button::builder()
        .label("Retry")
        .css_classes(["map-retry"])
        .build();
    let status = gtk::Box::builder()
        .spacing(6)
        .halign(gtk::Align::Start)
        .valign(gtk::Align::Start)
        .margin_top(10)
        .margin_start(10)
        .margin_end(66)
        .css_classes(["map-card"])
        .visible(false)
        .build();
    status.append(&status_text);
    status.append(&retry);

    let card_place = label(&["meta-label"]);
    let card_reading = label(&["summary-label"]);
    card_reading.set_wrap(true);
    let card_text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    card_text.append(&card_reading);
    card_text.append(&card_place);
    let clear = icon_button("window-close-symbolic", "Clear point");
    clear.add_css_class("flat");
    let card = gtk::Box::builder()
        .spacing(8)
        .valign(gtk::Align::End)
        .halign(gtk::Align::Start)
        .margin_start(10)
        .margin_end(10)
        .margin_bottom(10)
        .css_classes(["map-card"])
        .visible(false)
        .build();
    card.append(&card_text);
    card.append(&clear);

    let map = gtk::Overlay::builder().child(&canvas).vexpand(true).build();
    for w in [
        side.upcast_ref::<gtk::Widget>(),
        status.upcast_ref(),
        card.upcast_ref(),
    ] {
        map.add_overlay(w);
    }

    let layers = adw::ToggleGroup::builder()
        .homogeneous(true)
        .css_classes(["map-layers"])
        .build();
    for l in Layer::ALL {
        layers.add(adw::Toggle::builder().label(l.label()).name(l.label()).build());
    }
    layers.set_active_name(Some(opts.layer.label()));

    let play = icon_button("media-playback-start-symbolic", "Play the last two hours");
    play.set_valign(gtk::Align::Center);
    let slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, (RADAR_FRAMES - 1) as f64, 1.0);
    slider.set_hexpand(true);
    slider.set_draw_value(false);
    slider.set_value((RADAR_FRAMES - 1) as f64);
    slider.update_property(&[gtk::accessible::Property::Label("Radar time")]);
    let caption = label(&["map-caption"]);
    caption.set_hexpand(true);
    caption.set_wrap(true);
    let time = gtk::Label::builder()
        .xalign(1.0)
        .css_classes(["radar-time-label"])
        .build();
    let controls = gtk::Box::builder()
        .spacing(8)
        .css_classes(["map-controls"])
        .build();
    controls.append(&play);
    controls.append(&slider);
    controls.append(&caption);
    controls.append(&time);

    let legend = gtk::DrawingArea::builder()
        .content_height(28)
        .hexpand(true)
        .margin_start(14)
        .margin_end(14)
        .build();
    let credit = label(&["map-credit"]);
    credit.set_wrap(true);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&map);
    body.append(&layers);
    body.append(&controls);
    body.append(&legend);
    body.append(&credit);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let (job_tx, job_rx) = async_channel::unbounded::<Job>();
    let (done_tx, done_rx) = async_channel::unbounded::<(String, Result<Done, String>)>();
    let fixed_now = opts.fixed_now;
    for _ in 0..WORKERS {
        let (rx, tx) = (job_rx.clone(), done_tx.clone());
        std::thread::spawn(move || {
            let cache = if fixed_now.is_some() {
                None
            } else {
                Cache::open_default().ok()
            };
            while let Ok(job) = rx.recv_blocking() {
                let result = run(&job, cache.as_ref(), fixed_now);
                if tx.send_blocking((job.key(), result)).is_err() {
                    break;
                }
            }
        });
    }
    drop(done_tx);

    let view = Viewport::new(opts.place.lat, opts.place.lon, DEFAULT_ZOOM, 360.0, 400.0);
    let layer = opts.layer;
    let map = Rc::new(MapView {
        opts,
        ui: Widgets {
            canvas,
            side,
            layers,
            alerts_btn,
            play,
            slider,
            caption,
            time,
            legend,
            credit,
            status,
            status_text,
            retry,
            card,
            card_place,
            card_reading,
        },
        jobs: job_tx,
        view: Cell::new(view),
        layer: Cell::new(layer),
        dark: Cell::new(adw::StyleManager::default().is_dark()),
        moving: Cell::new(false),
        animation: RefCell::new(None),
        pin: Cell::new(None),
        tiles: RefCell::default(),
        clock: Cell::new(0),
        queue: RefCell::default(),
        in_flight: RefCell::default(),
        failed: RefCell::default(),
        overlay: RefCell::new(None),
        overlay_dirty: Cell::new(true),
        radar: RefCell::default(),
        satellite: RefCell::default(),
        alerts: RefCell::default(),
        smoke: RefCell::default(),
        wind: RefCell::default(),
        frame: Cell::new(RADAR_FRAMES - 1),
        looping: Cell::new(false),
        playing: RefCell::new(None),
        hold: Cell::new(0),
        ticker: RefCell::new(None),
        theme: RefCell::new(None),
    });
    map.connect(&dialog, &zoom_in, &zoom_out, &recenter, &clear);
    // A slow request must not keep a closed map in memory
    let results = done_rx.clone();
    dialog.connect_closed(move |_| {
        results.close();
    });
    map.sync_layer();

    #[cfg(feature = "look")]
    look::script(&map, &dialog);

    glib::spawn_future_local(async move {
        while let Ok((key, result)) = done_rx.recv().await {
            map.finish(&key, result);
            // Take everything that is ready before redrawing once
            while let Ok((key, result)) = done_rx.try_recv() {
                map.finish(&key, result);
            }
            map.refresh();
        }
    });
    dialog.present(Some(parent));
}

/// Runs one job on a worker thread.
fn run(job: &Job, cache: Option<&Cache>, fixed_now: Option<i64>) -> Result<Done, String> {
    #[cfg(feature = "look")]
    if let Some(now) = fixed_now
        && let Some(done) = fixture(job, now)
    {
        return Ok(done);
    }
    let _ = fixed_now;
    match job {
        Job::Base { z, x, y, dark, scale } => {
            let (data, w, h, stride) =
                draw::base_tile(*z, *x, *y, *dark, f64::from(*scale)).ok_or("Could not draw the base map")?;
            Ok(Done::Pixels(Pixels {
                data,
                w,
                h,
                stride,
                values: None,
            }))
        }
        Job::Tile {
            cache_key, url, kind, ..
        } => {
            let png = imagery::fetch_tile(cache, cache_key, url)?;
            let texture =
                gdk::Texture::from_bytes(&glib::Bytes::from_owned(png)).map_err(|e| e.to_string())?;
            let (w, h) = (texture.width(), texture.height());
            let mut data = vec![0; w as usize * h as usize * 4];
            texture.download(&mut data, w as usize * 4);
            if imagery::is_error_tile(&data) {
                if let Some(c) = cache {
                    c.delete_blob(cache_key);
                }
                return Err("Image not available".into());
            }
            Ok(Done::Pixels(finish_tile(data, w, h, *kind)))
        }
        Job::RadarTime(sector) => {
            // Once per opened layer is often enough to trim the store
            if let Some(c) = cache {
                c.prune_blobs(2500);
            }
            Ok(Done::RadarTime(
                *sector,
                imagery::fetch_radar_latest(cache, *sector)?,
            ))
        }
        Job::SatelliteTime(goes) => Ok(Done::SatelliteTime(
            *goes,
            imagery::fetch_satellite_latest(cache, *goes)?,
        )),
        Job::Alerts(bounds, zoom) => Ok(Done::Alerts(overlays::fetch_alerts(cache, *bounds, *zoom)?)),
        Job::Smoke => Ok(Done::Smoke(overlays::fetch_smoke(cache)?)),
        Job::Wind(view) => Ok(Done::Wind(
            *view,
            overlays::fetch_wind(cache, &overlays::grid_points(view))?,
        )),
        Job::Details(alerts) => Ok(Done::Details(
            alerts
                .iter()
                .map(|a| {
                    if a.detailed {
                        return a.alert.clone();
                    }
                    overlays::fetch_alert(&a.alert.id).unwrap_or_else(|e| Alert {
                        description: format!("The full text could not be loaded. {e}."),
                        ..a.alert.clone()
                    })
                })
                .collect(),
        )),
    }
}

fn finish_tile(mut data: Vec<u8>, w: i32, h: i32, kind: TileKind) -> Pixels {
    let values = match kind {
        TileKind::Radar { .. } => {
            let v = imagery::read_radar(&mut data);
            // Let the map show through a little
            for b in &mut data {
                *b = (u32::from(*b) * RADAR_ALPHA / 255) as u8;
            }
            v
        }
        TileKind::Satellite { dark } => imagery::read_satellite(&mut data, w as usize, dark),
    };
    Pixels {
        data,
        w,
        h,
        stride: w as usize * 4,
        values: Some(values),
    }
}

#[cfg(feature = "look")]
fn fixture(job: &Job, now: i64) -> Option<Done> {
    use crate::map_fixture as fx;
    Some(match job {
        Job::Base { .. } => return None,
        Job::Tile { spot, kind, .. } => {
            let data = match kind {
                TileKind::Radar { ts } => fx::radar_tile(*spot, now - ts),
                TileKind::Satellite { .. } => fx::satellite_tile(*spot),
            };
            Done::Pixels(finish_tile(data, 256, 256, *kind))
        }
        Job::RadarTime(s) => Done::RadarTime(*s, fx::latest(now)),
        Job::SatelliteTime(g) => Done::SatelliteTime(*g, fx::latest(now)),
        Job::Alerts(b, _) => Done::Alerts(fx::alerts(*b, now)),
        Job::Smoke => Done::Smoke(fx::smoke(now)),
        Job::Wind(v) => Done::Wind(*v, fx::wind(v, now)),
        Job::Details(a) => Done::Details(a.iter().map(|a| a.alert.clone()).collect()),
    })
}

fn texture(p: &Pixels) -> gdk::MemoryTexture {
    gdk::MemoryTexture::new(
        p.w,
        p.h,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &glib::Bytes::from(&p.data),
        p.stride,
    )
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
}

/// Runs `f` with the map if the dialog is still open.
fn with(weak: &Weak<MapView>, f: impl FnOnce(&Rc<MapView>)) {
    if let Some(m) = weak.upgrade() {
        f(&m);
    }
}

impl MapView {
    fn now(&self) -> i64 {
        self.opts.fixed_now.unwrap_or_else(now_unix)
    }

    fn connect(
        self: &Rc<Self>,
        dialog: &adw::Dialog,
        zoom_in: &gtk::Button,
        zoom_out: &gtk::Button,
        recenter: &gtk::Button,
        clear: &gtk::Button,
    ) {
        let weak = || Rc::downgrade(self);
        let ui = &self.ui;

        let w = weak();
        ui.canvas
            .connect_paint(move |snap, vw, vh| with(&w, |m| m.paint(snap, vw, vh)));
        let w = weak();
        ui.canvas.connect_resized(move |vw, vh| {
            with(&w, |m| {
                let v = m.view.get();
                if (v.w, v.h) != (vw, vh) {
                    m.view.set(Viewport { w: vw, h: vh, ..v }.clamped());
                    // Not from inside layout
                    let w = Rc::downgrade(m);
                    glib::idle_add_local_once(move || with(&w, |m| m.refresh()));
                }
            });
        });
        let w = weak();
        ui.legend.set_draw_func(move |_, cr, width, _| {
            with(&w, |m| {
                let _ = draw::legend(cr, f64::from(width), m.layer.get(), m.opts.units, m.dark.get());
            });
        });

        for (button, step) in [(zoom_in, 1.0), (zoom_out, -1.0)] {
            let w = weak();
            button.connect_clicked(move |_| with(&w, |m| m.zoom_by(step, None)));
        }
        let w = weak();
        recenter.connect_clicked(move |_| {
            with(&w, |m| {
                let (v, p) = (m.view.get(), &m.opts.place);
                m.glide(Viewport::new(p.lat, p.lon, DEFAULT_ZOOM, v.w, v.h), 320);
            });
        });
        let w = weak();
        clear.connect_clicked(move |_| {
            with(&w, |m| {
                m.pin.set(None);
                m.overlay_dirty.set(true);
                m.refresh();
            });
        });
        let w = weak();
        ui.retry.connect_clicked(move |_| with(&w, |m| m.retry()));
        let w = weak();
        ui.layers.connect_active_name_notify(move |g| {
            with(&w, |m| {
                let name = g.active_name();
                if let Some(l) = Layer::ALL
                    .into_iter()
                    .find(|l| name.as_deref() == Some(l.label()))
                {
                    m.layer.set(l);
                    m.sync_layer();
                    m.refresh();
                }
            });
        });
        let w = weak();
        ui.alerts_btn.connect_toggled(move |_| {
            with(&w, |m| {
                m.overlay_dirty.set(true);
                m.refresh();
            });
        });
        let w = weak();
        ui.play.connect_clicked(move |_| with(&w, |m| m.toggle_play()));
        let w = weak();
        ui.slider.connect_value_changed(move |s| {
            with(&w, |m| {
                m.frame.set((s.value().round() as usize).min(RADAR_FRAMES - 1));
                m.looping.set(true);
                m.refresh();
            });
        });

        self.connect_gestures();

        // Newer images, expiring alerts, and retries
        let w = weak();
        self.ticker
            .replace(Some(glib::timeout_add_seconds_local(5, move || {
                match w.upgrade() {
                    Some(m) => {
                        m.refresh();
                        glib::ControlFlow::Continue
                    }
                    None => glib::ControlFlow::Break,
                }
            })));
        let w = weak();
        self.theme
            .replace(Some(adw::StyleManager::default().connect_dark_notify(move |s| {
                with(&w, |m| {
                    m.dark.set(s.is_dark());
                    m.overlay_dirty.set(true);
                    m.ui.legend.queue_draw();
                    m.refresh();
                });
            })));

        let w = weak();
        dialog.connect_closed(move |_| {
            with(&w, |m| {
                for id in [m.playing.take(), m.ticker.take()].into_iter().flatten() {
                    id.remove();
                }
                if let Some(id) = m.theme.take() {
                    adw::StyleManager::default().disconnect(id);
                }
                m.stop_glide();
                m.queue.borrow_mut().clear();
                // Workers stop, their sender drops, and the receive loop lets go of the map
                m.jobs.close();
            });
        });
    }

    fn connect_gestures(self: &Rc<Self>) {
        let canvas = &self.ui.canvas;
        // The view when the current drag or pinch began; re-based when a finger joins or leaves
        let start = Rc::new(Cell::new((self.view.get(), 0.0, 0.0)));
        let pinching = Rc::new(Cell::new(false));
        let tap = Rc::new(Cell::new(false));
        let trail: Rc<RefCell<VecDeque<(Instant, f64, f64)>>> = Rc::default();

        let drag = gtk::GestureDrag::new();
        let pinch = gtk::GestureZoom::new();
        drag.group_with(&pinch);

        let (w, s, t, tr, p) = (
            Rc::downgrade(self),
            start.clone(),
            tap.clone(),
            trail.clone(),
            pinching.clone(),
        );
        drag.connect_drag_begin(move |g, _, _| {
            // Claim at once, or the dialog's swipe-to-close takes vertical drags
            g.set_state(gtk::EventSequenceState::Claimed);
            with(&w, |m| {
                m.ui.canvas.grab_focus();
                m.stop_glide();
                m.moving.set(true);
                s.set((m.view.get(), 0.0, 0.0));
                t.set(!p.get());
                tr.borrow_mut().clear();
            });
        });
        let (w, s, t, tr, p) = (
            Rc::downgrade(self),
            start.clone(),
            tap.clone(),
            trail.clone(),
            pinching.clone(),
        );
        drag.connect_drag_update(move |_, dx, dy| {
            with(&w, |m| {
                if p.get() {
                    // Remember where this finger is, for when the pinch ends
                    let (v, ..) = s.get();
                    s.set((v, dx, dy));
                    return;
                }
                if t.get() && dx.hypot(dy) < 9.0 {
                    return;
                }
                t.set(false);
                let (v, bx, by) = s.get();
                let now = m.view.get();
                m.view.set(Viewport {
                    w: now.w,
                    h: now.h,
                    ..v.panned(dx - bx, dy - by)
                });
                let mut tr = tr.borrow_mut();
                tr.push_back((Instant::now(), dx, dy));
                while tr.len() > 2 && tr[0].0.elapsed() > Duration::from_millis(90) {
                    tr.pop_front();
                }
                m.moved();
            });
        });
        let (w, t, tr, p) = (Rc::downgrade(self), tap.clone(), trail, pinching.clone());
        drag.connect_drag_end(move |g, dx, dy| {
            with(&w, |m| {
                if p.get() {
                    return;
                }
                m.moving.set(false);
                if t.replace(false) {
                    if let Some((x, y)) = g.start_point() {
                        m.inspect(x, y);
                    }
                    return;
                }
                // Carry on briefly at the speed the finger left with
                let first = tr.borrow().front().copied();
                if let Some((at, x, y)) = first {
                    let secs = at.elapsed().as_secs_f64();
                    if (0.004..0.12).contains(&secs) {
                        let (vx, vy) = ((dx - x) / secs, (dy - y) / secs);
                        if vx.hypot(vy) > 200.0 {
                            m.glide(m.view.get().panned(vx * 0.16, vy * 0.16), 480);
                            return;
                        }
                    }
                }
                m.refresh();
            });
        });
        let w = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| with(&w, |m| m.moving.set(false)));

        let origin = Rc::new(Cell::new((0.0, 0.0)));
        let from = Rc::new(Cell::new(self.view.get()));
        let (w, p, t, o, f) = (
            Rc::downgrade(self),
            pinching.clone(),
            tap,
            origin.clone(),
            from.clone(),
        );
        pinch.connect_begin(move |g, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            with(&w, |m| {
                m.stop_glide();
                m.moving.set(true);
                p.set(true);
                t.set(false);
                o.set(g.bounding_box_center().unwrap_or((0.0, 0.0)));
                f.set(m.view.get());
            });
        });
        let w = Rc::downgrade(self);
        pinch.connect_scale_changed(move |g, scale| {
            with(&w, |m| {
                let ((ox, oy), v) = (origin.get(), from.get());
                let (cx, cy) = g.bounding_box_center().unwrap_or((ox, oy));
                let zoom = v.zoom + scale.max(0.01).log2();
                m.view.set(v.zoomed_about(ox, oy, zoom).panned(cx - ox, cy - oy));
                m.moved();
            });
        });
        let end = {
            let w = Rc::downgrade(self);
            move || {
                with(&w, |m| {
                    let (_, dx, dy) = start.get();
                    start.set((m.view.get(), dx, dy));
                    pinching.set(false);
                    m.moving.set(false);
                    m.refresh();
                });
            }
        };
        let end2 = end.clone();
        pinch.connect_end(move |_, _| end());
        pinch.connect_cancel(move |_, _| end2());
        canvas.add_controller(drag);
        canvas.add_controller(pinch);

        // Desktop: wheel zooms at the pointer, arrows pan, + and - zoom
        let pointer = Rc::new(Cell::new(None));
        let motion = gtk::EventControllerMotion::new();
        let at = pointer.clone();
        motion.connect_motion(move |_, x, y| at.set(Some((x, y))));
        canvas.add_controller(motion);
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let w = Rc::downgrade(self);
        scroll.connect_scroll(move |_, _, dy| {
            with(&w, |m| {
                let v = m.view.get();
                let (x, y) = pointer.get().unwrap_or((v.w / 2.0, v.h / 2.0));
                m.stop_glide();
                m.view.set(v.zoomed_about(x, y, v.zoom - dy * 0.25));
                m.moved();
                m.refresh();
            });
            glib::Propagation::Stop
        });
        canvas.add_controller(scroll);
        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(m) = w.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let pan = |x: f64, y: f64| m.glide(m.view.get().panned(x, y), 160);
            match key {
                gdk::Key::Left => pan(90.0, 0.0),
                gdk::Key::Right => pan(-90.0, 0.0),
                gdk::Key::Up => pan(0.0, 90.0),
                gdk::Key::Down => pan(0.0, -90.0),
                gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => m.zoom_by(1.0, None),
                gdk::Key::minus | gdk::Key::KP_Subtract => m.zoom_by(-1.0, None),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        canvas.add_controller(keys);
    }

    /// Redraw while a gesture runs. Tiles are requested as they come into view; data waits for the end.
    fn moved(self: &Rc<Self>) {
        self.request();
        self.ui.canvas.queue_draw();
    }

    fn stop_glide(&self) {
        if let Some(a) = self.animation.take() {
            a.pause();
        }
        self.moving.set(false);
    }

    /// Eases to `to`, or jumps there when the system has animations off.
    fn glide(self: &Rc<Self>, to: Viewport, ms: u32) {
        self.stop_glide();
        let from = self.view.get();
        let to = to.clamped();
        self.moving.set(true);
        let w = Rc::downgrade(self);
        let target = adw::CallbackAnimationTarget::new(move |f| {
            with(&w, |m| {
                let now = m.view.get();
                // Shortest way round the world
                let dx = to.cx - from.cx;
                let dx = dx - dx.round();
                // Moving the centre in step with the scale keeps a zoom steady
                let (za, zb) = ((-from.zoom).exp2(), (-to.zoom).exp2());
                let zoom = from.zoom + (to.zoom - from.zoom) * f;
                let share = if (za - zb).abs() < 1e-12 {
                    f
                } else {
                    (za - (-zoom).exp2()) / (za - zb)
                };
                m.view.set(
                    Viewport {
                        cx: from.cx + dx * share,
                        cy: from.cy + (to.cy - from.cy) * share,
                        zoom,
                        w: now.w,
                        h: now.h,
                    }
                    .clamped(),
                );
                m.moved();
            });
        });
        let a = adw::TimedAnimation::new(&self.ui.canvas, 0.0, 1.0, ms, target);
        a.set_easing(adw::Easing::EaseOutCubic);
        let w = Rc::downgrade(self);
        a.connect_done(move |_| {
            with(&w, |m| {
                m.moving.set(false);
                m.refresh();
            });
        });
        self.animation.replace(Some(a.clone()));
        a.play();
    }

    fn zoom_by(self: &Rc<Self>, step: f64, at: Option<(f64, f64)>) {
        let v = self.view.get();
        let (x, y) = at.unwrap_or((v.w / 2.0, v.h / 2.0));
        self.glide(v.zoomed_about(x, y, (v.zoom + step).round()), 220);
    }

    /// Shows the controls that belong to the chosen layer.
    fn sync_layer(&self) {
        let l = self.layer.get();
        let radar = l == Layer::Radar;
        if !radar && self.playing.borrow().is_some() {
            self.toggle_play_off();
        }
        self.ui.play.set_visible(radar);
        self.ui.slider.set_visible(radar);
        self.ui.caption.set_visible(!radar);
        self.ui.credit.set_label(&format!(
            "{}. Alerts: NWS. Map: Natural Earth, US Census, GeoNames.",
            l.credit()
        ));
        self.ui.legend.queue_draw();
        self.overlay_dirty.set(true);
    }

    fn toggle_play_off(&self) {
        if let Some(id) = self.playing.take() {
            id.remove();
        }
        self.ui.play.set_icon_name("media-playback-start-symbolic");
        self.ui.play.set_tooltip_text(Some("Play the last two hours"));
    }

    fn toggle_play(self: &Rc<Self>) {
        if self.playing.borrow().is_some() {
            self.toggle_play_off();
            return;
        }
        self.ui.play.set_icon_name("media-playback-pause-symbolic");
        self.ui.play.set_tooltip_text(Some("Pause"));
        self.looping.set(true);
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(380), move || {
            let Some(m) = w.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let at = m.frame.get();
            // Rest on the newest frame before starting over
            if at == RADAR_FRAMES - 1 && m.hold.get() < 3 {
                m.hold.set(m.hold.get() + 1);
                return glib::ControlFlow::Continue;
            }
            let next = (at + 1) % RADAR_FRAMES;
            // Wait for a frame rather than flash an empty, dry-looking map
            if m.frame_ready(next) {
                m.hold.set(0);
                m.ui.slider.set_value(next as f64);
            }
            glib::ControlFlow::Continue
        });
        self.playing.replace(Some(id));
        self.refresh();
    }

    // ---- What is on screen ----

    fn sector(&self) -> RadarSector {
        let v = self.view.get();
        let (lat, lon) = v.to_lat_lon(v.w / 2.0, v.h / 2.0);
        RadarSector::at(lat, lon)
    }

    fn goes(&self) -> Goes {
        let v = self.view.get();
        Goes::at(v.to_lat_lon(v.w / 2.0, v.h / 2.0).1)
    }

    fn frame_ts(&self, frame: usize) -> Option<(RadarSector, i64)> {
        let r = self.radar.borrow();
        let (sector, latest) = r.value.as_ref()?;
        Some((*sector, *imagery::radar_frames(latest.ts).get(frame)?))
    }

    fn base_scale(&self) -> i32 {
        self.ui.canvas.scale_factor().clamp(1, 3)
    }

    /// The raster tile job for a spot in the current layer, or `None` when the layer has no tiles there.
    fn raster_job(&self, s: &TileSpot, frame: usize) -> Option<Job> {
        let (z, x, y) = (s.z, s.x, s.y);
        let (cache_key, url, kind) = match self.layer.get() {
            Layer::Radar => {
                if !self.sector().bounds().intersects(&self.view.get().bounds()) {
                    return None;
                }
                let (sector, ts) = self.frame_ts(frame)?;
                (
                    format!("radar:{}:{ts}:{z}:{x}:{y}", sector.code()),
                    imagery::radar_url(sector, ts, z, x, y),
                    TileKind::Radar { ts },
                )
            }
            Layer::Satellite => {
                let f = self.satellite.borrow();
                let (goes, latest) = f.value.as_ref()?;
                let dark = self.dark.get();
                (
                    format!("{}:{}:{z}:{x}:{y}", goes.name(), latest.ts),
                    imagery::satellite_url(*goes, z, x, y),
                    TileKind::Satellite { dark },
                )
            }
            _ => return None,
        };
        let key = match kind {
            TileKind::Satellite { dark } => format!("{cache_key}:{dark}"),
            TileKind::Radar { .. } => cache_key.clone(),
        };
        Some(Job::Tile {
            key,
            cache_key,
            url,
            spot: (z, x, y),
            kind,
        })
    }

    fn raster_spots(&self) -> Vec<TileSpot> {
        let v = self.view.get();
        let max = match self.layer.get() {
            Layer::Radar if self.sector().bounds().intersects(&v.bounds()) => imagery::RADAR_MAX_Z,
            Layer::Satellite => imagery::SATELLITE_MAX_Z,
            _ => return Vec::new(),
        };
        v.tiles(v.tile_zoom(max))
    }

    /// Loaded, waiting, and given-up tiles of one frame.
    fn frame_state(&self, frame: usize) -> (usize, usize, usize) {
        let (tiles, failed) = (self.tiles.borrow(), self.failed.borrow());
        let mut n = (0, 0, 0);
        for job in self
            .raster_spots()
            .iter()
            .filter_map(|s| self.raster_job(s, frame))
        {
            let key = job.key();
            if tiles.contains_key(&key) {
                n.0 += 1;
            } else if failed.contains_key(&key) {
                n.2 += 1;
            } else {
                n.1 += 1;
            }
        }
        n
    }

    fn frame_ready(&self, frame: usize) -> bool {
        let (loaded, waiting, _) = self.frame_state(frame);
        loaded > 0 && waiting == 0
    }

    // ---- Requests ----

    /// Asks for what the current view lacks, then updates labels and redraws.
    fn refresh(self: &Rc<Self>) {
        self.request();
        self.update_labels();
        self.ui.canvas.queue_draw();
    }

    /// Replaces the waiting queue with what the view needs now, so stale requests are never sent.
    fn request(&self) {
        let v = self.view.get();
        let mut want: Vec<Job> = Vec::new();
        let layer = self.layer.get();
        let sector = self.sector();
        let goes = self.goes();

        if layer == Layer::Radar && sector.bounds().intersects(&v.bounds()) {
            let mut r = self.radar.borrow_mut();
            r.keep_if(|(s, _)| *s == sector);
            if r.due(60) {
                want.push(Job::RadarTime(sector));
            }
        }
        if layer == Layer::Satellite {
            let mut s = self.satellite.borrow_mut();
            s.keep_if(|(g, _)| *g == goes);
            if s.due(60) {
                want.push(Job::SatelliteTime(goes));
            }
        }
        if layer == Layer::Smoke && self.smoke.borrow().due(1800) {
            want.push(Job::Smoke);
        }
        if !self.moving.get() {
            if layer == Layer::Wind {
                let f = self.wind.borrow();
                let elsewhere = f.value.as_ref().is_none_or(|(at, _)| {
                    draw::drift(at, &v) > v.w.min(v.h) * 0.1
                        || (at.zoom - v.zoom).abs() > 0.25
                        || (at.w - v.w).abs() + (at.h - v.h).abs() > 80.0
                });
                // After a failure wait, even if the map moved
                if f.due(900) || (elsewhere && f.error.is_none()) {
                    want.push(Job::Wind(v));
                }
            }
            if self.ui.alerts_btn.is_active() {
                let f = self.alerts.borrow();
                let elsewhere = f
                    .value
                    .as_ref()
                    .is_none_or(|a| !a.bounds.contains_bounds(&v.bounds()));
                if f.due(120) || (elsewhere && f.error.is_none()) {
                    want.push(Job::Alerts(v.bounds().padded(), v.zoom.round()));
                }
            }
        }

        let (dark, scale) = (self.dark.get(), self.base_scale());
        want.extend(v.tiles(v.tile_zoom(10)).into_iter().map(|s| Job::Base {
            z: s.z,
            x: s.x,
            y: s.y,
            dark,
            scale,
        }));
        let spots = self.raster_spots();
        let frame = self.frame.get();
        let mut frames = vec![frame];
        if layer == Layer::Radar && self.looping.get() && !self.moving.get() {
            // Rolling prefetch: next 4 frames ahead of the playhead to avoid spiking IEM connections
            frames.extend((1..=4).map(|i| (frame + i) % RADAR_FRAMES));
        }
        for f in frames {
            want.extend(spots.iter().filter_map(|s| self.raster_job(s, f)));
        }

        let (tiles, busy, failed) = (self.tiles.borrow(), self.in_flight.borrow(), self.failed.borrow());
        // Details asked for by a tap must survive the queue being replaced
        let mut queue = self.queue.borrow_mut();
        let mut next: VecDeque<Job> = queue.drain(..).filter(|j| matches!(j, Job::Details(_))).collect();
        next.extend(want.into_iter().filter(|j| {
            let key = j.key();
            !tiles.contains_key(&key)
                && !busy.contains(&key)
                && failed
                    .get(&key)
                    .is_none_or(|(tries, at)| *tries < 5 && Instant::now() >= *at)
        }));
        *queue = next;
        drop((tiles, busy, failed, queue));
        self.pump();
    }

    fn pump(&self) {
        while self.in_flight.borrow().len() < WORKERS + 1 {
            let Some(job) = self.queue.borrow_mut().pop_front() else {
                break;
            };
            let asked = Some(Instant::now());
            match &job {
                Job::RadarTime(_) => self.radar.borrow_mut().asked = asked,
                Job::SatelliteTime(_) => self.satellite.borrow_mut().asked = asked,
                Job::Alerts(..) => self.alerts.borrow_mut().asked = asked,
                Job::Smoke => self.smoke.borrow_mut().asked = asked,
                Job::Wind(_) => self.wind.borrow_mut().asked = asked,
                _ => {}
            }
            self.in_flight.borrow_mut().insert(job.key());
            if self.jobs.try_send(job).is_err() {
                break;
            }
        }
    }

    fn finish(&self, key: &str, result: Result<Done, String>) {
        self.in_flight.borrow_mut().remove(key);
        self.overlay_dirty
            .set(self.overlay_dirty.get() || !matches!(result, Ok(Done::Pixels(_))));
        match result {
            Ok(Done::Pixels(p)) => {
                self.failed.borrow_mut().remove(key);
                self.tiles.borrow_mut().insert(
                    key.to_string(),
                    Tile {
                        texture: texture(&p),
                        values: p.values,
                        used: Cell::new(self.clock.get()),
                    },
                );
                self.evict();
            }
            // An answer for a region the map has since left
            Ok(Done::RadarTime(sector, _)) if sector != self.sector() => {}
            Ok(Done::SatelliteTime(goes, _)) if goes != self.goes() => {}
            Ok(Done::RadarTime(sector, latest)) => {
                let error = latest.error.clone();
                // Someone looking at a past frame keeps that moment as newer ones arrive
                let keep = (self.frame.get() < RADAR_FRAMES - 1)
                    .then(|| self.frame_ts(self.frame.get()))
                    .flatten();
                self.radar.borrow_mut().set((sector, latest.clone()), error);
                if let Some((_, ts)) = keep {
                    let nearest = imagery::radar_frames(latest.ts)
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, t)| (*t - ts).abs())
                        .map_or(0, |(i, _)| i);
                    self.ui.slider.set_value(nearest as f64);
                }
            }
            Ok(Done::SatelliteTime(goes, latest)) => {
                let error = latest.error.clone();
                self.satellite.borrow_mut().set((goes, latest), error);
            }
            Ok(Done::Alerts(a)) => {
                let error = a.error.clone();
                self.alerts.borrow_mut().set(a, error);
            }
            Ok(Done::Smoke(s)) => {
                let error = s.error.clone();
                self.smoke.borrow_mut().set(s, error);
            }
            Ok(Done::Wind(at, grid)) => {
                let error = grid.error.clone();
                self.wind.borrow_mut().set((at, grid), error);
            }
            Ok(Done::Details(alerts)) => (self.opts.show_alerts)(&alerts),
            Err(e) => match key {
                "radar-time" => self.radar.borrow_mut().error = Some(e),
                "satellite-time" => self.satellite.borrow_mut().error = Some(e),
                "alerts" => self.alerts.borrow_mut().error = Some(e),
                "smoke" => self.smoke.borrow_mut().error = Some(e),
                "wind" => self.wind.borrow_mut().error = Some(e),
                _ => {
                    let mut failed = self.failed.borrow_mut();
                    let tries = failed.get(key).map_or(0, |f| f.0) + 1;
                    let wait = Duration::from_secs(2 << tries.min(5));
                    failed.insert(key.to_string(), (tries, Instant::now() + wait));
                }
            },
        }
    }

    /// Drops the tiles unused for longest once there are more than a full loop needs.
    fn evict(&self) {
        let spots = self.raster_spots().len().max(12);
        let mut tiles = self.tiles.borrow_mut();
        for (base, keep) in [(true, 48), (false, (spots * (RADAR_FRAMES + 2)).min(700))] {
            let mut ages: Vec<(u64, String)> = tiles
                .iter()
                .filter(|(k, _)| k.starts_with("base:") == base)
                .map(|(k, t)| (t.used.get(), k.clone()))
                .collect();
            if ages.len() > keep + 8 {
                ages.sort();
                for (_, k) in ages.iter().take(ages.len() - keep) {
                    tiles.remove(k);
                }
            }
        }
    }

    fn retry(self: &Rc<Self>) {
        self.failed.borrow_mut().clear();
        self.radar.borrow_mut().asked = None;
        self.satellite.borrow_mut().asked = None;
        self.alerts.borrow_mut().asked = None;
        self.smoke.borrow_mut().asked = None;
        self.wind.borrow_mut().asked = None;
        self.refresh();
    }

    // ---- Words ----

    /// What the map is missing, and whether trying again could help. `None` when it is complete.
    fn status(&self) -> Option<(String, bool)> {
        let v = self.view.get();
        let layer = self.layer.get();
        let off = self.opts.utc_offset_sec;
        let now = self.now();
        let missing = |what: &str, e: &Option<String>| match e {
            Some(e) => Some((format!("{what} unavailable. {e}."), true)),
            None => Some((format!("Loading {}…", what.to_lowercase()), false)),
        };
        let tiles = |what: &str, latest: &Latest| {
            if let Some(e) = &latest.error {
                let age = format_age(latest.ts, now);
                return Some((
                    format!("{e}. {what} from {}, {age}.", format_hhmm(latest.ts, off)),
                    true,
                ));
            }
            let (_, waiting, failed) = self.frame_state(self.frame.get());
            if waiting > 0 {
                return Some((format!("Loading {}…", what.to_lowercase()), false));
            }
            if failed > 0 {
                return Some((
                    format!("Part of the {} image did not load.", what.to_lowercase()),
                    true,
                ));
            }
            (now - latest.ts > 2700).then(|| {
                (
                    format!(
                        "Newest {} is {}.",
                        what.to_lowercase(),
                        format_age(latest.ts, now)
                    ),
                    false,
                )
            })
        };
        let layer_status = match layer {
            Layer::Radar => {
                let r = self.radar.borrow();
                match &r.value {
                    _ if !self.sector().bounds().intersects(&v.bounds()) => {
                        Some(("No US radar coverage here.".to_string(), false))
                    }
                    Some((_, latest)) => tiles("Radar", latest),
                    None => missing("Radar", &r.error),
                }
            }
            Layer::Satellite => {
                let s = self.satellite.borrow();
                match &s.value {
                    Some((_, latest)) => tiles("Satellite", latest),
                    None => missing("Satellite", &s.error),
                }
            }
            Layer::Smoke => {
                let s = self.smoke.borrow();
                match &s.value {
                    Some(k) => match &s.error {
                        Some(e) => Some((format!("{e}. Showing a saved smoke analysis."), true)),
                        None if k.plumes.is_empty() => {
                            Some(("No active smoke plumes in North America.".into(), false))
                        }
                        None if !k.plumes.iter().any(|p| p.shape.bounds.intersects(&v.bounds())) => {
                            Some(("No smoke plumes in view.".into(), false))
                        }
                        None => None,
                    },
                    None => missing("Smoke analysis", &s.error),
                }
            }
            Layer::Wind => {
                let w = self.wind.borrow();
                match (&w.value, &w.error) {
                    (Some(_), Some(e)) => Some((format!("{e}. Wind may not match this view."), true)),
                    (Some(_), None) => None,
                    (None, e) => missing("Wind", e),
                }
            }
        };
        layer_status.or_else(|| {
            if !self.ui.alerts_btn.is_active() {
                return None;
            }
            let a = self.alerts.borrow();
            match (&a.value, &a.error) {
                (None, e) => missing("Alerts", e),
                (Some(_), Some(e)) => Some((format!("Alerts incomplete. {e}."), true)),
                (Some(k), None) if !k.bounds.contains_bounds(&v.bounds()) => {
                    Some(("Loading alerts…".into(), false))
                }
                _ => None,
            }
        })
    }

    fn update_labels(&self) {
        let ui = &self.ui;
        let off = self.opts.utc_offset_sec;
        let status = self.status();
        let shown = (ui.status.is_visible(), ui.card.is_visible());
        ui.status.set_visible(status.is_some());
        if let Some((text, retry)) = status {
            ui.status_text.set_label(&text);
            ui.retry.set_visible(retry);
        }

        let hhmm = |ts: Option<i64>| ts.map(|t| format_hhmm(t, off)).unwrap_or_else(|| "–".into());
        let (caption, time) = match self.layer.get() {
            Layer::Radar => (String::new(), hhmm(self.frame_ts(self.frame.get()).map(|f| f.1))),
            Layer::Satellite => {
                let s = self.satellite.borrow();
                let caption = format!("{} infrared cloud tops", self.goes().name());
                (caption, hhmm(s.value.as_ref().map(|(_, l)| l.ts)))
            }
            Layer::Smoke => {
                let s = self.smoke.borrow();
                let caption = match &s.value {
                    // The analysis day is a UTC date
                    Some(k) => match k.window() {
                        Some((a, b)) => format!(
                            "Satellite passes {} {} to {}",
                            format_day_short(a, off),
                            format_hhmm(a, off),
                            format_hhmm(b, off)
                        ),
                        None => format!("Analysis for {} (UTC day)", format_day_short(k.day, 0)),
                    },
                    None => "Smoke seen from satellite".into(),
                };
                (caption, String::new())
            }
            Layer::Wind => {
                let w = self.wind.borrow();
                let caption = format!("Model wind in {} and temperature", self.opts.units.wind_unit());
                (caption, hhmm(w.value.as_ref().map(|(_, g)| g.valid)))
            }
        };
        ui.caption.set_label(&caption);
        ui.time.set_label(&time);
        ui.time.set_visible(!time.is_empty());

        ui.card.set_visible(self.pin.get().is_some());
        if let Some((lat, lon)) = self.pin.get() {
            let side =
                |v: f64, pos: char, neg: char| format!("{:.2}° {}", v.abs(), if v < 0.0 { neg } else { pos });
            ui.card_place
                .set_label(&format!("{}, {}", side(lat, 'N', 'S'), side(lon, 'E', 'W')));
            ui.card_reading.set_label(&self.reading(lat, lon));
        }
        if shown != (ui.status.is_visible(), ui.card.is_visible()) {
            // Names and readings move out from under a card
            self.overlay_dirty.set(true);
        }
    }

    /// The layer's value at a point, in words. Says so when it is not known.
    fn reading(&self, lat: f64, lon: f64) -> String {
        let units = self.opts.units;
        match self.layer.get() {
            Layer::Radar => {
                if !self.sector().bounds().contains(lat, lon) {
                    return "Outside radar coverage".into();
                }
                match self.sample(lat, lon) {
                    None => "Radar not loaded here".into(),
                    Some(0) => "No radar echo".into(),
                    Some(i) => {
                        let d = imagery::dbz(i);
                        format!("{d:.0} dBZ, {}", imagery::dbz_word(d))
                    }
                }
            }
            Layer::Satellite => match self.sample(lat, lon) {
                None => "Satellite not loaded here".into(),
                Some(0) => "Clear or low cloud".into(),
                Some(b) => format!(
                    "Cloud top {:.0}{}",
                    units.temp(f64::from(b) - imagery::IR_OFFSET),
                    units.temp_unit()
                ),
            },
            Layer::Smoke => match &self.smoke.borrow().value {
                None => "Smoke analysis not loaded".into(),
                Some(s) => match s.densest_at(lat, lon) {
                    Some(d) => format!("{} smoke overhead", d.label()),
                    None => "No smoke seen here".into(),
                },
            },
            Layer::Wind => match self.wind.borrow().value.as_ref().map(|(_, g)| g.at(lat, lon)) {
                Some(Some(w)) => {
                    let mut s = format!("About {:.0}{}, ", units.temp(w.temp_c), units.temp_unit());
                    s += &if w.wind_kmh < 3.0 {
                        "calm".to_string()
                    } else {
                        let from = deg_to_cardinal(w.from_deg.round() as u16 % 360);
                        format!("{from} {:.0} {}", units.wind(w.wind_kmh), units.wind_unit())
                    };
                    if units.wind(w.gust_kmh) - units.wind(w.wind_kmh) >= 5.0 {
                        s += &format!(", gusts {:.0}", units.wind(w.gust_kmh));
                    }
                    s
                }
                _ => "Wind not loaded here".into(),
            },
        }
    }

    /// The raster reading under a point, if its tile has loaded.
    fn sample(&self, lat: f64, lon: f64) -> Option<u8> {
        let (x, y) = self.view.get().to_screen(lat, lon);
        // The point may have been panned off screen, so find its tile from its own viewport
        let v = self.view.get();
        let at = Viewport::new(lat, lon, v.zoom, 1.0, 1.0);
        let on_screen = x >= 0.0 && y >= 0.0 && x < v.w && y < v.h;
        let spots = if on_screen {
            self.raster_spots()
        } else {
            let z = self.raster_spots().first()?.z;
            at.tiles(z)
        };
        let (x, y) = if on_screen { (x, y) } else { at.to_screen(lat, lon) };
        let s = spots
            .iter()
            .find(|s| (s.left..s.left + s.size).contains(&x) && (s.top..s.top + s.size).contains(&y))?;
        let key = self.raster_job(s, self.frame.get())?.key();
        let tiles = self.tiles.borrow();
        let t = tiles.get(&key)?;
        let (w, h) = (t.texture.width() as usize, t.texture.height() as usize);
        let px = |d: f64, n: usize| ((d / s.size * n as f64) as usize).min(n - 1);
        t.values
            .as_ref()?
            .get(px(y - s.top, h) * w + px(x - s.left, w))
            .copied()
    }

    /// A tap: mark the point, read the layer there, and open any alerts that cover it.
    fn inspect(self: &Rc<Self>, x: f64, y: f64) {
        let (lat, lon) = self.view.get().to_lat_lon(x, y);
        self.pin.set(Some((lat, lon)));
        self.overlay_dirty.set(true);
        self.refresh();
        if !self.ui.alerts_btn.is_active() {
            return;
        }
        let hits: Vec<MapAlert> = match &self.alerts.borrow().value {
            Some(a) => a.at(lat, lon, self.now()).into_iter().cloned().collect(),
            None => return,
        };
        if hits.is_empty() {
            return;
        }
        if hits.iter().all(|a| a.detailed) {
            let alerts: Vec<Alert> = hits.into_iter().map(|a| a.alert).collect();
            (self.opts.show_alerts)(&alerts);
        } else if !self.in_flight.borrow().contains("details") {
            self.queue.borrow_mut().push_front(Job::Details(hits));
            self.pump();
        }
    }

    // ---- Drawing ----

    fn paint(&self, snap: &gtk::Snapshot, w: f64, h: f64) {
        let v = self.view.get();
        let dark = self.dark.get();
        self.clock.set(self.clock.get() + 1);
        let c = draw::water(dark);
        snap.append_color(
            &gdk::RGBA::new(c.0 as f32, c.1 as f32, c.2 as f32, 1.0),
            &rect(0.0, 0.0, w, h),
        );
        let scale = self.base_scale();
        for s in v.tiles(v.tile_zoom(10)) {
            self.paint_tile(snap, &s, &|z, x, y| Some(base_key(z, x, y, dark, scale)));
        }
        let frame = self.frame.get();
        for s in self.raster_spots() {
            let drawn = self.paint_tile(snap, &s, &|z, x, y| {
                let spot = TileSpot { z, x, y, ..s };
                Some(self.raster_job(&spot, frame)?.key())
            });
            if !drawn {
                // A gap must not look like clear sky
                snap.append_color(
                    &gdk::RGBA::new(0.5, 0.5, 0.55, 0.22),
                    &rect(s.left, s.top, s.size, s.size),
                );
            }
        }
        self.paint_overlay(snap, &v);
    }

    /// Draws a tile, or the matching part of a coarser one until it arrives.
    fn paint_tile(
        &self,
        snap: &gtk::Snapshot,
        s: &TileSpot,
        key: &dyn Fn(u8, u32, u32) -> Option<String>,
    ) -> bool {
        let px = f64::from(self.ui.canvas.scale_factor());
        // Edges on whole device pixels leave no seams
        let r = |n: f64| (n * px).round() / px;
        let (l, t) = (r(s.left), r(s.top));
        let area = rect(l, t, r(s.left + s.size) - l, r(s.top + s.size) - t);
        let tiles = self.tiles.borrow();
        for up in 0..=3u8.min(s.z) {
            let Some(tile) = key(s.z - up, s.x >> up, s.y >> up).and_then(|k| tiles.get(&k)) else {
                continue;
            };
            tile.used.set(self.clock.get());
            let n = f64::from(1u32 << up);
            let part = |v: u32| f64::from(v & ((1 << up) - 1)) * s.size;
            // Smoothing fades a texture's outermost half pixel, which would show as a grid, so the
            // texture is drawn that much larger and clipped to its place
            let edge = s.size * n / f64::from(tile.texture.width());
            snap.push_clip(&area);
            snap.append_scaled_texture(
                &tile.texture,
                gsk::ScalingFilter::Linear,
                &rect(
                    s.left - part(s.x) - edge / 2.0,
                    s.top - part(s.y) - edge / 2.0,
                    s.size * n + edge,
                    s.size * n + edge,
                ),
            );
            snap.pop();
            return true;
        }
        false
    }

    /// Areas under the floating buttons and cards, in map pixels.
    fn covered(&self) -> Vec<(f64, f64, f64, f64)> {
        let ui = &self.ui;
        [
            ui.side.upcast_ref::<gtk::Widget>(),
            ui.status.upcast_ref(),
            ui.card.upcast_ref(),
        ]
        .into_iter()
        .filter(|w| w.is_visible())
        .filter_map(|w| w.compute_bounds(&ui.canvas))
        .map(|b| {
            let (x, y) = (f64::from(b.x()), f64::from(b.y()));
            (x, y, x + f64::from(b.width()), y + f64::from(b.height()))
        })
        .collect()
    }

    /// Borders, hazards, wind, and names are drawn once with a margin and then moved as one texture.
    fn paint_overlay(&self, snap: &gtk::Snapshot, v: &Viewport) {
        let fresh = self.overlay.borrow().as_ref().is_some_and(|o| {
            let same_size = (o.view.w, o.view.h) == (v.w, v.h);
            let near = if self.moving.get() {
                (o.view.zoom - v.zoom).abs() < 0.4 && draw::drift(&o.view, v) < MARGIN * 0.8
            } else {
                o.view == *v
            };
            same_size && near && !self.overlay_dirty.get() && o.until.is_none_or(|t| self.now() <= t)
        });
        if !fresh {
            let (alerts, smoke, wind) = (self.alerts.borrow(), self.smoke.borrow(), self.wind.borrow());
            let big = draw::grown(v, MARGIN);
            let scene = Scene {
                view: big,
                dark: self.dark.get(),
                units: self.opts.units,
                layer: self.layer.get(),
                now: self.now(),
                alerts: alerts.value.as_ref().filter(|_| self.ui.alerts_btn.is_active()),
                smoke: smoke.value.as_ref(),
                wind: wind.value.as_ref().map(|(_, g)| g),
                coverage: (self.layer.get() == Layer::Radar).then(|| self.sector().bounds()),
                place: (&self.opts.place.name, self.opts.place.lat, self.opts.place.lon),
                pin: self.pin.get(),
                margin: MARGIN,
                settled: !self.moving.get(),
                covered: self.covered(),
            };
            let until = scene.alerts.and_then(|a| a.next_expiry(scene.now));
            let scale = f64::from(self.ui.canvas.scale_factor());
            let painted = draw::paint_pixels(big.w, big.h, scale, |cr| draw::overlay(cr, &scene));
            if let Some((data, w, h, stride)) = painted {
                self.overlay_dirty.set(false);
                self.overlay.replace(Some(Overlay {
                    texture: texture(&Pixels {
                        data,
                        w,
                        h,
                        stride,
                        values: None,
                    }),
                    view: *v,
                    until,
                }));
            }
        }
        if let Some(o) = self.overlay.borrow().as_ref() {
            let (x, y, w, h) = draw::placed(&o.view, v, MARGIN);
            snap.append_texture(&o.texture, &rect(x, y, w, h));
        }
    }
}

/// Hooks for `test/run.py`.
#[cfg(feature = "look")]
pub mod look {
    use super::*;

    pub fn layer(name: &str) -> Layer {
        Layer::ALL
            .into_iter()
            .find(|l| l.label().eq_ignore_ascii_case(name))
            .unwrap_or(Layer::Radar)
    }

    /// `WEATHER_LOOK_TAP=lat,lon` taps the map; `WEATHER_LOOK_LEAK` works it hard and then closes it.
    pub(super) fn script(map: &Rc<MapView>, dialog: &adw::Dialog) {
        let weak = Rc::downgrade(map);
        if let Ok(at) = std::env::var("WEATHER_LOOK_TAP") {
            let at: Vec<f64> = at.split(',').filter_map(|n| n.parse().ok()).collect();
            glib::timeout_add_local_once(Duration::from_millis(900), move || {
                with(&weak, |m| {
                    let (x, y) = m.view.get().to_screen(at[0], at[1]);
                    m.inspect(x, y);
                });
            });
        } else if std::env::var_os("WEATHER_LOOK_LEAK").is_some() {
            let dialog = dialog.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                with(&weak, |m| {
                    m.toggle_play();
                    m.zoom_by(1.0, None);
                    m.inspect(20.0, 20.0);
                });
            });
            glib::timeout_add_local_once(Duration::from_millis(900), move || {
                if let Some(d) = dialog.upgrade() {
                    d.close();
                }
            });
        }
    }

    /// Proves that closing the dialog frees the whole map.
    impl Drop for MapView {
        fn drop(&mut self) {
            if std::env::var_os("WEATHER_LOOK_LEAK").is_some() {
                println!("map freed");
            }
        }
    }
}
