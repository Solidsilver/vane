//! The time graph, drawn with Cairo and Pango: time runs down on phones and across on wide windows. One finger
//! or the pointer picks a time. Two fingers change how much time is shown and move along it.
use crate::glyph::{self, Sky};
use gtk::cairo;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use weather_core::model::{BandWidth, HourSlot, Lane, PrecipKind, Reach, Units, WeatherBundle};
use weather_core::time::{format_clock, format_day_short, local_day_index, to_local};

type Rgb = (f64, f64, f64);

/// Windows at least this wide run time across.
const WIDE: f64 = 620.0;
const HOUR: i64 = 3600;
/// The farthest a temperature is printed from its line, however wide the likely range is.
const LABEL_REACH: f64 = 22.0;

/// What to draw behind and around the temperature line.
#[derive(Clone, Copy)]
pub struct Show {
    pub daylight: bool,
    pub clouds: bool,
    pub band: bool,
}

#[derive(Clone)]
pub struct StripState {
    pub bundle: Rc<WeatherBundle>,
    pub now_ts: i64,
    pub units: Units,
    pub band: BandWidth,
    pub reach: Reach,
    pub lane: Lane,
    pub show: Show,
    pub dark: bool,
    /// The hour picked, or `None` for now.
    pub selected: Option<i64>,
}

pub enum Touched {
    /// An hour was picked, or now.
    Picked(Option<i64>),
    /// The time picked before, given back because one finger turned out to be two. The graph stays where it is,
    /// even when that time is out of view.
    Restored(Option<i64>),
    /// Two fingers or the wheel changed the stretch shown.
    Moved(Reach),
    /// They let go.
    Settled(Reach),
}

pub struct WeatherStrip {
    pub widget: gtk::DrawingArea,
    state: Rc<RefCell<Option<StripState>>>,
}

/// Where the plot runs along the time axis, and whether that is across.
fn axis(w: f64, h: f64) -> (f64, f64, bool) {
    if w >= WIDE {
        (56.0, w - 18.0, true)
    } else {
        (28.0, h - 6.0, false)
    }
}

impl WeatherStrip {
    pub fn new(on_touch: impl Fn(Touched) + 'static) -> Self {
        let area = gtk::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .css_classes(["weather-strip"])
            .build();
        area.set_content_height(300);
        area.set_accessible_role(gtk::AccessibleRole::Slider);
        area.update_property(&[gtk::accessible::Property::Label(
            "Weather graph. Drag or use the arrow keys to pick an hour. Pinch, or use plus and minus, to change how much time it shows.",
        )]);

        let state: Rc<RefCell<Option<StripState>>> = Rc::new(RefCell::new(None));
        {
            let state = state.clone();
            area.set_draw_func(move |widget, cr, width, height| {
                if let Some(st) = state.borrow().as_ref() {
                    draw_strip(widget, cr, f64::from(width), f64::from(height), st);
                }
            });
        }
        let strip = Self { widget: area, state };
        strip.connect(Rc::new(on_touch));
        strip
    }

    fn connect(&self, on_touch: Rc<dyn Fn(Touched)>) {
        let reach_now = {
            let state = self.state.clone();
            move || {
                let st = state.borrow();
                let st = st.as_ref()?;
                Some(st.bundle.hours_in(st.now_ts, st.reach).1)
            }
        };
        let selected = {
            let state = self.state.clone();
            move || state.borrow().as_ref().and_then(|s| s.selected)
        };
        // The hour under a point. Outer `None` without a forecast, inner for now.
        let pick = {
            let state = self.state.clone();
            let area = self.widget.downgrade();
            move |x: f64, y: f64| -> Option<Option<i64>> {
                let area = area.upgrade()?;
                let st = state.borrow();
                let st = st.as_ref()?;
                let (slice, reach) = st.bundle.hours_in(st.now_ts, st.reach);
                let (a, b, across) = axis(f64::from(area.width()), f64::from(area.height()));
                let at = if across { x } else { y };
                let share = ((at - a) / (b - a).max(1.0)).clamp(0.0, 1.0);
                let i = (reach.start.fract() + share * reach.hours).round() as usize;
                let hour = slice.get(i.min(slice.len().checked_sub(1)?))?.ts;
                Some((hour > st.now_ts).then_some(hour))
            }
        };

        // One finger, for both taps and drags. The second finger of a pinch gives the time back.
        let drag = gtk::GestureDrag::new();
        let two = Rc::new(Cell::new(false));
        let before = Rc::new(Cell::new(None::<i64>));
        let last = Rc::new(Cell::new(None::<Option<i64>>));
        let scrub = {
            let (two, last, on_touch) = (two.clone(), last.clone(), on_touch.clone());
            move |x: f64, y: f64| {
                if two.get() {
                    return;
                }
                if let Some(hour) = pick(x, y)
                    && last.replace(Some(hour)) != Some(hour)
                {
                    on_touch(Touched::Picked(hour));
                }
            }
        };
        // A finger picks nothing for a moment, in case a second is on its way
        let wait: Rc<RefCell<Option<gtk::glib::SourceId>>> = Rc::default();
        let stop_waiting = {
            let wait = wait.clone();
            move || wait.take().map(gtk::glib::SourceId::remove).is_some()
        };
        {
            let (scrub, before, selected) = (scrub.clone(), before.clone(), selected.clone());
            let (wait, stop) = (wait.clone(), stop_waiting.clone());
            drag.connect_drag_begin(move |g, x, y| {
                if let Some(w) = g.widget() {
                    w.grab_focus();
                }
                before.set(selected());
                // The time may have been reset elsewhere since the last touch
                last.set(None);
                stop();
                if g.device()
                    .is_none_or(|d| d.source() != gtk::gdk::InputSource::Touchscreen)
                {
                    scrub(x, y);
                    return;
                }
                let (scrub, own) = (scrub.clone(), wait.clone());
                wait.replace(Some(gtk::glib::timeout_add_local_once(
                    std::time::Duration::from_millis(70),
                    move || {
                        own.take();
                        scrub(x, y);
                    },
                )));
            });
        }
        {
            let (scrub, wait, stop) = (scrub.clone(), wait.clone(), stop_waiting.clone());
            drag.connect_drag_update(move |g, dx, dy| {
                if wait.borrow().is_some() && dx.hypot(dy) < 8.0 {
                    return;
                }
                stop();
                if let Some((x, y)) = g.start_point() {
                    scrub(x + dx, y + dy);
                }
            });
        }
        {
            // A quick tap
            let (scrub, stop) = (scrub.clone(), stop_waiting.clone());
            drag.connect_drag_end(move |g, dx, dy| {
                if stop()
                    && let Some((x, y)) = g.start_point()
                {
                    scrub(x + dx, y + dy);
                }
            });
        }

        // Two fingers: whichever they do first, spread or slide, is what the gesture does
        #[derive(Clone, Copy, PartialEq)]
        enum Doing {
            Waiting,
            Spreading,
            Sliding,
        }
        let pinch = gtk::GestureZoom::new();
        pinch.set_propagation_phase(gtk::PropagationPhase::Capture);
        let from = Rc::new(Cell::new(None::<(Reach, (f64, f64), Doing)>));
        let latest = Rc::new(Cell::new(None::<Reach>));
        {
            let (from, latest, two, on_touch) = (from.clone(), latest.clone(), two.clone(), on_touch.clone());
            let (reach_now, single) = (reach_now.clone(), drag.downgrade());
            pinch.connect_begin(move |g, _| {
                let (Some(reach), Some(center)) = (reach_now(), g.bounding_box_center()) else {
                    return;
                };
                two.set(true);
                stop_waiting();
                if let Some(single) = single.upgrade() {
                    single.reset();
                }
                g.set_state(gtk::EventSequenceState::Claimed);
                on_touch(Touched::Restored(before.get()));
                latest.set(None);
                from.set(Some((reach, center, Doing::Waiting)));
            });
        }
        {
            let (from, latest, on_touch) = (from.clone(), latest.clone(), on_touch.clone());
            pinch.connect_scale_changed(move |g, scale| {
                let (Some((reach, center, doing)), Some(area)) = (from.get(), g.widget()) else {
                    return;
                };
                let (a, b, across) = axis(f64::from(area.width()), f64::from(area.height()));
                let along = |p: (f64, f64)| if across { p.0 } else { p.1 };
                let (was, is) = (along(center), along(g.bounding_box_center().unwrap_or(center)));
                let doing = match doing {
                    Doing::Waiting if scale.max(0.01).ln().abs() > 0.10 => Doing::Spreading,
                    Doing::Waiting if (is - was).abs() > 14.0 => Doing::Sliding,
                    d => d,
                };
                let next = match doing {
                    Doing::Waiting => return,
                    Doing::Spreading => reach.pinched(scale, ((was - a) / (b - a).max(1.0)).clamp(0.0, 1.0)),
                    Doing::Sliding => reach.moved((was - is) / (b - a).max(1.0)),
                };
                from.set(Some((reach, center, doing)));
                latest.set(Some(next));
                on_touch(Touched::Moved(next));
            });
        }
        let finish = {
            let on_touch = on_touch.clone();
            move || {
                two.set(false);
                from.set(None);
                if let Some(reach) = latest.take() {
                    on_touch(Touched::Settled(reach.settled()));
                }
            }
        };
        let cancel = finish.clone();
        pinch.connect_end(move |_, _| finish());
        pinch.connect_cancel(move |_, _| cancel());
        self.widget.add_controller(drag);
        self.widget.add_controller(pinch);

        // Wheel and touchpad: move along, or with Ctrl change the length
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        {
            let (on_touch, reach_now) = (on_touch.clone(), reach_now.clone());
            scroll.connect_scroll(move |c, dx, dy| {
                let Some(reach) = reach_now() else {
                    return gtk::glib::Propagation::Proceed;
                };
                let turn = if dx.abs() > dy.abs() { dx } else { dy };
                on_touch(Touched::Moved(
                    if c.current_event_state()
                        .contains(gtk::gdk::ModifierType::CONTROL_MASK)
                    {
                        reach.pinched((-turn * 0.12).exp(), 0.5)
                    } else {
                        reach.moved(turn * 0.08)
                    },
                ));
                gtk::glib::Propagation::Stop
            });
        }
        self.widget.add_controller(scroll);

        // Arrows step an hour, Page Up and Page Down six, Home and Escape return to now, + and - zoom
        let key = gtk::EventControllerKey::new();
        let state = self.state.clone();
        key.connect_key_pressed(move |_, keyval, _, _| {
            use gtk::gdk::Key;
            let next = {
                let st = state.borrow();
                let Some(st) = st.as_ref() else {
                    return gtk::glib::Propagation::Proceed;
                };
                let hours = st.bundle.next_hours(st.now_ts, 240);
                let Some(end) = hours.len().checked_sub(1) else {
                    return gtk::glib::Propagation::Proceed;
                };
                let at = st
                    .selected
                    .and_then(|ts| hours.iter().position(|h| h.ts == ts))
                    .unwrap_or(0);
                let zoom = |by: f64| {
                    let hours = Reach::nearest(st.reach.hours);
                    let i = Reach::LENGTHS.iter().position(|h| *h == hours).unwrap_or(0) as f64;
                    let i = (i + by).clamp(0.0, Reach::LENGTHS.len() as f64 - 1.0) as usize;
                    let scale = st.reach.hours / f64::from(Reach::LENGTHS[i]);
                    Touched::Settled(st.reach.pinched(scale, 0.5).settled())
                };
                let hour = |i: usize| {
                    let i = i.min(end);
                    Touched::Picked((i > 0).then(|| hours[i].ts))
                };
                match keyval {
                    Key::Down | Key::Right => hour(at + 1),
                    Key::Up | Key::Left => hour(at.saturating_sub(1)),
                    Key::Page_Down => hour(at + 6),
                    Key::Page_Up => hour(at.saturating_sub(6)),
                    Key::Home => hour(0),
                    Key::Escape if st.selected.is_some() || st.reach.start > 0.0 => hour(0),
                    Key::End => hour(end),
                    Key::plus | Key::equal | Key::KP_Add => zoom(-1.0),
                    Key::minus | Key::KP_Subtract => zoom(1.0),
                    _ => return gtk::glib::Propagation::Proceed,
                }
            };
            on_touch(next);
            gtk::glib::Propagation::Stop
        });
        self.widget.add_controller(key);
    }

    pub fn update(&self, new_state: StripState) {
        *self.state.borrow_mut() = Some(new_state);
        self.widget.queue_draw();
    }

    /// Shows nothing and ignores input until the next `update`.
    pub fn clear(&self) {
        *self.state.borrow_mut() = None;
        self.widget.queue_draw();
    }
}

/// Runs of the slice whose band is all measured or all estimated, as (first, last, estimated). Neighbours
/// share an end point, so the band has no gaps.
fn band_runs(slice: &[HourSlot]) -> Vec<(usize, usize, bool)> {
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    for i in 1..slice.len() {
        let guess = slice[i - 1].spread_estimated || slice[i].spread_estimated;
        match runs.last_mut() {
            Some(r) if r.2 == guess => r.1 = i,
            _ => runs.push((i - 1, i, guess)),
        }
    }
    runs
}

fn band_alpha(dark: bool, estimated: bool) -> f64 {
    match (dark, estimated) {
        (true, false) => 0.22,
        (false, false) => 0.16,
        (true, true) => 0.13,
        (false, true) => 0.10,
    }
}

struct Palette {
    ink: Rgb,
    mid: Rgb,
    low: Rgb,
    grid: Rgb,
    night: Rgb,
    day: Rgb,
    /// Laid over the background, thicker with more cloud.
    cloud: (f64, f64, f64, f64),
    band: Rgb,
    warm: Rgb,
    cold: Rgb,
    rain: Rgb,
    snow: Rgb,
    freezing: Rgb,
    sun: Rgb,
    alert: Rgb,
    cursor: Rgb,
}

impl Palette {
    /// Tuned for >= 4.5:1 text contrast on every daylight/night background (#23).
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                ink: (0.95, 0.945, 0.925),
                mid: (0.78, 0.78, 0.76),
                low: (0.68, 0.69, 0.68),
                grid: (0.20, 0.21, 0.24),
                night: (0.0, 0.0, 0.0),
                day: (0.115, 0.135, 0.19),
                cloud: (1.0, 1.0, 1.0, 0.13),
                band: (0.86, 0.87, 0.89),
                warm: (0.90, 0.58, 0.26),
                cold: (0.48, 0.78, 0.98),
                rain: (0.37, 0.67, 0.92),
                snow: (0.66, 0.88, 0.99),
                freezing: (0.93, 0.38, 0.64),
                sun: (0.95, 0.68, 0.34),
                alert: (0.91, 0.49, 0.13),
                cursor: (0.96, 0.96, 0.94),
            }
        } else {
            Self {
                ink: (0.06, 0.10, 0.14),
                mid: (0.15, 0.21, 0.27),
                low: (0.22, 0.28, 0.34),
                grid: (0.75, 0.80, 0.84),
                night: (0.84, 0.88, 0.91),
                day: (0.99, 0.995, 1.0),
                cloud: (0.30, 0.36, 0.42, 0.20),
                band: (0.12, 0.18, 0.24),
                warm: (0.74, 0.36, 0.05),
                cold: (0.10, 0.43, 0.72),
                rain: (0.12, 0.44, 0.74),
                snow: (0.16, 0.54, 0.79),
                freezing: (0.76, 0.14, 0.45),
                sun: (0.56, 0.25, 0.02),
                alert: (0.78, 0.34, 0.03),
                cursor: (0.06, 0.10, 0.14),
            }
        }
    }

    fn precip_color(&self, kind: PrecipKind) -> Rgb {
        match kind {
            PrecipKind::Freezing => self.freezing,
            PrecipKind::Snow | PrecipKind::Mixed => self.snow,
            PrecipKind::Rain | PrecipKind::None => self.rain,
        }
    }
}

#[derive(Clone, Copy)]
enum HAlign {
    Left,
    Center,
    Right,
}

/// Returns the text's width. `edge` outlines it.
/// Pango-backed text drawing respecting GNOME/Phosh Large Text DPI scaling (#26).
#[allow(clippy::too_many_arguments)]
fn draw_pango(
    widget: &gtk::DrawingArea,
    cr: &cairo::Context,
    x: f64,
    y_center: f64,
    pt: f64,
    bold: bool,
    text: &str,
    align: HAlign,
    edge: Option<Rgb>,
) -> f64 {
    let layout = layout(widget, pt, bold, text);
    let (pw, ph) = layout.pixel_size();
    let dx = match align {
        HAlign::Left => x,
        HAlign::Center => x - f64::from(pw) * 0.5,
        HAlign::Right => x - f64::from(pw),
    };
    cr.move_to(dx, y_center - f64::from(ph) * 0.5);
    if let Some(c) = edge {
        let ink = cr.source();
        pangocairo::functions::layout_path(cr, &layout);
        cr.set_source_rgba(c.0, c.1, c.2, 0.85);
        cr.set_line_width(3.5);
        cr.set_line_join(cairo::LineJoin::Round);
        let _ = cr.stroke();
        let _ = cr.set_source(&ink);
        cr.move_to(dx, y_center - f64::from(ph) * 0.5);
    }
    pangocairo::functions::show_layout(cr, &layout);
    f64::from(pw)
}

fn layout(widget: &gtk::DrawingArea, pt: f64, bold: bool, text: &str) -> pango::Layout {
    let layout = widget.create_pango_layout(Some(text));
    let mut desc = widget.pango_context().font_description().unwrap_or_default();
    let scale = (pt / 14.0).clamp(0.55, 1.15);
    let base_size = if desc.size() > 0 {
        desc.size() as f64
    } else {
        11.0 * f64::from(pango::SCALE)
    };
    desc.set_size((base_size * scale).round() as i32);
    desc.set_weight(if bold {
        pango::Weight::Semibold
    } else {
        pango::Weight::Normal
    });
    layout.set_font_description(Some(&desc));
    layout
}

fn measure(widget: &gtk::DrawingArea, pt: f64, bold: bool, text: &str) -> (f64, f64) {
    let (w, h) = layout(widget, pt, bold, text).pixel_size();
    (f64::from(w), f64::from(h))
}

/// Turns times into positions along the axis.
#[derive(Clone, Copy)]
struct Scale {
    t0: f64,
    /// Pixels per hour.
    pph: f64,
    a: f64,
    b: f64,
}

impl Scale {
    fn at(&self, ts: i64) -> f64 {
        self.a + (ts as f64 - self.t0) / HOUR as f64 * self.pph
    }

    fn shows(&self, ts: i64, inset: f64) -> bool {
        (self.a + inset..=self.b - inset).contains(&self.at(ts))
    }

    /// The fewest hours that leave `room` pixels, out of the steps that divide a day.
    fn step(&self, steps: &[i64], room: f64) -> i64 {
        steps
            .iter()
            .copied()
            .find(|s| *s as f64 * self.pph >= room)
            .unwrap_or(24)
    }
}

fn draw_strip(widget: &gtk::DrawingArea, cr: &cairo::Context, w: f64, h: f64, st: &StripState) {
    let (slice, reach) = st.bundle.hours_in(st.now_ts, st.reach);
    if slice.len() < 2 || reach.hours <= 0.0 {
        return;
    }
    let pal = Palette::for_theme(st.dark);
    let (a, b, across) = axis(w, h);
    let scale = Scale {
        t0: slice[0].ts as f64 + reach.start.fract() * HOUR as f64,
        pph: (b - a).max(40.0) / reach.hours,
        a,
        b: b.max(a + 40.0),
    };
    let p = Plot {
        widget,
        cr,
        w,
        h,
        st,
        slice,
        pal,
        scale,
        from_now: reach.start == 0.0,
    };
    let _ = if across { p.across() } else { p.down() };
}

/// Temperature limits and grid step, in display units.
fn temp_bounds(slice: &[HourSlot], band: Option<BandWidth>, units: Units) -> (f64, f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for s in slice {
        let (b_lo, b_hi) = band.map_or((s.temp_c, s.temp_c), |b| s.temp_band_c(b));
        lo = lo.min(units.temp(b_lo.min(s.temp_c)));
        hi = hi.max(units.temp(b_hi.max(s.temp_c)));
    }
    let span = (hi - lo).max(6.0);
    let pad = (span * 0.14).max(2.0);
    let min_v = ((lo - pad) / 5.0).floor() * 5.0;
    let max_v = ((hi + pad) / 5.0).ceil() * 5.0;
    let step = if max_v - min_v > 45.0 {
        20.0
    } else if max_v - min_v > 22.0 {
        10.0
    } else {
        5.0
    };
    (min_v, max_v.max(min_v + 5.0), step)
}

/// Highs and lows of the line that stand for at least 7 hours either way, as far as the slice goes.
fn turns(slice: &[HourSlot]) -> Vec<usize> {
    (2..slice.len().saturating_sub(2))
        .filter(|&i| {
            let t = slice[i].temp_c;
            let before = &slice[i.saturating_sub(7)..i];
            let after = &slice[i + 1..(i + 8).min(slice.len())];
            let top = before.iter().all(|h| h.temp_c < t) && after.iter().all(|h| h.temp_c <= t);
            let bottom = before.iter().all(|h| h.temp_c > t) && after.iter().all(|h| h.temp_c >= t);
            top || bottom
        })
        .collect()
}

/// One bar of the second column: a filled part, and an outline for what it may reach.
struct Bar {
    from: i64,
    to: i64,
    solid: f64,
    outline: f64,
    color: Rgb,
    text: String,
}

/// The second column's readings, ready to draw either way round.
struct Readings {
    name: String,
    name_color: Option<Rgb>,
    /// The end of the scale.
    limit: String,
    min: f64,
    max: f64,
    bars: Vec<Bar>,
    /// Values joined by a line instead of bars.
    line: Vec<(i64, Option<f64>)>,
    /// A value worth a rule across the column.
    rule: Option<f64>,
}

struct Plot<'a> {
    widget: &'a gtk::DrawingArea,
    cr: &'a cairo::Context,
    w: f64,
    h: f64,
    st: &'a StripState,
    slice: &'a [HourSlot],
    pal: Palette,
    scale: Scale,
    /// The graph starts at the current hour.
    from_now: bool,
}

type Drawn = Result<(), cairo::Error>;

impl Plot<'_> {
    fn ink(&self, c: Rgb) {
        self.cr.set_source_rgb(c.0, c.1, c.2);
    }

    fn tint(&self, c: Rgb, alpha: f64) {
        self.cr.set_source_rgba(c.0, c.1, c.2, alpha);
    }

    fn line(&self, a: (f64, f64), b: (f64, f64), width: f64) -> Drawn {
        self.cr.set_line_width(width);
        self.cr.move_to(a.0, a.1);
        self.cr.line_to(b.0, b.1);
        self.cr.stroke()
    }

    fn text(&self, x: f64, y: f64, pt: f64, bold: bool, text: &str, align: HAlign) -> f64 {
        draw_pango(self.widget, self.cr, x, y, pt, bold, text, align, None)
    }

    /// Text over the line and band, with an edge in the background's colour.
    fn label(&self, x: f64, y: f64, text: &str, align: HAlign) -> f64 {
        self.ink(self.pal.ink);
        draw_pango(
            self.widget,
            self.cr,
            x,
            y,
            10.0,
            true,
            text,
            align,
            Some(self.pal.night),
        )
    }

    fn off(&self) -> i32 {
        self.st.bundle.utc_offset_sec
    }

    fn hour_of(&self, ts: i64) -> i64 {
        i64::from(to_local(ts, self.off()).hour)
    }

    /// Paints `from..to` over the plot, `lo..hi` on the other axis.
    fn span(&self, from: i64, to: i64, lo: f64, hi: f64) -> Drawn {
        let (a, b) = (
            self.scale.at(from).max(self.scale.a),
            self.scale.at(to).min(self.scale.b),
        );
        if b > a {
            if self.w >= WIDE {
                self.cr.rectangle(a, lo, b - a, hi - lo);
            } else {
                self.cr.rectangle(lo, a, hi - lo, b - a);
            }
            self.cr.fill()?;
        }
        Ok(())
    }

    /// Night, day up to the minute the sun crosses the horizon, and cloud cover.
    fn sky(&self, lo: f64, hi: f64) -> Drawn {
        self.ink(self.pal.night);
        let (first, end) = (self.slice[0].ts, self.slice[self.slice.len() - 1].ts + HOUR);
        self.span(first, end, lo, hi)?;
        if self.st.show.daylight {
            self.ink(self.pal.day);
            // Joined up first, so no seams show between hours
            let mut runs: Vec<(i64, i64)> = Vec::new();
            let mut add = |a: i64, b: i64| match runs.last_mut() {
                Some(r) if r.1 == a => r.1 = b,
                _ => runs.push((a, b)),
            };
            for s in self.slice {
                let end = s.ts + HOUR;
                let turn = self
                    .st
                    .bundle
                    .sun_events
                    .iter()
                    .find(|e| (s.ts + 1..end).contains(&e.ts));
                match turn {
                    Some(e) if e.is_rise => add(e.ts, end),
                    Some(e) => add(s.ts, e.ts),
                    None if s.is_day => add(s.ts, end),
                    None => {}
                }
            }
            for (a, b) in runs {
                self.span(a, b, lo, hi)?;
            }
        }
        if self.st.show.clouds {
            let (r, g, b, most) = self.pal.cloud;
            for s in self.slice {
                self.tint((r, g, b), most * f64::from(s.cloud_pct) / 100.0);
                self.span(s.ts, s.ts + HOUR, lo, hi)?;
            }
        }
        Ok(())
    }

    fn alerts(&self, lo: f64, hi: f64) -> Drawn {
        self.ink(self.pal.alert);
        for a in self.st.bundle.valid_alerts(self.st.now_ts) {
            self.span(a.onset, a.shown_until(), lo, hi)?;
        }
        Ok(())
    }

    fn band_width(&self) -> Option<BandWidth> {
        self.st.show.band.then_some(self.st.band)
    }

    /// The likely range and the temperature line, with `at` placing a time and a temperature.
    fn temperature(&self, at: &dyn Fn(i64, f64) -> (f64, f64)) -> Drawn {
        let (cr, units) = (self.cr, self.st.units);
        if let Some(band) = self.band_width() {
            for (first, last, estimated) in band_runs(self.slice) {
                cr.new_path();
                let edge = |s: &HourSlot, high: bool| {
                    let (lo, hi) = s.temp_band_c(band);
                    let (x, y) = at(s.ts, units.temp(if high { hi } else { lo }));
                    cr.line_to(x, y);
                };
                self.slice[first..=last].iter().for_each(|s| edge(s, true));
                self.slice[first..=last].iter().rev().for_each(|s| edge(s, false));
                cr.close_path();
                self.tint(self.pal.band, band_alpha(self.st.dark, estimated));
                cr.fill()?;
            }
        }
        cr.set_line_width(2.6);
        cr.set_line_cap(cairo::LineCap::Round);
        for pair in self.slice.windows(2) {
            let cold = (pair[0].temp_c + pair[1].temp_c) * 0.5 <= 0.0;
            self.ink(if cold { self.pal.cold } else { self.pal.warm });
            for s in pair {
                let (x, y) = at(s.ts, units.temp(s.temp_c));
                cr.line_to(x, y);
            }
            cr.stroke()?;
        }
        cr.set_line_cap(cairo::LineCap::Butt);
        Ok(())
    }

    /// Hours to print a temperature at: every few when there is room, else the highs and lows.
    fn labelled(&self) -> Vec<&HourSlot> {
        if self.scale.pph >= 26.0 {
            self.slice
                .iter()
                .filter(|s| self.hour_of(s.ts) % 4 == 2)
                .collect()
        } else if self.scale.pph >= 4.4 {
            turns(self.slice).into_iter().map(|i| &self.slice[i]).collect()
        } else {
            Vec::new()
        }
    }

    /// The line is lowest at this hour.
    fn dips(&self, s: &HourSlot) -> bool {
        let i = self.slice.partition_point(|o| o.ts < s.ts);
        i > 0
            && self.slice[i - 1].temp_c > s.temp_c
            && self.slice.get(i + 1).is_some_and(|n| n.temp_c >= s.temp_c)
    }

    fn degrees(&self, celsius: f64) -> String {
        format!("{:.0}°", self.st.units.temp(celsius))
    }

    /// The hours of the local day that `ts` is in, whether or not they are on the graph.
    fn day_of(&self, ts: i64) -> &[HourSlot] {
        let hours = &self.st.bundle.hours;
        let day = local_day_index(ts, self.off());
        let from = hours.partition_point(|h| local_day_index(h.ts, self.off()) < day);
        let to = hours.partition_point(|h| local_day_index(h.ts, self.off()) <= day);
        &hours[from..to]
    }

    /// Hours grouped into bars of `bin`, split at the same times of day wherever the graph starts.
    fn bins(&self, bin: i64) -> impl Iterator<Item = &[HourSlot]> {
        let block = move |h: &HourSlot| (h.ts + i64::from(self.off())).div_euclid(bin * HOUR);
        self.slice.chunk_by(move |a, b| block(a) == block(b))
    }

    fn readings(&self) -> Readings {
        let (slice, units, pal) = (self.slice, self.st.units, &self.pal);
        let bin = self.scale.step(&[1, 2, 3, 6, 12], 11.0);
        let roomy = self.scale.pph >= 24.0;
        let most = |hours: &[HourSlot], of: &dyn Fn(&HourSlot) -> Option<f64>| {
            hours.iter().filter_map(of).fold(0.0, f64::max)
        };
        let mut out = Readings {
            name: self.st.lane.name().into(),
            name_color: None,
            limit: String::new(),
            min: 0.0,
            max: 1.0,
            bars: Vec::new(),
            line: Vec::new(),
            rule: None,
        };
        // A reading taken on the hour stands around it. Precipitation falls in the hour that follows.
        let around = |c: &[HourSlot]| (c[0].ts - HOUR / 2, c[c.len() - 1].ts + HOUR / 2);
        match self.st.lane {
            Lane::Precip => {
                out.max = slice
                    .iter()
                    .map(|s| s.precip_p90_mm.max(s.precip_mm))
                    .fold(if units.metric { 4.0 } else { 5.0 }, f64::max);
                out.limit = format!("{} {}", units.format_precip_rate(out.max), units.precip_unit());
                // The next 90 minutes come in quarter hours
                let soon = self
                    .st
                    .bundle
                    .imminent_precip(self.st.now_ts)
                    .filter(|_| roomy && self.from_now)
                    .unwrap_or_default();
                let after = soon.last().map_or(i64::MIN, |s| s.ts + 900);
                for s in &soon {
                    out.bars.push(Bar {
                        from: s.ts,
                        to: s.ts + 900,
                        solid: s.precip_mm,
                        outline: 0.0,
                        color: pal.precip_color(s.precip_kind),
                        text: String::new(),
                    });
                }
                let mut kinds: Vec<PrecipKind> = Vec::new();
                for c in self.bins(bin) {
                    let (from, to) = (c[0].ts.max(after), c[c.len() - 1].ts + HOUR);
                    let kind = c
                        .iter()
                        .find(|s| s.precip_kind == PrecipKind::Freezing)
                        .or_else(|| c.iter().find(|s| s.precip_kind != PrecipKind::None))
                        .map_or(PrecipKind::None, |s| s.precip_kind);
                    if kind != PrecipKind::None && !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                    if to - from < 600 {
                        continue;
                    }
                    let solid = most(c, &|s| Some(s.precip_mm));
                    out.bars.push(Bar {
                        from,
                        to,
                        solid,
                        outline: most(c, &|s| Some(s.precip_p90_mm)),
                        color: pal.precip_color(kind),
                        text: if roomy && solid >= 0.1 {
                            units.format_precip_rate(solid)
                        } else {
                            String::new()
                        },
                    });
                }
                if let [one] = kinds[..] {
                    out.name = match one {
                        PrecipKind::Freezing => "Ice",
                        PrecipKind::Mixed => "Mix",
                        k => k.noun(),
                    }
                    .into();
                    out.name_color = Some(pal.precip_color(one));
                }
            }
            Lane::Wind => {
                let top = most(slice, &|s| {
                    [s.gust_kmh, s.wind_kmh]
                        .into_iter()
                        .flatten()
                        .map(|v| units.wind(v))
                        .reduce(f64::max)
                });
                out.max = (top.max(25.0) / 10.0).ceil() * 10.0;
                out.limit = format!("{:.0} {}", out.max, units.wind_unit());
                for c in self.bins(bin) {
                    let (from, to) = around(c);
                    let solid = most(c, &|s| s.wind_kmh.map(|v| units.wind(v)));
                    let strong = most(c, &|s| s.wind_kmh) >= 35.0;
                    out.bars.push(Bar {
                        from,
                        to,
                        solid,
                        outline: most(c, &|s| s.gust_kmh.map(|v| units.wind(v))),
                        color: if strong { pal.alert } else { pal.mid },
                        text: if roomy {
                            format!("{solid:.0}")
                        } else {
                            String::new()
                        },
                    });
                }
            }
            Lane::Aqi => {
                let top = most(slice, &|s| s.aqi_us.map(f64::from)).clamp(150.0, 350.0);
                out.max = (top / 50.0).ceil() * 50.0;
                out.limit = format!("{:.0}", out.max);
                out.rule = Some(100.0);
                for c in self.bins(bin) {
                    let Some(aqi) = c.iter().filter_map(|s| s.aqi_us).max() else {
                        continue;
                    };
                    let (from, to) = around(c);
                    out.bars.push(Bar {
                        from,
                        to,
                        solid: f64::from(aqi),
                        outline: 0.0,
                        color: match aqi {
                            0..=50 => (0.30, 0.70, 0.50),
                            51..=100 => (0.85, 0.70, 0.22),
                            101..=150 => (0.91, 0.49, 0.13),
                            _ => (0.86, 0.28, 0.24),
                        },
                        text: if roomy { aqi.to_string() } else { String::new() },
                    });
                }
            }
            Lane::Uv => {
                out.max = 10.0;
                out.limit = "10".into();
                for c in self.bins(bin) {
                    let (from, to) = around(c);
                    let uv = most(c, &|s| s.uv_index);
                    if uv < 0.2 {
                        continue;
                    }
                    out.bars.push(Bar {
                        from,
                        to,
                        solid: uv,
                        outline: 0.0,
                        color: if uv >= 6.0 { pal.alert } else { pal.warm },
                        text: if roomy { format!("{uv:.0}") } else { String::new() },
                    });
                }
            }
            Lane::Pressure => {
                let all = || slice.iter().filter_map(|s| s.pressure_hpa);
                out.min = all().fold(1000.0, f64::min) - 3.0;
                out.max = all().fold(1026.0, f64::max) + 3.0;
                out.name = format!("{:.0}", out.min);
                out.limit = format!("{:.0} hPa", out.max);
                out.rule = Some(1013.25);
                out.line = slice.iter().map(|s| (s.ts, s.pressure_hpa)).collect();
            }
        }
        out
    }

    /// Time down the left, temperature in the middle, and the chosen reading on the right.
    fn down(&self) -> Drawn {
        let (cr, pal, scale, w, off) = (self.cr, &self.pal, self.scale, self.w, self.off());
        let (top, bot) = (scale.a, scale.b);
        const TEXT_X: f64 = 9.0;
        const ICON_X: f64 = 86.0;
        let temp_l = 108.0;
        let temp_r = (w * 0.69).max(temp_l + 80.0);
        let (lane_l, lane_r) = (temp_r + 8.0, w - 9.0);

        cr.save()?;
        cr.rectangle(0.0, top, w, bot - top);
        cr.clip();
        self.sky(0.0, w)?;
        self.alerts(0.0, 4.0)?;
        cr.restore()?;

        // Temperature grid, with freezing marked
        let (t_min, t_max, t_step) = temp_bounds(self.slice, self.band_width(), self.st.units);
        let x_at = |t: f64| temp_l + ((t - t_min) / (t_max - t_min)) * (temp_r - temp_l);
        let freeze = self.st.units.freezing_value();
        let show_freeze = freeze > t_min + 0.5 && freeze < t_max - 0.5;
        let mut tick = (t_min / t_step).ceil() * t_step;
        while tick <= t_max + 0.01 {
            let x = x_at(tick);
            self.tint(pal.grid, 0.65);
            self.line((x, top), (x, bot), 1.0)?;
            // The last one would run into the reading's name
            if x < temp_r - 14.0 && (!show_freeze || (x - x_at(freeze)).abs() >= 28.0) {
                self.ink(pal.low);
                self.text(
                    x,
                    13.0,
                    9.5,
                    false,
                    &format!("{:.0}°", tick + 0.0),
                    HAlign::Center,
                );
            }
            tick += t_step;
        }
        if show_freeze {
            let x = x_at(freeze);
            cr.save()?;
            self.tint(pal.cold, 0.80);
            cr.set_dash(&[4.0, 4.0], 0.0);
            self.line((x, top), (x, bot), 1.2)?;
            cr.restore()?;
            self.ink(pal.cold);
            self.text(x, 13.0, 9.5, true, &format!("{freeze:.0}°"), HAlign::Center);
        }

        // Days first, then the sun, then hours where there is room left
        let step = scale.step(&[1, 2, 3, 6, 12], 34.0);
        let days_only = step == 24;
        let mut taken: Vec<f64> = Vec::new();
        let free = |taken: &[f64], y: f64| {
            y >= top + 6.0 && y <= bot - 6.0 && taken.iter().all(|o| (y - o).abs() >= 15.0)
        };
        let midnights: Vec<i64> = self
            .slice
            .iter()
            .map(|s| s.ts)
            .filter(|ts| self.hour_of(*ts) == 0)
            .collect();
        let first_midnight = midnights.first().map_or(bot, |ts| scale.at(*ts));
        if first_midnight > top + 14.0 {
            let y = top + 10.0;
            self.ink(pal.ink);
            let name = if self.from_now {
                "Now".into()
            } else {
                format_day_short(self.slice[0].ts, off)
            };
            self.text(TEXT_X, y, 10.0, true, &name, HAlign::Left);
            taken.push(y);
        }
        for ts in &midnights {
            let y = scale.at(*ts);
            if y < top - 0.5 {
                continue;
            }
            self.tint(pal.mid, 0.35);
            self.line((TEXT_X, y), (w - 8.0, y), 1.0)?;
            if free(&taken, y + 11.0) {
                self.ink(pal.ink);
                self.text(
                    TEXT_X,
                    y + 11.0,
                    10.0,
                    true,
                    &format_day_short(*ts, off),
                    HAlign::Left,
                );
                taken.push(y + 11.0);
            }
            if days_only {
                let day = self.day_of(*ts);
                let tall = 24.0 * scale.pph;
                let mid = y + (tall * 0.5).min(24.0);
                if let Some(sky) = Sky::over(day)
                    && mid <= bot - 10.0
                {
                    sky.draw(cr, ICON_X, mid, 20.0, true, self.st.dark);
                }
                if tall >= 36.0 && y + 27.0 <= bot - 6.0 && day.len() >= 20 {
                    let hi = day.iter().map(|h| h.temp_c).fold(f64::MIN, f64::max);
                    let lo = day.iter().map(|h| h.temp_c).fold(f64::MAX, f64::min);
                    self.ink(pal.mid);
                    let x = TEXT_X + self.text(TEXT_X, y + 27.0, 9.5, true, &self.degrees(hi), HAlign::Left);
                    self.ink(pal.low);
                    self.text(x + 5.0, y + 27.0, 9.5, false, &self.degrees(lo), HAlign::Left);
                }
            }
        }
        if self.st.show.daylight && scale.pph >= 5.0 {
            for ev in &self.st.bundle.sun_events {
                let y = scale.at(ev.ts);
                // On the daylight side of its line
                let ly = if ev.is_rise { y + 9.0 } else { y - 9.0 };
                if !scale.shows(ev.ts, 0.0) || !free(&taken, ly) {
                    continue;
                }
                self.tint(pal.sun, 0.55);
                self.line((4.0, y), (temp_l - 8.0, y), 1.0)?;
                self.ink(pal.sun);
                glyph::horizon(cr, TEXT_X + 6.0, ly, 13.0, ev.is_rise);
                self.text(
                    TEXT_X + 16.0,
                    ly,
                    9.0,
                    false,
                    &format_clock(ev.ts, off),
                    HAlign::Left,
                );
                taken.push(ly);
            }
        }
        for s in self.slice {
            let hour = self.hour_of(s.ts);
            if days_only || hour % step != 0 {
                continue;
            }
            let y = scale.at(s.ts);
            if hour != 0 && scale.shows(s.ts, 0.0) {
                self.tint(pal.grid, 0.42);
                self.line((temp_l, y), (w - 8.0, y), 1.0)?;
                if free(&taken, y) {
                    self.ink(pal.low);
                    self.text(TEXT_X, y, 9.5, false, &format_clock(s.ts, off), HAlign::Left);
                    taken.push(y);
                }
            }
            // Midnight's icon sits beside the day's name, off the rule
            let y = if hour == 0 { y + 12.0 } else { y };
            if y >= top + 9.0 && y <= bot - 9.0 {
                let around: Vec<HourSlot> = self
                    .st
                    .bundle
                    .hours
                    .iter()
                    .filter(|h| {
                        let d = (h.ts - s.ts) / HOUR;
                        if step == 1 {
                            d == 0
                        } else {
                            (-step / 2..step - step / 2).contains(&d)
                        }
                    })
                    .cloned()
                    .collect();
                if let Some(sky) = Sky::over(&around) {
                    sky.draw(cr, ICON_X, y, 20.0, s.is_day, self.st.dark);
                }
            }
        }

        // The reading's column
        let r = self.readings();
        let need = measure(self.widget, 9.5, true, &r.name).0 + measure(self.widget, 9.0, false, &r.limit).0;
        // The lit tab names the reading too
        if need + 5.0 <= lane_r + 2.0 - lane_l || self.st.lane == Lane::Pressure {
            self.ink(r.name_color.unwrap_or(pal.mid));
            self.text(lane_l, 13.0, 9.5, true, &r.name, HAlign::Left);
        }
        self.ink(pal.low);
        self.text(lane_r + 2.0, 13.0, 9.0, false, &r.limit, HAlign::Right);
        self.tint(pal.grid, 0.85);
        self.line((lane_l, top), (lane_l, bot), 1.0)?;
        let room = if r.bars.iter().any(|b| !b.text.is_empty()) {
            27.0
        } else {
            0.0
        };
        let wide = |v: f64| ((v - r.min) / (r.max - r.min)).clamp(0.0, 1.0) * (lane_r - lane_l - room);

        cr.save()?;
        cr.rectangle(0.0, top, w, bot - top);
        cr.clip();
        if let Some(v) = r.rule {
            self.tint(pal.mid, 0.30);
            self.line((lane_l + wide(v), top), (lane_l + wide(v), bot), 1.0)?;
        }
        for b in &r.bars {
            let (y0, y1) = (scale.at(b.from) + 1.0, scale.at(b.to) - 1.0);
            // Thick enough to read, but not a wall of colour
            let (mid, half) = ((y0 + y1) / 2.0, ((y1 - y0) / 2.0).clamp(1.5, 11.0));
            let (solid, outline) = (wide(b.solid), wide(b.outline));
            if outline >= 2.0 {
                self.tint(b.color, 0.80);
                cr.set_line_width(1.1);
                cr.rectangle(
                    lane_l + 0.5,
                    mid - half + 0.5,
                    (outline - 1.0).max(1.0),
                    half * 2.0 - 1.0,
                );
                cr.stroke()?;
            }
            if solid >= 1.0 {
                self.tint(b.color, 0.90);
                cr.rectangle(lane_l, mid - half, solid, half * 2.0);
                cr.fill()?;
            }
            if !b.text.is_empty() {
                self.ink(pal.mid);
                self.text(
                    lane_l + solid.max(outline) + 4.0,
                    mid,
                    9.0,
                    false,
                    &b.text,
                    HAlign::Left,
                );
            }
        }
        self.joined(&r, &|ts, v| (lane_l + wide(v), scale.at(ts)))?;

        self.temperature(&|ts, t| (x_at(t), scale.at(ts)))?;
        for s in self.labelled() {
            let (_, hi) = self
                .band_width()
                .map_or((s.temp_c, s.temp_c), |b| s.temp_band_c(b));
            let (lo, _) = self
                .band_width()
                .map_or((s.temp_c, s.temp_c), |b| s.temp_band_c(b));
            let y = scale.at(s.ts);
            if !scale.shows(s.ts, 8.0) || self.st.selected == Some(s.ts) {
                continue;
            }
            let text = self.degrees(s.temp_c);
            let x = x_at(self.st.units.temp(s.temp_c));
            let right = (x_at(self.st.units.temp(hi)) + 6.0).min(x + LABEL_REACH);
            if right + 24.0 <= lane_l {
                self.label(right, y, &text, HAlign::Left);
            } else {
                let left = (x_at(self.st.units.temp(lo)) - 6.0).max(x - LABEL_REACH);
                self.label(left, y, &text, HAlign::Right);
            }
        }

        // The hour picked
        if let Some(s) = self.picked() {
            let y = scale.at(s.ts);
            self.tint(pal.cursor, 0.85);
            self.line((0.0, y), (w, y), 1.4)?;
            self.ink(pal.cursor);
            cr.arc(
                x_at(self.st.units.temp(s.temp_c)),
                y,
                5.0,
                0.0,
                std::f64::consts::TAU,
            );
            cr.fill()?;
            let text = format_clock(s.ts, off);
            // Whole at the very edges too
            self.pill(5.0, y.clamp(top + 11.0, bot - 11.0), &text, HAlign::Left);
        }
        cr.restore()
    }

    fn picked(&self) -> Option<&HourSlot> {
        let ts = self.st.selected?;
        self.slice
            .iter()
            .find(|s| s.ts == ts)
            .filter(|s| self.scale.shows(s.ts, -0.5))
    }

    /// The picked time, dark on light or the reverse.
    fn pill(&self, x: f64, y: f64, text: &str, align: HAlign) {
        let (tw, _) = measure(self.widget, 9.5, true, text);
        let (w, r) = (tw + 16.0, 11.0);
        let l = match align {
            HAlign::Left => x,
            HAlign::Center => (x - w / 2.0).clamp(0.0, (self.w - w).max(0.0)),
            HAlign::Right => x - w,
        };
        let cr = self.cr;
        cr.new_sub_path();
        cr.arc(
            l + w - r,
            y,
            r,
            -std::f64::consts::FRAC_PI_2,
            std::f64::consts::FRAC_PI_2,
        );
        cr.arc(
            l + r,
            y,
            r,
            std::f64::consts::FRAC_PI_2,
            3.0 * std::f64::consts::FRAC_PI_2,
        );
        cr.close_path();
        self.ink(self.pal.cursor);
        let _ = cr.fill();
        self.ink(self.pal.night);
        self.text(l + 8.0, y, 9.5, true, text, HAlign::Left);
    }

    fn joined(&self, r: &Readings, at: &dyn Fn(i64, f64) -> (f64, f64)) -> Drawn {
        self.ink(self.pal.ink);
        self.cr.set_line_width(2.0);
        let mut gap = true;
        for (ts, v) in &r.line {
            let Some(v) = v else {
                gap = true;
                continue;
            };
            let (x, y) = at(*ts, *v);
            if gap {
                self.cr.move_to(x, y);
            } else {
                self.cr.line_to(x, y);
            }
            gap = false;
        }
        self.cr.stroke()
    }

    /// Time across, for wide windows: temperature above and the chosen reading below.
    fn across(&self) -> Drawn {
        let (cr, pal, scale, h, off) = (self.cr, &self.pal, self.scale, self.h, self.off());
        let (left, right) = (scale.a, scale.b);
        let top = 26.0;
        let lane_b = h - 26.0;
        let temp_b = top + (lane_b - top) * 0.60;
        let sky_y = temp_b + 18.0;
        let lane_t = temp_b + 52.0;

        cr.save()?;
        cr.rectangle(left, top, right - left, lane_b - top);
        cr.clip();
        self.sky(top, lane_b)?;
        self.alerts(top, top + 4.0)?;
        cr.restore()?;

        let (t_min, t_max, t_step) = temp_bounds(self.slice, self.band_width(), self.st.units);
        let y_at = |t: f64| temp_b - ((t - t_min) / (t_max - t_min)) * (temp_b - top - 22.0);
        let freeze = self.st.units.freezing_value();
        let show_freeze = freeze > t_min + 0.5 && freeze < t_max - 0.5;
        let mut tick = (t_min / t_step).ceil() * t_step;
        while tick <= t_max + 0.01 {
            let y = y_at(tick);
            self.tint(pal.grid, 0.55);
            self.line((left, y), (right, y), 1.0)?;
            if !show_freeze || (y - y_at(freeze)).abs() >= 16.0 {
                self.ink(pal.low);
                self.text(
                    left - 6.0,
                    y,
                    9.5,
                    false,
                    &format!("{:.0}°", tick + 0.0),
                    HAlign::Right,
                );
            }
            tick += t_step;
        }
        if show_freeze {
            let y = y_at(freeze);
            cr.save()?;
            self.tint(pal.cold, 0.80);
            cr.set_dash(&[4.0, 4.0], 0.0);
            self.line((left, y), (right, y), 1.2)?;
            cr.restore()?;
            self.ink(pal.cold);
            self.text(left - 6.0, y, 9.5, true, &format!("{freeze:.0}°"), HAlign::Right);
        }

        // Days along the top, hours along the bottom, and the sky between the two graphs
        let step = scale.step(&[1, 2, 3, 6, 12], 58.0);
        let picked = self.picked().map(|s| scale.at(s.ts));
        let mut free_from = left;
        if self.slice.first().is_some_and(|s| self.hour_of(s.ts) != 0) {
            let name = if self.from_now {
                "Now".into()
            } else {
                format_day_short(self.slice[0].ts, off)
            };
            self.ink(pal.ink);
            free_from = left + self.text(left, 12.0, 9.5, true, &name, HAlign::Left) + 8.0;
        }
        for s in self.slice {
            let (x, hour) = (scale.at(s.ts), self.hour_of(s.ts));
            if !scale.shows(s.ts, 0.0) {
                continue;
            }
            if hour == 0 {
                self.tint(pal.mid, 0.35);
                self.line((x, top), (x, lane_b), 1.0)?;
                if x >= free_from {
                    self.ink(pal.ink);
                    self.text(
                        x + 4.0,
                        12.0,
                        9.5,
                        true,
                        &format_day_short(s.ts, off),
                        HAlign::Left,
                    );
                }
            }
            if step == 24 {
                if hour == 12
                    && let Some(sky) = Sky::over(self.day_of(s.ts))
                {
                    sky.draw(cr, x, sky_y, 22.0, true, self.st.dark);
                }
                continue;
            }
            if hour % step != 0 {
                continue;
            }
            // Not half under the picked time
            if picked.is_none_or(|p| (x - p).abs() >= 48.0) {
                self.ink(pal.low);
                self.text(x, h - 12.0, 9.0, false, &format_clock(s.ts, off), HAlign::Center);
            }
            let i = self.slice.partition_point(|o| o.ts < s.ts);
            let n = self.slice.len();
            if let Some(sky) = Sky::over(&self.slice[i..(i + step as usize).min(n)])
                && scale.shows(s.ts, 10.0)
            {
                sky.draw(cr, x, sky_y, 20.0, s.is_day, self.st.dark);
            }
        }
        if self.st.show.daylight && scale.pph >= 9.0 {
            for ev in self
                .st
                .bundle
                .sun_events
                .iter()
                .filter(|e| scale.shows(e.ts, 30.0))
            {
                let x = scale.at(ev.ts);
                self.ink(pal.sun);
                glyph::horizon(cr, x - 22.0, top + 14.0, 14.0, ev.is_rise);
                self.text(
                    x - 11.0,
                    top + 14.0,
                    9.0,
                    false,
                    &format_clock(ev.ts, off),
                    HAlign::Left,
                );
            }
        }

        let r = self.readings();
        let tall = |v: f64| ((v - r.min) / (r.max - r.min)).clamp(0.0, 1.0) * (lane_b - lane_t);
        self.tint(pal.grid, 0.7);
        self.line((left, lane_b), (right, lane_b), 1.0)?;
        self.ink(r.name_color.unwrap_or(pal.mid));
        self.text(left - 6.0, lane_b - 6.0, 9.0, true, &r.name, HAlign::Right);
        self.ink(pal.low);
        for (i, part) in r.limit.split(' ').enumerate() {
            self.text(
                left - 6.0,
                lane_t + 4.0 + 14.0 * i as f64,
                9.0,
                false,
                part,
                HAlign::Right,
            );
        }

        cr.save()?;
        cr.rectangle(left, top, right - left, lane_b - top + 1.0);
        cr.clip();
        if let Some(v) = r.rule {
            self.tint(pal.mid, 0.30);
            self.line((left, lane_b - tall(v)), (right, lane_b - tall(v)), 1.0)?;
        }
        for b in &r.bars {
            let (x0, x1) = (scale.at(b.from) + 1.0, scale.at(b.to) - 1.0);
            let (mid, half) = ((x0 + x1) / 2.0, ((x1 - x0) / 2.0).clamp(1.5, 18.0));
            let (solid, outline) = (tall(b.solid), tall(b.outline));
            if outline >= 2.0 {
                self.tint(b.color, 0.80);
                cr.set_line_width(1.1);
                cr.rectangle(mid - half + 0.5, lane_b - outline, half * 2.0 - 1.0, outline);
                cr.stroke()?;
            }
            if solid >= 1.0 {
                self.tint(b.color, 0.90);
                cr.rectangle(mid - half, lane_b - solid, half * 2.0, solid);
                cr.fill()?;
            }
            if !b.text.is_empty() && measure(self.widget, 9.0, false, &b.text).0 <= x1 - x0 {
                self.ink(pal.mid);
                self.text(
                    mid,
                    lane_b - solid.max(outline) - 9.0,
                    9.0,
                    false,
                    &b.text,
                    HAlign::Center,
                );
            }
        }
        self.joined(&r, &|ts, v| (scale.at(ts), lane_b - tall(v)))?;
        self.temperature(&|ts, t| (scale.at(ts), y_at(t)))?;
        for s in self.labelled() {
            if !scale.shows(s.ts, 14.0) || self.st.selected == Some(s.ts) {
                continue;
            }
            let (lo, hi) = self
                .band_width()
                .map_or((s.temp_c, s.temp_c), |b| s.temp_band_c(b));
            let y = y_at(self.st.units.temp(s.temp_c));
            let y = if self.dips(s) {
                (y_at(self.st.units.temp(lo)) + 11.0).min(y + LABEL_REACH)
            } else {
                (y_at(self.st.units.temp(hi)) - 11.0).max(y - LABEL_REACH)
            };
            self.label(scale.at(s.ts), y, &self.degrees(s.temp_c), HAlign::Center);
        }
        cr.restore()?;

        if let Some(s) = self.picked() {
            let x = scale.at(s.ts);
            self.tint(pal.cursor, 0.85);
            self.line((x, top), (x, lane_b), 1.4)?;
            self.ink(pal.cursor);
            cr.arc(
                x,
                y_at(self.st.units.temp(s.temp_c)),
                5.0,
                0.0,
                std::f64::consts::TAU,
            );
            cr.fill()?;
            self.pill(x, h - 12.0, &format_clock(s.ts, off), HAlign::Center);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highs_and_lows_are_found_once_a_day() {
        let b = weather_core::sample::spokane_snow();
        let found = turns(&b.hours[..49]);
        let hours: Vec<usize> = found.iter().map(|i| (14 + i) % 24).collect();
        assert_eq!(found.len(), 3, "{hours:?}");
        assert!(turns(&b.hours[..3]).is_empty());
    }
}
