//! The sheet behind the range button: how much time the graph shows, the lengths kept as buttons, and what is
//! drawn. It rises over the bottom of the graph, so every change shows at once.
use crate::strip::Show;
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use weather_core::model::{Reach, length_short, length_words};

pub enum Ask {
    /// Show this many hours.
    Length(u32),
    /// Keep the length shown as a button, or remove it.
    Keep(bool),
    Show(Show),
}

pub struct RangeSheet {
    pub widget: gtk::Revealer,
    title: gtk::Label,
    until: gtk::Label,
    lengths: adw::WrapBox,
    slider: gtk::Scale,
    toggles: [gtk::ToggleButton; 3],
    /// The buttons there now, and the length shown.
    built: RefCell<(Vec<u32>, u32)>,
    /// Being set from outside, so nothing is asked for.
    quiet: Rc<Cell<bool>>,
    ask: Rc<dyn Fn(Ask)>,
}

impl RangeSheet {
    pub fn new(ask: impl Fn(Ask) + 'static) -> Self {
        let ask: Rc<dyn Fn(Ask)> = Rc::new(ask);
        let quiet = Rc::new(Cell::new(false));
        let title = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["summary-label"])
            .build();
        let until = gtk::Label::builder().css_classes(["meta-label"]).build();
        let head = gtk::Box::builder().spacing(8).build();
        head.append(&title);
        head.append(&until);

        let lengths = adw::WrapBox::builder()
            .child_spacing(7)
            .line_spacing(7)
            .justify(adw::JustifyMode::Fill)
            .justify_last_line(true)
            .build();

        let last = Reach::LENGTHS.len() as f64 - 1.0;
        let slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, last, 1.0);
        slider.set_draw_value(false);
        slider.set_hexpand(true);
        slider.update_property(&[gtk::accessible::Property::Label("How much time to show")]);
        {
            let (ask, quiet) = (ask.clone(), quiet.clone());
            slider.connect_value_changed(move |s| {
                if !quiet.get() {
                    let i = s.value().round() as usize;
                    ask(Ask::Length(Reach::LENGTHS[i.min(Reach::LENGTHS.len() - 1)]));
                }
            });
        }

        let show = gtk::Box::builder().spacing(7).homogeneous(true).build();
        let toggles = [
            ("Daylight", "Shade the hours between sunrise and sunset"),
            ("Clouds", "Shade by how much cloud there is"),
            (
                "Likely range",
                "Show how far the temperature may stray from the line",
            ),
        ]
        .map(|(name, tip)| {
            let b = gtk::ToggleButton::builder()
                .label(name)
                .tooltip_text(tip)
                .css_classes(["mark"])
                .build();
            show.append(&b);
            b
        });
        for b in &toggles {
            let (ask, quiet) = (ask.clone(), quiet.clone());
            let all = toggles.each_ref().map(|t| t.downgrade());
            b.connect_toggled(move |_| {
                let on = |i: usize| all[i].upgrade().is_some_and(|b| b.is_active());
                if !quiet.get() {
                    ask(Ask::Show(Show {
                        daylight: on(0),
                        clouds: on(1),
                        band: on(2),
                    }));
                }
            });
        }

        let sheet = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .css_classes(["sheet", "range-sheet"])
            .build();
        sheet.append(&head);
        sheet.append(&lengths);
        sheet.append(&slider);
        sheet.append(&show);
        let clamp = adw::Clamp::builder().maximum_size(460).child(&sheet).build();
        let widget = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .transition_duration(200)
            .valign(gtk::Align::End)
            .child(&clamp)
            .visible(false)
            .build();
        // Gone once down, so it takes no touches or keys
        widget.connect_child_revealed_notify(|r| {
            if !r.is_child_revealed() && !r.reveals_child() {
                r.set_visible(false);
            }
        });
        let down = widget.downgrade();
        sheet.add_controller(swipe_down(move || {
            if let Some(r) = down.upgrade() {
                r.set_reveal_child(false);
            }
        }));
        Self {
            widget,
            title,
            until,
            lengths,
            slider,
            toggles,
            built: RefCell::default(),
            quiet,
            ask,
        }
    }

    pub fn is_open(&self) -> bool {
        self.widget.reveals_child()
    }

    pub fn open(&self, open: bool) {
        raise(&self.widget, open);
    }

    pub fn update(&self, hours: u32, until: &str, kept: &[u32], show: Show) {
        self.quiet.set(true);
        self.title.set_label(&length_words(hours));
        self.until.set_label(until);
        let i = Reach::LENGTHS.iter().position(|h| *h == hours).unwrap_or(0);
        self.slider.set_value(i as f64);
        self.slider
            .update_property(&[gtk::accessible::Property::ValueText(&length_words(hours))]);
        for (b, on) in self.toggles.iter().zip([show.daylight, show.clouds, show.band]) {
            b.set_active(on);
        }
        self.quiet.set(false);

        let now = (kept.to_vec(), hours);
        if *self.built.borrow() == now {
            return;
        }
        while let Some(child) = self.lengths.first_child() {
            self.lengths.remove(&child);
        }
        for h in kept {
            let b = gtk::Button::builder()
                .label(length_short(*h))
                .tooltip_text(length_words(*h))
                .css_classes(if *h == hours {
                    vec!["pick", "on"]
                } else {
                    vec!["pick"]
                })
                .build();
            let (ask, h) = (self.ask.clone(), *h);
            b.connect_clicked(move |_| later(&ask, Ask::Length(h)));
            self.lengths.append(&b);
        }
        let keep = !kept.contains(&hours);
        let (icon, tip) = if keep {
            (
                "list-add-symbolic",
                format!("Keep {} as a button", length_words(hours)),
            )
        } else {
            (
                "user-trash-symbolic",
                format!("Remove the {} button", length_short(hours)),
            )
        };
        let b = gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(&tip)
            .css_classes(["pick", "quiet"])
            .build();
        b.update_property(&[gtk::accessible::Property::Label(&tip)]);
        let ask = self.ask.clone();
        b.connect_clicked(move |_| later(&ask, Ask::Keep(keep)));
        self.lengths.append(&b);
        self.built.replace(now);
    }
}

/// Asks once the click is over, since the answer replaces the button clicked.
fn later(ask: &Rc<dyn Fn(Ask)>, what: Ask) {
    let ask = ask.clone();
    glib::idle_add_local_once(move || ask(what));
}

/// Slides a revealer up or down.
pub fn raise(r: &gtk::Revealer, up: bool) {
    if up {
        r.set_visible(true);
    }
    r.set_reveal_child(up);
    // Without animations there is no end of one to wait for
    if !up && !r.is_child_revealed() {
        r.set_visible(false);
    }
}

pub fn swipe_down(f: impl Fn() + 'static) -> gtk::GestureSwipe {
    let swipe = gtk::GestureSwipe::new();
    swipe.connect_swipe(move |_, vx, vy| {
        if vy > 250.0 && vy > vx.abs() * 1.5 {
            f();
        }
    });
    swipe
}
