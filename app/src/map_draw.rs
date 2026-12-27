//! Cairo drawing for the map: base tiles, the color layers, borders, hazards, names, and legends.
use gtk::cairo::{self, Context, Format, ImageSurface, LineCap, LineJoin};
use gtk::{gdk, glib};
use std::f64::consts::TAU;
use weather_core::basemap::{self, Feature, UNIT};
use weather_core::grid::{Blend, GRID, Grid, Reading};
use weather_core::imagery::{RADAR_MIN_DBZ, cloud_rgba};
use weather_core::map::{Bounds, Shape, Viewport};
use weather_core::model::{PrecipKind, Units};
use weather_core::overlays::{AlertKind, MapAlert, Smoke, SmokeDensity};

pub type Rgb = (f64, f64, f64);

/// The color that fills the map. There is one at a time, so any set of marks stays readable on top.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fill {
    None,
    Precip,
    Clouds,
    Smoke,
    Temp,
    Speed,
}

impl Fill {
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::Precip,
        Self::Clouds,
        Self::Smoke,
        Self::Temp,
        Self::Speed,
    ];

    /// Short names for the screenshot runs.
    #[cfg(feature = "look")]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Precip => "Precip",
            Self::Clouds => "Clouds",
            Self::Smoke => "Smoke",
            Self::Temp => "Temp",
            Self::Speed => "Speed",
        }
    }

    /// For screen readers and tooltips, where there is room.
    pub fn title(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Precip => "Precipitation",
            Self::Clouds => "Clouds",
            Self::Smoke => "Smoke",
            Self::Temp => "Temperature",
            Self::Speed => "Wind speed",
        }
    }

    /// Markup, with the links the sources ask for.
    pub fn credit(self) -> Option<&'static str> {
        match self {
            Self::Precip => Some(
                "Radar: NOAA via <a href=\"https://mesonet.agron.iastate.edu/\">Iowa Environmental Mesonet</a>",
            ),
            Self::Clouds => Some(
                "Satellite: NOAA via <a href=\"https://mesonet.agron.iastate.edu/\">Iowa Environmental Mesonet</a>",
            ),
            Self::Smoke => Some(
                "Smoke: <a href=\"https://www.ospo.noaa.gov/products/land/hms.html\">NOAA</a> and \
                 <a href=\"https://ads.atmosphere.copernicus.eu/\">CAMS</a>",
            ),
            Self::None | Self::Temp | Self::Speed => None,
        }
    }
}

/// An image on its way to a texture, premultiplied BGRA.
pub struct Pixels {
    pub data: Vec<u8>,
    pub w: i32,
    pub h: i32,
    pub stride: usize,
    /// One reading per pixel, for tap readouts.
    pub values: Option<Vec<u8>>,
}

impl Pixels {
    pub fn texture(&self) -> gdk::MemoryTexture {
        gdk::MemoryTexture::new(
            self.w,
            self.h,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &glib::Bytes::from(&self.data),
            self.stride,
        )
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

/// Text colour and the outline that keeps it readable on any layer.
pub fn ink(dark: bool) -> (Rgb, Rgb) {
    let p = palette(dark);
    (p.ink, p.halo)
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
    ramp(&STOPS, c)
}

fn ramp(stops: &[(f64, u32)], v: f64) -> Rgb {
    let i = stops
        .windows(2)
        .position(|w| v < w[1].0)
        .unwrap_or(stops.len() - 2);
    let ((t0, a), (t1, b)) = (stops[i], stops[i + 1]);
    let f = ((v - t0) / (t1 - t0)).clamp(0.0, 1.0);
    let (a, b) = (hex(a), hex(b));
    (
        a.0 + (b.0 - a.0) * f,
        a.1 + (b.1 - a.1) * f,
        a.2 + (b.2 - a.2) * f,
    )
}

/// Wind speed in km/h. One hue family per 25 km/h or so, brighter when stronger, and clear when calm.
fn speed_color(kmh: f64) -> (Rgb, f64) {
    const STOPS: [(f64, u32); 5] = [
        (0.0, 0x342c6e),
        (13.0, 0x48368c),
        (29.0, 0x96388c),
        (48.0, 0xe25c5c),
        (72.0, 0xfac45c),
    ];
    (ramp(&STOPS, kmh), (kmh / 24.0).clamp(0.0, 1.0) * 0.62)
}

/// The kinds of precipitation the map tells apart. Freezing rain and mix share one: both mean ice.
pub const KINDS: [PrecipKind; 4] = [
    PrecipKind::Rain,
    PrecipKind::Snow,
    PrecipKind::Mixed,
    PrecipKind::None,
];

pub fn map_kind(k: PrecipKind) -> PrecipKind {
    if k == PrecipKind::Freezing {
        PrecipKind::Mixed
    } else {
        k
    }
}

/// Precipitation by kind and strength: green to red rain, blue snow, pink ice, and grey while the kind is
/// not known. Snow and ice run towards white on the dark map and towards dark on the light one.
pub fn precip_color(kind: PrecipKind, dbz: f64, dark: bool) -> Rgb {
    let c: [u32; 5] = match (map_kind(kind), dark) {
        (PrecipKind::Rain, true) => [0x1f6b45, 0x2fae5e, 0xe3d23f, 0xee7d2b, 0xd92a3a],
        (PrecipKind::Rain, false) => [0x8fd0a4, 0x2f9e54, 0xd8b400, 0xe06a10, 0xb8142a],
        (PrecipKind::Snow, true) => [0x2f5c94, 0x4a90e0, 0x8cc8ff, 0xd4ecff, 0xffffff],
        (PrecipKind::Snow, false) => [0xa9cdf0, 0x5b9be0, 0x2a62c0, 0x2b3a9c, 0x3a1f7a],
        (PrecipKind::None, true) => [0x4a4f55, 0x7d848c, 0xb0b6bd, 0xdadee2, 0xffffff],
        (PrecipKind::None, false) => [0xc2c8ce, 0x98a0a8, 0x6c757e, 0x474f58, 0x22282e],
        (_, true) => [0x7d3a68, 0xd0559c, 0xff8fcf, 0xffc2e6, 0xffffff],
        (_, false) => [0xf0b5d8, 0xdd6bb0, 0xb82a85, 0x8a1463, 0x5a0a45],
    };
    ramp(
        &[
            (5.0, c[0]),
            (20.0, c[1]),
            (35.0, c[2]),
            (50.0, c[3]),
            (65.0, c[4]),
        ],
        dbz,
    )
}

const PRECIP_ALPHA: f64 = 0.86;

/// The echo a rate in mm/h gives, so radar and forecast share one scale (Marshall and Palmer).
pub fn rate_to_dbz(mm: f64) -> f64 {
    23.0 + 16.0 * mm.max(0.001).log10()
}

/// Radar readings in the colours of one kind.
pub fn radar_pixels(values: &[u8], w: i32, h: i32, kind: PrecipKind, dark: bool) -> Pixels {
    let table: Vec<[u8; 4]> = (0..=255u8)
        .map(|i| match i {
            0 => [0; 4],
            _ => bgra(
                precip_color(kind, weather_core::imagery::dbz(i), dark),
                PRECIP_ALPHA,
            ),
        })
        .collect();
    Pixels {
        data: values.iter().flat_map(|i| table[usize::from(*i)]).collect(),
        w,
        h,
        stride: w as usize * 4,
        values: None,
    }
}

fn bgra(c: Rgb, a: f64) -> [u8; 4] {
    [c.2 * a, c.1 * a, c.0 * a, a].map(|v| (v * 255.0).round() as u8)
}

/// Where each kind falls in `view`, as an opaque mask per kind present.
pub fn kind_masks(grid: Option<&Grid<Reading>>, view: &Viewport) -> Vec<(PrecipKind, Option<Pixels>)> {
    const N: usize = 72;
    let kinds: Vec<PrecipKind> = (0..N * N)
        .map(|i| {
            let at = |i: usize, len: f64| ((i as f64 + 0.5) / N as f64 - 0.5) * len / view.world();
            grid.and_then(|g| g.near_world(view.cx + at(i % N, view.w), view.cy + at(i / N, view.h)))
                .map_or(PrecipKind::None, |r| map_kind(r.kind()))
        })
        .collect();
    KINDS
        .into_iter()
        .filter(|k| kinds.contains(k))
        .map(|k| {
            let mixed = kinds.iter().any(|o| *o != k);
            let mask = mixed.then(|| Pixels {
                data: kinds
                    .iter()
                    .flat_map(|o| [if *o == k { 255 } else { 0 }; 4])
                    .collect(),
                w: N as i32,
                h: N as i32,
                stride: N * 4,
                values: None,
            });
            (k, mask)
        })
        .collect()
}

/// Fine particles in µg/m³ where the smoke scale turns light, medium, and heavy. 35 and 55 are where the
/// US air quality index turns unhealthy for sensitive groups and for everyone.
pub const PARTICLES: [f64; 3] = [9.0, 35.0, 55.0];

fn particle_color(v: f64, dark: bool) -> (Rgb, f64) {
    let [l, m, h] = SmokeDensity::ALL.map(|d| smoke_color(d, dark));
    let mix = |a: Rgb, b: Rgb, f: f64| {
        (
            a.0 + (b.0 - a.0) * f,
            a.1 + (b.1 - a.1) * f,
            a.2 + (b.2 - a.2) * f,
        )
    };
    let [a, b, c] = PARTICLES;
    let color = if v < b {
        mix(l, m, ((v - a) / (b - a)).clamp(0.0, 1.0))
    } else {
        mix(m, h, ((v - b) / (c - b)).clamp(0.0, 1.0))
    };
    (color, ((v - a / 2.0) / (a / 2.0)).clamp(0.0, 1.0) * 0.5)
}

/// Everything drawn around the streaks at one moment.
pub struct Scene<'a> {
    pub view: Viewport,
    pub dark: bool,
    pub fill: Fill,
    /// Alerts to outline, already chosen for the time on show.
    pub alerts: Vec<&'a MapAlert>,
    /// Plumes seen from satellite.
    pub smoke: Option<&'a Smoke>,
    /// Forecast fine particles.
    pub particles: Option<&'a Grid<f64>>,
    pub model: Option<&'a Grid<Reading>>,
    /// Edge of the radar mosaic, drawn so empty sky beyond it is not read as dry.
    pub coverage: Option<Bounds>,
    pub place: (&'a str, f64, f64),
    /// Readings under the place's name.
    pub lines: Vec<String>,
    /// The tapped point and its readings.
    pub pin: Option<(f64, f64, Vec<String>)>,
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
    drawn: Vec<(f64, f64, f64, f64)>,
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
        self.drawn.push((x, y, x + w, y + h));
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

/// What lies under the streaks: the color layer, borders, and hazard areas.
pub fn under(cr: &Context, s: &Scene) -> Result<(), cairo::Error> {
    let v = &s.view;
    let p = palette(s.dark);
    let shown = v.bounds();
    cr.set_line_join(LineJoin::Round);

    if let Some(smoke) = s.smoke {
        plumes(cr, v, &shown, smoke, s.dark)?;
    }
    if let Some(grid) = s.particles {
        field(cr, v, grid, &|v| Some(particle_color(*v, s.dark)))?;
    }
    if let Some(grid) = s.model {
        match s.fill {
            Fill::Precip => field(cr, v, grid, &|r| {
                let dbz = rate_to_dbz(r.precip_mm?);
                let alpha = ((dbz - 5.0) / 6.0).clamp(0.0, 1.0) * PRECIP_ALPHA;
                Some((precip_color(r.kind(), dbz, s.dark), alpha))
            })?,
            Fill::Temp => field(cr, v, grid, &|r| Some((temp_color(r.temp_c), 0.42)))?,
            Fill::Speed => field(cr, v, grid, &|r| Some(speed_color(r.wind_kmh)))?,
            _ => {}
        }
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
    hazards(cr, v, &shown, &s.alerts, s.dark)
}

type Area = (f64, f64, f64, f64);

/// What lies over the streaks: names, the place's readings, and the pin. Returns where the text went, and
/// where the pin's readings are.
pub fn over(cr: &Context, s: &Scene) -> Result<(Vec<Area>, Option<Area>), cairo::Error> {
    let v = &s.view;
    let p = palette(s.dark);
    let mut text = Text {
        cr,
        layout: pangocairo::functions::create_layout(cr),
        taken: Vec::new(),
        drawn: Vec::new(),
    };
    let (px, py) = v.to_screen(s.place.1, s.place.2);
    if let Some((lat, lon, _)) = &s.pin {
        let (x, y) = v.to_screen(*lat, *lon);
        text.taken.push((x - 12.0, y - 12.0, x + 12.0, y + 12.0));
    }
    text.taken.push((px - 8.0, py - 8.0, px + 8.0, py + 8.0));

    if s.settled {
        text.reserve(s);
    }
    // The chosen place first, then readings, then other towns where there is room
    let (w, h) = text.measure(s.place.0, 14.0, pango::Weight::Bold);
    text.draw(px + 11.0, py - h / 2.0, w, h, p.ink, p.halo)?;
    let mut y = py + h / 2.0;
    for line in &s.lines {
        let (lw, lh) = text.measure(line, 14.0, pango::Weight::Bold);
        text.draw(px + 11.0, y, lw, lh, p.ink, p.halo)?;
        y += lh;
    }
    let pin_label = match &s.pin {
        Some((lat, lon, lines)) => Some(pin_reading(&mut text, s, v.to_screen(*lat, *lon), lines, p)?),
        None => None,
    };
    towns(&mut text, v, s.place.0, p)?;

    // Place marker: a ringed dot that holds up on any colour
    for (r, c) in [(7.0, p.halo), (5.5, p.ink), (3.0, p.halo)] {
        cr.arc(px, py, r, 0.0, TAU);
        rgb(cr, c);
        cr.fill()?;
    }
    if let Some((lat, lon, _)) = &s.pin {
        let (x, y) = v.to_screen(*lat, *lon);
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
    Ok((text.drawn, pin_label))
}

/// The pin's readings on a small plate beside it, on whichever side has the most room.
fn pin_reading(
    t: &mut Text,
    s: &Scene,
    (x, y): (f64, f64),
    lines: &[String],
    p: &Palette,
) -> Result<Area, cairo::Error> {
    const GAP: f64 = 16.0;
    let (mut w, mut h) = (0.0f64, 0.0);
    for l in lines {
        let (lw, lh) = t.measure(l, 14.0, pango::Weight::Bold);
        w = w.max(lw);
        h += lh;
    }
    let (w, h) = (w + 20.0, h + 12.0);
    let (lo, right, bottom) = (
        s.margin + 6.0,
        s.view.w - s.margin - 6.0,
        s.view.h - s.margin - 6.0,
    );
    // A pin off the map keeps its plate beside it, out of sight, rather than at the edge
    let visible = x > lo && x < right && y > lo && y < bottom;
    let fit = |v: f64, size: f64, end: f64| {
        if visible {
            v.clamp(lo, (end - size).max(lo))
        } else {
            v
        }
    };
    let (mx, my) = (fit(x - w / 2.0, w, right), fit(y - h / 2.0, h, bottom));
    let hidden = |&(l, top): &(f64, f64)| {
        let outside = l < lo || top < lo || l + w > right || top + h > bottom;
        let over: f64 = t
            .taken
            .iter()
            .map(|b| {
                let dx = (l + w).min(b.2) - l.max(b.0);
                let dy = (top + h).min(b.3) - top.max(b.1);
                dx.max(0.0) * dy.max(0.0)
            })
            .sum();
        over + if outside { 1e6 } else { 0.0 }
    };
    let (left, top) = [(x + GAP, my), (x - GAP - w, my), (mx, y + GAP), (mx, y - GAP - h)]
        .into_iter()
        .min_by(|a, b| hidden(a).total_cmp(&hidden(b)))
        .unwrap_or((mx, my));

    let cr = t.cr;
    let r = 10.0;
    cr.new_sub_path();
    for (cx, cy, from) in [
        (left + w - r, top + r, -TAU / 4.0),
        (left + w - r, top + h - r, 0.0),
        (left + r, top + h - r, TAU / 4.0),
        (left + r, top + r, TAU / 2.0),
    ] {
        cr.arc(cx, cy, r, from, from + TAU / 4.0);
    }
    cr.close_path();
    rgba(cr, p.halo, 0.92);
    cr.fill_preserve()?;
    rgba(cr, p.ink, 0.35);
    cr.set_line_width(1.0);
    cr.stroke()?;
    let mut line_y = top + 6.0;
    for l in lines {
        let (lw, lh) = t.measure(l, 14.0, pango::Weight::Bold);
        t.draw(left + 10.0, line_y, lw, lh, p.ink, p.halo)?;
        line_y += lh;
    }
    let area = (left, top, left + w, top + h);
    t.taken.push(area);
    t.drawn.push(area);
    Ok(area)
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

/// Grid values as a smooth colour field. The values are averaged, not the colours, so the scale stays true.
fn field<T: Blend>(
    cr: &Context,
    v: &Viewport,
    grid: &Grid<T>,
    color: &dyn Fn(&T) -> Option<(Rgb, f64)>,
) -> Result<(), cairo::Error> {
    const N: usize = 80;
    let (x0, y0, x1, y1) = grid.frame;
    // Each point stands for the cell around it
    let (cw, ch) = ((x1 - x0) / (GRID - 1) as f64, (y1 - y0) / (GRID - 1) as f64);
    let (x0, y0) = (x0 - cw / 2.0, y0 - ch / 2.0);
    let (w, h) = (cw * GRID as f64, ch * GRID as f64);
    let mut px = ImageSurface::create(Format::ARgb32, N as i32, N as i32)?;
    let stride = px.stride() as usize;
    if let Ok(mut data) = px.data() {
        for i in 0..N * N {
            let at = |i: usize| (i as f64 + 0.5) / N as f64;
            let value = grid.at_world(x0 + at(i % N) * w, y0 + at(i / N) * h);
            if let Some((c, a)) = value.and_then(|v| color(&v)) {
                let at = i / N * stride + i % N * 4;
                data[at..at + 4].copy_from_slice(&bgra(c, a));
            }
        }
    }
    let (left, top) = v.to_screen_world(x0 + w / 2.0, y0 + h / 2.0);
    let (w, h) = (w * v.world(), h * v.world());
    let (left, top) = (left - w / 2.0, top - h / 2.0);
    cr.save()?;
    cr.rectangle(left, top, w, h);
    cr.clip();
    cr.translate(left, top);
    cr.scale(w / N as f64, h / N as f64);
    let pattern = cairo::SurfacePattern::create(&px);
    pattern.set_filter(cairo::Filter::Bilinear);
    pattern.set_extend(cairo::Extend::Pad);
    cr.set_source(&pattern)?;
    cr.paint()?;
    cr.restore()
}

fn coverage_edge(cr: &Context, v: &Viewport, b: &Bounds, p: &Palette) -> Result<(), cairo::Error> {
    let (x0, y0) = v.to_screen(b.n, b.w);
    let (x1, y1) = v.to_screen(b.s, b.e);
    // Each side goes to its nearest copy of the world, so the date line can swap them
    let x1 = if x1 < x0 { x1 + v.world() } else { x1 };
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
    alerts: &[&MapAlert],
    dark: bool,
) -> Result<(), cairo::Error> {
    let halo = palette(dark).halo;
    for a in alerts {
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
pub fn legend(
    cr: &Context,
    w: f64,
    fill: Fill,
    forecast: bool,
    units: Units,
    dark: bool,
) -> Result<(), cairo::Error> {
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
    match fill {
        Fill::None => {}
        Fill::Precip => {
            // One bar per kind, light to heavy
            let gap = 14.0;
            let bw = (w - gap * 2.0) / 3.0;
            for (i, (kind, name)) in [
                (PrecipKind::Rain, "Rain"),
                (PrecipKind::Snow, "Snow"),
                (PrecipKind::Mixed, "Ice or mix"),
            ]
            .into_iter()
            .enumerate()
            {
                let x0 = i as f64 * (bw + gap);
                for x in 0..bw as i32 {
                    let dbz = RADAR_MIN_DBZ + f64::from(x) / bw * (65.0 - RADAR_MIN_DBZ);
                    rgb(cr, precip_color(kind, dbz, dark));
                    cr.rectangle(x0 + f64::from(x), 0.0, 1.0, 9.0);
                    cr.fill()?;
                }
                put(name, x0, 0.0, 12.0);
            }
        }
        Fill::Clouds => {
            let (lo, hi) = (-10.0, -75.0);
            bar(lo, hi, &|v| cloud_rgba(v, dark))?;
            put("Low cloud or clear", 0.0, 0.0, 12.0);
            for c in [-40.0, -60.0] {
                let label = format!("{:.0}{}", units.temp(c), units.temp_unit());
                put(&label, (c - lo) / (hi - lo) * w, 0.5, 12.0);
            }
            put("High", w, 1.0, 12.0);
        }
        Fill::Smoke => {
            let mut x = 0.0;
            for (d, from) in SmokeDensity::ALL.into_iter().zip(PARTICLES) {
                let c = smoke_color(d, dark);
                rgb(cr, p.land);
                cr.rectangle(x, 6.0, 26.0, 14.0);
                cr.fill_preserve()?;
                rgba(cr, c, 0.5);
                cr.fill_preserve()?;
                rgb(cr, c);
                cr.set_line_width(1.0);
                cr.stroke()?;
                let label = if forecast {
                    format!("{} {from:.0}+", d.label())
                } else {
                    d.label().to_string()
                };
                x += 32.0 + put(&label, x + 32.0, 0.0, 5.0) + 14.0;
            }
        }
        Fill::Temp => {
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
        Fill::Speed => {
            let hi = 72.0;
            bar(0.0, hi, &|v| {
                let (c, a) = speed_color(v);
                (c.0, c.1, c.2, (a / 0.62).min(1.0))
            })?;
            for i in 0..4 {
                let f = f64::from(i) / 3.0;
                let n = units.wind(hi * f);
                let label = if i == 3 {
                    format!("{n:.0} {}", units.wind_unit())
                } else {
                    format!("{n:.0}")
                };
                put(&label, f * w, f, 12.0);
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
    fn radar_and_forecast_share_a_scale_and_kinds_look_different() {
        // Light, moderate, and heavy rain by the usual rates
        assert!((18.0..26.0).contains(&rate_to_dbz(1.0)));
        assert!((34.0..42.0).contains(&rate_to_dbz(8.0)));
        assert!((44.0..52.0).contains(&rate_to_dbz(30.0)));
        for dark in [true, false] {
            for dbz in [10.0, 30.0, 45.0] {
                let c = [PrecipKind::Rain, PrecipKind::Snow, PrecipKind::Mixed]
                    .map(|k| precip_color(k, dbz, dark));
                for (a, b) in [(0, 1), (1, 2), (0, 2)] {
                    let (a, b) = (c[a], c[b]);
                    let far = (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs();
                    assert!(far > 0.35, "{dbz} dBZ, dark {dark}: {far:.2}");
                }
            }
        }
        let px = radar_pixels(&[0, 124], 2, 1, PrecipKind::Snow, true);
        assert_eq!((&px.data[..4], px.data[7]), (&[0u8; 4][..], 219));
        // No model yet: one unmasked kind, drawn grey
        let v = Viewport::new(47.0, -117.0, 7.0, 360.0, 480.0);
        let m = kind_masks(None, &v);
        assert!(m.len() == 1 && m[0].0 == PrecipKind::None && m[0].1.is_none());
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
