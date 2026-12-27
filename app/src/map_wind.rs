//! Wind as free-floating streaks. Each one drifts at the model's steady wind, and thinner gust streaks
//! overtake at gust speed. No visible streak slows, stops, or jumps: it only leaves by fading.
//!
//! A frame is a few hundred small textures, moved and turned by the GPU, so nothing is redrawn on the CPU.
use crate::map_draw::{self as draw, Pixels};
use gtk::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use weather_core::grid::{GRID, Grid, Reading};
use weather_core::map::{Viewport, unproject};

/// Seconds a streak lives, and a gust streak.
const LIFE: f64 = 3.6;
const GUST_LIFE: f64 = 2.5;
/// One streak starts in each square of this many pixels, so cover stays even.
const CELL: f64 = 44.0;
/// Model minutes that pass in one second. Chosen per zoom, so the pace stays readable.
const PACES: [f64; 10] = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 240.0, 480.0];

struct Streak {
    col: i32,
    row: i32,
    /// World coordinates of the front.
    x: f64,
    y: f64,
    age: f64,
    /// When, and on which side, its gust starts. `None` for the streaks without one.
    gust: Option<(f64, f64)>,
}

struct Gust {
    x: f64,
    y: f64,
    age: f64,
}

struct Sprites {
    dark: bool,
    scale: i32,
    streak: gdk::MemoryTexture,
    gust: gdk::MemoryTexture,
    /// Pointed, for the still picture.
    arrow: gdk::MemoryTexture,
}

/// What to draw this frame.
pub struct Look<'a> {
    pub view: Viewport,
    pub dark: bool,
    pub scale: i32,
    pub streaks: bool,
    pub gusts: bool,
    /// Animations are off: an even lattice of arrows instead.
    pub still: bool,
    /// Screen rectangles of labels, which streaks dim beside.
    pub labels: &'a [(f64, f64, f64, f64)],
}

#[derive(Default)]
pub struct Flow {
    streaks: Vec<Streak>,
    gusts: Vec<Gust>,
    size: (f64, f64),
    seed: u32,
    sprites: Option<Sprites>,
}

fn smooth(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Near-calm air has no streaks, since its direction means little.
fn windy(kmh: f64) -> f64 {
    smooth((kmh - 3.5) / 6.5)
}

/// World units an hour of 1 km/h wind covers here.
fn per_km(y: f64) -> f64 {
    let (lat, _) = unproject(0.5, y.clamp(0.0, 1.0));
    1.0 / (40_075.0 * lat.to_radians().cos().max(0.05))
}

/// Hours of wind shown per second.
fn pace(v: &Viewport) -> f64 {
    let km_per_px = 1.0 / (per_km(v.cy) * v.world());
    let want = 30.0 * km_per_px / 48.0 * 60.0;
    let off = |p: f64| (p / want).ln().abs();
    PACES
        .into_iter()
        .min_by(|a, b| off(*a).total_cmp(&off(*b)))
        .unwrap_or(30.0)
        / 60.0
}

/// Unit vector the wind blows towards, with y down the map.
fn heading(r: &Reading) -> (f64, f64) {
    let a = r.from_deg.to_radians();
    (-a.sin(), a.cos())
}

/// Carries a point for `dt` seconds, in midpoint steps of at most 1/30 s.
fn drift(at: &mut (f64, f64), field: &Grid<Reading>, dt: f64, pace: f64, gust: bool) {
    let n = (dt * 30.0).ceil().max(1.0);
    let h = dt / n;
    let step = |x: f64, y: f64| {
        let r = field.near_world(x, y)?;
        let (dx, dy) = heading(&r);
        let speed = if gust {
            r.gust_kmh.unwrap_or(0.0).max(r.wind_kmh)
        } else {
            r.wind_kmh
        };
        let k = speed * pace * per_km(y);
        Some((dx * k, dy * k))
    };
    for _ in 0..n as usize {
        let Some((u, v)) = step(at.0, at.1) else { return };
        let Some((u, v)) = step(at.0 + u * h / 2.0, at.1 + v * h / 2.0) else {
            return;
        };
        at.0 += u * h;
        at.1 += v * h;
    }
}

impl Flow {
    /// Repeatable noise in 0..1.
    fn random(&mut self) -> f64 {
        self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        f64::from(self.seed >> 8) / f64::from(1u32 << 24)
    }

    fn birth(
        &mut self,
        col: i32,
        row: i32,
        age: f64,
        v: &Viewport,
        field: &Grid<Reading>,
        pace: f64,
    ) -> Streak {
        let mut spot = |i: i32| (f64::from(i) - 0.38 + 0.76 * self.random()) * CELL;
        let (sx, sy) = (spot(col), spot(row));
        let mut at = (
            v.cx + (sx - v.w / 2.0) / v.world(),
            v.cy + (sy - v.h / 2.0) / v.world(),
        );
        if let Some(r) = field.near_world(at.0, at.1) {
            // Start upwind, so the streak is brightest over its own square
            let (dx, dy) = heading(&r);
            let k = r.wind_kmh * pace * per_km(at.1) * LIFE * 0.4;
            at = (at.0 - dx * k, at.1 - dy * k);
        }
        drift(&mut at, field, age, pace, false);
        let when = 0.6 + 0.5 * self.random();
        let side = if self.random() < 0.5 { -1.0 } else { 1.0 };
        Streak {
            col,
            row,
            x: at.0,
            y: at.1,
            age,
            gust: ((col + row * 2).rem_euclid(3) == 0 && age < when).then_some((when, side)),
        }
    }

    /// Moves everything `dt` seconds on.
    pub fn step(&mut self, dt: f64, v: &Viewport, field: &Grid<Reading>) {
        let pace = pace(v);
        if self.size != (v.w, v.h) {
            self.size = (v.w, v.h);
            self.gusts.clear();
            self.streaks.clear();
            for row in 0..=(v.h / CELL).ceil() as i32 {
                for col in 0..=(v.w / CELL).ceil() as i32 {
                    // Neighbours are at unrelated points of their lives, so the map never pulses
                    let age = LIFE * (f64::from(col) * 0.7549 + f64::from(row) * 0.5698).fract();
                    let s = self.birth(col, row, age, v, field, pace);
                    self.streaks.push(s);
                }
            }
            return;
        }
        for g in &mut self.gusts {
            g.age += dt;
            let mut at = (g.x, g.y);
            drift(&mut at, field, dt, pace, true);
            (g.x, g.y) = at;
        }
        let seen = |x: f64, y: f64, pad: f64| {
            let (x, y) = v.to_screen_world(x, y);
            x > -pad && y > -pad && x < v.w + pad && y < v.h + pad
        };
        self.gusts.retain(|g| g.age < GUST_LIFE && seen(g.x, g.y, 130.0));
        for i in 0..self.streaks.len() {
            let s = &mut self.streaks[i];
            s.age += dt;
            let mut at = (s.x, s.y);
            drift(&mut at, field, dt, pace, false);
            (s.x, s.y) = at;
            if s.age >= LIFE || !seen(s.x, s.y, 90.0) {
                let (col, row) = (s.col, s.row);
                let age = if s.age >= LIFE { s.age % LIFE } else { 0.0 };
                self.streaks[i] = self.birth(col, row, age, v, field, pace);
            } else if let Some((when, side)) = s.gust
                && s.age > when
            {
                // The gust starts beside this streak and runs past it. Which one, and when, is illustrative
                s.gust = None;
                if let Some(r) = field.near_world(at.0, at.1) {
                    let (dx, dy) = heading(&r);
                    let back = r.wind_kmh * pace * per_km(at.1) * 0.8;
                    let off = 8.0 * side / v.world();
                    self.gusts.push(Gust {
                        x: at.0 - dx * back - dy * off,
                        y: at.1 - dy * back + dx * off,
                        age: 0.0,
                    });
                }
            }
        }
    }

    pub fn paint(&mut self, snap: &gtk::Snapshot, look: &Look, field: &Grid<Reading>) {
        if self
            .sprites
            .as_ref()
            .is_none_or(|s| (s.dark, s.scale) != (look.dark, look.scale))
        {
            self.sprites = sprites(look.dark, look.scale);
        }
        let Some(sprites) = &self.sprites else { return };
        let v = &look.view;
        // Pixels one second of 1 km/h wind covers
        let px = pace(v) * per_km(v.cy) * v.world();
        let edges = edges(v, field);
        let clear = |x: f64, y: f64| {
            let mut a = 1.0f64;
            for b in look.labels {
                let gap = (b.0 - x)
                    .max(x - b.2)
                    .max(0.0)
                    .hypot((b.1 - y).max(y - b.3).max(0.0));
                a = a.min(0.12 + 0.88 * smooth((gap - 2.0) / 18.0));
            }
            // Only an edge of the data inside the map needs a fade
            for (inside, visible) in [
                (x - edges.0, edges.0 > 1.0),
                (y - edges.1, edges.1 > 1.0),
                (edges.2 - x, edges.2 < v.w - 1.0),
                (edges.3 - y, edges.3 < v.h - 1.0),
            ] {
                if visible {
                    a *= smooth(inside / 28.0);
                }
            }
            a
        };
        // `len` pixels of texture ending at (x, y), pointing downwind
        let mark =
            |tex: &gdk::MemoryTexture, height: f64, x: f64, y: f64, r: &Reading, len: f64, alpha: f64| {
                let (dx, dy) = heading(r);
                let alpha = alpha
                    * windy(r.wind_kmh)
                    * clear(x, y).min(clear(x - dx * len / 2.0, y - dy * len / 2.0));
                if alpha < 0.01 {
                    return;
                }
                snap.save();
                snap.translate(&graphene::Point::new(x as f32, y as f32));
                snap.rotate(dy.atan2(dx).to_degrees() as f32);
                snap.push_opacity(alpha.min(1.0));
                snap.append_scaled_texture(
                    tex,
                    gsk::ScalingFilter::Linear,
                    &graphene::Rect::new(-len as f32, (-height / 2.0) as f32, len as f32, height as f32),
                );
                snap.pop();
                snap.restore();
            };
        let steady = |r: &Reading| (r.wind_kmh * px).max(9.0);
        let gusty = |r: &Reading| r.gust_kmh.map(|g| (g * px).max(steady(r)));

        if look.still {
            const GAP: f64 = 48.0;
            for row in 0..=(v.h / GAP) as i32 + 1 {
                for col in 0..=(v.w / GAP) as i32 + 1 {
                    let x = (f64::from(col) + if row % 2 == 0 { 0.0 } else { 0.5 }) * GAP + 6.0;
                    let y = f64::from(row) * GAP + 16.0;
                    let (wx, wy) = (
                        v.cx + (x - v.w / 2.0) / v.world(),
                        v.cy + (y - v.h / 2.0) / v.world(),
                    );
                    let Some(r) = field.near_world(wx, wy) else {
                        continue;
                    };
                    if look.gusts
                        && (!look.streaks || (col + row * 2) % 3 == 0)
                        && let Some(len) = gusty(&r)
                    {
                        let (dx, dy) = heading(&r);
                        let ahead = len - steady(&r);
                        let (gx, gy) = (x + dx * ahead - dy * 7.0, y + dy * ahead + dx * 7.0);
                        mark(&sprites.gust, 6.0, gx, gy, &r, len, 1.0);
                    }
                    if look.streaks {
                        mark(&sprites.arrow, 10.0, x, y, &r, steady(&r).max(14.0), 1.0);
                    }
                }
            }
            return;
        }
        if look.streaks {
            for s in &self.streaks {
                let Some(r) = field.near_world(s.x, s.y) else {
                    continue;
                };
                let (x, y) = v.to_screen_world(s.x, s.y);
                let life = smooth(s.age / 0.6) * smooth((LIFE - s.age) / 0.85);
                mark(&sprites.streak, 8.0, x, y, &r, (steady(&r) * 1.7).max(16.0), life);
            }
        }
        if look.gusts {
            for g in &self.gusts {
                let Some(r) = field.near_world(g.x, g.y) else {
                    continue;
                };
                let Some(len) = gusty(&r) else { continue };
                let (x, y) = v.to_screen_world(g.x, g.y);
                let life = smooth(g.age / 0.45) * smooth((GUST_LIFE - g.age) / 0.8);
                mark(&sprites.gust, 6.0, x, y, &r, len, life);
            }
        }
    }
}

/// Screen position of the data's edges: left, top, right, bottom.
fn edges(v: &Viewport, field: &Grid<Reading>) -> (f64, f64, f64, f64) {
    let (x0, y0, x1, y1) = field.frame;
    let half = 0.5 / (GRID - 1) as f64 * v.world();
    let (hx, hy) = ((x1 - x0) * half, (y1 - y0) * half);
    let (cx, cy) = v.to_screen_world((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (w, h) = ((x1 - x0) / 2.0 * v.world(), (y1 - y0) / 2.0 * v.world());
    (cx - w - hx, cy - h - hy, cx + w + hx, cy + h + hy)
}

/// Every sprite points right, with its front at the right edge.
fn sprites(dark: bool, scale: i32) -> Option<Sprites> {
    use gtk::cairo::{Context, Error, LinearGradient};
    let (ink, halo) = draw::ink(dark);
    let fade = |cr: &Context, c: draw::Rgb, w: f64, full: f64| -> Result<(), Error> {
        let g = LinearGradient::new(0.0, 0.0, w, 0.0);
        g.add_color_stop_rgba(0.0, c.0, c.1, c.2, 0.0);
        g.add_color_stop_rgba(full, c.0, c.1, c.2, 1.0);
        cr.set_source(&g)
    };
    let make = |w: f64, h: f64, body: &dyn Fn(&Context) -> Result<(), Error>| {
        let (data, w, h, stride) = draw::paint_pixels(w, h, f64::from(scale.max(2)), |cr| {
            cr.translate(0.0, h / 2.0);
            body(cr)
        })?;
        Some(
            Pixels {
                data,
                w,
                h,
                stride,
                values: None,
            }
            .texture(),
        )
    };
    let streak = make(60.0, 8.0, &|cr| {
        for (c, r) in [(halo, 2.7), (ink, 1.45)] {
            cr.move_to(0.0, -0.2);
            cr.line_to(58.0 - r, -r);
            cr.arc(
                58.0 - r,
                0.0,
                r,
                -std::f64::consts::FRAC_PI_2,
                std::f64::consts::FRAC_PI_2,
            );
            cr.line_to(0.0, 0.2);
            fade(cr, c, 58.0, 0.95)?;
            cr.fill()?;
        }
        Ok(())
    })?;
    let gust = make(40.0, 6.0, &|cr| {
        for (c, r, a) in [(halo, 1.8, 0.55), (ink, 0.75, 1.0)] {
            cr.push_group();
            cr.move_to(0.0, -0.2);
            cr.line_to(40.0, -r);
            cr.line_to(40.0, r);
            cr.line_to(0.0, 0.2);
            fade(cr, c, 40.0, 0.75)?;
            cr.fill()?;
            cr.pop_group_to_source()?;
            cr.paint_with_alpha(a)?;
        }
        Ok(())
    })?;
    let arrow = make(40.0, 10.0, &|cr| {
        for (c, o) in [(halo, 1.3), (ink, 0.0)] {
            for (i, (x, y)) in [
                (0.0, -0.2),
                (28.0, -0.6 - o),
                (26.0 - o, -2.7 - o),
                (40.0, 0.0),
                (26.0 - o, 2.7 + o),
                (28.0, 0.6 + o),
                (0.0, 0.2),
            ]
            .into_iter()
            .enumerate()
            {
                if i == 0 {
                    cr.move_to(x, y)
                } else {
                    cr.line_to(x, y)
                }
            }
            fade(cr, c, 40.0, 0.6)?;
            cr.fill()?;
        }
        Ok(())
    })?;
    Some(Sprites {
        dark,
        scale,
        streak,
        gust,
        arrow,
    })
}

/// Whether anything can move on this widget: the system may have animations off.
pub fn animated(w: &impl glib::object::IsA<gtk::Widget>) -> bool {
    adw::is_animations_enabled(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn west_wind(v: &Viewport, kmh: f64) -> Grid<Reading> {
        let r = Reading {
            temp_c: 0.0,
            wind_kmh: kmh,
            gust_kmh: Some(kmh * 2.0),
            from_deg: 270.0,
            precip_mm: None,
            melt: 0.0,
            ice: 0.0,
        };
        let (w, h) = (v.w / v.world() * 0.4, v.h / v.world() * 0.4);
        Grid {
            points: vec![Some(r); GRID * GRID],
            frame: (v.cx - w, v.cy - h, v.cx + w, v.cy + h),
        }
    }

    #[test]
    fn streaks_move_downwind_at_the_wind_speed() {
        let v = Viewport::new(47.6588, -117.4260, 7.0, 360.0, 480.0);
        let field = west_wind(&v, 30.0);
        let mut at = (v.cx, v.cy);
        drift(&mut at, &field, 1.0, pace(&v), false);
        let mut gust = (v.cx, v.cy);
        drift(&mut gust, &field, 1.0, pace(&v), true);
        let km = |x: f64| (x - v.cx) / per_km(v.cy);
        assert!(
            (km(at.0) - 30.0 * pace(&v)).abs() < 0.01,
            "east, at the wind speed"
        );
        assert!((at.1 - v.cy).abs() < 1e-12);
        assert!((km(gust.0) / km(at.0) - 2.0).abs() < 1e-6, "gusts overtake");
    }

    /// The first prototype's arrows all faded at once. The sum of brightness must stay level.
    #[test]
    fn the_map_never_pulses() {
        let v = Viewport::new(47.6588, -117.4260, 7.0, 360.0, 480.0);
        let field = west_wind(&v, 25.0);
        let mut flow = Flow::default();
        let totals: Vec<f64> = (0..600)
            .map(|_| {
                flow.step(1.0 / 60.0, &v, &field);
                let on = |s: &Streak| smooth(s.age / 0.6) * smooth((LIFE - s.age) / 0.85);
                flow.streaks.iter().map(on).sum()
            })
            .collect();
        let (lo, hi) = totals
            .iter()
            .fold((f64::MAX, 0.0f64), |(l, h), t| (l.min(*t), h.max(*t)));
        assert!(hi / lo < 1.2, "{lo:.1} to {hi:.1}");
        assert!(!flow.gusts.is_empty());
    }
}
