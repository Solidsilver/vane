//! The map page. One color fills the map, any marks go on top, and one time applies to all of them.
//! Each layer shows what it has for that time, or says that it has nothing.
//!
//! Ownership: the receive loop holds the only lasting `Rc<MapView>`. Closing the page closes the
//! channels, which ends the loop and frees the view, its workers, and every texture. All signal
//! handlers and timers hold weak references.
use crate::glyph::Icon;
use crate::map_canvas::MapCanvas;
use crate::map_draw::{self as draw, Fill, Mark, Pixels, Scene};
use crate::map_wind::{self, Flow, Look};
use crate::range::{raise, swipe_down};
use adw::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use weather_core::cache::Cache;
use weather_core::grid::{self, Grid, Reading, Series};
use weather_core::imagery::{self, Goes, Latest, RADAR_FRAMES, RadarSector};
use weather_core::map::{Bounds, DEFAULT_ZOOM, TileSpot, Viewport};
use weather_core::model::{Alert, Place, PrecipKind, Units, deg_to_cardinal};
use weather_core::overlays::{self, MapAlert, MapAlerts, Smoke, SmokeDensity};
use weather_core::time::{format_age, format_clock, format_day_short, now_unix, to_local};

const WORKERS: usize = 3;
/// The overlay is drawn this much larger than the map, so short pans need no redraw.
const MARGIN: f64 = 64.0;
/// The slider's steps: 10 minutes each up to now, then an hour each. Equal steps for both keep the radar
/// loop easy to scrub on a phone.
const NOW: usize = RADAR_FRAMES - 1;
const LAST: usize = NOW + 24;
const HOUR: i64 = 3600;
/// The model grid reaches this much past the map, so short pans have wind to show.
const MODEL_REACH: f64 = 1.2;
/// Streaks rest after this long without a touch, to save the battery.
const REST: Duration = Duration::from_secs(180);

/// Between the map's buttons and what is under them.
const GAP: i32 = 10;

/// The page's name in the window's stack.
const PAGE: &str = "map";
/// Zoom buttons appear on maps at least this wide. Narrower ones are phones, where fingers do it.
const WIDE: f64 = 600.0;
/// Two taps closer together than this zoom in.
const DOUBLE_TAP: Duration = Duration::from_millis(260);

/// Cached map textures extend beyond the viewport so they can follow small pans and zooms.
fn covers_view(from: &Viewport, to: &Viewport) -> bool {
    let (x, y, w, h) = draw::placed(from, to, MARGIN);
    x <= 0.0 && y <= 0.0 && x + w >= to.w && y + h >= to.h
}

/// Opens the alert details dialog.
pub type ShowAlerts = Box<dyn Fn(&[Alert])>;

pub struct MapOptions {
    pub place: Place,
    pub utc_offset_sec: i32,
    pub units: Units,
    /// Set for screenshot checks, which also replaces every request with fixtures.
    pub fixed_now: Option<i64>,
    pub fill: Fill,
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
    Model(Viewport),
    Particles(Viewport),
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
            Self::Model(_) => "model".into(),
            Self::Particles(_) => "particles".into(),
            Self::Details(_) => "details".into(),
        }
    }
}

enum Done {
    Pixels(Pixels),
    RadarTime(RadarSector, Latest),
    SatelliteTime(Goes, Latest),
    Alerts(MapAlerts),
    Smoke(Smoke),
    Model(Viewport, Series<Reading>),
    Particles(Viewport, Series<f64>),
    Details(Vec<Alert>),
}

struct Tile {
    /// Empty for radar, which is coloured by kind when first drawn.
    texture: gdk::MemoryTexture,
    kinds: RefCell<Vec<((PrecipKind, bool), gdk::MemoryTexture)>>,
    values: Option<Vec<u8>>,
    used: Cell<u64>,
}

impl Tile {
    /// The radar image in the colours of one kind, made when first needed.
    fn for_kind(&self, kind: PrecipKind, dark: bool) -> gdk::MemoryTexture {
        let mut kinds = self.kinds.borrow_mut();
        if let Some((_, t)) = kinds.iter().find(|(k, _)| *k == (kind, dark)) {
            return t.clone();
        }
        let (w, h) = (self.texture.width(), self.texture.height());
        let values = self.values.as_deref().unwrap_or_default();
        let t = draw::radar_pixels(values, w, h, kind, dark).texture();
        kinds.push(((kind, dark), t.clone()));
        t
    }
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

type Masks = Vec<(PrecipKind, Option<gdk::MemoryTexture>)>;

/// What the map draws below and above the streaks, kept as textures until something changes.
struct Overlay {
    under: gdk::MemoryTexture,
    over: gdk::MemoryTexture,
    /// Where `over` has text, in its own pixels.
    labels: Vec<(f64, f64, f64, f64)>,
    view: Viewport,
    settled: bool,
    /// The time shown, to five minutes.
    at: i64,
    /// When the next drawn alert expires, so its outline goes even if the map stays still.
    until: Option<i64>,
}

struct Widgets {
    canvas: MapCanvas,
    side: gtk::Box,
    zoom: gtk::Box,
    title: adw::WindowTitle,
    fills: Vec<(Fill, gtk::ToggleButton)>,
    streaks_btn: gtk::ToggleButton,
    gusts_btn: gtk::ToggleButton,
    alerts_btn: gtk::ToggleButton,
    play: gtk::Button,
    slider: gtk::Scale,
    hours: gtk::DrawingArea,
    caption: gtk::Label,
    time: gtk::Label,
    legend: gtk::DrawingArea,
    about: gtk::Label,
    layers: gtk::Button,
    /// Close the map: at the top in wide windows, else in reach of a thumb.
    down: gtk::Button,
    leave: gtk::Button,
    put_away: gtk::Button,
    sheet: gtk::Revealer,
    bottom: gtk::Box,
    card: Card,
    status: gtk::Box,
    status_text: gtk::Label,
    retry: gtk::Button,
}

/// The tapped point's readings, on a card that rises from the time slider.
struct Card {
    widget: gtk::Revealer,
    swatch: gtk::DrawingArea,
    color: Rc<Cell<Option<(f64, f64, f64)>>>,
    fill: gtk::Label,
    arrow: gtk::DrawingArea,
    /// Where the wind comes from, in degrees.
    from: Rc<Cell<f64>>,
    wind: gtk::Label,
    gusts: gtk::Label,
    close: gtk::Button,
    alert: gtk::Button,
    alert_name: gtk::Label,
    /// Colors the alert button like its outline on the map.
    alert_css: gtk::CssProvider,
}

/// What is on show at a point.
#[derive(Default)]
struct PointReading {
    fill: Option<String>,
    mark: Option<Mark>,
    wind: Option<WindReading>,
    alerts: Vec<MapAlert>,
}

struct WindReading {
    /// `SW 13 mph`, or why there is none.
    words: String,
    /// Speed alone, for beside an arrow, and where the wind comes from. `None` when calm or not loaded.
    arrow: Option<(String, f64)>,
    gusts: Option<String>,
}

impl WindReading {
    fn line(&self) -> String {
        match &self.gusts {
            Some(g) => format!("{}, {g}", self.words),
            None => self.words.clone(),
        }
    }
}

impl Card {
    fn new() -> Self {
        let color: Rc<Cell<Option<(f64, f64, f64)>>> = Rc::default();
        let small = |size: i32| {
            gtk::DrawingArea::builder()
                .content_width(size)
                .content_height(size)
                .valign(gtk::Align::Center)
                .accessible_role(gtk::AccessibleRole::Presentation)
                .build()
        };
        let swatch = small(16);
        let c = color.clone();
        swatch.set_draw_func(move |_, cr, w, h| {
            if let Some((r, g, b)) = c.get() {
                cr.set_source_rgb(r, g, b);
                rounded(cr, f64::from(w), f64::from(h), 5.0);
                let _ = cr.fill();
            }
        });
        let from = Rc::new(Cell::new(0.0f64));
        let arrow = small(18);
        let f = from.clone();
        arrow.set_draw_func(move |area, cr, w, h| {
            let ink = area.color();
            cr.set_source_rgb(
                f64::from(ink.red()),
                f64::from(ink.green()),
                f64::from(ink.blue()),
            );
            cr.translate(f64::from(w) / 2.0, f64::from(h) / 2.0);
            // Drawn pointing down, the way a north wind blows
            cr.rotate(f.get().to_radians());
            for (x, y) in [(0.0, 8.0), (-6.0, -7.0), (0.0, -3.5), (6.0, -7.0)] {
                cr.line_to(x, y);
            }
            cr.close_path();
            let _ = cr.fill();
        });
        let fill = label(&["reading-fill"]);
        fill.set_wrap(true);
        fill.set_lines(2);
        fill.set_ellipsize(gtk::pango::EllipsizeMode::End);
        fill.set_hexpand(true);
        let wind = label(&["reading-fill"]);
        let gusts = label(&["meta-label"]);
        let close = icon_button("window-close-symbolic", "Close");
        let row = gtk::Box::builder().spacing(8).build();
        row.append(&swatch);
        row.append(&fill);
        row.append(&arrow);
        row.append(&wind);
        row.append(&gusts);
        row.append(&close);
        let alert_name = label(&[]);
        alert_name.set_hexpand(true);
        alert_name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let inside = gtk::Box::builder().spacing(10).build();
        inside.append(&Icon::Warning.image(19));
        inside.append(&alert_name);
        inside.append(&Icon::Next.image(16));
        let alert = gtk::Button::builder()
            .child(&inside)
            .css_classes(["point-alert"])
            .tooltip_text("Read the alert")
            .build();
        let alert_css = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &alert.display(),
            &alert_css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .css_classes(["sheet", "point-card"])
            .build();
        body.append(&row);
        body.append(&alert);
        let clamp = adw::Clamp::builder().maximum_size(460).child(&body).build();
        let widget = riser(&clamp);
        Self {
            widget,
            swatch,
            color,
            fill,
            arrow,
            from,
            wind,
            gusts,
            close,
            alert,
            alert_name,
            alert_css,
        }
    }

    fn set(&self, r: &PointReading, dark: bool) {
        self.color.set(r.mark.map(|m| m.color(dark)));
        self.swatch.set_visible(r.mark.is_some());
        self.swatch.queue_draw();
        let nothing = r.fill.is_none() && r.wind.is_none() && r.alerts.is_empty();
        self.fill.set_label(match &r.fill {
            Some(f) => f,
            None if nothing => "Nothing to read here",
            None => "",
        });
        let arrow = r.wind.as_ref().and_then(|w| w.arrow.as_ref());
        self.arrow.set_visible(arrow.is_some());
        self.from.set(arrow.map_or(0.0, |a| a.1));
        self.arrow.queue_draw();
        self.wind.set_visible(r.wind.is_some());
        self.gusts.set_visible(false);
        if let Some(w) = &r.wind {
            self.wind.set_label(arrow.map_or(&w.words, |a| &a.0));
            self.wind.set_tooltip_text(Some(&w.line()));
            self.gusts.set_visible(w.gusts.is_some());
            self.gusts.set_label(w.gusts.as_deref().unwrap_or_default());
        }
        // Without a color to name, the wind leads
        self.fill.set_visible(r.fill.is_some() || nothing);
        self.gusts.set_hexpand(r.fill.is_none());
        self.wind
            .set_hexpand(r.fill.is_none() && r.wind.as_ref().is_some_and(|w| w.gusts.is_none()));
        self.alert.set_visible(!r.alerts.is_empty());
        if let Some(a) = r.alerts.first() {
            self.alert_name.set_label(&match r.alerts.len() {
                1 => a.alert.event.clone(),
                n => format!("{} +{}", a.alert.event, n - 1),
            });
            let c = draw::hazard_color(&a.alert.event, dark);
            let (ink, _) = draw::ink(dark);
            let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0) as u8;
            // Most of the way to the ink for the words, so every hazard's color stays readable
            let mix = |a: f64, b: f64| byte(a + (b - a) * 0.45);
            self.alert_css.load_from_string(&format!(
                ".sheet button.point-alert {{ background: rgba({r}, {g}, {b}, 0.24); color: rgb({}, {}, {}); \
                 box-shadow: inset 0 0 0 1px rgba({r}, {g}, {b}, 0.6); }}",
                mix(c.0, ink.0),
                mix(c.1, ink.1),
                mix(c.2, ink.2),
                r = byte(c.0),
                g = byte(c.1),
                b = byte(c.2),
            ));
        }
    }
}

pub fn rounded(cr: &gtk::cairo::Context, w: f64, h: f64, r: f64) {
    use std::f64::consts::FRAC_PI_2 as Q;
    cr.new_sub_path();
    cr.arc(w - r, r, r, -Q, 0.0);
    cr.arc(w - r, h - r, r, 0.0, Q);
    cr.arc(r, h - r, r, Q, 2.0 * Q);
    cr.arc(r, r, r, 2.0 * Q, 3.0 * Q);
    cr.close_path();
}

/// Holds something that rises from the bottom edge, and takes no touches while down.
fn riser(child: &impl IsA<gtk::Widget>) -> gtk::Revealer {
    let r = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideUp)
        .transition_duration(180)
        .valign(gtk::Align::End)
        .child(child)
        .visible(false)
        .build();
    r.connect_child_revealed_notify(|r| {
        if !r.is_child_revealed() && !r.reveals_child() {
            r.set_visible(false);
        }
    });
    r
}

struct MapView {
    opts: MapOptions,
    ui: Widgets,
    jobs: async_channel::Sender<Job>,
    view: Cell<Viewport>,
    fill: Cell<Fill>,
    dark: Cell<bool>,
    /// A finger, fling, or zoom animation is in progress.
    moving: Cell<bool>,
    last_motion_request: Cell<Option<Instant>>,
    animation: RefCell<Option<adw::TimedAnimation>>,
    pin: Cell<Option<(f64, f64)>>,
    /// The last tap, and the reading it will ask for unless a second tap follows.
    tapped: Cell<Option<(f64, f64)>>,
    tap_wait: RefCell<Option<glib::SourceId>>,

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
    model: RefCell<Feed<(Viewport, Series<Reading>)>>,
    particles: RefCell<Feed<(Viewport, Series<f64>)>>,

    /// Where each kind of precipitation falls, for this view and time.
    masks: RefCell<Option<(Viewport, i64, Rc<Masks>)>>,
    flow: RefCell<Flow>,
    /// Wind for the streaks, and its time. It eases towards the chosen time, so directions turn smoothly.
    flow_field: RefCell<Option<(f64, Grid<Reading>)>>,
    flow_tick: RefCell<Option<gtk::TickCallbackId>>,
    touched: Cell<Instant>,

    /// Position on the slider.
    step: Cell<usize>,
    /// The forecast hour being looked at, so it stays put as the clock passes the hour.
    held: Cell<Option<i64>>,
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

/// A layer button: its icon over its name.
fn tile(icon: Icon, name: &str) -> gtk::ToggleButton {
    let inside = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .valign(gtk::Align::Center)
        .build();
    inside.append(&icon.image(20));
    inside.append(&gtk::Label::new(Some(name)));
    let b = gtk::ToggleButton::builder()
        .child(&inside)
        .css_classes(["tile"])
        .build();
    b.update_property(&[gtk::accessible::Property::Label(name)]);
    b
}

fn label(css: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .xalign(0.0)
        .css_classes(css.to_vec())
        .build()
}

/// Slides the map up over everything else in `stack`.
pub fn open_map_page(stack: &gtk::Stack, opts: MapOptions) {
    if stack.child_by_name(PAGE).is_some() {
        return;
    }
    let title = adw::WindowTitle::new(&opts.place.display_title(), "");
    let header = adw::HeaderBar::builder()
        .title_widget(&title)
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    let down = icon_button("go-down-symbolic", "Close map");
    down.add_css_class("map-close");
    down.set_visible(false);
    header.pack_start(&down);

    let canvas = MapCanvas::new();
    canvas.update_property(&[gtk::accessible::Property::Label("Weather map")]);
    let zoom_in = icon_button("list-add-symbolic", "Zoom in");
    let zoom_out = icon_button("list-remove-symbolic", "Zoom out");
    let recenter = icon_button("find-location-symbolic", &format!("Back to {}", opts.place.name));
    let side = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .margin_bottom(GAP)
        .margin_end(10)
        .css_classes(["map-side"])
        .build();
    let layers = icon_button("map-layers-symbolic", "Layers");
    let zoom = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .visible(false)
        .build();
    zoom.append(&zoom_in);
    zoom.append(&zoom_out);
    side.append(&zoom);
    side.append(&recenter);
    side.append(&layers);
    // Within reach of the thumb that opened the map. Wide windows have it at the top, where a pointer looks.
    let leave = icon_button("go-down-symbolic", "Close map");
    side.append(&leave);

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

    let map = gtk::Overlay::builder().child(&canvas).vexpand(true).build();
    map.add_overlay(&side);
    map.add_overlay(&status);
    let card = Card::new();
    map.add_overlay(&card.widget);

    // One color at a time
    let grid = gtk::Grid::builder()
        .column_spacing(7)
        .row_spacing(7)
        .column_homogeneous(true)
        .build();
    let mut fills: Vec<(Fill, gtk::ToggleButton)> = Vec::new();
    for (i, f) in Fill::ALL.into_iter().enumerate() {
        let b = tile(f.icon(), f.title());
        b.add_css_class("one");
        b.set_active(f == opts.fill);
        b.set_group(fills.first().map(|(_, first)| first));
        grid.attach(&b, i as i32 % 3, i as i32 / 3, 1, 1);
        fills.push((f, b));
    }

    let marks = gtk::Box::builder().spacing(7).homogeneous(true).build();
    let mark = |icon: Icon, label: &str, tip: &str, on: bool| {
        let b = tile(icon, label);
        b.add_css_class("mark");
        b.set_active(on);
        b.set_tooltip_text(Some(tip));
        marks.append(&b);
        b
    };
    let streaks_btn = mark(Icon::Wind, "Wind", "Show the wind as moving streaks", true);
    let gusts_btn = mark(
        Icon::Gusts,
        "Gusts",
        "Show gusts as faster, thinner streaks",
        false,
    );
    let alerts_btn = mark(
        Icon::Warning,
        "Alerts",
        "Show NWS warnings, watches, and advisories",
        true,
    );

    let play = icon_button("media-playback-start-symbolic", "Play");
    play.set_valign(gtk::Align::Center);
    let slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, LAST as f64, 1.0);
    slider.set_hexpand(true);
    slider.set_draw_value(false);
    slider.set_has_origin(false);
    slider.set_value(NOW as f64);
    slider.update_property(&[gtk::accessible::Property::Label("Map time")]);
    let hours = gtk::DrawingArea::builder().content_height(20).build();
    let caption = label(&["map-caption"]);
    caption.set_hexpand(true);
    caption.set_xalign(1.0);
    caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let time = label(&["radar-time-label"]);
    let read = gtk::Box::builder().spacing(8).css_classes(["map-read"]).build();
    read.append(&time);
    read.append(&caption);
    let when = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .hexpand(true)
        .build();
    when.append(&read);
    when.append(&slider);
    when.append(&hours);
    let controls = gtk::Box::builder()
        .spacing(8)
        .css_classes(["map-controls"])
        .build();
    controls.append(&play);
    controls.append(&when);

    let about = label(&["map-about"]);
    about.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let legend = gtk::DrawingArea::builder()
        .content_height(36)
        .margin_top(2)
        .margin_bottom(8)
        .hexpand(true)
        .margin_start(14)
        .margin_end(14)
        .build();
    let heading = |text: &str| {
        let l = label(&["map-heading"]);
        l.set_label(text);
        l.set_hexpand(true);
        l
    };
    let sheet_title = gtk::Label::builder()
        .label("Map layers")
        .css_classes(["sheet-title"])
        .build();
    let put_away = icon_button("window-close-symbolic", "Close");
    put_away.add_css_class("sheet-close");
    let head = gtk::CenterBox::new();
    head.set_center_widget(Some(&sheet_title));
    head.set_end_widget(Some(&put_away));
    let sources = gtk::Button::builder()
        .label("Data and licenses")
        .halign(gtk::Align::Center)
        .css_classes(["sheet-link"])
        .build();
    sources.connect_clicked(crate::credits::present);
    let menu = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(7)
        .css_classes(["sheet", "map-menu"])
        .build();
    menu.append(&head);
    menu.append(&heading("Color"));
    menu.append(&grid);
    menu.append(&heading("On top"));
    menu.append(&marks);
    menu.append(&sources);
    let sheet = riser(&adw::Clamp::builder().maximum_size(460).child(&menu).build());

    let bottom = gtk::Box::new(gtk::Orientation::Vertical, 0);
    bottom.append(&controls);
    bottom.append(&about);
    bottom.append(&legend);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&map);
    body.append(&bottom);
    // The layers cover the time slider first, and only then the map
    let body = gtk::Overlay::builder().child(&body).build();
    body.add_overlay(&sheet);
    let page = adw::ToolbarView::new();
    page.add_css_class("map-page");
    page.add_top_bar(&header);
    page.set_content(Some(&body));

    // Slides down, and lets go of the page once it is out of sight
    let close: Rc<dyn Fn()> = {
        let (stack, page) = (stack.downgrade(), page.downgrade());
        Rc::new(move || {
            let (Some(stack), Some(page)) = (stack.upgrade(), page.upgrade()) else {
                return;
            };
            if stack.visible_child().as_ref() != Some(page.upcast_ref()) {
                return;
            }
            if let Some(home) = stack.first_child() {
                stack.set_transition_type(gtk::StackTransitionType::UnderDown);
                stack.set_visible_child(&home);
            }
            if !stack.is_transition_running() {
                stack.remove(&page);
                return;
            }
            let page = page.downgrade();
            let waiting: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
            let own = waiting.clone();
            let id = stack.connect_transition_running_notify(move |stack| {
                if stack.is_transition_running() {
                    return;
                }
                if let Some(id) = own.take() {
                    stack.disconnect(id);
                }
                if let Some(page) = page.upgrade() {
                    stack.remove(&page);
                }
            });
            waiting.replace(Some(id));
        })
    };
    let c = close.clone();
    down.connect_clicked(move |_| c());
    let c = close.clone();
    leave.connect_clicked(move |_| c());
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
    let fill = opts.fill;
    let map = Rc::new(MapView {
        opts,
        ui: Widgets {
            canvas,
            side,
            zoom,
            title,
            fills,
            streaks_btn,
            gusts_btn,
            alerts_btn,
            play,
            slider,
            hours,
            caption,
            time,
            legend,
            about,
            layers,
            down,
            leave,
            put_away,
            sheet,
            bottom,
            card,
            status,
            status_text,
            retry,
        },
        jobs: job_tx,
        view: Cell::new(view),
        fill: Cell::new(fill),
        dark: Cell::new(adw::StyleManager::default().is_dark()),
        moving: Cell::new(false),
        last_motion_request: Cell::new(None),
        animation: RefCell::new(None),
        pin: Cell::new(None),
        tapped: Cell::new(None),
        tap_wait: RefCell::new(None),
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
        model: RefCell::default(),
        particles: RefCell::default(),
        masks: RefCell::new(None),
        flow: RefCell::default(),
        flow_field: RefCell::new(None),
        flow_tick: RefCell::new(None),
        touched: Cell::new(Instant::now()),
        step: Cell::new(NOW),
        held: Cell::new(None),
        looping: Cell::new(false),
        playing: RefCell::new(None),
        hold: Cell::new(0),
        ticker: RefCell::new(None),
        theme: RefCell::new(None),
    });
    map.connect(&page, &zoom_in, &zoom_out, &recenter);
    // A slow request must not keep a closed map in memory
    let results = done_rx.clone();
    page.connect_parent_notify(move |p| {
        if p.parent().is_none() {
            results.close();
        }
    });
    map.sync_fill();
    let keys = gtk::EventControllerKey::new();
    let (c, w) = (close.clone(), Rc::downgrade(&map));
    keys.connect_key_pressed(move |_, key, _, _| {
        if key != gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        // One thing at a time: the layers, then the card, then the map
        let mut done = false;
        with(&w, |m| done = m.put_down());
        if !done {
            c();
        }
        glib::Propagation::Stop
    });
    page.add_controller(keys);

    #[cfg(feature = "look")]
    look::script(&map, close);

    let canvas = map.ui.canvas.clone();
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
    stack.add_named(&page, Some(PAGE));
    stack.set_transition_type(gtk::StackTransitionType::OverUp);
    stack.set_visible_child(&page);
    canvas.grab_focus();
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
        Job::Model(view) => Ok(Done::Model(
            *view,
            grid::fetch_model(cache, &grid::grid_points(&reach(view)))?,
        )),
        Job::Particles(view) => Ok(Done::Particles(
            *view,
            grid::fetch_particles(cache, &grid::grid_points(&reach(view)))?,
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

/// The view with a little more on every side, for the model grid.
fn reach(v: &Viewport) -> Viewport {
    Viewport {
        w: v.w * MODEL_REACH,
        h: v.h * MODEL_REACH,
        ..*v
    }
}

fn finish_tile(mut data: Vec<u8>, w: i32, h: i32, kind: TileKind) -> Pixels {
    match kind {
        TileKind::Radar { .. } => Pixels {
            values: Some(imagery::read_radar(&mut data)),
            data,
            w,
            h,
            stride: w as usize * 4,
        },
        TileKind::Satellite { dark } => Pixels {
            values: Some(imagery::read_satellite(&mut data, w as usize, dark)),
            data,
            w,
            h,
            stride: w as usize * 4,
        },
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
        Job::Model(v) => Done::Model(*v, fx::model(&reach(v), now)),
        Job::Particles(v) => Done::Particles(*v, fx::particles(&reach(v), now)),
        Job::Details(a) => Done::Details(a.iter().map(|a| a.alert.clone()).collect()),
    })
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
}

/// Runs `f` with the map if the page is still open.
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
        page: &adw::ToolbarView,
        zoom_in: &gtk::Button,
        zoom_out: &gtk::Button,
        recenter: &gtk::Button,
    ) {
        let weak = || Rc::downgrade(self);
        let ui = &self.ui;

        let w = weak();
        ui.canvas
            .connect_paint(move |snap, vw, vh| with(&w, |m| m.paint(snap, vw, vh)));
        // Names are left out under the card, once it is where it stays
        let w = weak();
        ui.card.widget.connect_child_revealed_notify(move |_| {
            with(&w, |m| {
                m.overlay_dirty.set(true);
                m.ui.canvas.queue_draw();
            })
        });
        let w = weak();
        ui.canvas.connect_resized(move |vw, vh| {
            with(&w, |m| {
                let v = m.view.get();
                if (v.w, v.h) != (vw, vh) {
                    m.view.set(Viewport { w: vw, h: vh, ..v }.clamped());
                    // Not from inside layout
                    let w = Rc::downgrade(m);
                    glib::idle_add_local_once(move || {
                        with(&w, |m| {
                            let wide = vw >= WIDE;
                            m.ui.zoom.set_visible(wide);
                            m.ui.down.set_visible(wide);
                            m.ui.leave.set_visible(!wide);
                            m.refresh();
                        })
                    });
                }
            });
        });
        let w = weak();
        ui.legend.set_draw_func(move |_, cr, width, _| {
            with(&w, |m| {
                let _ = draw::legend(
                    cr,
                    f64::from(width),
                    m.fill.get(),
                    m.step.get() > NOW,
                    m.opts.units,
                    m.dark.get(),
                    m.pin_reading().and_then(|r| r.mark),
                );
            });
        });

        let w = weak();
        ui.hours.set_draw_func(move |_, cr, _, _| {
            with(&w, |m| {
                let _ = m.paint_hours(cr);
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
        ui.layers
            .connect_clicked(move |_| with(&w, |m| m.show_layers(!m.ui.sheet.reveals_child())));
        let w = weak();
        ui.put_away
            .connect_clicked(move |_| with(&w, |m| m.show_layers(false)));
        let w = weak();
        ui.sheet
            .child()
            .unwrap()
            .add_controller(swipe_down(move || with(&w, |m| m.show_layers(false))));
        let w = weak();
        ui.card
            .widget
            .child()
            .unwrap()
            .add_controller(swipe_down(move || with(&w, |m| m.unpin())));
        let w = weak();
        ui.card.close.connect_clicked(move |_| with(&w, |m| m.unpin()));
        let w = weak();
        ui.card.alert.connect_clicked(move |_| {
            with(&w, |m| {
                m.open_pin_alerts();
            })
        });
        let w = weak();
        ui.retry.connect_clicked(move |_| with(&w, |m| m.act()));
        for (f, b) in &ui.fills {
            let (w, f) = (weak(), *f);
            b.connect_toggled(move |b| {
                // The button being left also says so
                if b.is_active() {
                    with(&w, |m| {
                        m.fill.set(f);
                        m.sync_fill();
                        m.refresh();
                    });
                }
            });
        }
        for b in [&ui.streaks_btn, &ui.gusts_btn, &ui.alerts_btn] {
            let w = weak();
            b.connect_toggled(move |_| {
                with(&w, |m| {
                    m.touched.set(Instant::now());
                    m.overlay_dirty.set(true);
                    m.ui.hours.queue_draw();
                    m.refresh();
                });
            });
        }
        let w = weak();
        ui.play.connect_clicked(move |_| with(&w, |m| m.toggle_play()));
        let w = weak();
        ui.slider.connect_value_changed(move |s| {
            with(&w, |m| {
                let step = (s.value().round() as usize).min(LAST);
                if m.step.replace(step) == step {
                    return;
                }
                m.touched.set(Instant::now());
                m.held.set((step > NOW).then(|| m.time_of(step)));
                m.looping.set(true);
                m.ui.legend.queue_draw();
                m.refresh();
            });
        });

        // The hour marks follow the slider's own geometry
        let w = weak();
        ui.slider
            .connect_map(move |_| with(&w, |m| m.ui.hours.queue_draw()));

        self.connect_gestures();

        // Newer images, expiring alerts, and retries
        let w = weak();
        self.ticker
            .replace(Some(glib::timeout_add_seconds_local(5, move || {
                match w.upgrade() {
                    Some(m) => {
                        if !m.out_of_sight() {
                            m.refresh();
                        }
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
                    m.ui.hours.queue_draw();
                    m.refresh();
                });
            })));

        let w = weak();
        page.connect_parent_notify(move |p| {
            if p.parent().is_some() {
                return;
            }
            with(&w, |m| {
                for id in [m.playing.take(), m.ticker.take(), m.tap_wait.take()]
                    .into_iter()
                    .flatten()
                {
                    id.remove();
                }
                if let Some(id) = m.theme.take() {
                    adw::StyleManager::default().disconnect(id);
                }
                if let Some(id) = m.flow_tick.take() {
                    id.remove();
                }
                m.stop_glide();
                gtk::style_context_remove_provider_for_display(&p.display(), &m.ui.card.alert_css);
                m.queue.borrow_mut().clear();
                // Workers stop, their sender drops, and the receive loop lets go of the map
                m.jobs.close();
            });
        });
    }

    fn connect_gestures(self: &Rc<Self>) {
        let canvas = &self.ui.canvas;
        let start = Rc::new(Cell::new(self.view.get()));
        let pinching = Rc::new(Cell::new(false));
        let tap = Rc::new(Cell::new(false));
        let quick_zoom = Rc::new(Cell::new(None::<(f64, f64)>));
        let trail: Rc<RefCell<VecDeque<(Instant, f64, f64)>>> = Rc::default();

        let drag = gtk::GestureDrag::new();
        let pinch = gtk::GestureZoom::new();
        // Let pinch see both touches before the single-pointer drag handles them.
        pinch.set_propagation_phase(gtk::PropagationPhase::Capture);

        let (w, s, t, tr, p, q) = (
            Rc::downgrade(self),
            start.clone(),
            tap.clone(),
            trail.clone(),
            pinching.clone(),
            quick_zoom.clone(),
        );
        drag.connect_drag_begin(move |_, x, y| {
            if p.get() {
                return;
            }
            with(&w, |m| {
                let second = m
                    .tapped
                    .take()
                    .is_some_and(|(tx, ty)| (x - tx).hypot(y - ty) < 40.0);
                if let Some(id) = m.tap_wait.take() {
                    id.remove();
                }
                q.set(second.then_some((x, y)));
                m.ui.canvas.grab_focus();
                m.stop_glide();
                m.moving.set(true);
                s.set(m.view.get());
                t.set(true);
                tr.borrow_mut().clear();
            });
        });
        let (w, t, tr, p, q) = (
            Rc::downgrade(self),
            tap.clone(),
            trail.clone(),
            pinching.clone(),
            quick_zoom.clone(),
        );
        drag.connect_drag_update(move |_, dx, dy| {
            let threshold = if q.get().is_some() { dy.abs() } else { dx.hypot(dy) };
            if p.get() || (t.get() && threshold < 9.0) {
                return;
            }
            with(&w, |m| {
                t.set(false);
                let v = start.get();
                let now = m.view.get();
                let v = Viewport {
                    w: now.w,
                    h: now.h,
                    ..v
                };
                if let Some((x, y)) = q.get() {
                    // Drag up to zoom in, keeping the point under the second tap anchored.
                    m.view.set(v.zoomed_about(x, y, v.zoom - dy / 140.0));
                } else {
                    m.view.set(v.panned(dx, dy));
                    let mut tr = tr.borrow_mut();
                    tr.push_back((Instant::now(), dx, dy));
                    while tr.len() > 2 && tr[0].0.elapsed() > Duration::from_millis(90) {
                        tr.pop_front();
                    }
                }
                m.moved();
            });
        });
        let (w, t, p, q) = (Rc::downgrade(self), tap.clone(), pinching.clone(), quick_zoom);
        drag.connect_drag_end(move |g, dx, dy| {
            if p.get() {
                return;
            }
            with(&w, |m| {
                m.moving.set(false);
                let zoom_at = q.take();
                if t.replace(false) {
                    if let Some(at) = zoom_at {
                        m.zoom_by(1.0, Some(at));
                    } else if let Some((x, y)) = g.start_point() {
                        m.tap(x, y);
                        m.refresh();
                    }
                    return;
                }
                // Carry on briefly at the speed the finger left with, for panning only.
                if zoom_at.is_none()
                    && let Some((at, x, y)) = trail.borrow().front().copied()
                {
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

        let origin = Rc::new(Cell::new(None));
        let from = Rc::new(Cell::new(self.view.get()));
        let (w, p, o, f, single) = (
            Rc::downgrade(self),
            pinching.clone(),
            origin.clone(),
            from.clone(),
            drag.downgrade(),
        );
        pinch.connect_begin(move |g, _| {
            let Some(center) = g.bounding_box_center() else {
                return;
            };
            with(&w, |m| {
                p.set(true);
                if let Some(single) = single.upgrade() {
                    single.reset();
                }
                g.set_state(gtk::EventSequenceState::Claimed);
                if let Some(id) = m.tap_wait.take() {
                    id.remove();
                }
                m.tapped.take();
                m.stop_glide();
                m.moving.set(true);
                o.set(Some(center));
                f.set(m.view.get());
            });
        });
        let (w, o) = (Rc::downgrade(self), origin.clone());
        pinch.connect_scale_changed(move |g, scale| {
            if let Some((ox, oy)) = o.get() {
                with(&w, |m| {
                    let v = from.get();
                    let (cx, cy) = g.bounding_box_center().unwrap_or((ox, oy));
                    let zoom = v.zoom + scale.max(0.01).log2();
                    m.view.set(v.zoomed_about(ox, oy, zoom).panned(cx - ox, cy - oy));
                    m.moved();
                });
            }
        });
        let end = {
            let w = Rc::downgrade(self);
            let p = pinching.clone();
            move || {
                if origin.take().is_some() {
                    p.set(false);
                    with(&w, |m| {
                        m.moving.set(false);
                        m.refresh();
                    });
                }
            }
        };
        let cancel = end.clone();
        pinch.connect_end(move |_, _| end());
        pinch.connect_cancel(move |_, _| cancel());
        let w = Rc::downgrade(self);
        drag.connect_cancel(move |_, _| {
            if !pinching.get() {
                with(&w, |m| {
                    m.moving.set(false);
                    m.refresh();
                });
            }
        });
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
            let v = m.view.get();
            let pan = |x: f64, y: f64| m.glide(m.view.get().panned(x, y), 160);
            match key {
                gdk::Key::Left => pan(90.0, 0.0),
                gdk::Key::Right => pan(-90.0, 0.0),
                gdk::Key::Up => pan(0.0, 90.0),
                gdk::Key::Down => pan(0.0, -90.0),
                gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => m.zoom_by(1.0, None),
                gdk::Key::minus | gdk::Key::KP_Subtract => m.zoom_by(-1.0, None),
                // Read the middle of the map, then open the alerts found there
                gdk::Key::Return | gdk::Key::KP_Enter if !m.open_pin_alerts() => {
                    m.inspect(v.w / 2.0, v.h / 2.0);
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {}
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        canvas.add_controller(keys);
    }

    /// Redraw while a gesture runs. Tiles are requested as they come into view; data waits for the end.
    fn moved(self: &Rc<Self>) {
        let now = Instant::now();
        self.touched.set(now);
        if self
            .last_motion_request
            .get()
            .is_none_or(|at| now - at >= Duration::from_millis(75))
        {
            self.last_motion_request.set(Some(now));
            self.request();
        }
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

    /// Sets up what depends on the chosen color.
    fn sync_fill(&self) {
        self.touched.set(Instant::now());
        let f = self.fill.get();
        self.toggle_play_off();
        self.ui.legend.set_visible(f != Fill::None);
        self.ui.about.set_visible(f == Fill::None);
        self.ui.legend.queue_draw();
        self.ui.hours.queue_draw();
        self.overlay_dirty.set(true);
    }

    fn toggle_play_off(&self) {
        if let Some(id) = self.playing.take() {
            id.remove();
        }
        self.ui.play.set_icon_name("media-playback-start-symbolic");
        self.ui.play.set_tooltip_text(Some("Play"));
    }

    /// Plays towards now from a past moment, as radar loops do, and otherwise through the next 24 hours.
    fn toggle_play(self: &Rc<Self>) {
        if self.playing.borrow().is_some() {
            self.toggle_play_off();
            return;
        }
        self.touched.set(Instant::now());
        self.ui.play.set_icon_name("media-playback-pause-symbolic");
        self.ui.play.set_tooltip_text(Some("Pause"));
        self.looping.set(true);
        self.hold.set(0);
        // Precipitation runs from the radar into the forecast
        let first = if self.fill.get() == Fill::Precip { 0 } else { NOW };
        if self.step.get() == LAST || (first == 0 && self.step.get() == NOW) {
            self.ui.slider.set_value(first as f64);
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(380), move || {
            let Some(m) = w.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if m.touched.get().elapsed() >= REST {
                // Left running, so stop at now rather than on some other hour
                m.playing.take();
                m.toggle_play_off();
                m.ui.slider.set_value(NOW as f64);
                return glib::ControlFlow::Break;
            }
            if m.out_of_sight() {
                return glib::ControlFlow::Continue;
            }
            let at = m.step.get();
            // Rest at now, and at the end before starting over
            let rest = if at == LAST {
                3
            } else if at == NOW {
                2
            } else {
                0
            };
            if m.hold.get() < rest {
                m.hold.set(m.hold.get() + 1);
                return glib::ControlFlow::Continue;
            }
            let next = if at == LAST { first } else { at + 1 };
            // Wait for a frame rather than flash an empty, dry-looking map
            if m.fill.get() != Fill::Precip || next > NOW || m.frame_ready(next) {
                m.hold.set(0);
                // The slider counts as a touch, but this one is not the user's
                let touched = m.touched.get();
                m.ui.slider.set_value(next as f64);
                m.touched.set(touched);
            }
            glib::ControlFlow::Continue
        });
        self.playing.replace(Some(id));
        self.refresh();
    }

    // ---- Time ----

    /// The moment a slider step stands for.
    fn time_of(&self, step: usize) -> i64 {
        let now = self.now();
        match step {
            NOW => now,
            s if s > NOW => now - now.rem_euclid(HOUR) + (s - NOW) as i64 * HOUR,
            s => match self.frame_ts(s) {
                Some((_, ts)) if self.fill.get() == Fill::Precip => ts,
                _ => now - now.rem_euclid(300) - (NOW - s) as i64 * imagery::RADAR_STEP_SEC,
            },
        }
    }

    fn shown_time(&self) -> i64 {
        self.time_of(self.step.get())
    }

    /// Where a moment falls on the slider, in steps.
    fn step_at(&self, ts: i64) -> f64 {
        let now = self.now();
        let steps = if ts <= now {
            NOW as f64 - (now - ts) as f64 / imagery::RADAR_STEP_SEC as f64
        } else {
            NOW as f64 + ((ts - (now - now.rem_euclid(HOUR))) as f64 / HOUR as f64).max(0.0)
        };
        steps.clamp(0.0, LAST as f64)
    }

    /// The steps for which a color has something to show.
    fn has(&self) -> (usize, usize) {
        match self.fill.get() {
            Fill::Clouds => (NOW, NOW),
            _ => (0, LAST),
        }
    }

    fn fill_ready(&self) -> bool {
        let (a, b) = self.has();
        (a..=b).contains(&self.step.get())
    }

    /// Radar shows for now and the past, and the forecast after that.
    fn radar_shown(&self) -> bool {
        self.fill.get() == Fill::Precip && self.step.get() <= NOW
    }

    /// Now shows every alert not over yet, so tomorrow's watch is seen. A forecast hour shows what applies then.
    fn alert_shown(&self, a: &Alert) -> bool {
        if a.is_expired(self.now()) {
            return false;
        }
        self.step.get() <= NOW || a.is_active_at(self.shown_time())
    }

    fn model_at(&self, ts: i64) -> Option<Grid<Reading>> {
        self.model.borrow().value.as_ref()?.1.at_time(ts)
    }

    /// The screen is off or the window is hidden, so drawing and downloads can wait.
    fn out_of_sight(&self) -> bool {
        self.ui
            .canvas
            .root()
            .and_downcast::<gtk::Window>()
            .is_some_and(|w| w.is_suspended())
    }

    fn wind_on(&self) -> bool {
        self.ui.streaks_btn.is_active() || self.ui.gusts_btn.is_active()
    }

    // ---- Streaks ----

    /// Runs the streaks while there is wind to show and someone may be looking.
    fn sync_flow(self: &Rc<Self>) {
        let ts = self.shown_time() as f64;
        if self.flow_field.borrow().is_none() {
            let field = self.model_at(ts as i64).map(|g| (ts, g));
            self.flow_field.replace(field);
        }
        let run = self.wind_on()
            && self.flow_field.borrow().is_some()
            && map_wind::animated(&self.ui.canvas)
            && self.touched.get().elapsed() < REST;
        if !run {
            if let Some(id) = self.flow_tick.take() {
                id.remove();
            }
            self.ease_flow(1.0);
            return;
        }
        if self.flow_tick.borrow().is_some() {
            return;
        }
        let w = Rc::downgrade(self);
        let last = Cell::new(None::<i64>);
        let id = self.ui.canvas.add_tick_callback(move |_, clock| {
            let Some(m) = w.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let now = clock.frame_time();
            let dt = last.replace(Some(now)).map_or(0.0, |t| (now - t) as f64 / 1e6);
            // After a pause, carry on rather than leap
            let dt = dt.clamp(0.0, 0.1);
            m.ease_flow(dt * 6.0);
            if let Some((_, field)) = m.flow_field.borrow().as_ref() {
                m.flow.borrow_mut().step(dt, &m.view.get(), field);
            }
            m.ui.canvas.queue_draw();
            glib::ControlFlow::Continue
        });
        self.flow_tick.replace(Some(id));
    }

    /// Moves the streaks' time a `share` of the way to the chosen one.
    fn ease_flow(&self, share: f64) {
        let target = self.shown_time() as f64;
        let Some(at) = self.flow_field.borrow().as_ref().map(|f| f.0) else {
            return;
        };
        if (target - at).abs() < 1.0 {
            return;
        }
        let next = at + (target - at) * share.min(1.0);
        let next = if (target - next).abs() < 60.0 {
            target
        } else {
            next
        };
        if let Some(g) = self.model_at(next as i64) {
            self.flow_field.replace(Some((next, g)));
        }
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
        let (cache_key, url, kind) = match self.fill.get() {
            Fill::Precip => {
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
            Fill::Clouds => {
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
        if !self.fill_ready() || (self.fill.get() == Fill::Precip && !self.radar_shown()) {
            return Vec::new();
        }
        let max = match self.fill.get() {
            Fill::Precip if self.sector().bounds().intersects(&v.bounds()) => imagery::RADAR_MAX_Z,
            Fill::Clouds => imagery::SATELLITE_MAX_Z,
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
        if let Some(held) = self.held.get() {
            let now = self.now();
            let ahead = (held - (now - now.rem_euclid(HOUR))) / HOUR;
            let step = NOW + ahead.clamp(0, (LAST - NOW) as i64) as usize;
            if step != self.step.get() {
                self.ui.slider.set_value(step as f64);
                return;
            }
        }
        self.request();
        self.sync_flow();
        self.update_labels();
        self.ui.canvas.queue_draw();
    }

    /// Replaces the waiting queue with what the view needs now, so stale requests are never sent.
    fn request(&self) {
        let v = self.view.get();
        let mut want: Vec<Job> = Vec::new();
        let fill = self.fill.get();
        let sector = self.sector();
        let goes = self.goes();

        if fill == Fill::Precip && sector.bounds().intersects(&v.bounds()) {
            let mut r = self.radar.borrow_mut();
            r.keep_if(|(s, _)| *s == sector);
            if r.due(60) {
                want.push(Job::RadarTime(sector));
            }
        }
        if fill == Fill::Clouds {
            let mut s = self.satellite.borrow_mut();
            s.keep_if(|(g, _)| *g == goes);
            if s.due(60) {
                want.push(Job::SatelliteTime(goes));
            }
        }
        if fill == Fill::Smoke && self.smoke.borrow().due(1800) {
            want.push(Job::Smoke);
        }
        if !self.moving.get() {
            // Fetched for another view: too far off, or at another scale
            let elsewhere = |at: Option<&Viewport>| {
                at.is_none_or(|at| {
                    draw::drift(at, &v) > v.w.min(v.h) * 0.1
                        || (at.zoom - v.zoom).abs() > 0.25
                        || (at.w - v.w).abs() + (at.h - v.h).abs() > 80.0
                })
            };
            // After a failure wait, even if the map moved
            if self.wind_on() || matches!(fill, Fill::Precip | Fill::Temp | Fill::Speed) {
                let f = self.model.borrow();
                if f.due(900) || (elsewhere(f.value.as_ref().map(|m| &m.0)) && f.error.is_none()) {
                    want.push(Job::Model(v));
                }
            }
            if fill == Fill::Smoke && self.step.get() > NOW {
                let f = self.particles.borrow();
                if f.due(3600) || (elsewhere(f.value.as_ref().map(|m| &m.0)) && f.error.is_none()) {
                    want.push(Job::Particles(v));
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
        let frame = self.step.get().min(NOW);
        let mut frames = vec![frame];
        if self.radar_shown() && self.looping.get() && !self.moving.get() {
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
                Job::Model(_) => self.model.borrow_mut().asked = asked,
                Job::Particles(_) => self.particles.borrow_mut().asked = asked,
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
                if self.pin.get().is_some() && !key.starts_with("base:") {
                    // The pin's reading comes from these pixels
                    self.overlay_dirty.set(true);
                }
                self.failed.borrow_mut().remove(key);
                self.tiles.borrow_mut().insert(
                    key.to_string(),
                    Tile {
                        texture: p.texture(),
                        kinds: RefCell::default(),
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
                let keep = (self.step.get() < NOW)
                    .then(|| self.frame_ts(self.step.get()))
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
            Ok(Done::Model(at, series)) => {
                let error = series.error.clone();
                // Keep the streaks' own time, with the new values
                let ts = self
                    .flow_field
                    .borrow()
                    .as_ref()
                    .map_or(self.shown_time() as f64, |f| f.0);
                let field = series.at_time(ts as i64).map(|g| (ts, g));
                self.flow_field.replace(field);
                self.model.borrow_mut().set((at, series), error);
                self.masks.replace(None);
            }
            Ok(Done::Particles(at, series)) => {
                let error = series.error.clone();
                self.particles.borrow_mut().set((at, series), error);
            }
            Ok(Done::Details(alerts)) => (self.opts.show_alerts)(&alerts),
            Err(e) => match key {
                "radar-time" => self.radar.borrow_mut().error = Some(e),
                "satellite-time" => self.satellite.borrow_mut().error = Some(e),
                "alerts" => self.alerts.borrow_mut().error = Some(e),
                "smoke" => self.smoke.borrow_mut().error = Some(e),
                "model" => self.model.borrow_mut().error = Some(e),
                "particles" => self.particles.borrow_mut().error = Some(e),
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

    /// The status card's button: go to a time the color has, or ask again for what failed.
    fn act(self: &Rc<Self>) {
        if !self.fill_ready() {
            self.toggle_play_off();
            self.ui.slider.set_value(NOW as f64);
            return;
        }
        self.failed.borrow_mut().clear();
        self.radar.borrow_mut().asked = None;
        self.satellite.borrow_mut().asked = None;
        self.alerts.borrow_mut().asked = None;
        self.smoke.borrow_mut().asked = None;
        self.model.borrow_mut().asked = None;
        self.particles.borrow_mut().asked = None;
        self.refresh();
    }

    // ---- Words ----

    /// What the map is missing, and whether its button could help. `None` when it is complete.
    fn status(&self) -> Option<(String, bool)> {
        let v = self.view.get();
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
                    format!("{e}. {what} from {}, {age}.", format_clock(latest.ts, off)),
                    true,
                ));
            }
            let (_, waiting, failed) = self.frame_state(self.step.get().min(NOW));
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
        // Model values for the shown time, for a color or for the streaks
        let model = |what: &str| {
            let f = self.model.borrow();
            match (&f.value, &f.error) {
                (Some((_, s)), _) if s.at_time(self.shown_time()).is_none() => {
                    Some((format!("No {} for this time.", what.to_lowercase()), true))
                }
                (Some(_), Some(e)) => Some((format!("{e}. {what} may be out of date."), true)),
                (Some(_), None) => None,
                (None, e) => missing(what, e),
            }
        };
        let fill_status = match self.fill.get() {
            _ if !self.fill_ready() => Some(("Clouds: latest picture only.".to_string(), true)),
            Fill::None => None,
            Fill::Precip if !self.radar_shown() => model("Forecast"),
            Fill::Precip => {
                let r = self.radar.borrow();
                match &r.value {
                    _ if !self.sector().bounds().intersects(&v.bounds()) => {
                        Some(("No US radar coverage here.".to_string(), false))
                    }
                    Some((_, latest)) => tiles("Radar", latest).or_else(|| {
                        let failed =
                            self.model.borrow().error.is_some() && self.model.borrow().value.is_none();
                        failed.then(|| ("Kind of precipitation unavailable.".into(), true))
                    }),
                    None => missing("Radar", &r.error),
                }
            }
            Fill::Clouds => {
                let s = self.satellite.borrow();
                match &s.value {
                    Some((_, latest)) => tiles("Satellite", latest),
                    None => missing("Satellite", &s.error),
                }
            }
            Fill::Smoke if self.step.get() > NOW => {
                let f = self.particles.borrow();
                match (&f.value, &f.error) {
                    (Some(_), Some(e)) => Some((format!("{e}. Smoke forecast may be out of date."), true)),
                    (Some((_, s)), None) if s.at_time(self.shown_time()).is_none() => {
                        Some(("No smoke forecast for this time.".into(), false))
                    }
                    (Some(_), None) => None,
                    (None, e) => missing("Smoke forecast", e),
                }
            }
            Fill::Smoke => {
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
            Fill::Temp => model("Temperature"),
            Fill::Speed => model("Wind"),
        };
        let wind_status = || self.wind_on().then(|| model("Wind")).flatten();
        fill_status.or_else(wind_status).or_else(|| {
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
        let shown = ui.status.is_visible();
        ui.status.set_visible(status.is_some());
        if shown != ui.status.is_visible() {
            // Names move out from under the card
            self.overlay_dirty.set(true);
        }
        if let Some((text, retry)) = status {
            ui.status_text.set_label(&text);
            ui.retry.set_visible(retry);
            ui.retry
                .set_label(if self.fill_ready() { "Retry" } else { "Go to now" });
        }
        let on: Vec<&str> = [
            (self.fill.get() != Fill::None).then(|| self.fill.get().title()),
            ui.streaks_btn.is_active().then_some("Wind"),
            ui.gusts_btn.is_active().then_some("Gusts"),
            ui.alerts_btn.is_active().then_some("Alerts"),
        ]
        .into_iter()
        .flatten()
        .collect();
        ui.title.set_subtitle(&on.join(" · "));
        // Alerts may have arrived, and the clock moves on
        ui.hours.queue_draw();

        let step = self.step.get();
        let ts = self.shown_time();
        let when = match step {
            NOW => "Now".to_string(),
            s if s > NOW => format!("In {} h", s - NOW),
            _ => format_age(ts, self.now()),
        };
        let latest = |l: &Latest| format_clock(l.ts, off);
        let source = match self.fill.get() {
            Fill::Precip if step == NOW => self
                .radar
                .borrow()
                .value
                .as_ref()
                .map(|(_, l)| format!("radar {}", latest(l))),
            Fill::Precip if step < NOW => Some("radar".into()),
            Fill::Clouds if step == NOW => self
                .satellite
                .borrow()
                .value
                .as_ref()
                .map(|(g, l)| format!("{} {}", g.name(), latest(l))),
            // The analysis day is a UTC date
            Fill::Smoke if step <= NOW => self.smoke.borrow().value.as_ref().map(|k| match k.window() {
                Some((a, b)) => {
                    let day = format_day_short(a, off);
                    // Today goes without saying, and the line is short
                    let day = if day == format_day_short(self.now(), off) {
                        String::new()
                    } else {
                        day + " "
                    };
                    format!("seen {day}{} to {}", format_clock(a, off), format_clock(b, off))
                }
                None => format!("seen {} (UTC day)", format_day_short(k.day, 0)),
            }),
            Fill::Smoke => Some("PM2.5 forecast, µg/m³".into()),
            _ if step > NOW => Some("forecast".into()),
            _ => None,
        };
        let caption = source.map_or(when.clone(), |s| format!("{when} · {s}"));
        ui.caption.set_label(&caption);
        ui.time.set_label(&format_clock(ts, off));
        ui.slider
            .update_property(&[gtk::accessible::Property::ValueText(&format!(
                "{}, {caption}",
                format_clock(ts, off)
            ))]);
        ui.about
            .set_label(match (ui.streaks_btn.is_active(), ui.gusts_btn.is_active()) {
                (true, true) => "Streaks move with the wind. Thin ones are gusts.",
                (true, false) => "Streaks move with the wind. Longer is stronger.",
                (false, true) => "Thin streaks move at gust speed.",
                (false, false) => "Pick a color or turn on the wind in Layers.",
            });

        let reading = self.pin_reading();
        if let Some(r) = &reading {
            ui.card.set(r, self.dark.get());
        }
        ui.legend.queue_draw();
        let words = reading.map_or(String::new(), |r| {
            r.fill
                .into_iter()
                .chain(r.wind.map(|w| w.line()))
                .chain(r.alerts.iter().map(|a| a.alert.event.clone()))
                .collect::<Vec<_>>()
                .join(", ")
        });
        ui.canvas
            .update_property(&[gtk::accessible::Property::Description(&words)]);
    }

    /// Wind at a point, when it is on show.
    fn wind_at(&self, model: Option<&Grid<Reading>>, lat: f64, lon: f64) -> Option<WindReading> {
        if !self.wind_on() && self.fill.get() != Fill::Speed {
            return None;
        }
        let units = self.opts.units;
        let Some(r) = model.and_then(|g| g.at(lat, lon)) else {
            return Some(WindReading {
                words: "Wind not loaded".into(),
                arrow: None,
                gusts: None,
            });
        };
        let speed = format!("{:.0} {}", units.wind(r.wind_kmh), units.wind_unit());
        let calm = r.wind_kmh < 3.0;
        let asked = self.ui.gusts_btn.is_active();
        let gusts = match r.gust_kmh {
            Some(g) if asked || units.wind(g) - units.wind(r.wind_kmh) >= 5.0 => {
                Some(format!("gusts {:.0}", units.wind(g)))
            }
            None if asked => Some("gusts not reported".into()),
            _ => None,
        };
        Some(WindReading {
            words: if calm {
                "Calm".into()
            } else {
                format!(
                    "{} {speed}",
                    deg_to_cardinal(r.from_deg.round().rem_euclid(360.0) as u16)
                )
            },
            arrow: (!calm).then_some((speed, r.from_deg)),
            gusts,
        })
    }

    /// What is on show at the pin.
    fn pin_reading(&self) -> Option<PointReading> {
        let (lat, lon) = self.pin.get()?;
        let model = self.model_at(self.shown_time());
        let (fill, mark) = self.fill_at(model.as_ref(), lat, lon).unzip();
        Some(PointReading {
            fill: fill.filter(|f| !f.is_empty()),
            mark: mark.flatten(),
            wind: self.wind_at(model.as_ref(), lat, lon),
            alerts: self.alerts_at(lat, lon),
        })
    }

    /// Alerts on show that cover a point, most serious first.
    fn alerts_at(&self, lat: f64, lon: f64) -> Vec<MapAlert> {
        if !self.ui.alerts_btn.is_active() {
            return Vec::new();
        }
        self.alerts.borrow().value.as_ref().map_or(Vec::new(), |a| {
            a.at(lat, lon, self.now())
                .into_iter()
                .filter(|a| self.alert_shown(&a.alert))
                .cloned()
                .collect()
        })
    }

    /// The color's meaning at a point, and where that is on its key. Says so when it is not known.
    fn fill_at(&self, model: Option<&Grid<Reading>>, lat: f64, lon: f64) -> Option<(String, Option<Mark>)> {
        let units = self.opts.units;
        let here = model.and_then(|g| g.at(lat, lon));
        if !self.fill_ready() {
            return None;
        }
        let plain = |s: &str| Some((s.to_string(), None));
        match self.fill.get() {
            Fill::None => None,
            // The wind beside it says the rest
            Fill::Speed => here.map(|r| (String::new(), Some(Mark::Speed(r.wind_kmh)))),
            Fill::Precip if !self.radar_shown() => match here.and_then(|r| Some((r.precip_mm?, r.kind()))) {
                None => plain("Forecast not loaded"),
                Some((mm, _)) if mm < 0.1 => plain("Dry"),
                Some((mm, kind)) => Some((
                    format!(
                        "{}, {} {}",
                        kind.noun(),
                        units.format_precip_rate(mm),
                        units.precip_unit()
                    ),
                    Some(Mark::Echo(kind, draw::rate_to_dbz(mm))),
                )),
            },
            Fill::Precip => {
                if !self.sector().bounds().contains(lat, lon) {
                    return plain("Outside radar coverage");
                }
                match self.sample(lat, lon) {
                    None => plain("Radar not loaded"),
                    Some(0) => plain("Dry on radar"),
                    Some(i) => {
                        let dbz = imagery::dbz(i);
                        let how = imagery::dbz_word(dbz);
                        // Radar cannot tell the kind, so this is the model's word
                        let (kind, noun) = here.map_or((PrecipKind::None, "precipitation".into()), |r| {
                            (r.kind(), r.kind().noun().to_lowercase())
                        });
                        let mut words = match how.split_once(',') {
                            Some((strength, more)) => format!("{strength} {noun},{more}"),
                            None => format!("{how} {noun}"),
                        };
                        words[..1].make_ascii_uppercase();
                        Some((words, Some(Mark::Echo(kind, dbz))))
                    }
                }
            }
            Fill::Clouds => match self.sample(lat, lon) {
                None => plain("Satellite not loaded"),
                Some(0) => plain("Clear or low cloud"),
                Some(b) => {
                    let c = f64::from(b) - imagery::IR_OFFSET;
                    Some((
                        format!("Cloud top {:.0}{}", units.temp(c), units.temp_unit()),
                        Some(Mark::CloudTop(c)),
                    ))
                }
            },
            Fill::Smoke if self.step.get() > NOW => {
                let f = self.particles.borrow();
                let v = f
                    .value
                    .as_ref()
                    .and_then(|(_, s)| s.at_time(self.shown_time())?.at(lat, lon));
                let Some(v) = v else {
                    return plain("Smoke not loaded");
                };
                let level = SmokeDensity::ALL
                    .into_iter()
                    .zip(draw::PARTICLES)
                    .rfind(|(_, from)| v >= *from)
                    .map(|(d, _)| d);
                Some(match level {
                    None => ("Clean air".into(), None),
                    Some(d) => (format!("{} smoke", d.label()), Some(Mark::Smoke(d))),
                })
            }
            Fill::Smoke => match &self.smoke.borrow().value {
                None => plain("Smoke not loaded"),
                Some(s) => match s.densest_at(lat, lon) {
                    Some(d) => Some((format!("{} smoke", d.label()), Some(Mark::Smoke(d)))),
                    None => plain("No smoke seen here"),
                },
            },
            Fill::Temp => match here {
                None => plain("Temperature not loaded"),
                Some(r) => Some((
                    format!("{:.0}{}", units.temp(r.temp_c), units.temp_unit()),
                    Some(Mark::Temp(r.temp_c)),
                )),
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
        let key = self.raster_job(s, self.step.get().min(NOW))?.key();
        let tiles = self.tiles.borrow();
        let t = tiles.get(&key)?;
        let (w, h) = (t.texture.width() as usize, t.texture.height() as usize);
        let px = |d: f64, n: usize| ((d / s.size * n as f64) as usize).min(n - 1);
        t.values
            .as_ref()?
            .get(px(y - s.top, h) * w + px(x - s.left, w))
            .copied()
    }

    /// Wait for the second press before inspecting a point.
    fn tap(self: &Rc<Self>, x: f64, y: f64) {
        self.tapped.set(Some((x, y)));
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(DOUBLE_TAP, move || {
            with(&w, |m| {
                m.tap_wait.take();
                m.tapped.take();
                m.inspect(x, y);
            });
        });
        self.tap_wait.replace(Some(id));
    }

    /// Marks a point and reads what is on show there. Tapping the mark again removes it, and a tap with the
    /// layers up only puts those away.
    fn inspect(self: &Rc<Self>, x: f64, y: f64) {
        self.touched.set(Instant::now());
        if self.ui.sheet.reveals_child() {
            self.show_layers(false);
            return;
        }
        let v = self.view.get();
        if let Some((lat, lon)) = self.pin.get() {
            let (px, py) = v.to_screen(lat, lon);
            if (x - px).hypot(y - py) < 22.0 {
                self.unpin();
                return;
            }
        }
        self.pin.set(Some(v.to_lat_lon(x, y)));
        self.overlay_dirty.set(true);
        self.refresh();
        self.lift();
        // A point the card would cover moves up above it
        let edge = v.h - f64::from(self.card_height()) - 34.0;
        if y > edge {
            self.glide(v.panned(0.0, edge - y), 220);
        }
    }

    fn unpin(self: &Rc<Self>) {
        self.pin.set(None);
        self.overlay_dirty.set(true);
        self.lift();
        self.refresh();
    }

    fn show_layers(self: &Rc<Self>, show: bool) {
        raise(&self.ui.sheet, show);
        if show {
            self.ui.layers.add_css_class("open");
        } else {
            self.ui.layers.remove_css_class("open");
        }
        self.lift();
    }

    /// Puts away what is up, top first. False when nothing was.
    fn put_down(self: &Rc<Self>) -> bool {
        if self.ui.sheet.reveals_child() {
            self.show_layers(false);
        } else if self.pin.get().is_some() {
            self.unpin();
        } else {
            return false;
        }
        true
    }

    fn card_height(&self) -> i32 {
        self.natural_height(&self.ui.card.widget)
    }

    /// How tall a riser is once it is up.
    fn natural_height(&self, r: &gtk::Revealer) -> i32 {
        let width = self.ui.canvas.width().max(-1);
        r.child()
            .map_or(0, |c| c.measure(gtk::Orientation::Vertical, width).1)
    }

    /// Shows the card when there is a point to read, and keeps the map's buttons above whatever is up.
    fn lift(&self) {
        let ui = &self.ui;
        let sheet = ui.sheet.reveals_child();
        let card = self.pin.get().is_some() && !sheet;
        raise(&ui.card.widget, card);
        let up = if sheet {
            (self.natural_height(&ui.sheet) - ui.bottom.height()).max(0)
        } else if card {
            self.card_height()
        } else {
            0
        };
        if ui.side.margin_bottom() != up + GAP {
            ui.side.set_margin_bottom(up + GAP);
            self.overlay_dirty.set(true);
            ui.canvas.queue_draw();
        }
    }

    /// Opens the details of the alerts at the pin, if there are any.
    fn open_pin_alerts(&self) -> bool {
        let hits = self
            .pin
            .get()
            .map_or(Vec::new(), |(lat, lon)| self.alerts_at(lat, lon));
        if hits.is_empty() {
            return false;
        }
        if hits.iter().all(|a| a.detailed) {
            let alerts: Vec<Alert> = hits.into_iter().map(|a| a.alert).collect();
            (self.opts.show_alerts)(&alerts);
        } else if !self.in_flight.borrow().contains("details") {
            self.queue.borrow_mut().push_front(Job::Details(hits));
            self.pump();
        }
        true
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
            self.paint_tile_as(snap, &s, &|z, x, y| Some(base_key(z, x, y, dark, scale)), None);
        }
        let radar = self.radar_shown();
        let spots = self.raster_spots();
        // Radar is drawn once per kind of precipitation, each through a mask of where that kind falls
        if radar && !spots.is_empty() {
            let (mask_view, masks) = self.kind_masks(&v);
            let (x, y, w, h) = draw::placed(&mask_view, &v, MARGIN);
            for (i, (kind, mask)) in masks.iter().enumerate() {
                if let Some(mask) = mask {
                    snap.push_mask(gsk::MaskMode::Alpha);
                    snap.append_scaled_texture(mask, gsk::ScalingFilter::Linear, &rect(x, y, w, h));
                    snap.pop();
                }
                for spot in &spots {
                    self.paint_raster(snap, spot, Some(*kind), i == 0);
                }
                if mask.is_some() {
                    snap.pop();
                }
            }
        } else {
            for spot in &spots {
                self.paint_raster(snap, spot, None, true);
            }
        }
        self.draw_overlay(&v);
        let overlay = self.overlay.borrow();
        if let Some(o) = overlay.as_ref() {
            let (x, y, w, h) = draw::placed(&o.view, &v, MARGIN);
            snap.append_texture(&o.under, &rect(x, y, w, h));
        }
        if self.wind_on()
            && let Some((_, field)) = self.flow_field.borrow().as_ref()
        {
            let labels: Vec<_> = overlay.as_ref().map_or(Vec::new(), |o| {
                let (x, y, w, _) = draw::placed(&o.view, &v, MARGIN);
                let k = w / (o.view.w + MARGIN * 2.0);
                o.labels
                    .iter()
                    .map(|b| (x + b.0 * k, y + b.1 * k, x + b.2 * k, y + b.3 * k))
                    .collect()
            });
            let look = Look {
                view: v,
                dark,
                scale,
                streaks: self.ui.streaks_btn.is_active(),
                gusts: self.ui.gusts_btn.is_active(),
                still: !map_wind::animated(&self.ui.canvas),
                labels: &labels,
            };
            self.flow.borrow_mut().paint(snap, &look, field);
        }
        if let Some(o) = overlay.as_ref() {
            let (x, y, w, h) = draw::placed(&o.view, &v, MARGIN);
            snap.append_texture(&o.over, &rect(x, y, w, h));
        }
    }

    fn kind_masks(&self, v: &Viewport) -> (Viewport, Rc<Masks>) {
        let at = self.shown_time().div_euclid(300);
        if let Some((view, time, masks)) = self.masks.borrow().as_ref()
            && *time == at
            && (view.zoom - v.zoom).abs() < 0.4
            && covers_view(view, v)
        {
            return (*view, masks.clone());
        }
        let masks: Rc<Masks> = Rc::new(
            draw::kind_masks(self.model_at(self.shown_time()).as_ref(), &draw::grown(v, MARGIN))
                .into_iter()
                .map(|(k, m)| (k, m.map(|m| m.texture())))
                .collect(),
        );
        self.masks.replace(Some((*v, at, masks.clone())));
        (*v, masks)
    }

    /// One radar or satellite tile. `first` is false for the second and later kinds of a masked radar.
    fn paint_raster(&self, snap: &gtk::Snapshot, s: &TileSpot, kind: Option<PrecipKind>, first: bool) {
        let frame = self.step.get().min(NOW);
        let key = |z, x, y| {
            let spot = TileSpot { z, x, y, ..*s };
            Some(self.raster_job(&spot, frame)?.key())
        };
        if !self.paint_tile_as(snap, s, &key, kind) && (first || kind.is_some()) {
            // A gap must not look like clear sky
            snap.append_color(
                &gdk::RGBA::new(0.5, 0.5, 0.55, 0.22),
                &rect(s.left, s.top, s.size, s.size),
            );
        }
    }

    /// Draws a tile, or the matching part of a coarser one until it arrives.
    /// Radar is coloured for `kind`.
    fn paint_tile_as(
        &self,
        snap: &gtk::Snapshot,
        s: &TileSpot,
        key: &dyn Fn(u8, u32, u32) -> Option<String>,
        kind: Option<PrecipKind>,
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
            let tinted = kind.map(|k| tile.for_kind(k, self.dark.get()));
            snap.append_scaled_texture(
                tinted.as_ref().unwrap_or(&tile.texture),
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
            ui.card.widget.upcast_ref(),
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

    /// Colors, borders, hazards, and names are drawn once with a margin and then moved as textures.
    fn draw_overlay(&self, v: &Viewport) {
        let ts = self.shown_time();
        let at = ts.div_euclid(300);
        let fresh = self.overlay.borrow().as_ref().is_some_and(|o| {
            let same_size = (o.view.w, o.view.h) == (v.w, v.h);
            let near = if self.moving.get() {
                (o.view.zoom - v.zoom).abs() < 0.4 && covers_view(&o.view, v)
            } else {
                o.settled && o.view == *v
            };
            same_size
                && near
                && o.at == at
                && !self.overlay_dirty.get()
                && o.until.is_none_or(|t| self.now() <= t)
        });
        if fresh {
            return;
        }
        let (alerts, smoke, particles) = (self.alerts.borrow(), self.smoke.borrow(), self.particles.borrow());
        let alerts = alerts.value.as_ref().filter(|_| self.ui.alerts_btn.is_active());
        let model = self.model_at(ts);
        let fill = self.fill.get();
        let past = self.step.get() <= NOW;
        let particles = particles.value.as_ref().and_then(|(_, s)| s.at_time(ts));
        let place = &self.opts.place;
        let mut lines = Vec::new();
        // The place carries its own reading once there is one
        if let Some(r) = model.as_ref().and_then(|g| g.at(place.lat, place.lon)) {
            lines.extend(
                self.wind_at(model.as_ref(), place.lat, place.lon)
                    .map(|w| w.line()),
            );
            if fill == Fill::Temp {
                lines.push(format!(
                    "{:.0}{}",
                    self.opts.units.temp(r.temp_c),
                    self.opts.units.temp_unit()
                ));
            }
        }
        let big = draw::grown(v, MARGIN);
        let scene = Scene {
            view: big,
            dark: self.dark.get(),
            fill,
            alerts: alerts.map_or(Vec::new(), |a| {
                a.alerts.iter().filter(|a| self.alert_shown(&a.alert)).collect()
            }),
            smoke: smoke.value.as_ref().filter(|_| fill == Fill::Smoke && past),
            particles: particles.as_ref().filter(|_| fill == Fill::Smoke && !past),
            model: model.as_ref().filter(|_| fill != Fill::Precip || !past),
            coverage: self.radar_shown().then(|| self.sector().bounds()),
            place: (&place.name, place.lat, place.lon),
            lines,
            pin: self.pin.get(),
            margin: MARGIN,
            settled: !self.moving.get(),
            covered: self.covered(),
        };
        let until = alerts.and_then(|a| a.next_expiry(self.now()));
        // During motion a logical-resolution texture is enough. Restore full detail at rest.
        let scale = if scene.settled {
            f64::from(self.ui.canvas.scale_factor())
        } else {
            1.0
        };
        let sheet = |draw: &mut dyn FnMut(&gtk::cairo::Context) -> Result<(), gtk::cairo::Error>| {
            let (data, w, h, stride) = draw::paint_pixels(big.w, big.h, scale, draw)?;
            let px = Pixels {
                data,
                w,
                h,
                stride,
                values: None,
            };
            Some(px.texture())
        };
        let mut labels = Vec::new();
        let under = sheet(&mut |cr| draw::under(cr, &scene));
        let over = sheet(&mut |cr| {
            labels = draw::over(cr, &scene)?;
            Ok(())
        });
        if let (Some(under), Some(over)) = (under, over) {
            self.overlay_dirty.set(false);
            self.overlay.replace(Some(Overlay {
                under,
                over,
                labels,
                view: *v,
                settled: scene.settled,
                at,
                until,
            }));
        }
    }

    /// Under the slider: when the color has data, when an alert applies to the place, and the hours.
    fn paint_hours(&self, cr: &gtk::cairo::Context) -> Result<(), gtk::cairo::Error> {
        let s = &self.ui.slider;
        let (trough, (a, b)) = (s.range_rect(), s.slider_range());
        let thumb = f64::from(b - a);
        let left = f64::from(trough.x()) + thumb / 2.0;
        let wide = f64::from(trough.width()) - thumb;
        if wide <= 0.0 {
            return Ok(());
        }
        let x = |step: f64| left + step / LAST as f64 * wide;
        let (ink, _) = draw::ink(self.dark.get());
        let bar = |from: f64, to: f64, y: f64, h: f64| {
            cr.rectangle(x(from), y, (x(to) - x(from)).max(3.0), h);
            cr.fill()
        };
        cr.set_source_rgba(ink.0, ink.1, ink.2, 0.6);
        let (from, to) = self.has();
        if from == to {
            bar(from as f64 - 0.4, to as f64 + 0.4, 0.0, 2.0)?;
        } else {
            bar(from as f64, to as f64, 0.0, 2.0)?;
        }
        if self.ui.alerts_btn.is_active()
            && let Some(alerts) = &self.alerts.borrow().value
        {
            let place = &self.opts.place;
            // Most serious last, so its colour is the one that shows
            for a in alerts.at(place.lat, place.lon, self.now()).into_iter().rev() {
                let end = a.alert.ends.map_or(LAST as f64, |t| self.step_at(t));
                let start = self.step_at(a.alert.onset);
                if start < LAST as f64 {
                    let c = draw::hazard_color(&a.alert.event, self.dark.get());
                    cr.set_source_rgb(c.0, c.1, c.2);
                    bar(start, end, 0.0, 3.0)?;
                }
            }
        }

        let layout = pangocairo::functions::create_layout(cr);
        let mut font = gtk::pango::FontDescription::from_string("Adwaita Sans, sans-serif");
        font.set_absolute_size(11.5 * f64::from(gtk::pango::SCALE));
        layout.set_font_description(Some(&font));
        cr.set_source_rgba(ink.0, ink.1, ink.2, 0.85);
        let full = f64::from(self.ui.hours.width());
        let mut last = f64::MIN;
        let mut put = |text: &str, at: f64| {
            layout.set_text(text);
            let w = f64::from(layout.pixel_size().0);
            let l = (at - w / 2.0).clamp(0.0, (full - w).max(0.0));
            if l > last + 8.0 {
                cr.move_to(l, 5.0);
                pangocairo::functions::show_layout(cr, &layout);
                last = l + w;
            }
        };
        let off = self.opts.utc_offset_sec;
        put("2 h ago", x(0.0));
        put("Now", x(NOW as f64));
        for step in NOW + 1..=LAST {
            let t = self.time_of(step);
            if to_local(t, off).hour.is_multiple_of(6) {
                put(&format_clock(t, off), x(step as f64));
            }
        }
        Ok(())
    }
}

/// Hooks for `test/run.py`.
#[cfg(feature = "look")]
pub mod look {
    use super::*;

    pub fn fill(name: &str) -> Fill {
        Fill::ALL
            .into_iter()
            .find(|f| f.label().eq_ignore_ascii_case(name))
            .unwrap_or(Fill::None)
    }

    /// `WEATHER_LOOK_STEP` moves the time slider and `WEATHER_LOOK_GUSTS` turns gusts on.
    /// `WEATHER_LOOK_MENU` opens the layers menu.
    /// `WEATHER_LOOK_TAP=lat,lon` taps the map, and `WEATHER_LOOK_OPEN` then opens the alerts there; `WEATHER_LOOK_LEAK` works it hard and then closes it.
    pub(super) fn script(map: &Rc<MapView>, close: Rc<dyn Fn()>) {
        let weak = Rc::downgrade(map);
        if let Some(step) = std::env::var("WEATHER_LOOK_STEP")
            .ok()
            .and_then(|s| s.parse().ok())
        {
            map.ui.slider.set_value(step);
        }
        map.ui
            .gusts_btn
            .set_active(std::env::var_os("WEATHER_LOOK_GUSTS").is_some());
        if std::env::var_os("WEATHER_LOOK_MENU").is_some() {
            let weak = weak.clone();
            glib::timeout_add_local_once(Duration::from_millis(900), move || {
                with(&weak, |m| m.show_layers(true));
            });
        }
        if let Ok(at) = std::env::var("WEATHER_LOOK_TAP") {
            let at: Vec<f64> = at.split(',').filter_map(|n| n.parse().ok()).collect();
            glib::timeout_add_local_once(Duration::from_millis(900), move || {
                with(&weak, |m| {
                    let (x, y) = m.view.get().to_screen(at[0], at[1]);
                    m.inspect(x, y);
                    if std::env::var_os("WEATHER_LOOK_OPEN").is_some() {
                        m.open_pin_alerts();
                    }
                });
            });
        } else if std::env::var_os("WEATHER_LOOK_LEAK").is_some() {
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                with(&weak, |m| {
                    m.toggle_play();
                    m.zoom_by(1.0, None);
                    m.tap(20.0, 20.0);
                    m.tap(200.0, 200.0);
                });
            });
            glib::timeout_add_local_once(Duration::from_millis(900), move || close());
        }
    }

    /// Proves that closing the page frees the whole map.
    impl Drop for MapView {
        fn drop(&mut self) {
            if std::env::var_os("WEATHER_LOOK_LEAK").is_some() {
                println!("map freed");
            }
        }
    }
}
