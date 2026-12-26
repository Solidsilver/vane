//! A bare widget that hands its snapshot to the map. Tiles are drawn as GPU textures, so panning stays smooth.
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::RefCell;

type Paint = Box<dyn Fn(&gtk::Snapshot, f64, f64)>;
type Resized = Box<dyn Fn(f64, f64)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct MapCanvas {
        pub paint: RefCell<Option<Paint>>,
        pub resized: RefCell<Option<Resized>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MapCanvas {
        const NAME: &'static str = "WeatherMapCanvas";
        type Type = super::MapCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for MapCanvas {}

    impl WidgetImpl for MapCanvas {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (200, 360, -1, -1),
                _ => (140, 400, -1, -1),
            }
        }

        fn size_allocate(&self, w: i32, h: i32, _baseline: i32) {
            if let Some(f) = self.resized.borrow().as_ref() {
                f(f64::from(w), f64::from(h));
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let (w, h) = (f64::from(self.obj().width()), f64::from(self.obj().height()));
            if let Some(f) = self.paint.borrow().as_ref()
                && w > 0.0
                && h > 0.0
            {
                f(snapshot, w, h);
            }
        }
    }
}

glib::wrapper! {
    pub struct MapCanvas(ObjectSubclass<imp::MapCanvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl MapCanvas {
    pub fn new() -> Self {
        glib::Object::builder()
            .property("hexpand", true)
            .property("vexpand", true)
            .property("focusable", true)
            .property("overflow", gtk::Overflow::Hidden)
            .property("accessible-role", gtk::AccessibleRole::Img)
            .build()
    }

    pub fn connect_paint(&self, f: impl Fn(&gtk::Snapshot, f64, f64) + 'static) {
        self.imp().paint.replace(Some(Box::new(f)));
    }

    pub fn connect_resized(&self, f: impl Fn(f64, f64) + 'static) {
        self.imp().resized.replace(Some(Box::new(f)));
    }
}
