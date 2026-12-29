//! Takes the wording of an NWS alert apart. Most follow one pattern: `* WHAT...`, `* WHERE...`, `* WHEN...`,
//! `* IMPACTS...`, with the figures that matter inside the sentences. Text that does not is left whole.
use crate::model::Alert;

/// An alert's text in parts, all in the forecaster's own words.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlertText {
    /// What is expected.
    pub what: Vec<Line>,
    pub impacts: Vec<Line>,
    pub place: Vec<Line>,
    /// Set only when the alert itself carries no end time.
    pub when: Vec<Line>,
    pub details: Vec<Line>,
    pub actions: Vec<Line>,
    pub figures: Vec<Figure>,
    /// Some of the text was about other alerts, or was left out, so the original has more.
    pub trimmed: bool,
}

/// A paragraph, or one point of a list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Line {
    pub point: bool,
    /// `Flood stage` in `Flood stage...7 feet`.
    pub lead: Option<String>,
    pub text: String,
}

/// A number worth reading first, such as `Gusts` and `45–55 mph`. Units stay as issued.
#[derive(Debug, Clone, PartialEq)]
pub struct Figure {
    pub name: &'static str,
    pub value: String,
}

/// Who issued the alert and when, from `... issued December 29 at 5:54AM PST until ... by NWS Pendleton OR`.
pub fn issued(headline: &str) -> Option<(String, String)> {
    let (_, rest) = headline.split_once(" issued ")?;
    let (when, by) = rest.rsplit_once(" by ")?;
    let when = when.split(" until ").next()?.trim();
    (!when.is_empty() && !by.trim().is_empty()).then(|| (by.trim().into(), when.into()))
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    What,
    Impacts,
    Place,
    When,
    Details,
    Actions,
    Skip,
}

/// `WHAT...` and its rest, or `None` when the paragraph does not open with a heading.
fn heading(paragraph: &str) -> Option<(Part, &str)> {
    let p = paragraph.trim_start_matches('*').trim_start();
    let end = p.find("...").or_else(|| p.find(':'))?;
    let name = p[..end].trim();
    // Headings are in capitals
    if name.is_empty() || name.len() > 48 || name.chars().any(char::is_lowercase) {
        return None;
    }
    let part = match name {
        "WHAT" | "HAZARD" | "HAZARDS" => Part::What,
        "IMPACT" | "IMPACTS" => Part::Impacts,
        "WHERE" | "LOCATION" => Part::Place,
        "WHEN" | "TIMING" => Part::When,
        "ADDITIONAL DETAILS" | "SOURCE" | "OUTLOOK" => Part::Details,
        "CHANGES" => Part::Skip,
        n if n.contains("PREPAREDNESS ACTION") || n.contains("PRECAUTIONARY") => Part::Actions,
        _ => return None,
    };
    Some((part, p[end..].trim_start_matches(['.', ':']).trim()))
}

impl AlertText {
    /// `None` when the description does not follow the pattern, or holds nothing under WHAT.
    pub fn parse(alert: &Alert) -> Option<Self> {
        let mut out = Self::default();
        let mut opening: Vec<Line> = Vec::new();
        let mut part = None;
        let mut mixed = false;
        for p in alert.description.split("\n\n").map(str::trim) {
            if p.is_empty() {
                continue;
            }
            let (now, rest) = match heading(p) {
                Some((now, rest)) => (Some(now), rest),
                // A plain paragraph after the last heading's own is general again
                None if part.is_some() && !p.starts_with(['-', '*']) => (Some(Part::Details), p),
                None => (part, p),
            };
            part = now;
            let mut rest = rest.to_string();
            if matches!(now, Some(Part::What | Part::Place | Part::When | Part::Impacts)) {
                match own_words(&rest, &alert.event) {
                    Words::Own(own) => {
                        out.trimmed = true;
                        rest = own;
                    }
                    Words::Others => mixed |= now == Some(Part::What),
                    Words::Whole => {}
                }
            }
            let Some(line) = line(&rest) else { continue };
            match now {
                None => {
                    // An office's product code, such as `AVAVEF`
                    if !line
                        .text
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                    {
                        opening.push(line);
                    }
                }
                Some(Part::What) => out.what.push(line),
                Some(Part::Impacts) => out.impacts.push(line),
                Some(Part::Place) => out.place.push(line),
                Some(Part::When) if alert.ends.is_none() => out.when.push(line),
                Some(Part::Details) => out.details.push(line),
                Some(Part::Actions) => out.actions.push(line),
                Some(Part::When | Part::Skip) => out.trimmed = true,
            }
        }
        if out.what.is_empty() {
            return None;
        }
        out.details.splice(0..0, opening);
        out.actions
            .extend(lines(alert.instruction.as_deref().unwrap_or("")));
        // Another alert's figures would be worse than none
        if !mixed {
            out.figures = figures(&out);
        }
        Some(out)
    }
}

/// Paragraphs and list points of text without headings.
pub fn lines(text: &str) -> Vec<Line> {
    text.split("\n\n").filter_map(line).collect()
}

fn line(p: &str) -> Option<Line> {
    let p = p.trim();
    if is_period(p)
        && let Some((name, rest)) = p[1..].split_once("...")
    {
        // `.WED NIGHT...NW wind 50 kt.`
        return Some(Line {
            point: true,
            lead: Some(capital(&name.trim().to_lowercase())),
            text: rest.split_whitespace().collect::<Vec<_>>().join(" "),
        });
    }
    let point = p.starts_with(['-', '*']) && !p.starts_with("--");
    let p = if point { p[1..].trim() } else { p };
    // Double spaces and stray breaks are left over from fixed-width lines
    let text = p.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    let mut out = Line {
        point,
        lead: None,
        text,
    };
    if point
        && let Some((lead, rest)) = out.text.split_once("...")
        && (1..=32).contains(&lead.len())
        && !lead.contains('.')
        && !rest.trim().is_empty()
    {
        out.lead = Some(lead.trim().to_string());
        out.text = capital(rest.trim());
    }
    Some(out)
}

/// The start of a marine forecast period, such as `.WED NIGHT...NW wind 50 kt.`
pub fn is_period(line: &str) -> bool {
    line.strip_prefix('.')
        .and_then(|l| l.split_once("..."))
        .is_some_and(|(name, _)| !name.is_empty() && !name.contains(char::is_lowercase))
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

enum Words {
    /// Not split by alert, or split in a way that cannot be told apart.
    Whole,
    Own(String),
    /// Only about other alerts.
    Others,
}

const KINDS: [&str; 6] = ["warning", "watch", "advisory", "statement", "alert", "risk"];

/// Several alerts are often written as one: `For the Gale Warning, ... For the Storm Watch, ...`. Keeps what is
/// about `event`, and whatever comes before the first of them.
fn own_words(text: &str, event: &str) -> Words {
    // Same length as `text`, since only ASCII changes case
    let low = text.to_ascii_lowercase();
    let mut cuts: Vec<(usize, &str, usize)> = Vec::new();
    for (at, _) in low.match_indices("for the ") {
        let from = at + "for the ".len();
        // The name ends in a kind of alert, a few words on
        let mut end = from;
        let name = low[from..].split_inclusive(' ').take(5).find_map(|w| {
            let word = w.trim_end_matches([' ', ',', '.', ':']);
            end += w.len();
            KINDS
                .contains(&word)
                .then(|| (&low[from..end - w.len() + word.len()], end - w.len() + word.len()))
        });
        let begins = at == 0 || low[..at].trim_end().ends_with(['.', ':', ';']);
        if let (Some((name, end)), true) = (name, begins) {
            cuts.push((at, name, end));
        }
    }
    let event = event.to_ascii_lowercase();
    if cuts.len() < 2 && cuts.first().is_none_or(|c| c.1 != event) {
        return Words::Whole;
    }
    let mut out = String::from(text[..cuts[0].0].trim());
    let mut found = false;
    for (i, (_, name, end)) in cuts.iter().enumerate() {
        // Beaches are given a "High Rip Current Risk" in a "Rip Current Statement"
        let same = *name == event || event == "rip current statement" && name.ends_with("rip current risk");
        if !same {
            continue;
        }
        let stop = cuts.get(i + 1).map_or(text.len(), |c| c.0);
        let own = text[*end..stop].trim_start_matches([',', ':', '.', ' ']).trim();
        if !own.is_empty() {
            found = true;
            out = format!("{out} {}", capital(own));
        }
    }
    if found {
        Words::Own(out.trim().to_string())
    } else if cuts.iter().any(|c| c.1.contains(&event)) {
        // `For the first Gale Warning, ...`
        Words::Whole
    } else {
        Words::Others
    }
}

// ---- Figures ----

/// `lo` to `hi`, or only `hi` for "up to 45 mph".
#[derive(Clone, Copy, Debug)]
struct Amount {
    lo: Option<f64>,
    hi: f64,
    /// "45 mph", with no "up to" or "to" before it.
    plain: bool,
    /// "25 knots or greater".
    more: bool,
}

fn number(word: &str) -> Option<f64> {
    let w = word.trim_start_matches('$');
    Some(match w {
        "one" | "a" | "an" => 1.0,
        "two" => 2.0,
        "three" => 3.0,
        "four" => 4.0,
        "five" => 5.0,
        "six" => 6.0,
        "half" | "one-half" => 0.5,
        "quarter" | "one-quarter" => 0.25,
        "tenth" | "one-tenth" => 0.1,
        _ => match w.split_once('/') {
            Some((a, b)) => {
                let (a, b) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
                (b > 0.0).then(|| a / b)?
            }
            None if w.starts_with(|c: char| c.is_ascii_digit() || c == '.') => w.parse().ok()?,
            None => return None,
        },
    })
}

/// Reads the amount that ends just before word `end`: `25 to 35`, `one quarter of an`, `1 1/2`. Returns it and
/// where it starts.
fn amount_before(words: &[&str], end: usize) -> Option<(Amount, usize)> {
    let one = |mut end: usize| -> Option<(f64, usize)> {
        // "a quarter of an inch"
        if end >= 3 && matches!(words[end - 1], "an" | "a") && words[end - 2] == "of" {
            end -= 2;
        }
        let v = number(words.get(end.checked_sub(1)?)?)?;
        let mut start = end - 1;
        // "one quarter", "three quarters" is rare enough to skip, "1 1/2"
        if start > 0
            && let Some(before) = number(words[start - 1])
            && v < 1.0
            && before >= 1.0
        {
            start -= 1;
            let sum = words[start].contains(|c: char| c.is_ascii_digit());
            return Some((if sum { before + v } else { before * v }, start));
        }
        Some((v, start))
    };
    let (hi, start) = one(end)?;
    if start >= 2
        && matches!(words[start - 1], "to" | "and" | "or")
        && let Some((lo, from)) = one(start - 1)
        && lo < hi
    {
        return Some((
            Amount {
                lo: Some(lo),
                hi,
                plain: false,
                more: false,
            },
            from,
        ));
    }
    let before = words[..start].iter().rev().find(|w| {
        !matches!(
            **w,
            "around" | "about" | "near" | "approximately" | "nearly" | "roughly"
        )
    });
    let capped = matches!(
        before,
        Some(&("to" | "as" | "than" | "below" | "approaching" | "over" | "exceed"))
    );
    Some((
        Amount {
            lo: None,
            hi,
            plain: !capped,
            more: false,
        },
        start,
    ))
}

fn show(v: f64) -> String {
    let near = |a: f64| (v - a).abs() < 0.005;
    if near(0.25) {
        "¼".into()
    } else if near(0.5) {
        "½".into()
    } else if near(0.75) {
        "¾".into()
    } else if near(v.round()) {
        format!("{v:.0}")
    } else {
        format!("{v:.2}").trim_end_matches('0').to_string()
    }
}

/// Everything found under one name, as one range.
#[derive(Default)]
struct Found {
    lo: Option<f64>,
    hi: Option<f64>,
    plain: bool,
    more: bool,
    unit: &'static str,
}

impl Found {
    fn add(&mut self, a: Amount, unit: &'static str) {
        if self.unit.is_empty() {
            (self.unit, self.plain) = (unit, true);
        }
        if self.unit != unit {
            return;
        }
        let low = a.lo.or(a.plain.then_some(a.hi));
        self.plain &= a.plain || a.lo.is_some();
        self.lo = match (self.lo, low) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        };
        if self.hi.is_none_or(|h| a.hi >= h) {
            (self.hi, self.more) = (Some(a.hi), a.more);
        }
    }

    fn value(&self) -> Option<String> {
        let hi = self.hi?;
        if self.more && self.lo.is_none_or(|l| l >= hi) {
            return Some(format!("{}+ {}", show(hi), self.unit));
        }
        // Deep snow reads better in feet
        if self.unit == "in" && hi >= 24.0 && hi % 12.0 == 0.0 {
            let feet = hi / 12.0;
            return Some(match self.lo {
                Some(lo) if lo >= 12.0 && lo % 12.0 == 0.0 && lo < hi => {
                    format!("{}–{} ft", show(lo / 12.0), show(feet))
                }
                Some(lo) if lo < hi => format!("{} in to {} ft", show(lo), show(feet)),
                _ if self.plain => format!("{} ft", show(feet)),
                _ => format!("up to {} ft", show(feet)),
            });
        }
        Some(match self.lo {
            Some(lo) if lo < hi => format!("{}–{} {}", show(lo), show(hi), self.unit),
            _ if self.plain => format!("{} {}", show(hi), self.unit),
            _ => format!("up to {} {}", show(hi), self.unit),
        })
    }
}

/// The figures under WHAT, plus rain from anywhere, since offices put that under the details.
fn figures(t: &AlertText) -> Vec<Figure> {
    let mut snow = Found::default();
    let mut ice = Found::default();
    let mut rain = Found::default();
    let mut wind = Found::default();
    let mut gusts = Found::default();
    let mut waves = Found::default();
    let mut seas = Found::default();
    let mut water = Found::default();
    let mut crest = None;
    let mut stage = None;
    let mut sight: Option<f64> = None;
    let mut degrees: Option<(&'static str, String)> = None;

    let all = [&t.what, &t.impacts, &t.details];
    for (i, lines) in all.into_iter().enumerate() {
        // What the last amount in inches was of
        let mut falling: Option<usize> = None;
        for sentence in lines.iter().flat_map(|l| sentences(&l.text)) {
            let low = spread(&sentence.to_ascii_lowercase());
            let words: Vec<&str> = low
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')'))
                .map(|w| w.trim_end_matches(['.', ':']))
                .filter(|w| !w.is_empty())
                .collect();
            for (at, word) in words.iter().enumerate() {
                let unit = match *word {
                    "inch" | "inches" => "in",
                    "mph" => "mph",
                    "kt" | "kts" | "knots" => "kt",
                    "feet" | "foot" | "ft" => "ft",
                    "mile" | "miles" => "mi",
                    _ => continue,
                };
                let Some((mut a, start)) = amount_before(&words, at) else {
                    continue;
                };
                let next = |n: usize| words.get(at + n).copied().unwrap_or("");
                a.more = next(1) == "or" && matches!(next(2), "greater" | "higher" | "more" | "stronger");
                // The subject closest before the amount, or just after it
                let near = |names: &[&str]| {
                    words[..start]
                        .iter()
                        .rposition(|w| names.iter().any(|n| w.starts_with(n)))
                };
                match unit {
                    "in" => {
                        // How fast it falls is not how much
                        if matches!(
                            (next(1), next(2)),
                            ("per", _) | ("an" | "each", "hour") | ("in", "diameter")
                        ) {
                            continue;
                        }
                        let after = if next(1) == "of" { next(2) } else { "" };
                        let kinds = [&["snow"][..], &["ice", "icing", "glaze"], &["rain"]];
                        let kind = kinds
                            .iter()
                            .position(|k| k.iter().any(|n| after.starts_with(n)))
                            .or_else(|| {
                                (0..3)
                                    .filter_map(|k| near(kinds[k]).map(|p| (p, k)))
                                    .max()
                                    .map(|(_, k)| k)
                            })
                            // "Higher accumulations of 6 to 9 inches around Bondurant"
                            .or(falling);
                        // Ice is measured in fractions, so whole inches after a mention of it are snow
                        let kind = if kind == Some(1) && a.hi > 2.0 {
                            Some(0)
                        } else {
                            kind
                        };
                        falling = kind;
                        match kind {
                            Some(0) if i == 0 => snow.add(a, unit),
                            Some(1) if i == 0 => ice.add(a, unit),
                            Some(2) => rain.add(a, unit),
                            _ => {}
                        }
                    }
                    "mph" | "kt" if i == 0 => match (near(&["gust"]), near(&["wind"])) {
                        (Some(g), w) if w.is_none_or(|w| g > w) => gusts.add(a, unit),
                        (_, Some(_)) => wind.add(a, unit),
                        _ => {}
                    },
                    "ft" => {
                        // Heights of the land come in the thousands, and follow these words
                        let land = a.hi > 99.0 || start > 0 && matches!(words[start - 1], "above" | "below");
                        let deep = Amount {
                            lo: a.lo.map(|v| v * 12.0),
                            hi: a.hi * 12.0,
                            ..a
                        };
                        if i == 0 && !land {
                            let kinds = [&["wave", "surf", "breaker"][..], &["seas"], &["inundation"]];
                            let kind = (0..3)
                                .filter_map(|k| near(kinds[k]).map(|p| (p, k)))
                                .filter(|(p, _)| start - p <= 16)
                                .max();
                            match kind {
                                Some((_, 0)) => waves.add(a, unit),
                                Some((_, 1)) => seas.add(a, unit),
                                Some((_, 2)) => water.add(a, unit),
                                // "1.1 ft of inundation"
                                None if next(2) == "inundation" => water.add(a, unit),
                                None if falling == Some(0)
                                    || near(&["snow", "accumulation"]).is_some()
                                    || next(2) == "snow" =>
                                {
                                    falling = Some(0);
                                    snow.add(deep, "in");
                                }
                                _ => {}
                            }
                        }
                        if low.contains("flood stage is") && near(&["stage"]).is_some() {
                            stage.get_or_insert(a.hi);
                        } else if let Some(p) = near(&["crest"])
                            && start - p <= 3
                            && a.plain
                            && !words[..p].contains(&"previous")
                        {
                            crest.get_or_insert(a.hi);
                        }
                    }
                    "mi" if near(&["visib"]).is_some_and(|p| start - p <= 7) => {
                        sight = Some(sight.map_or(a.hi, |s| s.min(a.hi)));
                    }
                    _ => {}
                }
            }
            if i == 0 && degrees.is_none() {
                degrees = temperature(&words);
            }
        }
    }

    let mut out = Vec::new();
    let mut put = |name: &'static str, value: Option<String>| {
        if let Some(value) = value {
            out.push(Figure { name, value });
        }
    };
    put("Snow", snow.value());
    let glaze = t
        .what
        .iter()
        .any(|l| l.text.to_ascii_lowercase().contains("glaze"));
    put("Ice", ice.value().or(glaze.then(|| "light glaze".into())));
    put("Rain", rain.value());
    put("Wind", wind.value());
    put("Gusts", gusts.value());
    put("Waves", waves.value());
    put("Seas", seas.value());
    put("Water depth", water.value());
    if let Some(stage) = stage {
        // A lower one belongs to another river, or another time
        put(
            "River crest",
            crest.filter(|c| *c >= stage).map(|c| format!("{} ft", show(c))),
        );
        put("Flood stage", Some(format!("{} ft", show(stage))));
    }
    if let Some((name, value)) = degrees {
        put(name, Some(value));
    }
    put("Visibility", sight.map(|s| format!("{} mi or less", show(s))));
    out
}

/// `Wind chill` and `−35°` from "wind chills as low as 35 below zero".
fn temperature(words: &[&str]) -> Option<(&'static str, String)> {
    let at = words.iter().position(|w| {
        w.starts_with("temperature")
            || w.starts_with("chill")
            || (*w == "index")
            || (*w == "lows")
            || *w == "highs"
    })?;
    let is = |w: &str| words[..=at].iter().rev().take(4).any(|x| x.starts_with(w));
    let from = (at + 1..words.len().min(at + 10)).find(|i| {
        words[*i].starts_with(|c: char| c.is_ascii_digit() || c == '-')
            && words[*i].trim_start_matches('-').parse::<f64>().is_ok()
    })?;
    let value = |i: usize| words.get(i).and_then(|w| w.parse::<f64>().ok());
    let mut hi = value(from)?;
    let mut end = from + 1;
    let mut lo = None;
    if words.get(end) == Some(&"below") && value(end + 2).is_some() {
        // "10 below to 20 below zero"
        lo = Some(-hi);
        hi = -value(end + 2)?;
        end += 3;
    } else if matches!(words.get(end), Some(&("to" | "and")))
        && let Some(v) = value(end + 1)
    {
        lo = Some(hi);
        hi = v;
        end += 2;
    }
    if words.get(end) == Some(&"degrees") {
        end += 1;
    }
    // Some other unit, so not a temperature
    if words
        .get(end)
        .is_some_and(|w| matches!(*w, "mph" | "inches" | "feet" | "percent" | "am" | "pm" | "hours"))
    {
        return None;
    }
    if words.get(end) == Some(&"below") && hi > 0.0 {
        (lo, hi) = (lo.map(|l| -l), -hi);
    }
    let name = if is("chill") {
        "Wind chill"
    } else if is("heat") || is("index") {
        "Heat index"
    } else {
        "Temperature"
    };
    let deg = |v: f64| format!("{v:.0}°").replace('-', "−");
    Some((
        name,
        match lo {
            Some(lo) if (lo - hi).abs() >= 1.0 => format!("{} to {}", deg(lo), deg(hi)),
            _ if words[at..from].ends_with(&["low", "as"]) => format!("down to {}", deg(hi)),
            _ => deg(hi),
        },
    ))
}

/// `5-12 inches` as `5 to 12 inches`, without stray marks.
fn spread(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, ch) in c.iter().enumerate() {
        let digit = |i: Option<usize>| i.and_then(|i| c.get(i)).is_some_and(char::is_ascii_digit);
        match ch {
            '-' if digit(i.checked_sub(1)) && digit(Some(i + 1)) => out.push_str(" to "),
            '|' => {}
            _ => out.push(*ch),
        }
    }
    out
}

/// Splits at full stops, but not inside `7.1`.
fn sentences(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive(". ").map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nws::parse_alert_feature;
    use serde_json::json;

    /// An alert with the text as NWS sends it.
    fn alert(event: &str, description: &str) -> Alert {
        parse_alert_feature(
            &json!({"properties": {"event": event, "description": description, "instruction": "Slow down.",
                "onset": "2026-12-29T19:00:00-08:00", "ends": "2026-12-30T23:00:00-08:00"}}),
            0,
        )
        .unwrap()
    }

    fn figures_of(event: &str, what: &str) -> String {
        let t = AlertText::parse(&alert(event, &format!("* WHAT...{what}"))).unwrap();
        let all: Vec<String> = t
            .figures
            .iter()
            .map(|f| format!("{} {}", f.name, f.value))
            .collect();
        all.join(", ")
    }

    #[test]
    fn the_usual_pattern_comes_apart() {
        let a = alert(
            "Winter Storm Warning",
            "* WHAT...Heavy snow expected.  Total snow accumulations between 5 and\n12 inches in the mountains and 2 to 6 inches in the low-\nlying valleys.\n\n\
             * WHERE...Republic and Winthrop.\n\n* WHEN...From 7 PM this evening to 11 PM PST\nWednesday.\n\n\
             * IMPACTS...Travel could be very difficult.\n\n* ADDITIONAL DETAILS...\n- Forecast...Snow tapers off\nlate.\n- Second point.",
        );
        let t = AlertText::parse(&a).unwrap();
        assert_eq!(
            t.what[0].text,
            "Heavy snow expected. Total snow accumulations between 5 and 12 inches in the mountains and 2 to 6 inches in the low-lying valleys."
        );
        assert_eq!(t.place[0].text, "Republic and Winthrop.");
        assert_eq!(t.impacts[0].text, "Travel could be very difficult.");
        // The alert's own times say it better
        assert!(t.when.is_empty() && t.trimmed);
        assert_eq!(
            (t.details.len(), t.details[0].lead.as_deref()),
            (2, Some("Forecast"))
        );
        assert_eq!(t.actions[0].text, "Slow down.");
        assert_eq!(t.figures[0].value, "2–12 in");
    }

    #[test]
    fn one_alert_is_picked_out_of_several() {
        let text = "* WHAT...For the Gale Warning, southeast winds 25 to 35 kt with\ngusts to 45 kt. For the Storm Watch, south winds 35 to 45 kt\npossible.";
        let what = |event| AlertText::parse(&alert(event, text)).unwrap();
        assert_eq!(
            what("Gale Warning").what[0].text,
            "Southeast winds 25 to 35 kt with gusts to 45 kt."
        );
        assert_eq!(
            what("Storm Watch").what[0].text,
            "South winds 35 to 45 kt possible."
        );
        // Not named, so all of it is shown, without figures that are not its own
        let other = what("Small Craft Advisory");
        assert!(other.what[0].text.starts_with("For the Gale") && other.figures.is_empty());
    }

    #[test]
    fn figures_keep_their_meaning() {
        let snow = |t| figures_of("Winter Storm Warning", t);
        assert_eq!(
            figures_of(
                "Wind Advisory",
                "South winds 25 to 35 mph with gusts of 45 to 55 mph expected."
            ),
            "Wind 25–35 mph, Gusts 45–55 mph"
        );
        // Not the rate, and not the height of the land
        assert_eq!(
            snow(
                "Snowfall rates greater than 1 inch per hour. Total snow accumulations of 2 to 4 feet above 4000 feet, with locally up to 6 feet."
            ),
            "Snow 2–6 ft"
        );
        assert_eq!(
            snow(
                "Snow accumulations between 5 to 10 inches in mountain valleys above 4500 feet with 10 to 20 inches above 7000 feet."
            ),
            "Snow 5–20 in"
        );
        assert_eq!(
            snow(
                "Total snow accumulations up to two inches and ice accumulations around a light glaze in the valleys and 3 to 5 inches over Lookout Pass."
            ),
            "Snow 3–5 in, Ice light glaze"
        );
        assert_eq!(
            snow(
                "Total snow accumulations of 3 to 6 inches. Higher accumulations of 6 to 9 inches around Bondurant."
            ),
            "Snow 3–9 in"
        );
        assert_eq!(
            figures_of(
                "High Surf Advisory",
                "Large breaking waves of 5 to 8 feet, increasing to 9 to 13 feet Friday."
            ),
            "Waves 5–13 ft"
        );
        assert_eq!(
            figures_of(
                "Dense Fog Advisory",
                "Visibility one quarter mile or less in dense fog."
            ),
            "Visibility ¼ mi or less"
        );
        assert_eq!(
            figures_of(
                "Extreme Cold Warning",
                "Dangerously cold wind chills as low as 35 below zero."
            ),
            "Wind chill down to −35°"
        );
        assert_eq!(
            figures_of(
                "Small Craft Advisory",
                "Northeast winds 25 knots or greater with seas 10 feet or higher."
            ),
            "Wind 25+ kt, Seas 10+ ft"
        );
        assert_eq!(figures_of("Flood Watch", "Flooding is possible."), "");
    }

    #[test]
    fn other_text_is_left_whole() {
        let a = alert(
            "Air Quality Alert",
            "Smoke from wood burning can\ncause health problems.\n\n.TODAY...NW wind 30 kt.\n.WED NIGHT...N wind 25 kt.",
        );
        assert_eq!(AlertText::parse(&a), None);
        let l = lines(&a.description);
        assert_eq!(l[0].text, "Smoke from wood burning can cause health problems.");
        assert_eq!(
            (l[2].lead.as_deref(), l[2].text.as_str()),
            (Some("Wed night"), "N wind 25 kt.")
        );
        // Nothing in it may trip the reader up
        for odd in [
            "",
            "* WHAT",
            "* WHAT...",
            "* WHAT...é to 5 inches. For the \u{130} Warning, a.",
            "* WHAT...inches of mph ft",
        ] {
            AlertText::parse(&alert("Flood Watch", odd));
        }
    }

    #[test]
    fn the_office_is_read_from_the_headline() {
        assert_eq!(
            issued(
                "Wind Advisory issued December 29 at 5:54AM PST until December 30 at 4:00AM PST by NWS Pendleton OR"
            ),
            Some(("NWS Pendleton OR".into(), "December 29 at 5:54AM PST".into()))
        );
        assert_eq!(issued("River rises possible"), None);
    }
}
