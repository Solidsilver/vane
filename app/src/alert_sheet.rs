//! The sheet that explains weather alerts. Each is a card: figures first, then the forecaster's own words in
//! parts. With several, one is open at a time, and its heading stays at the top while it scrolls.
use crate::glyph::Icon;
use crate::map_draw::hazard_color;
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use weather_core::alert_text::{AlertText, Line, issued, lines};
use weather_core::model::Alert;
use weather_core::time::{format_clock, format_day_short, local_day_index, weekday_short};

/// How tall the sheet is before it is pulled up.
const SHORT: i32 = 500;
/// Space left above a sheet that is all the way up.
const ABOVE: i32 = 36;
/// How far a finger moves before the sheet follows it.
const SLACK: f64 = 9.0;

/// Portrait phones get the full width, desktops a compact dialog.
pub fn sheet_width(parent: &impl IsA<gtk::Widget>) -> i32 {
    if is_phone(parent) { parent.width() } else { 360 }
}

fn is_phone(parent: &impl IsA<gtk::Widget>) -> bool {
    let (width, height) = (parent.width(), parent.height());
    (1..600).contains(&width) && width < height
}

/// `10pm`, `Wed 10pm`, or `Sat 9, 10pm` when a weekday alone could mean two days.
fn moment(ts: i64, now: i64, off: i32) -> String {
    let clock = format_clock(ts, off);
    match local_day_index(ts, off) - local_day_index(now, off) {
        0 => clock,
        1..=6 => {
            let day = weather_core::time::to_local(ts, off).weekday;
            format!("{} {clock}", weekday_short(day))
        }
        _ => format!("{}, {clock}", format_day_short(ts, off)),
    }
}

/// `Until Wed 4am`, or `7pm to Wed 11pm`.
fn period(a: &Alert, now: i64, off: i32) -> String {
    match a.ends {
        Some(end) if now >= a.onset => format!("Until {}", moment(end, now, off)),
        Some(end) => {
            // The day is said once
            let end_text = if local_day_index(a.onset, off) == local_day_index(end, off) {
                format_clock(end, off)
            } else {
                moment(end, now, off)
            };
            format!("{} to {end_text}", moment(a.onset, now, off))
        }
        None if now >= a.onset => "Now, no end time given".into(),
        None => format!("From {}", moment(a.onset, now, off)),
    }
}

/// `Starts in 5 h`, or `Ends in 14 h`.
fn countdown(a: &Alert, now: i64) -> Option<String> {
    let left = |sec: i64| match sec {
        ..3600 => format!("{} min", (sec / 60).max(1)),
        3600..172_800 => format!("{} h", (sec + 1800) / 3600),
        _ => format!("{} days", (sec + 43_200) / 86_400),
    };
    if now < a.onset {
        Some(format!("Starts in {}", left(a.onset - now)))
    } else {
        a.ends
            .filter(|e| *e > now)
            .map(|e| format!("Ends in {}", left(e - now)))
    }
}

fn icon(event: &str) -> Icon {
    let has = |words: &[&str]| words.iter().any(|w| event.contains(w));
    if has(&["Winter", "Snow", "Blizzard", "Avalanche", "Ice", "Squall"]) {
        Icon::Flake
    } else if has(&["Surf", "Rip", "Beach", "Coastal", "Seas", "Tsunami", "Craft"]) {
        Icon::Waves
    } else if has(&["Flood", "Hydrologic"]) {
        Icon::Drop
    } else if has(&["Heat", "Cold", "Freez", "Frost", "Chill"]) {
        Icon::Thermometer
    } else if has(&["Fog", "Smoke", "Air Quality", "Dust", "Ash"]) {
        Icon::Smoke
    } else if has(&["Wind", "Gale"]) {
        Icon::Wind
    } else {
        Icon::Warning
    }
}

fn label(text: &str, class: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .css_classes([class])
        .build()
}

fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

/// Markup for text from outside, with its web addresses as links.
fn linked(text: &str) -> String {
    let words = text.split(' ').map(|w| {
        let url = w.trim_matches(['(', ')', ',', ';', '.']);
        let safe = glib::markup_escape_text(w).to_string();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return safe;
        }
        let url = glib::markup_escape_text(url).to_string();
        let name = url.split_once("//").map_or(url.as_str(), |(_, n)| n);
        let name = name.strip_prefix("www.").unwrap_or(name).trim_end_matches('/');
        safe.replacen(&url, &format!("<a href=\"{url}\">{name}</a>"), 1)
    });
    words.collect::<Vec<_>>().join(" ")
}

fn paragraphs(to: &gtk::Box, lines: &[Line], class: &str) {
    for l in lines {
        let text = label("", class);
        let lead = l.lead.as_deref().map_or_else(String::new, |s| {
            format!("<b>{}</b>  ", glib::markup_escape_text(s))
        });
        text.set_markup(&format!("{lead}{}", linked(&l.text)));
        if l.point {
            let row = gtk::Box::builder().spacing(8).build();
            let dot = label("•", "alert-dot");
            dot.set_valign(gtk::Align::Start);
            text.set_hexpand(true);
            row.append(&dot);
            row.append(&text);
            to.append(&row);
        } else {
            to.append(&text);
        }
    }
}

fn section(to: &gtk::Box, name: &str, lines: &[Line]) {
    if lines.is_empty() {
        return;
    }
    let part = column(4);
    part.append(&label(name, "alert-part"));
    paragraphs(&part, lines, "alert-text");
    to.append(&part);
}

/// Places run long, so only the start shows until it is tapped.
fn places(to: &gtk::Box, text: &str) {
    if text.is_empty() {
        return;
    }
    // Lists come with dots at the end of each line
    let text = text.replace("... ", ", ");
    let text = text.trim_end_matches("...");
    let part = column(4);
    part.append(&label("Where", "alert-part"));
    let list = label(text, "alert-text");
    part.append(&list);
    if text.chars().count() > 130 {
        list.set_lines(2);
        list.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let more = gtk::Button::builder()
            .label("Show all")
            .halign(gtk::Align::Start)
            .css_classes(["alert-more-text"])
            .build();
        more.connect_clicked(move |b| {
            let whole = list.lines() == 2;
            list.set_lines(if whole { -1 } else { 2 });
            list.set_ellipsize(if whole {
                gtk::pango::EllipsizeMode::None
            } else {
                gtk::pango::EllipsizeMode::End
            });
            b.set_label(if whole { "Show less" } else { "Show all" });
        });
        part.append(&more);
    }
    to.append(&part);
}

/// From start to end, filled up to now.
fn timeline(a: &Alert, now: i64) -> Option<gtk::Box> {
    let end = a.ends.filter(|e| *e > a.onset)?;
    let words = countdown(a, now)?;
    let done = (now - a.onset) as f64 / (end - a.onset) as f64;
    let bar = gtk::DrawingArea::builder()
        .content_height(10)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    let event = a.event.clone();
    bar.set_draw_func(move |area, cr, w, h| {
        let (w, y) = (f64::from(w), f64::from(h) / 2.0);
        let ink = area.color();
        let (r, g, b) = hazard_color(&event, adw::StyleManager::default().is_dark());
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_width(4.0);
        cr.set_source_rgba(
            f64::from(ink.red()),
            f64::from(ink.green()),
            f64::from(ink.blue()),
            0.2,
        );
        cr.move_to(3.0, y);
        cr.line_to(w - 3.0, y);
        let _ = cr.stroke();
        if done > 0.0 {
            let x = 5.0 + (w - 10.0) * done.min(1.0);
            cr.set_source_rgb(r, g, b);
            cr.move_to(3.0, y);
            cr.line_to(x, y);
            let _ = cr.stroke();
            cr.arc(x, y, 5.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
    });
    let row = gtk::Box::builder().spacing(12).build();
    row.append(&bar);
    let left = label(&words, "alert-left");
    left.set_wrap(false);
    row.append(&left);
    Some(row)
}

/// The colored icon, name, and period that top a card.
struct Head {
    row: gtk::Box,
    up: gtk::DrawingArea,
    down: gtk::DrawingArea,
}

impl Head {
    fn new(a: &Alert, sub: &str) -> Self {
        let badge = gtk::DrawingArea::builder()
            .content_width(38)
            .content_height(38)
            .valign(gtk::Align::Center)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let event = a.event.clone();
        badge.set_draw_func(move |_, cr, w, h| {
            let (w, h) = (f64::from(w), f64::from(h));
            let (r, g, b) = hazard_color(&event, adw::StyleManager::default().is_dark());
            cr.set_source_rgba(r, g, b, 0.2);
            crate::map_view::rounded(cr, w, h, 11.0);
            let _ = cr.fill();
            cr.set_source_rgb(r, g, b);
            icon(&event).draw(cr, w / 2.0, h / 2.0, 22.0);
        });
        let words = column(1);
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        words.append(&label(&a.event, "alert-name"));
        words.append(&label(sub, "alert-when"));
        let row = gtk::Box::builder().spacing(12).build();
        row.append(&badge);
        row.append(&words);
        let (up, down) = (Icon::Up.image(18), Icon::Down.image(18));
        up.set_visible(false);
        down.set_visible(false);
        row.append(&up);
        row.append(&down);
        Self { row, up, down }
    }

    fn point(&self, open: bool) {
        self.up.set_visible(open);
        self.down.set_visible(!open);
    }

    fn button(&self) -> gtk::Button {
        gtk::Button::builder()
            .child(&self.row)
            .css_classes(["alert-head"])
            .build()
    }
}

fn body(a: &Alert, now: i64) -> gtk::Box {
    let out = column(14);
    out.add_css_class("alert-body");
    let area = a.area.replace("; ", ", ");
    let text = AlertText::parse(a);
    if let Some(t) = &text
        && !t.figures.is_empty()
    {
        let row = adw::WrapBox::builder().child_spacing(8).line_spacing(8).build();
        for f in &t.figures {
            let tile = column(0);
            tile.add_css_class("alert-figure");
            tile.append(&label(f.name, "alert-figure-name"));
            let value = label(&f.value, "alert-figure-value");
            value.set_wrap(false);
            tile.append(&value);
            row.append(&tile);
        }
        out.append(&row);
    }
    if let Some(row) = timeline(a, now) {
        out.append(&row);
    }
    let mut original = None;
    match &text {
        Some(t) => {
            let what = column(6);
            paragraphs(&what, &t.what, "alert-what");
            out.append(&what);
            section(&out, "Impacts", &t.impacts);
            section(&out, "What to do", &t.actions);
            section(&out, "When", &t.when);
            let place: Vec<&str> = t.place.iter().map(|l| l.text.as_str()).collect();
            let place = place.join(" ");
            places(&out, if place.is_empty() { &area } else { &place });
            section(&out, "Details", &t.details);
            original = Some(&a.description);
        }
        None => {
            let said = lines(&a.description);
            let what = column(8);
            paragraphs(&what, &said, "alert-text");
            out.append(&what);
            section(&out, "What to do", &lines(a.instruction.as_deref().unwrap_or("")));
            places(&out, &area);
        }
    }

    // Who said so, and their text as it was sent
    let foot = column(6);
    let by = match issued(&a.headline) {
        Some((office, when)) => format!("{office}, {when}"),
        None => a.headline.clone(),
    };
    if by != a.event {
        foot.append(&label(&by, "alert-by"));
    }
    if let Some(all) = original {
        let whole = label(all, "alert-text");
        whole.set_visible(false);
        let show = gtk::Button::builder()
            .label("Show original text")
            .halign(gtk::Align::Start)
            .css_classes(["alert-more-text"])
            .build();
        let w = whole.clone();
        show.connect_clicked(move |b| {
            w.set_visible(!w.is_visible());
            b.set_label(if w.is_visible() {
                "Hide original text"
            } else {
                "Show original text"
            });
        });
        foot.append(&show);
        foot.append(&whole);
    }
    out.append(&foot);
    out
}

struct Card {
    widget: gtk::Box,
    head: Head,
    button: Option<gtk::Button>,
    body: gtk::Revealer,
}

impl Card {
    fn set_open(&self, open: bool, slide: bool) {
        self.body.set_transition_duration(if slide { 220 } else { 0 });
        self.body.set_reveal_child(open);
        self.head.point(open);
        if let Some(b) = &self.button {
            b.update_state(&[gtk::accessible::State::Expanded(Some(open))]);
        }
    }
}

type Playing = RefCell<Option<adw::TimedAnimation>>;

struct Sheet {
    dialog: glib::WeakRef<adw::Dialog>,
    scroll: gtk::ScrolledWindow,
    content: gtk::Box,
    cards: Vec<Card>,
    open: Cell<Option<usize>>,
    /// Stands in for the open card's heading once that has scrolled away.
    stuck: gtk::Box,
    stuck_heads: Vec<gtk::Button>,
    /// Under way: the text moving, and the sheet growing or shrinking.
    slide: Playing,
    growth: Playing,
    /// The sheet's height before it is pulled up, and at most.
    short: i32,
    tall: i32,
}

impl Sheet {
    fn top(&self, i: usize) -> f64 {
        self.cards[i]
            .widget
            .compute_bounds(&self.content)
            .map_or(0.0, |b| f64::from(b.y()))
    }

    /// Opens a card and closes the one before it, or closes the open one. What was tapped stays under the finger.
    fn toggle(&self, i: usize) {
        let at = self.scroll.vadjustment();
        let was = self.open.get();
        if was == Some(i) {
            self.open.set(None);
            let top = self.top(i);
            if at.value() > top {
                at.set_value(top);
            }
            self.cards[i].set_open(false, true);
            self.stick();
            return;
        }
        let mut to = self.top(i);
        if let Some(p) = was {
            let above = p < i;
            let gone = f64::from(self.cards[p].body.height());
            self.cards[p].set_open(false, !above);
            if above {
                // Everything below moves up at once, and so does the view
                at.set_value(at.value() - gone);
                to -= gone;
            }
        }
        self.cards[i].set_open(true, true);
        self.open.set(Some(i));
        // Then the card moves to the top, as far as there is something to scroll
        let to = if i == 0 { 0.0 } else { to - 4.0 };
        self.glide(&self.slide, at.value(), to, {
            let at = at.clone();
            move |v| at.set_value(v)
        });
        self.stick();
    }

    fn glide(&self, slot: &Playing, from: f64, to: f64, set: impl Fn(f64) + 'static) {
        if let Some(a) = slot.take() {
            a.pause();
        }
        let a = adw::TimedAnimation::new(
            &self.scroll,
            from,
            to,
            240,
            adw::CallbackAnimationTarget::new(set),
        );
        a.set_easing(adw::Easing::EaseOutCubic);
        a.play();
        slot.replace(Some(a));
    }

    /// Shows the heading at the top while its card's own is out of view and its text is not.
    fn stick(&self) {
        let y = self.scroll.vadjustment().value();
        let at = self.open.get().filter(|i| {
            let card = &self.cards[*i];
            let head = card.button.as_ref().map_or(0, |b| b.height());
            let top = self.top(*i);
            card.button.is_some() && y > top + 1.0 && y < top + f64::from(card.widget.height() - head)
        });
        for (i, b) in self.stuck_heads.iter().enumerate() {
            b.set_visible(at == Some(i));
        }
        self.stuck.set_visible(at.is_some());
    }

    fn set_height(&self, h: i32) {
        if let Some(d) = self.dialog.upgrade() {
            d.set_content_height(h);
        }
    }

    fn settle(self: &Rc<Self>, tall: bool) {
        let Some(d) = self.dialog.upgrade() else {
            return;
        };
        let to = if tall { self.tall } else { self.short };
        let me = Rc::downgrade(self);
        let from = f64::from(d.content_height());
        self.glide(&self.growth, from, f64::from(to), move |v| {
            if let Some(me) = me.upgrade() {
                me.set_height(v.round() as i32);
            }
        });
    }

    /// Dragging the sheet up makes it taller before its text scrolls, and dragging down from the top undoes that.
    fn follow_fingers(self: &Rc<Self>, sheet: &adw::ToolbarView, header: &impl IsA<gtk::Widget>) {
        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        // The sheet moves under the finger, so distances are measured against the window
        let place = |g: &gtk::GestureDrag, dy: f64| -> Option<f64> {
            let w = g.widget()?;
            let (x, y) = g.start_point()?;
            let p = gtk::graphene::Point::new(x as f32, (y + dy) as f32);
            Some(f64::from(w.compute_point(&w.root()?, &p)?.y()))
        };
        // Where the finger was and how tall the sheet, once it follows
        let from: Rc<Cell<Option<(f64, i32)>>> = Rc::default();
        let f = from.clone();
        drag.connect_drag_begin(move |_, _, _| f.set(None));
        let (me, f) = (Rc::downgrade(self), from.clone());
        let header = header.as_ref().downgrade();
        drag.connect_drag_update(move |g, dx, dy| {
            let (Some(me), Some(at)) = (me.upgrade(), place(g, dy)) else {
                return;
            };
            let Some(d) = me.dialog.upgrade() else { return };
            if let Some((start, height)) = f.get() {
                let h = height + (start - at).round() as i32;
                me.set_height(h.clamp(me.short, me.tall));
                return;
            }
            if dx.hypot(dy) < SLACK {
                return;
            }
            let on_head = g
                .start_point()
                .zip(header.upgrade())
                .is_some_and(|((_, y), h)| y < f64::from(h.height()));
            let (scroll, height) = (me.scroll.vadjustment(), d.content_height());
            let follows = dy.abs() > dx.abs()
                && if dy < 0.0 {
                    height < me.tall && (on_head || scroll.upper() > scroll.page_size() + 1.0)
                } else {
                    height > me.short && (on_head || scroll.value() < 1.0)
                };
            if follows {
                if let Some(a) = me.growth.take() {
                    a.pause();
                }
                g.set_state(gtk::EventSequenceState::Claimed);
                f.set(Some((at, height)));
            } else {
                g.set_state(gtk::EventSequenceState::Denied);
            }
        });
        let me = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            let (Some(me), Some((_, height))) = (me.upgrade(), from.take()) else {
                return;
            };
            let Some(now) = me.dialog.upgrade().map(|d| d.content_height()) else {
                return;
            };
            // A short pull is enough, either way
            let moved = now - height;
            me.settle(if moved.abs() > 36 {
                moved > 0
            } else {
                height > me.short
            });
        });
        sheet.add_controller(drag);
    }
}

/// Explains the alerts, most pressing first.
pub fn present(parent: &impl IsA<gtk::Widget>, alerts: &[Alert], off: i32, now: i64) {
    let phone = is_phone(parent);
    let several = alerts.len() > 1;
    let content = column(10);
    content.add_css_class("sheet-content");
    let stuck = column(0);
    stuck.add_css_class("alert-stuck");
    stuck.set_valign(gtk::Align::Start);
    stuck.set_visible(false);

    let mut cards = Vec::new();
    let mut stuck_heads = Vec::new();
    for a in alerts {
        // Offices next to each other often warn of the same thing
        let twin = alerts.iter().filter(|b| b.event == a.event).count() > 1;
        let mut sub = period(a, now, off);
        if let Some((office, _)) = issued(&a.headline).filter(|_| twin) {
            sub = format!("{sub}  ·  {office}");
        }
        let head = Head::new(a, &sub);
        let reveal = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .child(&body(a, now))
            .reveal_child(!several)
            .build();
        let widget = column(0);
        widget.add_css_class("alert-card");
        let button = if several {
            let b = head.button();
            widget.append(&b);
            let copy = Head::new(a, &sub);
            copy.point(true);
            let copy = copy.button();
            copy.set_visible(false);
            stuck.append(&copy);
            stuck_heads.push(copy);
            Some(b)
        } else {
            head.row.add_css_class("alert-head");
            widget.append(&head.row);
            None
        };
        widget.append(&reveal);
        content.append(&widget);
        cards.push(Card {
            widget,
            head,
            button,
            body: reveal,
        });
    }

    let scroll = gtk::ScrolledWindow::builder()
        .child(&content)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let over = gtk::Overlay::builder().child(&scroll).build();
    over.add_overlay(&stuck);
    let title = if several {
        format!("{} alerts", alerts.len())
    } else {
        "Weather alert".into()
    };
    let header = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new(&title, ""))
        .build();
    let top = gtk::Overlay::builder().child(&header).build();
    if phone {
        // Says that the sheet can be pulled up
        let grip = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .can_target(false)
            .css_classes(["grip"])
            .build();
        top.add_overlay(&grip);
    }
    let page = adw::ToolbarView::new();
    page.add_top_bar(&top);
    page.set_content(Some(&over));

    // Focus starts at the top, or a button further down would be scrolled to
    content.set_focusable(true);
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(if phone { sheet_width(parent) } else { 440 })
        .content_height(SHORT)
        .child(&page)
        .build();
    dialog.set_focus(Some(&content));
    let sheet = Rc::new(Sheet {
        dialog: dialog.downgrade(),
        scroll,
        content,
        cards,
        open: Cell::new(None),
        stuck,
        stuck_heads,
        slide: RefCell::default(),
        growth: RefCell::default(),
        short: SHORT,
        tall: (parent.height() - ABOVE).max(SHORT),
    });
    for (i, card) in sheet.cards.iter().enumerate() {
        for b in card.button.iter().chain(sheet.stuck_heads.get(i)) {
            let me = Rc::downgrade(&sheet);
            b.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    me.toggle(i);
                }
            });
        }
    }
    let at = sheet.scroll.vadjustment();
    let me = Rc::downgrade(&sheet);
    at.connect_value_changed(move |_| {
        if let Some(me) = me.upgrade() {
            me.stick();
        }
    });
    if phone {
        sheet.follow_fingers(&page, &top);
    }
    if several {
        sheet.cards[0].set_open(true, false);
        for c in &sheet.cards[1..] {
            c.set_open(false, false);
        }
        sheet.open.set(Some(0));
    }
    #[cfg(feature = "look")]
    look(&sheet);
    // The dialog keeps the sheet's state alive, and lets go of it on closing
    let keep = RefCell::new(Some(sheet));
    dialog.connect_closed(move |_| {
        keep.take();
    });
    dialog.present(Some(parent));
}

/// `WEATHER_LOOK_ALERT=card,scroll` opens a card, pulls the sheet up, and scrolls.
#[cfg(feature = "look")]
fn look(sheet: &Rc<Sheet>) {
    let Ok(what) = std::env::var("WEATHER_LOOK_ALERT") else {
        return;
    };
    let n: Vec<f64> = what.split(',').filter_map(|n| n.parse().ok()).collect();
    let me = sheet.clone();
    glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
        me.settle(true);
        if n[0] > 0.0 {
            me.toggle(n[0] as usize);
        }
        glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
            let at = me.scroll.vadjustment();
            at.set_value(at.value() + n[1]);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_become_links_and_nothing_else_does() {
        assert_eq!(
            linked("See http://www.weather.gov/flood. A < B & C"),
            "See <a href=\"http://www.weather.gov/flood\">weather.gov/flood</a>. A &lt; B &amp; C"
        );
        assert_eq!(
            linked("http://a.b/?x=1&y=\"2"),
            "<a href=\"http://a.b/?x=1&amp;y=&quot;2\">a.b/?x=1&amp;y=&quot;2</a>"
        );
    }

    #[test]
    fn periods_name_the_day_only_when_needed() {
        let b = weather_core::sample::spokane_snow();
        let (off, mut a) = (b.utc_offset_sec, b.alerts[0].clone());
        let end = a.ends.unwrap();
        assert_eq!(period(&a, a.onset - 60, off), "15:00 to 22:00");
        assert_eq!(period(&a, a.onset, off), "Until 22:00");
        assert_eq!(countdown(&a, a.onset - 5 * 3600).unwrap(), "Starts in 5 h");
        assert_eq!(countdown(&a, a.onset).unwrap(), "Ends in 7 h");
        assert_eq!(countdown(&a, end), None);
        a.ends = Some(end + 86_400);
        assert_eq!(period(&a, a.onset, off), "Until Sun 22:00");
        a.ends = None;
        assert_eq!(period(&a, a.onset, off), "Now, no end time given");
    }
}
