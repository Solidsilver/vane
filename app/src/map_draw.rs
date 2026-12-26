//! Cairo drawing for the map: base tiles, the vector overlay (borders, plumes, wind, hazards, names), and legends.
use gtk::cairo::{self, Context, Format, ImageSurface, LineCap, LineJoin};
use std::f64::consts::{PI, TAU};
use weather_core::basemap::{self, Feature, UNIT};
use weather_core::imagery::{RADAR_MIN_DBZ, cloud_rgba, n0q_rgb};
use weather_core::map::{Bounds, Shape, Viewport};
use weather_core::model::{Units, deg_to_cardinal};
use weather_core::overlays::{AlertKind, MapAlerts, Smoke, SmokeDensity, WindGrid};

pub type Rgb = (f64, f64, f64);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layer {
    Radar,
    Satellite,
    Smoke,
    Wind,
}

impl Layer {
    pub const ALL: [Self; 4] = [Self::Radar, Self::Satellite, Self::Smoke, Self::Wind];

    pub fn label(self) -> &'static str {
        match self {
            Self::Radar => "Radar",
            Self::Satellite => "Satellite",
            Self::Smoke => "Smoke",
            Self::Wind => "Wind",
        }
    }

    pub fn credit(self) -> &'static str {
        match self {
            Self::Radar => "Radar: NWS NEXRAD via Iowa Environmental Mesonet",
            Self::Satellite => "Satellite: NOAA GOES via Iowa Environmental Mesonet",
            Self::Smoke => "Smoke: NOAA Hazard Mapping System",
            Self::Wind => "Wind and temperature: Open-Meteo.com (CC BY 4.0)",
        }
    }
}

const fn hex(v: u32) -> Rgb {
    (
        (v >> 16 & 255) as f64 / 255.0,
        (v >> 8 & 255) as f64 / 255.0,
        (v & 255) as f64 / 255.0,
    )
}

struct Palette {
    water: Rgb,
    land: Rgb,
    coast: Rgb,
    river: Rgb,
    county: Rgb,
    state: Rgb,
    road: Rgb,
    highway: Rgb,
    ink: Rgb,
    halo: Rgb,
}

const DARK: Palette = Palette {
    water: hex(0x04070b),
    land: hex(0x15191d),
    coast: hex(0x3a4650),
    river: hex(0x16283a),
    county: hex(0x262c32),
    state: hex(0x6d7a86),
    road: hex(0x2f353b),
    highway: hex(0x4a4740),
    ink: hex(0xf2f1ec),
    halo: hex(0x000000),
};
const LIGHT: Palette = Palette {
    water: hex(0xc3d5e2),
    land: hex(0xf3f6f8),
    coast: hex(0x8fa5b6),
    river: hex(0xb7cddd),
    county: hex(0xdce3e8),
    state: hex(0x7f8f9d),
    road: hex(0xd3d8dc),
    highway: hex(0xc4b69c),
    ink: hex(0x101c27),
    halo: hex(0xffffff),
};

fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

pub fn water(dark: bool) -> Rgb {
    palette(dark).water
}

fn rgb(cr: &Context, c: Rgb) {
    cr.set_source_rgb(c.0, c.1, c.2);
}

fn rgba(cr: &Context, c: Rgb, a: f64) {
    cr.set_source_rgba(c.0, c.1, c.2, a);
}

/// Runs `draw` on a fresh surface and returns its BGRA pixels with width, height, and stride.
pub fn paint_pixels(
    w: f64,
    h: f64,
    scale: f64,
    draw: impl FnOnce(&Context) -> Result<(), cairo::Error>,
) -> Option<(Vec<u8>, i32, i32, usize)> {
    let (pw, ph) = ((w * scale).ceil() as i32, (h * scale).ceil() as i32);
    let mut surface = ImageSurface::create(Format::ARgb32, pw, ph).ok()?;
    {
        let cr = Context::new(&surface).ok()?;
        cr.scale(scale, scale);
        draw(&cr).ok()?;
    }
    let stride = surface.stride() as usize;
    let data = surface.data().ok()?.to_vec();
    Some((data, pw, ph, stride))
}

/// One 256-pixel base tile, drawn from the bundled vector map. Safe on a worker thread.
pub fn base_tile(z: u8, x: u32, y: u32, dark: bool, scale: f64) -> Option<(Vec<u8>, i32, i32, usize)> {
    let m = basemap::get();
    let p = palette(dark);
    let span = UNIT / f64::from(1u32 << z);
    let (ox, oy) = (f64::from(x) * span, f64::from(y) * span);
    let k = 256.0 / span;
    let pad = 4.0 / k;
    let view = [ox - pad, oy - pad, ox + span + pad, oy + span + pad];

    paint_pixels(256.0, 256.0, scale, |cr| {
        let trace = |feats: &[Feature]| {
            for f in feats {
                let b = f.bbox.map(f64::from);
                if b[0] > view[2] || b[2] < view[0] || b[1] > view[3] || b[3] < view[1] {
                    continue;
                }
                let mut last = (f64::MIN, f64::MIN);
                for (i, &(px, py)) in f.points.iter().enumerate() {
                    let at = ((f64::from(px) - ox) * k, (f64::from(py) - oy) * k);
                    if i == 0 {
                        cr.move_to(at.0, at.1);
                    } else if (at.0 - last.0).abs() + (at.1 - last.1).abs() < 0.4 && i + 1 < f.points.len() {
                        continue;
                    } else {
                        cr.line_to(at.0, at.1);
                    }
                    last = at;
                }
            }
        };
        let stroke = |feats: &[Feature], c: Rgb, width: f64| {
            trace(feats);
            rgb(cr, c);
            cr.set_line_width(width);
            cr.stroke()
        };
        // Overlapping cells must not cancel out
        cr.set_fill_rule(cairo::FillRule::Winding);
        cr.set_line_join(LineJoin::Round);
        cr.set_line_cap(LineCap::Round);
        rgb(cr, p.water);
        cr.paint()?;
        for (feats, c) in [(&m.land, p.land), (&m.lakes, p.water)] {
            // One path per feature: rings may wind either way
            for f in feats.iter() {
                trace(std::slice::from_ref(f));
                rgb(cr, c);
                cr.fill()?;
            }
        }
        if z >= 6 {
            stroke(&m.rivers, p.river, if z >= 8 { 1.4 } else { 0.9 })?;
        }
        if z >= 7 {
            stroke(&m.counties, p.county, 0.8)?;
        }
        if z >= 9 {
            stroke(&m.minor_roads, p.road, 0.9)?;
        }
        if z >= 7 {
            stroke(&m.roads, p.road, if z >= 9 { 1.5 } else { 0.9 })?;
        }
        if z >= 6 {
            stroke(&m.highways, p.highway, if z >= 9 { 2.2 } else { 1.2 })?;
        }
        stroke(&m.coast, p.coast, 0.9)
    })
}

/// NWS hazard colours follow the family people know (red tornado, blue winter, gold wind, green flood),
/// lightened or darkened so outlines stay visible on each map.
pub fn hazard_color(event: &str, dark: bool) -> Rgb {
    let has = |words: &[&str]| words.iter().any(|w| event.contains(w));
    let (d, l) = if has(&["Tornado", "Extreme Wind", "Tsunami"]) {
        (0xff4d4d, 0xc40018)
    } else if has(&["Thunderstorm", "Hurricane", "Tropical"]) {
        (0xff9d3c, 0xa84a00)
    } else if has(&["Flood", "Surf", "Rip Current", "Beach", "Hydrologic"]) {
        (0x55d38a, 0x0c7040)
    } else if has(&[
        "Winter",
        "Snow",
        "Blizzard",
        "Ice",
        "Freez",
        "Frost",
        "Cold",
        "Chill",
        "Avalanche",
    ]) {
        (0x86b6ff, 0x2350b8)
    } else if has(&["Red Flag", "Fire", "Smoke", "Air Quality", "Ash"]) {
        (0xff8fd0, 0xa3126b)
    } else if has(&["Heat"]) {
        (0xff8a70, 0xb53216)
    } else if has(&["Wind", "Gale", "Storm", "Craft", "Seas", "Dust"]) {
        (0xe8c35a, 0x7a5600)
    } else {
        (0xc9ced4, 0x4c5965)
    };
    hex(if dark { d } else { l })
}

pub fn smoke_color(d: SmokeDensity, dark: bool) -> Rgb {
    let (a, b) = match d {
        SmokeDensity::Light => (0xd9c58a, 0xb79a45),
        SmokeDensity::Medium => (0xe39a3f, 0xb8650f),
        SmokeDensity::Heavy => (0xd8553a, 0x9c2414),
    };
    hex(if dark { a } else { b })
}

/// Temperature colours in °C, chosen so equal steps look equal; freezing sits at the blue/green break.
pub fn temp_color(c: f64) -> Rgb {
    const STOPS: [(f64, u32); 7] = [
        (-30.0, 0x8a5cc8),
        (-15.0, 0x4a6fd8),
        (0.0, 0x46b1d8),
        (10.0, 0x5fb87a),
        (20.0, 0xe0bd45),
        (30.0, 0xe27a35),
        (42.0, 0xc0302f),
    ];
    let i = STOPS
        .windows(2)
        .position(|w| c < w[1].0)
        .unwrap_or(STOPS.len() - 2);
    let ((t0, a), (t1, b)) = (STOPS[i], STOPS[i + 1]);
    let f = ((c - t0) / (t1 - t0)).clamp(0.0, 1.0);
    let (a, b) = (hex(a), hex(b));
    (
        a.0 + (b.0 - a.0) * f,
        a.1 + (b.1 - a.1) * f,
        a.2 + (b.2 - a.2) * f,
    )
}

/// Everything the vector overlay shows at one moment.
pub struct Scene<'a> {
    pub view: Viewport,
    pub dark: bool,
    pub units: Units,
    pub layer: Layer,
    pub now: i64,
    pub alerts: Option<&'a MapAlerts>,
    pub smoke: Option<&'a Smoke>,
    pub wind: Option<&'a WindGrid>,
    /// Edge of the radar mosaic, drawn so empty sky beyond it is not read as dry.
    pub coverage: Option<Bounds>,
    pub place: (&'a str, f64, f64),
    pub pin: Option<(f64, f64)>,
    /// How far `view` reaches past the visible map on each side.
    pub margin: f64,
    /// Not moving, so text can avoid the map's edges and what floats over it.
    pub settled: bool,
    /// Rectangles hidden by buttons and cards, in visible-map pixels.
    pub covered: Vec<(f64, f64, f64, f64)>,
}

struct Text<'a> {
    cr: &'a Context,
    layout: pango::Layout,
    taken: Vec<(f64, f64, f64, f64)>,
}

impl Text<'_> {
    fn measure(&self, text: &str, size: f64, weight: pango::Weight) -> (f64, f64) {
        let mut font = pango::FontDescription::from_string("Adwaita Sans, sans-serif");
        font.set_absolute_size(size * f64::from(pango::SCALE));
        font.set_weight(weight);
        self.layout.set_font_description(Some(&font));
        self.layout.set_text(text);
        let (w, h) = self.layout.pixel_size();
        (f64::from(w), f64::from(h))
    }

    fn free(&self, r: (f64, f64, f64, f64)) -> bool {
        self.taken
            .iter()
            .all(|t| r.0 > t.2 || r.2 < t.0 || r.1 > t.3 || r.3 < t.1)
    }

    /// Keeps labels clear of floating controls and off the visible edge, where they would be cut.
    fn reserve(&mut self, s: &Scene) {
        let (m, w, h) = (s.margin, s.view.w - s.margin, s.view.h - s.margin);
        self.taken
            .extend(s.covered.iter().map(|r| (r.0 + m, r.1 + m, r.2 + m, r.3 + m)));
        self.taken
            .extend([(m, m, w, m), (m, h, w, h), (m, m, m, h), (w, m, w, h)]);
    }

    /// Draws the measured text with an outline, so it reads over any layer.
    fn draw(&mut self, x: f64, y: f64, w: f64, h: f64, ink: Rgb, halo: Rgb) -> Result<(), cairo::Error> {
        self.taken.push((x - 3.0, y - 1.0, x + w + 3.0, y + h + 1.0));
        self.cr.move_to(x, y);
        pangocairo::functions::layout_path(self.cr, &self.layout);
        rgba(self.cr, halo, 0.85);
        self.cr.set_line_width(3.0);
        self.cr.set_line_join(LineJoin::Round);
        self.cr.stroke_preserve()?;
        rgb(self.cr, ink);
        self.cr.fill()
    }
}

pub fn overlay(cr: &Context, s: &Scene) -> Result<(), cairo::Error> {
    let v = &s.view;
    let p = palette(s.dark);
    let shown = v.bounds();
    cr.set_line_join(LineJoin::Round);
    let mut text = Text {
        cr,
        layout: pangocairo::functions::create_layout(cr),
        taken: Vec::new(),
    };

    if let (Layer::Smoke, Some(smoke)) = (s.layer, s.smoke) {
        plumes(cr, v, &shown, smoke, s.dark)?;
    }
    if let (Layer::Wind, Some(grid)) = (s.layer, s.wind) {
        temperature_field(cr, v, grid)?;
    }

    // Borders go above the imagery
    for (feats, width) in [(&basemap::get().states, 1.0), (&basemap::get().countries, 1.5)] {
        for f in feats.iter() {
            let c = f.bbox.map(|n| f64::from(n) / UNIT);
            let (x0, y0) = v.to_screen_world(c[0], c[1]);
            let k = v.world();
            if x0 > v.w || y0 > v.h || x0 + (c[2] - c[0]) * k < 0.0 || y0 + (c[3] - c[1]) * k < 0.0 {
                continue;
            }
            for (i, &(px, py)) in f.points.iter().enumerate() {
                let (x, y) = (
                    x0 + (f64::from(px) / UNIT - c[0]) * k,
                    y0 + (f64::from(py) / UNIT - c[1]) * k,
                );
                if i == 0 {
                    cr.move_to(x, y)
                } else {
                    cr.line_to(x, y)
                }
            }
        }
        rgba(cr, p.state, 0.9);
        cr.set_line_width(width);
        cr.stroke()?;
    }

    if let Some(b) = s.coverage.filter(|b| !b.contains_bounds(&shown)) {
        coverage_edge(cr, v, &b, p)?;
    }
    if let Some(a) = s.alerts {
        hazards(cr, v, &shown, a, s.now, s.dark)?;
    }

    let (px, py) = v.to_screen(s.place.1, s.place.2);
    if let Some((lat, lon)) = s.pin {
        let (x, y) = v.to_screen(lat, lon);
        text.taken.push((x - 12.0, y - 12.0, x + 12.0, y + 12.0));
    }
    text.taken.push((px - 8.0, py - 8.0, px + 8.0, py + 8.0));

    if s.settled {
        text.reserve(s);
    }
    // The chosen place first, then readings, then other towns where there is room
    let (w, h) = text.measure(s.place.0, 14.0, pango::Weight::Bold);
    text.draw(px + 11.0, py - h / 2.0, w, h, p.ink, p.halo)?;
    if let (Layer::Wind, Some(r)) = (s.layer, s.wind.and_then(|g| g.at(s.place.1, s.place.2))) {
        // The marker covers the middle grid point, so the place carries its own reading
        let line = format!(
            "{:.0}°  {} {:.0}",
            s.units.temp(r.temp_c),
            deg_to_cardinal(r.from_deg.round() as u16 % 360),
            s.units.wind(r.wind_kmh)
        );
        let (rw, rh) = text.measure(&line, 14.0, pango::Weight::Bold);
        text.draw(px + 11.0, py + h / 2.0, rw, rh, p.ink, p.halo)?;
    }
    if let (Layer::Wind, Some(grid)) = (s.layer, s.wind) {
        wind_marks(&mut text, v, grid, s.units, p)?;
    }
    towns(&mut text, v, s.place.0, p)?;

    // Place marker: a ringed dot that holds up on any colour
    for (r, c) in [(7.0, p.halo), (5.5, p.ink), (3.0, p.halo)] {
        cr.arc(px, py, r, 0.0, TAU);
        rgb(cr, c);
        cr.fill()?;
    }
    if let Some((lat, lon)) = s.pin {
        let (x, y) = v.to_screen(lat, lon);
        for (width, c) in [(4.5, p.halo), (2.0, p.ink)] {
            rgb(cr, c);
            cr.set_line_width(width);
            cr.new_sub_path();
            cr.arc(x, y, 9.0, 0.0, TAU);
            for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                cr.move_to(x + dx * 5.0, y + dy * 5.0);
                cr.line_to(x + dx * 13.0, y + dy * 13.0);
            }
            cr.stroke()?;
        }
    }
    Ok(())
}

fn trace(cr: &Context, v: &Viewport, shape: &Shape) {
    for ring in &shape.rings {
        for (i, &(lon, lat)) in ring.iter().enumerate() {
            let (x, y) = v.to_screen(lat, lon);
            if i == 0 {
                cr.move_to(x, y)
            } else {
                cr.line_to(x, y)
            }
        }
        cr.close_path();
    }
}

/// Plumes from different passes overlap, so each density is painted flat and denser replaces lighter.
fn plumes(cr: &Context, v: &Viewport, shown: &Bounds, smoke: &Smoke, dark: bool) -> Result<(), cairo::Error> {
    cr.push_group();
    for d in SmokeDensity::ALL {
        for p in &smoke.plumes {
            if p.density == d && p.shape.bounds.intersects(shown) {
                trace(cr, v, &p.shape);
                rgb(cr, smoke_color(d, dark));
                cr.fill()?;
            }
        }
    }
    cr.pop_group_to_source()?;
    cr.paint_with_alpha(0.5)
}

/// The 5×5 temperatures stretched smoothly between grid points.
fn temperature_field(cr: &Context, v: &Viewport, grid: &WindGrid) -> Result<(), cairo::Error> {
    const N: i32 = weather_core::overlays::GRID as i32;
    let mut px = ImageSurface::create(Format::ARgb32, N, N)?;
    let stride = px.stride() as usize;
    if let Ok(mut data) = px.data() {
        for (i, p) in grid.points.iter().enumerate() {
            let Some(p) = p else { continue };
            let c = temp_color(p.temp_c);
            let at = i / N as usize * stride + i % N as usize * 4;
            for (k, v) in [c.2, c.1, c.0, 1.0].into_iter().enumerate() {
                data[at + k] = (v * 255.0) as u8;
            }
        }
    }
    let (x0, y0, x1, y1) = grid.frame;
    let (sx, sy) = v.to_screen_world(x0, y0);
    let step = f64::from(N - 1);
    let (cw, ch) = ((x1 - x0) * v.world() / step, (y1 - y0) * v.world() / step);
    cr.save()?;
    cr.rectangle(sx - cw / 2.0, sy - ch / 2.0, cw * f64::from(N), ch * f64::from(N));
    cr.clip();
    cr.translate(sx - cw / 2.0, sy - ch / 2.0);
    cr.scale(cw, ch);
    let pattern = cairo::SurfacePattern::create(&px);
    pattern.set_filter(cairo::Filter::Bilinear);
    pattern.set_extend(cairo::Extend::Pad);
    cr.set_source(&pattern)?;
    cr.paint_with_alpha(0.34)?;
    cr.restore()
}

fn coverage_edge(cr: &Context, v: &Viewport, b: &Bounds, p: &Palette) -> Result<(), cairo::Error> {
    let (x0, y0) = v.to_screen(b.n, b.w);
    let (x1, y1) = v.to_screen(b.s, b.e);
    cr.save()?;
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.rectangle(0.0, 0.0, v.w, v.h);
    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
    cr.clip();
    rgba(cr, p.state, 0.28);
    cr.set_line_width(1.0);
    let mut x = -v.h;
    while x < v.w {
        cr.move_to(x, v.h);
        cr.line_to(x + v.h, 0.0);
        x += 9.0;
    }
    cr.stroke()?;
    cr.restore()?;
    rgba(cr, p.state, 0.9);
    cr.set_line_width(1.0);
    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
    cr.stroke()
}

fn hazards(
    cr: &Context,
    v: &Viewport,
    shown: &Bounds,
    a: &MapAlerts,
    now: i64,
    dark: bool,
) -> Result<(), cairo::Error> {
    let halo = palette(dark).halo;
    for a in a.alerts.iter().filter(|a| !a.alert.is_expired(now)) {
        let color = hazard_color(&a.alert.event, dark);
        let kind = a.kind();
        for shape in a.shapes.iter().filter(|s| s.bounds.intersects(shown)) {
            trace(cr, v, shape);
            rgba(cr, color, if kind == AlertKind::Warning { 0.16 } else { 0.08 });
            cr.set_fill_rule(cairo::FillRule::EvenOdd);
            cr.fill_preserve()?;
            let width = if kind == AlertKind::Advisory { 1.4 } else { 2.4 };
            rgba(cr, halo, 0.7);
            cr.set_line_width(width + 1.8);
            cr.stroke_preserve()?;
            rgb(cr, color);
            cr.set_line_width(width);
            if kind == AlertKind::Watch {
                cr.set_dash(&[7.0, 4.0], 0.0);
            }
            cr.stroke()?;
            cr.set_dash(&[], 0.0);
        }
    }
    Ok(())
}

/// An arrow pointing where the wind blows, longer when stronger, over the temperature and speed.
fn wind_marks(
    t: &mut Text,
    v: &Viewport,
    grid: &WindGrid,
    units: Units,
    p: &Palette,
) -> Result<(), cairo::Error> {
    for w in grid.points.iter().flatten() {
        let (x, y) = v.to_screen(w.lat, w.lon);
        if x < -40.0 || y < -40.0 || x > v.w + 40.0 || y > v.h + 40.0 {
            continue;
        }
        let cy = y - 12.0;
        let mark = (x - 17.0, cy - 17.0, x + 17.0, cy + 17.0);
        let speed = format!("{:.0}", units.wind(w.wind_kmh));
        let temp = format!("{:.0}°", units.temp(w.temp_c));
        let (tw, th) = t.measure(&temp, 14.0, pango::Weight::Bold);
        let (sw, sh) = t.measure(&speed, 12.0, pango::Weight::Medium);
        let left = x - (tw + 5.0 + sw) / 2.0;
        let top = cy + 17.0;
        let label = (left, top, left + tw + 5.0 + sw, top + th);
        if !t.free(mark) || !t.free(label) {
            continue;
        }
        t.taken.push(mark);
        let cr = t.cr;
        if w.wind_kmh < 3.0 {
            // Calm: a ring, since direction means nothing
            for (width, c) in [(5.0, p.halo), (2.0, p.ink)] {
                cr.new_sub_path();
                cr.arc(x, cy, 5.0, 0.0, TAU);
                rgb(cr, c);
                cr.set_line_width(width);
                cr.stroke()?;
            }
        } else {
            let half = 6.0 + (w.wind_kmh / 60.0).min(1.0) * 9.0;
            cr.save()?;
            cr.translate(x, cy);
            // 0° points up the screen and the wind blows away from where it comes from
            cr.rotate(w.from_deg.to_radians() + PI);
            cr.set_line_cap(LineCap::Round);
            for (width, c) in [(5.6, p.halo), (2.6, p.ink)] {
                cr.move_to(0.0, half);
                cr.line_to(0.0, -half);
                cr.move_to(-5.0, -half + 6.0);
                cr.line_to(0.0, -half);
                cr.line_to(5.0, -half + 6.0);
                rgb(cr, c);
                cr.set_line_width(width);
                cr.stroke()?;
            }
            cr.restore()?;
        }
        t.measure(&temp, 14.0, pango::Weight::Bold);
        t.draw(left, top, tw, th, p.ink, p.halo)?;
        t.measure(&speed, 12.0, pango::Weight::Medium);
        t.draw(left + tw + 5.0, top + (th - sh) * 0.75, sw, sh, p.ink, p.halo)?;
    }
    Ok(())
}

fn towns(t: &mut Text, v: &Viewport, place: &str, p: &Palette) -> Result<(), cairo::Error> {
    let floor = match v.zoom {
        z if z < 5.0 => 400,
        z if z < 6.0 => 150,
        z if z < 7.0 => 50,
        z if z < 8.0 => 18,
        z if z < 9.0 => 8,
        _ => 0,
    };
    let room = (v.w * v.h / 13_000.0) as usize;
    let mut drawn = 0;
    for c in basemap::get()
        .cities
        .iter()
        .take_while(|c| c.pop_thousands >= floor)
    {
        if drawn >= room {
            break;
        }
        let (x, y) = v.to_screen_world(c.x, c.y);
        if x < 0.0 || y < 0.0 || x > v.w || y > v.h || c.name == place {
            continue;
        }
        let (w, h) = t.measure(&c.name, 12.0, pango::Weight::Medium);
        let left = if x + 6.0 + w < v.w { x + 6.0 } else { x - 6.0 - w };
        let rect = (left - 6.0, y - h / 2.0, left + w, y + h / 2.0);
        if !t.free(rect) {
            continue;
        }
        t.cr.arc(x, y, 2.2, 0.0, TAU);
        rgb(t.cr, p.ink);
        t.cr.fill()?;
        t.draw(left, y - h / 2.0, w, h, p.ink, p.halo)?;
        drawn += 1;
    }
    Ok(())
}

/// Colour key under the map, with numbers where the scale is a measurement.
pub fn legend(cr: &Context, w: f64, layer: Layer, units: Units, dark: bool) -> Result<(), cairo::Error> {
    let p = palette(dark);
    let layout = pangocairo::functions::create_layout(cr);
    let mut font = pango::FontDescription::from_string("Adwaita Sans, sans-serif");
    font.set_absolute_size(12.0 * f64::from(pango::SCALE));
    layout.set_font_description(Some(&font));
    let put = |text: &str, x: f64, align: f64, y: f64| {
        layout.set_text(text);
        let (tw, _) = layout.pixel_size();
        let left = (x - f64::from(tw) * align).clamp(0.0, (w - f64::from(tw)).max(0.0));
        cr.move_to(left, y);
        rgb(cr, p.ink);
        pangocairo::functions::show_layout(cr, &layout);
        f64::from(tw)
    };
    // A bar of `lo..hi` with a colour at every pixel, on the map's own land colour
    let bar = |lo: f64, hi: f64, color: &dyn Fn(f64) -> (f64, f64, f64, f64)| -> Result<(), cairo::Error> {
        rgb(cr, p.land);
        cr.rectangle(0.0, 0.0, w, 9.0);
        cr.fill()?;
        for x in 0..w as i32 {
            let c = color(lo + (f64::from(x) + 0.5) / w * (hi - lo));
            cr.set_source_rgba(c.0, c.1, c.2, c.3);
            cr.rectangle(f64::from(x), 0.0, 1.0, 9.0);
            cr.fill()?;
        }
        Ok(())
    };
    match layer {
        Layer::Radar => {
            let (lo, hi) = (RADAR_MIN_DBZ, 70.0);
            bar(lo, hi, &|v| {
                let c = n0q_rgb(v);
                (
                    f64::from(c.0) / 255.0,
                    f64::from(c.1) / 255.0,
                    f64::from(c.2) / 255.0,
                    1.0,
                )
            })?;
            put("5 dBZ", 0.0, 0.0, 12.0);
            for (v, name) in [(20.0, "20 light"), (35.0, "35"), (50.0, "50 heavy")] {
                put(name, (v - lo) / (hi - lo) * w, 0.5, 12.0);
            }
            put("70 hail", w, 1.0, 12.0);
        }
        Layer::Satellite => {
            let (lo, hi) = (-10.0, -75.0);
            bar(lo, hi, &|v| cloud_rgba(v, dark))?;
            put("Low cloud or clear", 0.0, 0.0, 12.0);
            for c in [-40.0, -60.0] {
                let label = format!("{:.0}{}", units.temp(c), units.temp_unit());
                put(&label, (c - lo) / (hi - lo) * w, 0.5, 12.0);
            }
            put("High", w, 1.0, 12.0);
        }
        Layer::Smoke => {
            let mut x = 0.0;
            for d in SmokeDensity::ALL {
                let c = smoke_color(d, dark);
                rgb(cr, p.land);
                cr.rectangle(x, 6.0, 26.0, 14.0);
                cr.fill_preserve()?;
                rgba(cr, c, 0.5);
                cr.fill_preserve()?;
                rgb(cr, c);
                cr.set_line_width(1.0);
                cr.stroke()?;
                x += 32.0 + put(d.label(), x + 32.0, 0.0, 5.0) + 18.0;
            }
        }
        Layer::Wind => {
            let (lo, hi) = (-20.0, 40.0);
            bar(lo, hi, &|v| {
                let c = temp_color(v);
                (c.0, c.1, c.2, 1.0)
            })?;
            for c in [-20.0, 0.0, 20.0, 40.0] {
                let label = format!("{:.0}{}", units.temp(c), units.temp_unit());
                let at = (c - lo) / (hi - lo);
                put(&label, at * w, at, 12.0);
            }
        }
    }
    Ok(())
}

/// How far a point may drift before the overlay's margin runs out.
pub fn drift(a: &Viewport, b: &Viewport) -> f64 {
    let (lat, lon) = weather_core::map::unproject(a.cx, a.cy);
    let (x, y) = b.to_screen(lat, lon);
    (x - b.w / 2.0).abs().max((y - b.h / 2.0).abs())
}

/// Where a texture drawn for `from` (with `margin` on every side) lands in `to`: x, y, width, height.
pub fn placed(from: &Viewport, to: &Viewport, margin: f64) -> (f64, f64, f64, f64) {
    let k = (to.zoom - from.zoom).exp2();
    let (w, h) = ((from.w + margin * 2.0) * k, (from.h + margin * 2.0) * k);
    let (cx, cy) = to.to_screen_world(from.cx, from.cy);
    (cx - w / 2.0, cy - h / 2.0, w, h)
}

/// The same centre and zoom with `margin` more on every side.
pub fn grown(v: &Viewport, margin: f64) -> Viewport {
    Viewport {
        w: v.w + margin * 2.0,
        h: v.h + margin * 2.0,
        ..*v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use weather_core::map::project;

    #[test]
    fn overlay_texture_follows_the_map() {
        let v = Viewport::new(47.6588, -117.4260, 7.0, 360.0, 480.0);
        assert_eq!(placed(&v, &v, 64.0), (-64.0, -64.0, 488.0, 608.0));
        let moved = placed(&v, &v.panned(20.0, -10.0), 64.0);
        assert!((moved.0 + 44.0).abs() < 1e-6 && (moved.1 + 74.0).abs() < 1e-6);
        assert!((drift(&v, &v.panned(20.0, -10.0)) - 20.0).abs() < 1e-6);
        // Growing keeps every point in place
        let g = grown(&v, 64.0);
        let (x, y) = v.to_screen(47.0, -118.0);
        let (gx, gy) = g.to_screen(47.0, -118.0);
        assert!((gx - x - 64.0).abs() < 1e-6 && (gy - y - 64.0).abs() < 1e-6);
        assert_eq!(project(47.6588, -117.4260), (v.cx, v.cy));
    }

    #[test]
    fn base_tile_is_opaque_and_themed() {
        let (dark, w, h, stride) = base_tile(7, 22, 44, true, 1.0).unwrap();
        assert_eq!((w, h, stride), (256, 256, 1024));
        assert!(dark.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        let mean = |d: &[u8]| d.iter().map(|&b| u64::from(b)).sum::<u64>() / d.len() as u64;
        let (light, ..) = base_tile(7, 22, 44, false, 1.0).unwrap();
        assert!(mean(&light) > mean(&dark) + 80);
    }
}
