//! Icons drawn in code: the sky on the graph and in the header, and line icons that take the text colour.
use gtk::cairo::{Context, LineCap, LineJoin};
use gtk::prelude::*;
use std::f64::consts::{PI, TAU};
use weather_core::model::{HourSlot, PrecipKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sky {
    Clear,
    Partly,
    Cloudy,
    Fog,
    Rain,
    Snow,
    Ice,
    Storm,
}

impl Sky {
    /// One icon for a stretch of hours: a storm or ice anywhere, then what falls for a fair part of it, then
    /// the clouds. `None` when nothing was reported.
    pub fn over(hours: &[HourSlot]) -> Option<Self> {
        if hours.is_empty() {
            return None;
        }
        let code = |h: &HourSlot| h.weather_code.unwrap_or(0);
        if hours.iter().any(|h| code(h) >= 95) {
            return Some(Self::Storm);
        }
        let wet = |h: &&HourSlot| h.precip_mm >= 0.2 || (51..=94).contains(&code(h));
        if hours
            .iter()
            .filter(wet)
            .any(|h| h.precip_kind == PrecipKind::Freezing)
        {
            return Some(Self::Ice);
        }
        let falling: Vec<PrecipKind> = hours.iter().filter(wet).map(|h| h.precip_kind).collect();
        if !falling.is_empty() && falling.len() * 6 >= hours.len() {
            let snow = falling.iter().filter(|k| **k == PrecipKind::Snow).count();
            return Some(if falling.contains(&PrecipKind::Mixed) {
                Self::Ice
            } else if snow * 2 >= falling.len() {
                Self::Snow
            } else {
                Self::Rain
            });
        }
        let known: Vec<&HourSlot> = hours.iter().filter(|h| h.weather_code.is_some()).collect();
        if known.is_empty() {
            return None;
        }
        if known.iter().filter(|h| matches!(code(h), 45 | 48)).count() * 2 > known.len() {
            return Some(Self::Fog);
        }
        // The forecast's own scale, 0 clear to 3 overcast, so the icon agrees with the words
        let cloud = known.iter().map(|h| f64::from(code(h).min(3))).sum::<f64>() / known.len() as f64;
        Some(if cloud < 1.0 {
            Self::Clear
        } else if cloud < 2.5 {
            Self::Partly
        } else {
            Self::Cloudy
        })
    }

    /// What a station reports, such as "Light Snow and Fog".
    pub fn reported(words: &str) -> Option<Self> {
        let w = words.to_lowercase();
        let has = |any: &[&str]| any.iter().any(|a| w.contains(a));
        Some(if has(&["thunder"]) {
            Self::Storm
        } else if has(&["freezing rain", "freezing drizzle", "ice", "sleet", "mix"]) {
            Self::Ice
        } else if has(&["snow", "flurr"]) {
            Self::Snow
        } else if has(&["rain", "drizzle", "shower"]) {
            Self::Rain
        } else if has(&["fog", "mist", "haze", "smoke"]) {
            Self::Fog
        } else if has(&[
            "partly",
            "few clouds",
            "scattered",
            "mostly clear",
            "mostly sunny",
        ]) {
            Self::Partly
        } else if has(&["overcast", "cloud", "broken"]) {
            Self::Cloudy
        } else if has(&["clear", "sunny", "fair"]) {
            Self::Clear
        } else {
            return None;
        })
    }

    pub fn draw(self, cr: &Context, x: f64, y: f64, size: f64, day: bool, dark: bool) {
        let _ = cr.save();
        cr.translate(x - size / 2.0, y - size / 2.0);
        cr.scale(size / 24.0, size / 24.0);
        let _ = self.paint(cr, day, dark);
        let _ = cr.restore();
    }

    /// In a 24 by 24 box.
    fn paint(self, cr: &Context, day: bool, dark: bool) -> Result<(), gtk::cairo::Error> {
        let set = |c: (f64, f64, f64)| cr.set_source_rgb(c.0, c.1, c.2);
        let (cloud, sun, moon, rain, snow, ice) = if dark {
            (
                (0.60, 0.62, 0.66),
                (0.98, 0.76, 0.38),
                (0.82, 0.84, 0.92),
                (0.42, 0.70, 0.96),
                (0.72, 0.90, 1.0),
                (0.95, 0.48, 0.72),
            )
        } else {
            (
                (0.45, 0.50, 0.55),
                (0.80, 0.46, 0.02),
                (0.32, 0.37, 0.52),
                (0.10, 0.42, 0.74),
                (0.13, 0.50, 0.76),
                (0.76, 0.14, 0.45),
            )
        };
        cr.set_line_cap(LineCap::Round);
        cr.set_line_width(1.9);
        let light = |x: f64, y: f64, r: f64, rays: bool| {
            if day {
                set(sun);
                cr.arc(x, y, r, 0.0, TAU);
                cr.fill()?;
                if rays {
                    for i in 0..8 {
                        let a = f64::from(i) * PI / 4.0;
                        cr.move_to(x + a.cos() * (r + 2.6), y + a.sin() * (r + 2.6));
                        cr.line_to(x + a.cos() * (r + 4.6), y + a.sin() * (r + 4.6));
                    }
                    cr.stroke()?;
                }
            } else {
                // A disc with a smaller one taken out of its upper right
                set(moon);
                cr.new_sub_path();
                cr.arc(x, y, r, -0.10 * PI, 1.40 * PI);
                cr.curve_to(
                    x - r * 0.25,
                    y + r * 0.1,
                    x + r * 0.1,
                    y + r * 0.45,
                    x + r * 0.95,
                    y - r * 0.31,
                );
                cr.close_path();
                cr.fill()?;
            }
            Ok::<(), gtk::cairo::Error>(())
        };
        let puff = |dy: f64| {
            set(cloud);
            for (x, y, r) in [(7.0, 13.4, 3.6), (11.6, 10.6, 5.2), (16.9, 12.8, 4.2)] {
                cr.new_sub_path();
                cr.arc(x, y + dy, r, 0.0, TAU);
            }
            cr.rectangle(7.0, 11.0 + dy, 9.9, 6.0);
            cr.fill()
        };
        match self {
            Self::Clear if day => light(12.0, 12.0, 4.8, true)?,
            Self::Clear => light(12.0, 12.0, 7.0, false)?,
            Self::Partly => {
                light(16.6, 7.2, 4.6, false)?;
                puff(3.0)?;
            }
            Self::Cloudy => puff(0.0)?,
            Self::Fog => {
                set(cloud);
                for (y, a, b) in [(7.0, 6.0, 18.0), (12.0, 3.5, 20.5), (17.0, 6.0, 18.0)] {
                    cr.move_to(a, y);
                    cr.line_to(b, y);
                }
                cr.stroke()?;
            }
            Self::Rain | Self::Snow | Self::Ice | Self::Storm => {
                puff(-3.4)?;
                match self {
                    Self::Snow => {
                        set(snow);
                        for (x, y) in [(7.6, 17.6), (12.0, 20.6), (16.4, 17.6)] {
                            cr.new_sub_path();
                            cr.arc(x, y, 1.6, 0.0, TAU);
                        }
                        cr.fill()?;
                    }
                    Self::Storm => {
                        set(sun);
                        for (i, (x, y)) in [
                            (12.8, 14.8),
                            (8.6, 19.6),
                            (11.6, 19.6),
                            (10.2, 23.4),
                            (15.6, 17.8),
                            (12.6, 17.8),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            if i == 0 {
                                cr.move_to(x, y);
                            } else {
                                cr.line_to(x, y);
                            }
                        }
                        cr.close_path();
                        cr.fill()?;
                    }
                    _ => {
                        set(if self == Self::Ice { ice } else { rain });
                        for x in [8.4, 12.6, 16.8] {
                            cr.move_to(x, 16.8);
                            cr.line_to(x - 1.6, 21.0);
                        }
                        cr.stroke()?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// The sun coming up over the horizon or going down behind it, `size` wide around a point.
pub fn horizon(cr: &Context, x: f64, y: f64, size: f64, rise: bool) {
    let _ = cr.save();
    cr.translate(x - size / 2.0, y - size / 2.0);
    cr.scale(size / 24.0, size / 24.0);
    cr.set_line_cap(LineCap::Round);
    cr.set_line_join(LineJoin::Round);
    cr.set_line_width(2.2);
    cr.move_to(2.5, 20.0);
    cr.line_to(21.5, 20.0);
    cr.new_sub_path();
    cr.arc(12.0, 20.0, 5.6, PI, TAU);
    let (tip, tail) = if rise { (3.0, 10.0) } else { (10.0, 3.0) };
    let barb = if rise { 3.4 } else { -3.4 };
    cr.move_to(12.0, tail);
    cr.line_to(12.0, tip);
    cr.move_to(8.6, tip + barb);
    cr.line_to(12.0, tip);
    cr.line_to(15.4, tip + barb);
    let _ = cr.stroke();
    let _ = cr.restore();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Map,
    Warning,
    Up,
    Down,
    Next,
    Drop,
    Cloud,
    Smoke,
    Thermometer,
    Gauge,
    Nothing,
    Wind,
    Gusts,
    Waves,
    Flake,
}

impl Icon {
    pub fn image(self, size: i32) -> gtk::DrawingArea {
        let area = gtk::DrawingArea::builder()
            .content_width(size)
            .content_height(size)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .can_target(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        area.set_draw_func(move |w, cr, width, height| {
            let c = w.color();
            cr.set_source_rgba(
                f64::from(c.red()),
                f64::from(c.green()),
                f64::from(c.blue()),
                f64::from(c.alpha()),
            );
            let k = f64::from(width.min(height)) / 24.0;
            cr.scale(k, k);
            self.trace(cr);
        });
        area
    }

    /// Centered on a point, in the current colour.
    pub fn draw(self, cr: &Context, x: f64, y: f64, size: f64) {
        let _ = cr.save();
        cr.translate(x - size / 2.0, y - size / 2.0);
        cr.scale(size / 24.0, size / 24.0);
        self.trace(cr);
        let _ = cr.restore();
    }

    /// In a 24 by 24 box, in the current colour.
    fn trace(self, cr: &Context) {
        cr.set_line_cap(LineCap::Round);
        cr.set_line_join(LineJoin::Round);
        cr.set_line_width(2.0);
        let line = |points: &[(f64, f64)]| {
            cr.new_sub_path();
            for (x, y) in points {
                cr.line_to(*x, *y);
            }
        };
        match self {
            Self::Map => {
                line(&[
                    (3.0, 6.0),
                    (9.0, 4.0),
                    (15.0, 6.0),
                    (21.0, 4.0),
                    (21.0, 18.0),
                    (15.0, 20.0),
                    (9.0, 18.0),
                    (3.0, 20.0),
                ]);
                cr.close_path();
                line(&[(9.0, 4.0), (9.0, 18.0)]);
                line(&[(15.0, 6.0), (15.0, 20.0)]);
            }
            Self::Warning => {
                line(&[(12.0, 3.5), (22.0, 20.0), (2.0, 20.0)]);
                cr.close_path();
                line(&[(12.0, 10.0), (12.0, 14.2)]);
                line(&[(12.0, 17.2), (12.0, 17.3)]);
            }
            Self::Up => line(&[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]),
            Self::Down => line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
            Self::Next => line(&[(9.0, 5.0), (16.0, 12.0), (9.0, 19.0)]),
            Self::Drop => {
                cr.move_to(12.0, 3.0);
                cr.curve_to(15.5, 7.5, 18.0, 11.0, 18.0, 14.5);
                cr.arc(12.0, 14.5, 6.0, 0.0, PI);
                cr.curve_to(6.0, 11.0, 8.5, 7.5, 12.0, 3.0);
                cr.close_path();
            }
            Self::Cloud => {
                cr.move_to(7.0, 19.0);
                cr.line_to(17.0, 19.0);
                cr.arc_negative(17.0, 14.5, 4.5, PI / 2.0, -PI / 2.0);
                cr.arc_negative(11.8, 11.0, 5.6, -0.10 * PI, -0.95 * PI);
                cr.arc_negative(7.0, 14.9, 4.1, -0.62 * PI, -1.5 * PI);
                cr.close_path();
            }
            Self::Smoke => {
                for y in [7.0, 12.0, 17.0] {
                    cr.move_to(3.0, y);
                    cr.curve_to(6.0, y - 3.4, 9.0, y - 3.4, 12.0, y);
                    cr.curve_to(15.0, y + 3.4, 18.0, y + 3.4, 21.0, y);
                }
            }
            Self::Waves => {
                for y in [8.0, 13.5, 19.0] {
                    cr.new_sub_path();
                    for x in [6.0, 12.0, 18.0] {
                        cr.arc_negative(x, y - 2.6, 3.4, 0.83 * PI, 0.17 * PI);
                    }
                }
            }
            Self::Flake => {
                for i in 0..3 {
                    let a = f64::from(i) * PI / 3.0 + PI / 2.0;
                    let at = |r: f64, t: f64| (12.0 + r * (a + t).cos(), 12.0 + r * (a + t).sin());
                    line(&[at(9.0, 0.0), at(-9.0, 0.0)]);
                    for s in [1.0, -1.0] {
                        line(&[at(s * 8.4, 0.42), at(s * 5.4, 0.0), at(s * 8.4, -0.42)]);
                    }
                }
            }
            Self::Thermometer => {
                cr.new_sub_path();
                cr.arc(12.0, 5.5, 2.6, PI, TAU);
                cr.line_to(14.6, 13.2);
                cr.arc(12.0, 17.0, 4.4, -0.30 * PI, 1.30 * PI);
                cr.close_path();
                line(&[(12.0, 9.5), (12.0, 17.0)]);
            }
            Self::Gauge => {
                cr.new_sub_path();
                cr.arc(12.0, 14.0, 9.0, 0.85 * PI, 0.15 * PI);
                line(&[(12.0, 15.0), (16.0, 9.5)]);
            }
            Self::Nothing => {
                cr.new_sub_path();
                cr.arc(12.0, 12.0, 8.5, 0.0, TAU);
                line(&[(6.2, 6.2), (17.8, 17.8)]);
            }
            Self::Wind | Self::Gusts => {
                cr.move_to(3.0, 9.0);
                cr.line_to(13.0, 9.0);
                cr.arc_negative(13.0, 6.2, 2.8, PI / 2.0, -0.85 * PI);
                cr.move_to(3.0, 13.5);
                cr.line_to(17.5, 13.5);
                cr.arc(17.5, 16.5, 3.0, -PI / 2.0, 0.85 * PI);
                if self == Self::Gusts {
                    line(&[(3.0, 18.0), (11.0, 18.0)]);
                    line(&[(17.5, 6.0), (21.0, 6.0)]);
                } else {
                    line(&[(3.0, 18.0), (8.0, 18.0)]);
                }
            }
        }
        let _ = cr.stroke();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_icon_speaks_for_many_hours() {
        let mut b = weather_core::sample::spokane_snow();
        let day = &mut b.hours[..24];
        for h in day.iter_mut() {
            (h.precip_mm, h.precip_kind, h.weather_code, h.cloud_pct) = (0.0, PrecipKind::None, Some(0), 10);
        }
        assert_eq!(Sky::over(day), Some(Sky::Clear));
        assert_eq!(Sky::over(&day[..1]), Some(Sky::Clear));
        // A passing shower does not make a rainy day, but four hours do
        for h in &mut day[4..7] {
            (h.precip_mm, h.precip_kind, h.weather_code) = (1.0, PrecipKind::Rain, Some(61));
        }
        assert_eq!(Sky::over(day), Some(Sky::Clear));
        (day[7].precip_mm, day[7].precip_kind) = (1.0, PrecipKind::Rain);
        assert_eq!(Sky::over(day), Some(Sky::Rain));
        // Ice is dangerous even briefly
        (day[20].precip_mm, day[20].precip_kind) = (0.3, PrecipKind::Freezing);
        assert_eq!(Sky::over(day), Some(Sky::Ice));
        for h in day.iter_mut() {
            (h.precip_mm, h.weather_code) = (0.0, None);
        }
        assert_eq!((Sky::over(day), Sky::over(&[])), (None, None));
        assert_eq!(Sky::reported("Light Snow and Fog"), Some(Sky::Snow));
        assert_eq!(Sky::reported("Mostly Cloudy"), Some(Sky::Cloudy));
        assert_eq!(Sky::reported(""), None);
    }
}
