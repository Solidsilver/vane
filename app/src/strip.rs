//! Custom GTK4 / Cairo + Pango time strip (vertical on phones, horizontal on wide desktops)
//! plus the conditional 90-minute 15-min precipitation micro-bar.
use gtk::cairo;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use weather_core::model::{BandWidth, HourSlot, Lane, Min15Slot, PrecipKind, Span, Units, WeatherBundle};
use weather_core::time::{format_day_short, format_hhmm, local_day_index, to_local};

#[derive(Clone)]
pub struct StripState {
    pub bundle: Rc<WeatherBundle>,
    pub now_ts: i64,
    pub units: Units,
    pub band: BandWidth,
    pub span: Span,
    pub lane: Lane,
    pub dark: bool,
    /// Selected index within the visible slice (None = Now / index 0).
    pub selected: Option<usize>,
}

pub struct WeatherStrip {
    pub widget: gtk::DrawingArea,
    state: Rc<RefCell<Option<StripState>>>,
}

impl WeatherStrip {
    pub fn new(on_scrub: impl Fn(Option<usize>) + 'static) -> Self {
        let area = gtk::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .build();
        area.set_content_height(320);
        area.set_accessible_role(gtk::AccessibleRole::Slider);
        area.update_property(&[gtk::accessible::Property::Label(
            "Weather timeline strip. Drag or use arrow keys to inspect hours.",
        )]);

        let state: Rc<RefCell<Option<StripState>>> = Rc::new(RefCell::new(None));
        let on_scrub = Rc::new(on_scrub);
        let last_emitted = Rc::new(Cell::new(None::<Option<usize>>));

        // Draw function using Pango layout from widget context so Large Text scales cleanly (#26)
        {
            let state = state.clone();
            area.set_draw_func(move |widget, cr, width, height| {
                let borrow = state.borrow();
                if let Some(st) = borrow.as_ref() {
                    draw_strip(widget, cr, f64::from(width), f64::from(height), st);
                }
            });
        }

        // Redraw focus ring on focus change (#26)
        area.connect_has_focus_notify(|w| w.queue_draw());

        let pick_index = {
            let state = state.clone();
            let area = area.downgrade();
            move |x: f64, y: f64| -> Option<usize> {
                let area = area.upgrade()?;
                let borrow = state.borrow();
                let st = borrow.as_ref()?;
                let slice = st.bundle.slice_for_span(st.now_ts, st.span);
                if slice.is_empty() {
                    return None;
                }
                let w = f64::from(area.width());
                let h = f64::from(area.height());
                let horizontal = w >= 620.0;
                let frac = if horizontal {
                    let left = 54.0;
                    let right = w - 16.0;
                    ((x - left) / (right - left).max(1.0)).clamp(0.0, 1.0)
                } else {
                    let top = 28.0;
                    let bot = h - 12.0;
                    ((y - top) / (bot - top).max(1.0)).clamp(0.0, 1.0)
                };
                let idx = (frac * (slice.len().saturating_sub(1)) as f64).round() as usize;
                Some(idx.min(slice.len().saturating_sub(1)))
            }
        };

        // Single GestureDrag handles both tap and drag without double-firing (#16)
        {
            let drag = gtk::GestureDrag::new();
            let origin = Rc::new(RefCell::new((0.0, 0.0)));
            {
                let origin = origin.clone();
                let pick = pick_index.clone();
                let on_scrub = on_scrub.clone();
                let last_emitted = last_emitted.clone();
                drag.connect_drag_begin(move |g, sx, sy| {
                    if let Some(w) = g.widget() {
                        w.grab_focus();
                    }
                    // The selection may have been reset elsewhere since the last touch
                    last_emitted.set(None);
                    *origin.borrow_mut() = (sx, sy);
                    if let Some(idx) = pick(sx, sy) {
                        let val = if idx == 0 { None } else { Some(idx) };
                        if last_emitted.get() != Some(val) {
                            last_emitted.set(Some(val));
                            on_scrub(val);
                        }
                    }
                });
            }
            {
                let origin = origin.clone();
                let pick = pick_index.clone();
                let on_scrub = on_scrub.clone();
                let last_emitted = last_emitted.clone();
                drag.connect_drag_update(move |_, dx, dy| {
                    let (sx, sy) = *origin.borrow();
                    if let Some(idx) = pick(sx + dx, sy + dy) {
                        let val = if idx == 0 { None } else { Some(idx) };
                        if last_emitted.get() != Some(val) {
                            last_emitted.set(Some(val));
                            on_scrub(val);
                        }
                    }
                });
            }
            area.add_controller(drag);
        }

        // Keyboard navigation: arrows step 1h, PageUp/PageDown step 6h, Home/Esc -> Now, End -> last
        {
            let key = gtk::EventControllerKey::new();
            let state = state.clone();
            let on_scrub = on_scrub.clone();
            let last_emitted = last_emitted.clone();
            key.connect_key_pressed(move |_, keyval, _, _| {
                let borrow = state.borrow();
                let Some(st) = borrow.as_ref() else {
                    return gtk::glib::Propagation::Proceed;
                };
                let len = st.bundle.slice_for_span(st.now_ts, st.span).len();
                if len == 0 {
                    return gtk::glib::Propagation::Proceed;
                }
                let cur = st.selected.unwrap_or(0);
                let next = match keyval {
                    gtk::gdk::Key::Down | gtk::gdk::Key::Right => Some((cur + 1).min(len - 1)),
                    gtk::gdk::Key::Up | gtk::gdk::Key::Left => Some(cur.saturating_sub(1)),
                    gtk::gdk::Key::Page_Down => Some((cur + 6).min(len - 1)),
                    gtk::gdk::Key::Page_Up => Some(cur.saturating_sub(6)),
                    gtk::gdk::Key::Home | gtk::gdk::Key::Escape => Some(0),
                    gtk::gdk::Key::End => Some(len - 1),
                    _ => return gtk::glib::Propagation::Proceed,
                };
                drop(borrow);
                if let Some(idx) = next {
                    let val = if idx == 0 { None } else { Some(idx) };
                    last_emitted.set(Some(val));
                    on_scrub(val);
                }
                gtk::glib::Propagation::Stop
            });
            area.add_controller(key);
        }

        Self { widget: area, state }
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
    ink: (f64, f64, f64),
    mid: (f64, f64, f64),
    low: (f64, f64, f64),
    grid: (f64, f64, f64),
    night: (f64, f64, f64),
    overcast: (f64, f64, f64),
    clear_day: (f64, f64, f64),
    band: (f64, f64, f64),
    warm: (f64, f64, f64),
    cold: (f64, f64, f64),
    rain: (f64, f64, f64),
    snow: (f64, f64, f64),
    freezing: (f64, f64, f64),
    sun: (f64, f64, f64),
    alert: (f64, f64, f64),
    cursor: (f64, f64, f64),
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
                overcast: (0.08, 0.09, 0.11),
                clear_day: (0.14, 0.16, 0.19),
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
                overcast: (0.91, 0.94, 0.96),
                clear_day: (0.99, 0.995, 1.0),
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

    fn paper_for(&self, is_day: bool, cloud_pct: u8) -> (f64, f64, f64) {
        if !is_day {
            return self.night;
        }
        let t = (1.0 - f64::from(cloud_pct) / 100.0).clamp(0.0, 1.0);
        (
            self.overcast.0 + (self.clear_day.0 - self.overcast.0) * t,
            self.overcast.1 + (self.clear_day.1 - self.overcast.1) * t,
            self.overcast.2 + (self.clear_day.2 - self.overcast.2) * t,
        )
    }

    fn precip_color(&self, kind: PrecipKind) -> (f64, f64, f64) {
        match kind {
            PrecipKind::Freezing => self.freezing,
            PrecipKind::Snow | PrecipKind::Mixed => self.snow,
            PrecipKind::Rain | PrecipKind::None => self.rain,
        }
    }
}

fn draw_strip(widget: &gtk::DrawingArea, cr: &cairo::Context, w: f64, h: f64, st: &StripState) {
    let slice = st.bundle.slice_for_span(st.now_ts, st.span);
    if slice.len() < 2 {
        return;
    }
    let pal = Palette::for_theme(st.dark);
    if w >= 620.0 {
        draw_horizontal(widget, cr, w, h, st, slice, &pal);
    } else {
        draw_vertical(widget, cr, w, h, st, slice, &pal);
    }

    if widget.has_focus() {
        cr.set_source_rgba(pal.cursor.0, pal.cursor.1, pal.cursor.2, 0.55);
        cr.set_line_width(2.0);
        cr.rectangle(1.0, 1.0, w - 2.0, h - 2.0);
        let _ = cr.stroke();
    }
}

fn temp_bounds(slice: &[HourSlot], band: BandWidth, units: Units) -> (f64, f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for s in slice {
        let (b_lo, b_hi) = s.temp_band_c(band);
        lo = lo.min(units.temp(b_lo));
        hi = hi.max(units.temp(b_hi));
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

#[derive(Clone, Copy)]
enum HAlign {
    Left,
    Center,
    Right,
}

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
) {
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
    let (pw, ph) = layout.pixel_size();
    let dx = match align {
        HAlign::Left => x,
        HAlign::Center => x - f64::from(pw) * 0.5,
        HAlign::Right => x - f64::from(pw),
    };
    cr.move_to(dx, y_center - f64::from(ph) * 0.5);
    pangocairo::functions::show_layout(cr, &layout);
}

fn draw_vertical(
    widget: &gtk::DrawingArea,
    cr: &cairo::Context,
    w: f64,
    h: f64,
    st: &StripState,
    slice: &[HourSlot],
    pal: &Palette,
) {
    let top = 28.0;
    let bot = h - 12.0;
    let body_h = (bot - top).max(40.0);

    let label_r = (w * 0.33).clamp(116.0, 134.0);
    let temp_l = label_r + 8.0;
    let temp_r = w * 0.70;
    let lane_l = temp_r + 12.0;
    let lane_r = w - 10.0;

    let n = slice.len();
    let y_at = |i: usize| top + (i as f64 / (n - 1) as f64) * body_h;
    let row_h = body_h / (n - 1) as f64;

    // 1. Paper luminance bands for daylight & cloud cover (clipped cleanly to [top, bot])
    let _ = cr.save();
    cr.rectangle(0.0, top, w, body_h);
    cr.clip();
    for (i, slot) in slice.iter().enumerate() {
        let y0 = if i == 0 { top } else { y_at(i) - row_h * 0.5 };
        let y1 = if i + 1 == n { bot } else { y_at(i) + row_h * 0.5 };
        let (r, g, b) = pal.paper_for(slot.is_day, slot.cloud_pct);
        cr.set_source_rgb(r, g, b);
        cr.rectangle(0.0, y0, w, (y1 - y0).max(1.0));
        let _ = cr.fill();
    }

    // 2. Orange NWS alert edge on the far left for covered hours (unexpired alerts only)
    for (i, slot) in slice.iter().enumerate() {
        if !st.bundle.active_alerts_at(slot.ts, st.now_ts).is_empty() {
            let y0 = if i == 0 { top } else { y_at(i) - row_h * 0.5 };
            let y1 = if i + 1 == n { bot } else { y_at(i) + row_h * 0.5 };
            cr.set_source_rgb(pal.alert.0, pal.alert.1, pal.alert.2);
            cr.rectangle(0.0, y0, 4.0, (y1 - y0).max(1.0));
            let _ = cr.fill();
        }
    }
    let _ = cr.restore();

    // 3. Temperature grid + 32°F / 0°C freezing line
    let (t_min, t_max, t_step) = temp_bounds(slice, st.band, st.units);
    let tx_at = |t_disp: f64| temp_l + ((t_disp - t_min) / (t_max - t_min)) * (temp_r - temp_l);
    let freeze = st.units.freezing_value();
    let show_freeze = freeze > t_min + 0.5 && freeze < t_max - 0.5;
    let freeze_x = tx_at(freeze);

    let mut tick = (t_min / t_step).ceil() * t_step;
    while tick <= t_max + 0.01 {
        let clean = if tick.abs() < 0.05 { 0.0 } else { tick };
        let x = tx_at(clean);
        cr.set_source_rgba(pal.grid.0, pal.grid.1, pal.grid.2, 0.65);
        cr.set_line_width(1.0);
        cr.move_to(x, top);
        cr.line_to(x, bot);
        let _ = cr.stroke();

        if !show_freeze || (x - freeze_x).abs() >= 26.0 {
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                x,
                13.0,
                9.5,
                false,
                &format!("{:.0}°", clean),
                HAlign::Center,
            );
        }
        tick += t_step;
    }

    if show_freeze {
        let _ = cr.save();
        cr.set_source_rgba(pal.cold.0, pal.cold.1, pal.cold.2, 0.80);
        cr.set_line_width(1.2);
        cr.set_dash(&[4.0, 4.0], 0.0);
        cr.move_to(freeze_x, top);
        cr.line_to(freeze_x, bot);
        let _ = cr.stroke();
        let _ = cr.restore();
        cr.set_source_rgb(pal.cold.0, pal.cold.1, pal.cold.2);
        draw_pango(
            widget,
            cr,
            freeze_x,
            13.0,
            9.5,
            true,
            &format!("{:.0}°", freeze),
            HAlign::Center,
        );
    }

    // 4. Time ticks, day dividers, sun events, and collision-free condition words (#21)
    let off = st.bundle.utc_offset_sec;
    let mut left_ys: Vec<f64> = Vec::new();
    let mut right_ys: Vec<f64> = Vec::new();
    let mut day_ys: Vec<f64> = Vec::new();
    let mut prev_day = local_day_index(slice[0].ts, off);

    // Pass A: day boundary rules & bold day labels (highest priority)
    for (i, slot) in slice.iter().enumerate() {
        let y = y_at(i);
        let day = local_day_index(slot.ts, off);
        if i > 0 && day != prev_day {
            cr.set_source_rgba(pal.mid.0, pal.mid.1, pal.mid.2, 0.35);
            cr.set_line_width(1.0);
            cr.move_to(6.0, y);
            cr.line_to(w - 8.0, y);
            let _ = cr.stroke();
            day_ys.push(y);

            let ly = y + 10.0;
            if ly < bot - 6.0 && left_ys.iter().all(|oy| (ly - oy).abs() >= 15.0) {
                cr.set_source_rgb(pal.ink.0, pal.ink.1, pal.ink.2);
                draw_pango(
                    widget,
                    cr,
                    8.0,
                    ly,
                    10.0,
                    true,
                    &format_day_short(slot.ts, off),
                    HAlign::Left,
                );
                left_ys.push(ly);
            }
            prev_day = day;
        }
    }

    // Pass B: hour grid lines & hour labels
    for (i, slot) in slice.iter().enumerate() {
        let y = y_at(i);
        let dt = to_local(slot.ts, off);
        let show_tick = match st.span {
            Span::Hours12 => true,
            Span::Days2 => dt.hour.is_multiple_of(6) && dt.hour != 0,
            Span::Days10 => false,
        };
        if show_tick && day_ys.iter().all(|dy| (y - dy).abs() > 4.0) {
            cr.set_source_rgba(pal.grid.0, pal.grid.1, pal.grid.2, 0.42);
            cr.set_line_width(1.0);
            cr.move_to(label_r, y);
            cr.line_to(w - 8.0, y);
            let _ = cr.stroke();

            if y >= top + 6.0 && y <= bot - 6.0 && left_ys.iter().all(|oy| (y - oy).abs() >= 16.0) {
                cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
                draw_pango(
                    widget,
                    cr,
                    8.0,
                    y,
                    9.5,
                    false,
                    &format!("{:02}:00", dt.hour),
                    HAlign::Left,
                );
                left_ys.push(y);
            }
        }
    }

    // Pass C: Sunrise & sunset markers (higher priority than condition words on right side of label col)
    if st.span != Span::Days10 {
        let t0 = slice[0].ts as f64;
        let t1 = slice[n - 1].ts as f64;
        for ev in &st.bundle.sun_events {
            let ets = ev.ts as f64;
            if ets > t0 && ets < t1 {
                let y = top + ((ets - t0) / (t1 - t0)) * body_h;
                if y > top + 8.0
                    && y < bot - 8.0
                    && day_ys.iter().all(|dy| (y - dy).abs() >= 12.0)
                    && right_ys.iter().all(|oy| (y - oy).abs() >= 16.0)
                {
                    let lbl = format!(
                        "{} {}",
                        if ev.is_rise { "Rise" } else { "Set" },
                        format_hhmm(ev.ts, off)
                    );
                    cr.set_source_rgb(pal.sun.0, pal.sun.1, pal.sun.2);
                    draw_pango(widget, cr, label_r - 3.0, y, 9.0, false, &lbl, HAlign::Right);
                    right_ys.push(y);
                }
            }
        }
    }

    // Pass D: Plain condition transition words — ONLY at the exact hour the condition starts (#21)
    if st.span != Span::Days10 {
        let mut prev_word = "";
        for (i, slot) in slice.iter().enumerate() {
            let word = slot.condition_word();
            let is_transition = word != prev_word;
            prev_word = word;
            if !is_transition {
                continue;
            }
            let y = y_at(i);
            if y >= top + 8.0
                && y <= bot - 8.0
                && day_ys.iter().all(|dy| (y - dy).abs() >= 13.0)
                && right_ys.iter().all(|oy| (y - oy).abs() >= 18.0)
            {
                cr.set_source_rgb(pal.mid.0, pal.mid.1, pal.mid.2);
                draw_pango(widget, cr, label_r - 3.0, y, 9.5, false, word, HAlign::Right);
                right_ys.push(y);
            }
        }
    }

    // 5. Neutral ensemble band, fainter where it is estimated rather than measured
    for (first, last, estimated) in band_runs(slice) {
        cr.new_path();
        for (i, slot) in slice.iter().enumerate().take(last + 1).skip(first) {
            cr.line_to(tx_at(st.units.temp(slot.temp_band_c(st.band).1)), y_at(i));
        }
        for i in (first..=last).rev() {
            cr.line_to(tx_at(st.units.temp(slice[i].temp_band_c(st.band).0)), y_at(i));
        }
        cr.close_path();
        cr.set_source_rgba(pal.band.0, pal.band.1, pal.band.2, band_alpha(st.dark, estimated));
        let _ = cr.fill();
    }

    // Forecast trace (warm above freezing, cool ice-blue at/below freezing)
    cr.set_line_width(2.6);
    cr.set_line_cap(cairo::LineCap::Round);
    for i in 0..(n - 1) {
        let a = &slice[i];
        let b = &slice[i + 1];
        let col = if (a.temp_c + b.temp_c) * 0.5 <= 0.0 {
            pal.cold
        } else {
            pal.warm
        };
        cr.set_source_rgb(col.0, col.1, col.2);
        cr.move_to(tx_at(st.units.temp(a.temp_c)), y_at(i));
        cr.line_to(tx_at(st.units.temp(b.temp_c)), y_at(i + 1));
        let _ = cr.stroke();
    }

    // 6. Right-hand switchable lane (clipped cleanly to [top, bot], binned in 10d!) (#19, #22)
    draw_vertical_lane(widget, cr, (lane_l, lane_r, top, bot, row_h), st, slice, pal);

    // 7. Scrubbing cursor hairline + dot
    if let Some(sel) = st.selected
        && sel < n
    {
        let sy = y_at(sel);
        let sx = tx_at(st.units.temp(slice[sel].temp_c));
        cr.set_source_rgba(pal.cursor.0, pal.cursor.1, pal.cursor.2, 0.80);
        cr.set_line_width(1.25);
        cr.move_to(6.0, sy);
        cr.line_to(w - 8.0, sy);
        let _ = cr.stroke();

        cr.set_source_rgb(pal.cursor.0, pal.cursor.1, pal.cursor.2);
        cr.arc(sx, sy, 4.5, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }
}

fn draw_vertical_lane(
    widget: &gtk::DrawingArea,
    cr: &cairo::Context,
    geom: (f64, f64, f64, f64, f64),
    st: &StripState,
    slice: &[HourSlot],
    pal: &Palette,
) {
    let (lane_l, lane_r, top, bot, row_h) = geom;
    let lane_w = (lane_r - lane_l).max(36.0);
    let n = slice.len();
    let y_at = |i: usize| top + (i as f64 / (n - 1) as f64) * (bot - top);

    // Bin 10-day bars into 6-hour buckets so hollow outlines stay unmistakably hollow (#19)
    let bin = match st.span {
        Span::Days10 => 6usize,
        Span::Days2 => 2usize,
        Span::Hours12 => 1usize,
    };
    let bar_h = (row_h * bin as f64 * 0.74).clamp(5.0, 16.0);

    // Left baseline of right lane
    cr.set_source_rgba(pal.grid.0, pal.grid.1, pal.grid.2, 0.75);
    cr.set_line_width(1.0);
    cr.move_to(lane_l, top);
    cr.line_to(lane_l, bot);
    let _ = cr.stroke();

    // Axis header ticks (drawn above clip box)
    match st.lane {
        Lane::Precip => {
            let max_mm = slice
                .iter()
                .map(|s| s.precip_p90_mm.max(s.precip_mm))
                .fold(if st.units.metric { 4.0 } else { 5.0 }, f64::max);
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                lane_l + lane_w * 0.5,
                13.0,
                9.0,
                false,
                &st.units.format_precip_rate(max_mm * 0.5),
                HAlign::Center,
            );
            draw_pango(
                widget,
                cr,
                lane_r,
                13.0,
                9.0,
                false,
                &st.units.format_precip_rate(max_mm),
                HAlign::Right,
            );

            let _ = cr.save();
            cr.rectangle(lane_l, top, lane_w + 2.0, bot - top);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let chunk = &slice[start..end];
                let med = chunk.iter().map(|s| s.precip_mm).fold(0.0, f64::max);
                let hi = chunk.iter().map(|s| s.precip_p90_mm).fold(0.0, f64::max);
                let kind = chunk
                    .iter()
                    .find(|s| s.precip_kind == PrecipKind::Freezing)
                    .or_else(|| chunk.iter().find(|s| s.precip_kind != PrecipKind::None))
                    .map(|s| s.precip_kind)
                    .unwrap_or(PrecipKind::Rain);
                let mid_idx = (start + end - 1) as f64 * 0.5;
                let yc = top + (mid_idx / (n - 1) as f64) * (bot - top);
                let y = yc - bar_h * 0.5;
                let col = pal.precip_color(kind);
                let hi_w = (hi / max_mm).clamp(0.0, 1.0) * lane_w;
                let med_w = (med / max_mm).clamp(0.0, 1.0) * lane_w;

                if hi_w >= 2.0 {
                    cr.set_source_rgba(col.0, col.1, col.2, 0.86);
                    cr.set_line_width(1.2);
                    cr.rectangle(
                        lane_l + 0.6,
                        y + 0.6,
                        (hi_w - 1.2).max(1.0),
                        (bar_h - 1.2).max(1.0),
                    );
                    let _ = cr.stroke();
                }
                if med_w >= 1.5 {
                    cr.set_source_rgba(col.0, col.1, col.2, 0.90);
                    cr.rectangle(lane_l, y, med_w, bar_h);
                    let _ = cr.fill();
                }
            }
            let _ = cr.restore();
        }
        Lane::Wind => {
            let max_w = slice
                .iter()
                .flat_map(|s| [s.gust_kmh, s.wind_kmh])
                .flatten()
                .map(|v| st.units.wind(v))
                .fold(25.0, f64::max);
            let max_w = (max_w / 10.0).ceil() * 10.0;
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                lane_l + lane_w * 0.5,
                13.0,
                9.0,
                false,
                &format!("{:.0}", max_w * 0.5),
                HAlign::Center,
            );
            draw_pango(
                widget,
                cr,
                lane_r,
                13.0,
                9.0,
                false,
                &format!("{:.0}", max_w),
                HAlign::Right,
            );

            let _ = cr.save();
            cr.rectangle(lane_l, top, lane_w + 2.0, bot - top);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let chunk = &slice[start..end];
                let sus = chunk
                    .iter()
                    .filter_map(|s| s.wind_kmh)
                    .map(|v| st.units.wind(v))
                    .fold(0.0, f64::max);
                let gust = chunk
                    .iter()
                    .filter_map(|s| s.gust_kmh)
                    .map(|v| st.units.wind(v))
                    .fold(0.0, f64::max);
                let mid_idx = (start + end - 1) as f64 * 0.5;
                let yc = top + (mid_idx / (n - 1) as f64) * (bot - top);
                let y = yc - bar_h * 0.5;
                let gust_w = (gust / max_w).clamp(0.0, 1.0) * lane_w;
                let sus_w = (sus / max_w).clamp(0.0, 1.0) * lane_w;

                if gust_w >= 2.0 {
                    cr.set_source_rgba(pal.mid.0, pal.mid.1, pal.mid.2, 0.72);
                    cr.set_line_width(1.1);
                    cr.rectangle(
                        lane_l + 0.5,
                        y + 0.5,
                        (gust_w - 1.0).max(1.0),
                        (bar_h - 1.0).max(1.0),
                    );
                    let _ = cr.stroke();
                }
                if sus_w >= 1.5 {
                    let col = if sus >= 22.0 { pal.alert } else { pal.ink };
                    cr.set_source_rgba(col.0, col.1, col.2, 0.82);
                    cr.rectangle(lane_l, y, sus_w, bar_h);
                    let _ = cr.fill();
                }
            }
            let _ = cr.restore();
        }
        Lane::Aqi => {
            let max_aqi = slice
                .iter()
                .filter_map(|s| s.aqi_us)
                .map(f64::from)
                .fold(150.0, f64::max)
                .min(350.0);
            let max_aqi = (max_aqi / 50.0).ceil() * 50.0;
            let x50 = lane_l + (50.0 / max_aqi) * lane_w;
            let x100 = lane_l + (100.0 / max_aqi) * lane_w;
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(widget, cr, x50, 13.0, 9.0, false, "50", HAlign::Center);
            draw_pango(widget, cr, x100, 13.0, 9.0, false, "100", HAlign::Center);
            draw_pango(
                widget,
                cr,
                lane_r,
                13.0,
                9.0,
                false,
                &format!("{:.0}", max_aqi),
                HAlign::Right,
            );

            cr.set_source_rgba(pal.alert.0, pal.alert.1, pal.alert.2, 0.42);
            cr.set_line_width(1.0);
            cr.move_to(x100, top);
            cr.line_to(x100, bot);
            let _ = cr.stroke();

            let _ = cr.save();
            cr.rectangle(lane_l, top, lane_w + 2.0, bot - top);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let Some(aqi) = slice[start..end].iter().filter_map(|s| s.aqi_us).max() else {
                    continue;
                };
                let mid_idx = (start + end - 1) as f64 * 0.5;
                let yc = top + (mid_idx / (n - 1) as f64) * (bot - top);
                let y = yc - bar_h * 0.5;
                let bw = (f64::from(aqi) / max_aqi).clamp(0.0, 1.0) * lane_w;
                let (r, g, b) = match aqi {
                    0..=50 => (0.30, 0.70, 0.50),
                    51..=100 => (0.85, 0.70, 0.22),
                    101..=150 => (0.91, 0.49, 0.13),
                    _ => (0.86, 0.28, 0.24),
                };
                cr.set_source_rgba(r, g, b, 0.88);
                cr.rectangle(lane_l, y, bw.max(2.0), bar_h);
                let _ = cr.fill();
            }
            let _ = cr.restore();
        }
        Lane::Uv => {
            let max_uv = 10.0;
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                lane_l + lane_w * 0.5,
                13.0,
                9.0,
                false,
                "5",
                HAlign::Center,
            );
            draw_pango(widget, cr, lane_r, 13.0, 9.0, false, "10", HAlign::Right);

            let _ = cr.save();
            cr.rectangle(lane_l, top, lane_w + 2.0, bot - top);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let uv = slice[start..end]
                    .iter()
                    .filter_map(|s| s.uv_index)
                    .fold(0.0, f64::max);
                if uv < 0.2 {
                    continue;
                }
                let mid_idx = (start + end - 1) as f64 * 0.5;
                let yc = top + (mid_idx / (n - 1) as f64) * (bot - top);
                let y = yc - bar_h * 0.5;
                let bw = (uv / max_uv).clamp(0.0, 1.0) * lane_w;
                let col = if uv >= 6.0 { pal.alert } else { pal.warm };
                cr.set_source_rgba(col.0, col.1, col.2, 0.86);
                cr.rectangle(lane_l, y, bw, bar_h);
                let _ = cr.fill();
            }
            let _ = cr.restore();
        }
        Lane::Pressure => {
            let p_min = slice.iter().filter_map(|s| s.pressure_hpa).fold(1000.0, f64::min) - 3.0;
            let p_max = slice.iter().filter_map(|s| s.pressure_hpa).fold(1026.0, f64::max) + 3.0;
            let px = |p: f64| lane_l + ((p - p_min) / (p_max - p_min).max(1.0)) * lane_w;

            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                lane_l + 2.0,
                13.0,
                9.0,
                false,
                &format!("{:.0}", p_min),
                HAlign::Left,
            );
            draw_pango(
                widget,
                cr,
                lane_r,
                13.0,
                9.0,
                false,
                &format!("{:.0}", p_max),
                HAlign::Right,
            );

            if (p_min..=p_max).contains(&1013.25) {
                let x0 = px(1013.25);
                cr.set_source_rgba(pal.grid.0, pal.grid.1, pal.grid.2, 0.7);
                cr.set_line_width(1.0);
                cr.move_to(x0, top);
                cr.line_to(x0, bot);
                let _ = cr.stroke();
            }

            cr.set_source_rgb(pal.ink.0, pal.ink.1, pal.ink.2);
            cr.set_line_width(2.0);
            let mut pen_down = false;
            for (i, s) in slice.iter().enumerate() {
                if let Some(p) = s.pressure_hpa {
                    let x = px(p);
                    let y = y_at(i);
                    if !pen_down {
                        cr.move_to(x, y);
                        pen_down = true;
                    } else {
                        cr.line_to(x, y);
                    }
                } else {
                    pen_down = false;
                }
            }
            let _ = cr.stroke();
        }
    }
}

/// Complete adaptive desktop layout: time left -> right with day dividers, sun markers, freezing label, and lane scale (#18).
fn draw_horizontal(
    widget: &gtk::DrawingArea,
    cr: &cairo::Context,
    w: f64,
    h: f64,
    st: &StripState,
    slice: &[HourSlot],
    pal: &Palette,
) {
    let left = 56.0;
    let right = w - 18.0;
    let plot_w = (right - left).max(100.0);
    let top = 26.0;
    let temp_b = h * 0.62;
    let lane_t = temp_b + 18.0;
    let lane_b = h - 24.0;

    let n = slice.len();
    let x_at = |i: usize| left + (i as f64 / (n - 1) as f64) * plot_w;
    let col_w = plot_w / (n - 1) as f64;
    let off = st.bundle.utc_offset_sec;

    // 1. Daylight/cloud columns + top alert strip
    let _ = cr.save();
    cr.rectangle(left, top, plot_w, lane_b - top);
    cr.clip();
    for (i, slot) in slice.iter().enumerate() {
        let x0 = if i == 0 { left } else { x_at(i) - col_w * 0.5 };
        let x1 = if i + 1 == n { right } else { x_at(i) + col_w * 0.5 };
        let (r, g, b) = pal.paper_for(slot.is_day, slot.cloud_pct);
        cr.set_source_rgb(r, g, b);
        cr.rectangle(x0, top, (x1 - x0).max(1.0), lane_b - top);
        let _ = cr.fill();

        if !st.bundle.active_alerts_at(slot.ts, st.now_ts).is_empty() {
            cr.set_source_rgb(pal.alert.0, pal.alert.1, pal.alert.2);
            cr.rectangle(x0, top, (x1 - x0).max(1.0), 4.0);
            let _ = cr.fill();
        }
    }
    let _ = cr.restore();

    // 2. Day dividers + top date labels
    let mut prev_day = local_day_index(slice[0].ts, off);
    for (i, slot) in slice.iter().enumerate() {
        let day = local_day_index(slot.ts, off);
        if i > 0 && day != prev_day {
            let x = x_at(i);
            cr.set_source_rgba(pal.mid.0, pal.mid.1, pal.mid.2, 0.35);
            cr.set_line_width(1.0);
            cr.move_to(x, top);
            cr.line_to(x, lane_b);
            let _ = cr.stroke();
            cr.set_source_rgb(pal.ink.0, pal.ink.1, pal.ink.2);
            draw_pango(
                widget,
                cr,
                x + 4.0,
                12.0,
                9.5,
                true,
                &format_day_short(slot.ts, off),
                HAlign::Left,
            );
            prev_day = day;
        }
    }

    // 3. Temperature grid + 32° freezing line & label
    let (t_min, t_max, t_step) = temp_bounds(slice, st.band, st.units);
    let ty_at = |t_disp: f64| temp_b - ((t_disp - t_min) / (t_max - t_min)) * (temp_b - top - 8.0);
    let freeze = st.units.freezing_value();
    let show_freeze = freeze > t_min + 0.5 && freeze < t_max - 0.5;
    let freeze_y = ty_at(freeze);

    let mut tick = (t_min / t_step).ceil() * t_step;
    while tick <= t_max + 0.01 {
        let clean = if tick.abs() < 0.05 { 0.0 } else { tick };
        let y = ty_at(clean);
        cr.set_source_rgba(pal.grid.0, pal.grid.1, pal.grid.2, 0.55);
        cr.set_line_width(1.0);
        cr.move_to(left, y);
        cr.line_to(right, y);
        let _ = cr.stroke();
        if !show_freeze || (y - freeze_y).abs() >= 16.0 {
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                left - 6.0,
                y,
                9.5,
                false,
                &format!("{:.0}°", clean),
                HAlign::Right,
            );
        }
        tick += t_step;
    }

    if show_freeze {
        let _ = cr.save();
        cr.set_source_rgba(pal.cold.0, pal.cold.1, pal.cold.2, 0.80);
        cr.set_line_width(1.2);
        cr.set_dash(&[4.0, 4.0], 0.0);
        cr.move_to(left, freeze_y);
        cr.line_to(right, freeze_y);
        let _ = cr.stroke();
        let _ = cr.restore();
        cr.set_source_rgb(pal.cold.0, pal.cold.1, pal.cold.2);
        draw_pango(
            widget,
            cr,
            left - 6.0,
            freeze_y,
            9.5,
            true,
            &format!("{:.0}°", freeze),
            HAlign::Right,
        );
    }

    // Sun events along top edge
    if st.span != Span::Days10 {
        let t0 = slice[0].ts as f64;
        let t1 = slice[n - 1].ts as f64;
        for ev in &st.bundle.sun_events {
            let ets = ev.ts as f64;
            if ets > t0 && ets < t1 {
                let x = left + ((ets - t0) / (t1 - t0)) * plot_w;
                cr.set_source_rgb(pal.sun.0, pal.sun.1, pal.sun.2);
                draw_pango(
                    widget,
                    cr,
                    x,
                    top + 12.0,
                    9.0,
                    false,
                    &format!(
                        "{} {}",
                        if ev.is_rise { "Rise" } else { "Set" },
                        format_hhmm(ev.ts, off)
                    ),
                    HAlign::Center,
                );
            }
        }
    }

    // 4. Neutral ensemble band (fainter where estimated) + forecast curve
    for (first, last, estimated) in band_runs(slice) {
        cr.new_path();
        for (i, slot) in slice.iter().enumerate().take(last + 1).skip(first) {
            cr.line_to(x_at(i), ty_at(st.units.temp(slot.temp_band_c(st.band).1)));
        }
        for i in (first..=last).rev() {
            cr.line_to(x_at(i), ty_at(st.units.temp(slice[i].temp_band_c(st.band).0)));
        }
        cr.close_path();
        cr.set_source_rgba(pal.band.0, pal.band.1, pal.band.2, band_alpha(st.dark, estimated));
        let _ = cr.fill();
    }

    cr.set_line_width(2.6);
    for i in 0..(n - 1) {
        let a = &slice[i];
        let b = &slice[i + 1];
        let col = if (a.temp_c + b.temp_c) * 0.5 <= 0.0 {
            pal.cold
        } else {
            pal.warm
        };
        cr.set_source_rgb(col.0, col.1, col.2);
        cr.move_to(x_at(i), ty_at(st.units.temp(a.temp_c)));
        cr.line_to(x_at(i + 1), ty_at(st.units.temp(b.temp_c)));
        let _ = cr.stroke();
    }

    // 5. Lower lane with axis scale values + clipping
    let lh = (lane_b - lane_t).max(28.0);
    let bin = match st.span {
        Span::Days10 => 6usize,
        Span::Days2 => 2usize,
        Span::Hours12 => 1usize,
    };
    let bw = (col_w * bin as f64 * 0.74).clamp(4.0, 22.0);
    cr.set_source_rgba(pal.grid.0, pal.grid.1, pal.grid.2, 0.7);
    cr.set_line_width(1.0);
    cr.move_to(left, lane_b);
    cr.line_to(right, lane_b);
    let _ = cr.stroke();
    cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
    draw_pango(
        widget,
        cr,
        left - 6.0,
        lane_b - 6.0,
        9.0,
        false,
        st.lane.short_title(st.units),
        HAlign::Right,
    );

    let _ = cr.save();
    cr.rectangle(left, lane_t, plot_w, lh + 1.0);
    cr.clip();
    match st.lane {
        Lane::Precip => {
            let max_mm = slice
                .iter()
                .map(|s| s.precip_p90_mm.max(s.precip_mm))
                .fold(4.5, f64::max);
            let _ = cr.restore();
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                left - 6.0,
                lane_t + 6.0,
                9.0,
                false,
                &st.units.format_precip_rate(max_mm),
                HAlign::Right,
            );
            let _ = cr.save();
            cr.rectangle(left, lane_t, plot_w, lh + 1.0);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let chunk = &slice[start..end];
                let med = chunk.iter().map(|s| s.precip_mm).fold(0.0, f64::max);
                let hi = chunk.iter().map(|s| s.precip_p90_mm).fold(0.0, f64::max);
                let kind = chunk
                    .iter()
                    .find(|s| s.precip_kind == PrecipKind::Freezing)
                    .or_else(|| chunk.iter().find(|s| s.precip_kind != PrecipKind::None))
                    .map(|s| s.precip_kind)
                    .unwrap_or(PrecipKind::Rain);
                let xc = left + ((start + end - 1) as f64 * 0.5 / (n - 1) as f64) * plot_w;
                let x = xc - bw * 0.5;
                let col = pal.precip_color(kind);
                let hh = (hi / max_mm).clamp(0.0, 1.0) * lh;
                let mh = (med / max_mm).clamp(0.0, 1.0) * lh;
                if hh >= 2.0 {
                    cr.set_source_rgba(col.0, col.1, col.2, 0.85);
                    cr.set_line_width(1.2);
                    cr.rectangle(x, lane_b - hh, bw, hh);
                    let _ = cr.stroke();
                }
                if mh >= 1.5 {
                    cr.set_source_rgba(col.0, col.1, col.2, 0.90);
                    cr.rectangle(x, lane_b - mh, bw, mh);
                    let _ = cr.fill();
                }
            }
        }
        Lane::Wind => {
            let max_w = (slice
                .iter()
                .flat_map(|s| [s.gust_kmh, s.wind_kmh])
                .flatten()
                .map(|v| st.units.wind(v))
                .fold(25.0, f64::max)
                / 10.0)
                .ceil()
                * 10.0;
            let _ = cr.restore();
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                left - 6.0,
                lane_t + 6.0,
                9.0,
                false,
                &format!("{:.0}", max_w),
                HAlign::Right,
            );
            let _ = cr.save();
            cr.rectangle(left, lane_t, plot_w, lh + 1.0);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let chunk = &slice[start..end];
                let sus = chunk
                    .iter()
                    .filter_map(|s| s.wind_kmh)
                    .map(|v| st.units.wind(v))
                    .fold(0.0, f64::max);
                let gust = chunk
                    .iter()
                    .filter_map(|s| s.gust_kmh)
                    .map(|v| st.units.wind(v))
                    .fold(0.0, f64::max);
                let xc = left + ((start + end - 1) as f64 * 0.5 / (n - 1) as f64) * plot_w;
                let x = xc - bw * 0.5;
                let gh = (gust / max_w).clamp(0.0, 1.0) * lh;
                let sh = (sus / max_w).clamp(0.0, 1.0) * lh;
                if gh >= 2.0 {
                    cr.set_source_rgba(pal.mid.0, pal.mid.1, pal.mid.2, 0.7);
                    cr.rectangle(x, lane_b - gh, bw, gh);
                    let _ = cr.stroke();
                }
                if sh >= 1.5 {
                    let col = if sus >= 22.0 { pal.alert } else { pal.ink };
                    cr.set_source_rgba(col.0, col.1, col.2, 0.82);
                    cr.rectangle(x, lane_b - sh, bw, sh);
                    let _ = cr.fill();
                }
            }
        }
        Lane::Aqi => {
            let max_a = (slice
                .iter()
                .filter_map(|s| s.aqi_us)
                .map(f64::from)
                .fold(150.0, f64::max)
                / 50.0)
                .ceil()
                * 50.0;
            let _ = cr.restore();
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                left - 6.0,
                lane_t + 6.0,
                9.0,
                false,
                &format!("{:.0}", max_a),
                HAlign::Right,
            );
            let _ = cr.save();
            cr.rectangle(left, lane_t, plot_w, lh + 1.0);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let Some(a) = slice[start..end].iter().filter_map(|s| s.aqi_us).max() else {
                    continue;
                };
                let xc = left + ((start + end - 1) as f64 * 0.5 / (n - 1) as f64) * plot_w;
                let x = xc - bw * 0.5;
                let ah = (f64::from(a) / max_a).clamp(0.0, 1.0) * lh;
                let (r, g, b) = if a > 100 { pal.alert } else { (0.30, 0.70, 0.50) };
                cr.set_source_rgba(r, g, b, 0.86);
                cr.rectangle(x, lane_b - ah, bw, ah);
                let _ = cr.fill();
            }
        }
        Lane::Uv => {
            let _ = cr.restore();
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                left - 6.0,
                lane_t + 6.0,
                9.0,
                false,
                "10",
                HAlign::Right,
            );
            let _ = cr.save();
            cr.rectangle(left, lane_t, plot_w, lh + 1.0);
            cr.clip();
            for start in (0..n).step_by(bin) {
                let end = (start + bin).min(n);
                let uv = slice[start..end]
                    .iter()
                    .filter_map(|s| s.uv_index)
                    .fold(0.0, f64::max);
                if uv < 0.2 {
                    continue;
                }
                let xc = left + ((start + end - 1) as f64 * 0.5 / (n - 1) as f64) * plot_w;
                let x = xc - bw * 0.5;
                let uh = (uv / 10.0).clamp(0.0, 1.0) * lh;
                cr.set_source_rgba(pal.warm.0, pal.warm.1, pal.warm.2, 0.86);
                cr.rectangle(x, lane_b - uh, bw, uh);
                let _ = cr.fill();
            }
        }
        Lane::Pressure => {
            let p_min = slice.iter().filter_map(|s| s.pressure_hpa).fold(1000.0, f64::min) - 3.0;
            let p_max = slice.iter().filter_map(|s| s.pressure_hpa).fold(1026.0, f64::max) + 3.0;
            let _ = cr.restore();
            cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
            draw_pango(
                widget,
                cr,
                left - 6.0,
                lane_t + 6.0,
                9.0,
                false,
                &format!("{:.0}", p_max),
                HAlign::Right,
            );
            let _ = cr.save();
            cr.rectangle(left, lane_t, plot_w, lh + 1.0);
            cr.clip();
            cr.set_source_rgb(pal.ink.0, pal.ink.1, pal.ink.2);
            cr.set_line_width(2.0);
            let mut down = false;
            for (i, s) in slice.iter().enumerate() {
                if let Some(p) = s.pressure_hpa {
                    let y = lane_b - ((p - p_min) / (p_max - p_min).max(1.0)) * lh;
                    if !down {
                        cr.move_to(x_at(i), y);
                        down = true;
                    } else {
                        cr.line_to(x_at(i), y);
                    }
                } else {
                    down = false;
                }
            }
            let _ = cr.stroke();
        }
    }
    let _ = cr.restore();

    // 6. Bottom time labels
    let step = (n / 8).max(1);
    for i in (0..n).step_by(step) {
        let lbl = match st.span {
            Span::Days10 => format_day_short(slice[i].ts, off),
            Span::Days2 => format!(
                "{} {}",
                format_day_short(slice[i].ts, off),
                format_hhmm(slice[i].ts, off)
            ),
            Span::Hours12 => format_hhmm(slice[i].ts, off),
        };
        cr.set_source_rgb(pal.low.0, pal.low.1, pal.low.2);
        draw_pango(widget, cr, x_at(i), h - 10.0, 9.0, false, &lbl, HAlign::Center);
    }

    if let Some(sel) = st.selected
        && sel < n
    {
        let sx = x_at(sel);
        let sy = ty_at(st.units.temp(slice[sel].temp_c));
        cr.set_source_rgba(pal.cursor.0, pal.cursor.1, pal.cursor.2, 0.80);
        cr.set_line_width(1.25);
        cr.move_to(sx, top);
        cr.line_to(sx, lane_b);
        let _ = cr.stroke();
        cr.set_source_rgb(pal.cursor.0, pal.cursor.1, pal.cursor.2);
        cr.arc(sx, sy, 4.5, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }
}

/// Conditional 90-minute 15-min precipitation micro-bar.
pub struct ImminentBar {
    pub container: gtk::Box,
    area: gtk::DrawingArea,
    label: gtk::Label,
    data: Rc<RefCell<(Vec<Min15Slot>, bool)>>,
}

impl ImminentBar {
    pub fn new() -> Self {
        let container = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .css_classes(["imminent-box"])
            .visible(false)
            .build();
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::builder()
            .label("Next 90 min (15m steps)")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["meta-label"])
            .build();
        let label = gtk::Label::builder()
            .xalign(1.0)
            .css_classes(["meta-label"])
            .build();
        top.append(&title);
        top.append(&label);

        let area = gtk::DrawingArea::builder()
            .hexpand(true)
            .content_height(26)
            .build();
        let data: Rc<RefCell<(Vec<Min15Slot>, bool)>> = Rc::new(RefCell::new((Vec::new(), true)));
        {
            let data = data.clone();
            area.set_draw_func(move |_, cr, w, h| {
                let (slots, dark) = &*data.borrow();
                if slots.is_empty() {
                    return;
                }
                let pal = Palette::for_theme(*dark);
                let wf = f64::from(w);
                let hf = f64::from(h);
                let gap = 5.0;
                let bw = ((wf - gap * (slots.len() - 1) as f64) / slots.len() as f64).max(4.0);
                let max_mm = slots.iter().map(|s| s.precip_mm).fold(3.0, f64::max);

                for (i, s) in slots.iter().enumerate() {
                    let x = i as f64 * (bw + gap);
                    let bh = ((s.precip_mm / max_mm).clamp(0.0, 1.0) * (hf - 3.0)).max(2.5);
                    if s.precip_mm >= 0.08 {
                        let c = pal.precip_color(s.precip_kind);
                        cr.set_source_rgba(c.0, c.1, c.2, 0.92);
                    } else {
                        cr.set_source_rgba(pal.grid.0, pal.grid.1, pal.grid.2, 0.72);
                    }
                    cr.rectangle(x, hf - bh, bw, bh);
                    let _ = cr.fill();
                }
            });
        }

        container.append(&top);
        container.append(&area);
        Self {
            container,
            area,
            label,
            data,
        }
    }

    pub fn update(&self, slots: Option<Vec<Min15Slot>>, dark: bool) {
        match slots {
            Some(v) if !v.is_empty() => {
                let kind = v
                    .iter()
                    .find(|s| s.precip_kind == PrecipKind::Freezing)
                    .or_else(|| v.iter().find(|s| s.precip_kind != PrecipKind::None))
                    .map(|s| s.precip_kind.noun())
                    .unwrap_or("Rain");
                self.label.set_label(kind);
                *self.data.borrow_mut() = (v, dark);
                self.container.set_visible(true);
                self.area.queue_draw();
            }
            _ => {
                self.container.set_visible(false);
            }
        }
    }
}
