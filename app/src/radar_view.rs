//! Secondary NEXRAD Radar dialog: Carto base tiles + IEM NEXRAD past-50m loop with cached Cairo surfaces.
use adw::prelude::*;
use gtk::{cairo, gdk, glib};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use weather_core::cache::Cache;
use weather_core::model::Place;
use weather_core::radar::{
    RADAR_MINUTES_AGO, base_tile_url, fetch_tile_cached, lat_lon_to_tile_f, nexrad_cache_key,
    nexrad_tile_url, radar_frame_label, radar_frame_ts,
};
use weather_core::time::now_unix;

enum TileMsg {
    Loaded { key: String, bytes: Vec<u8> },
    Failed { key: String },
}

pub fn present_radar_dialog(parent: &impl IsA<gtk::Widget>, place: Place, utc_offset_sec: i32, dark: bool) {
    let dialog = adw::Dialog::builder()
        .title(format!("Radar — {}", place.display_title()))
        .content_width(360)
        .content_height(560)
        .build();

    let base_now = now_unix();
    let zoom = Rc::new(Cell::new(7u8));
    let frame = Rc::new(Cell::new(RADAR_MINUTES_AGO.len() - 1));
    let playing = Rc::new(Cell::new(false));
    let surfaces: Rc<RefCell<HashMap<String, cairo::ImageSurface>>> = Rc::new(RefCell::new(HashMap::new()));
    let in_flight: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));
    let failed_count = Rc::new(Cell::new(0usize));
    let (tx, rx) = async_channel::unbounded::<TileMsg>();

    let area = gtk::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .content_height(360)
        .build();
    let time_label = gtk::Label::builder()
        .label(radar_frame_label(
            base_now,
            RADAR_MINUTES_AGO.len() - 1,
            utc_offset_sec,
        ))
        .css_classes(["radar-time-label"])
        .xalign(1.0)
        .build();
    let status_label = gtk::Label::builder()
        .label("Loading radar tiles…")
        .css_classes(["meta-label"])
        .xalign(0.0)
        .build();

    let request_visible_tiles = {
        let place = place.clone();
        let zoom = zoom.clone();
        let frame = frame.clone();
        let surfaces = surfaces.clone();
        let in_flight = in_flight.clone();
        let tx = tx.clone();
        let status_label = status_label.clone();
        move || {
            let z = zoom.get();
            let (fx, fy) = lat_lon_to_tile_f(place.lat, place.lon, z);
            let cx = fx.floor() as i32;
            let cy = fy.floor() as i32;
            let max_tile = (1i32 << z) - 1;
            let f_idx = frame.get();
            let mins = RADAR_MINUTES_AGO[f_idx];
            let f_ts = radar_frame_ts(base_now, f_idx);

            let mut jobs: Vec<(String, String, i64)> = Vec::new();
            let surfs = surfaces.borrow();
            let mut inflight = in_flight.borrow_mut();

            for dy in -1..=1 {
                for dx in -1..=1 {
                    let x = (cx + dx).clamp(0, max_tile) as u32;
                    let y = (cy + dy).clamp(0, max_tile) as u32;
                    let bkey = format!("base:{}:{z}:{x}:{y}", if dark { "d" } else { "l" });
                    if !surfs.contains_key(&bkey) && inflight.insert(bkey.clone()) {
                        jobs.push((bkey, base_tile_url(z, x, y, dark), 7 * 86_400));
                    }
                    let rkey = nexrad_cache_key(f_ts, z, x, y);
                    if !surfs.contains_key(&rkey) && inflight.insert(rkey.clone()) {
                        jobs.push((rkey, nexrad_tile_url(z, x, y, mins), 3600));
                    }
                }
            }
            drop(surfs);
            drop(inflight);

            if !jobs.is_empty() {
                status_label.set_label("Loading radar…");
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let cache = Cache::open_default().ok();
                    for (key, url, ttl) in jobs {
                        if tx.is_closed() {
                            break;
                        }
                        match fetch_tile_cached(cache.as_ref(), &key, &url, ttl) {
                            Ok(bytes) => {
                                let _ = tx.send_blocking(TileMsg::Loaded { key, bytes });
                            }
                            Err(_) => {
                                let _ = tx.send_blocking(TileMsg::Failed { key });
                            }
                        }
                    }
                });
            }
        }
    };

    // Draw cached Cairo surfaces + high-contrast crosshair + reflectivity legend (#17)
    {
        let place = place.clone();
        let zoom = zoom.clone();
        let frame = frame.clone();
        let surfaces = surfaces.clone();
        area.set_draw_func(move |_, cr, w, h| {
            let wf = f64::from(w);
            let hf = f64::from(h);
            if dark {
                cr.set_source_rgb(0.05, 0.07, 0.09);
            } else {
                cr.set_source_rgb(0.86, 0.90, 0.93);
            }
            cr.rectangle(0.0, 0.0, wf, hf);
            let _ = cr.fill();

            let z = zoom.get();
            let (fx, fy) = lat_lon_to_tile_f(place.lat, place.lon, z);
            let cx = fx.floor() as i32;
            let cy = fy.floor() as i32;
            let ox = wf * 0.5 - (fx - f64::from(cx)) * 256.0;
            let oy = hf * 0.5 - (fy - f64::from(cy)) * 256.0;
            let f_ts = radar_frame_ts(base_now, frame.get());
            let max_tile = (1i32 << z) - 1;
            let surfs = surfaces.borrow();

            for layer_is_radar in [false, true] {
                let alpha = if layer_is_radar { 0.80 } else { 1.0 };
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let x = (cx + dx).clamp(0, max_tile) as u32;
                        let y = (cy + dy).clamp(0, max_tile) as u32;
                        let key = if layer_is_radar {
                            nexrad_cache_key(f_ts, z, x, y)
                        } else {
                            format!("base:{}:{z}:{x}:{y}", if dark { "d" } else { "l" })
                        };
                        if let Some(surf) = surfs.get(&key) {
                            let px = ox + f64::from(dx) * 256.0;
                            let py = oy + f64::from(dy) * 256.0;
                            let _ = cr.save();
                            let _ = cr.set_source_surface(surf, px, py);
                            let _ = cr.paint_with_alpha(alpha);
                            let _ = cr.restore();
                        }
                    }
                }
            }

            // High-contrast crosshair visible on BOTH dark and light maps (#17)
            let mx = wf * 0.5;
            let my = hf * 0.5;
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.72);
            cr.set_line_width(3.0);
            cr.arc(mx, my, 12.0, 0.0, std::f64::consts::TAU);
            let _ = cr.stroke();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
            cr.set_line_width(1.4);
            cr.arc(mx, my, 12.0, 0.0, std::f64::consts::TAU);
            let _ = cr.stroke();

            cr.set_source_rgb(0.05, 0.07, 0.09);
            cr.arc(mx, my, 5.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.arc(mx, my, 3.2, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();

            // Compact reflectivity legend (dBZ) bottom-left (#17)
            let lx = 10.0;
            let ly = hf - 22.0;
            let swatches: [(f64, f64, f64); 6] = [
                (0.25, 0.85, 0.90), // light
                (0.18, 0.75, 0.35), // light-mod
                (0.95, 0.85, 0.15), // mod
                (0.95, 0.52, 0.10), // heavy
                (0.88, 0.18, 0.18), // intense
                (0.82, 0.25, 0.85), // hail/extreme
            ];
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.62);
            cr.rectangle(lx - 4.0, ly - 4.0, 114.0, 18.0);
            let _ = cr.fill();
            for (i, (r, g, b)) in swatches.iter().enumerate() {
                cr.set_source_rgb(*r, *g, *b);
                cr.rectangle(lx + i as f64 * 18.0, ly, 16.0, 10.0);
                let _ = cr.fill();
            }
        });
    }

    // Receive tiles and decode once into cached ImageSurface (#15, #17)
    {
        let surfaces = surfaces.clone();
        let in_flight = in_flight.clone();
        let failed_count = failed_count.clone();
        let area_weak = area.downgrade();
        let status_weak = status_label.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                match msg {
                    TileMsg::Loaded { key, bytes } => {
                        in_flight.borrow_mut().remove(&key);
                        if let Some(surf) = decode_png_to_surface(bytes) {
                            surfaces.borrow_mut().insert(key, surf);
                        }
                        if in_flight.borrow().is_empty()
                            && let Some(lbl) = status_weak.upgrade()
                        {
                            if failed_count.get() > 0 {
                                lbl.set_label("Some tiles unavailable (offline?)");
                            } else {
                                lbl.set_label("Light → Heavy dBZ");
                            }
                        }
                        if let Some(a) = area_weak.upgrade() {
                            a.queue_draw();
                        }
                    }
                    TileMsg::Failed { key } => {
                        // Remove from in_flight so retries work (#17)
                        in_flight.borrow_mut().remove(&key);
                        failed_count.set(failed_count.get() + 1);
                        if let Some(lbl) = status_weak.upgrade() {
                            lbl.set_label("Radar tiles unavailable — check connection");
                        }
                    }
                }
            }
        });
    }

    // Header bar with >=44px zoom buttons
    let header = adw::HeaderBar::new();
    let zoom_out = gtk::Button::builder()
        .icon_name("zoom-out-symbolic")
        .tooltip_text("Zoom out")
        .css_classes(["touch-icon"])
        .build();
    let zoom_in = gtk::Button::builder()
        .icon_name("zoom-in-symbolic")
        .tooltip_text("Zoom in")
        .css_classes(["touch-icon"])
        .build();
    header.pack_start(&zoom_out);
    header.pack_start(&zoom_in);

    {
        let zoom = zoom.clone();
        let failed_count = failed_count.clone();
        let req = request_visible_tiles.clone();
        let area_weak = area.downgrade();
        zoom_out.connect_clicked(move |_| {
            zoom.set(zoom.get().saturating_sub(1).max(5));
            failed_count.set(0);
            req();
            if let Some(a) = area_weak.upgrade() {
                a.queue_draw();
            }
        });
    }
    {
        let zoom = zoom.clone();
        let failed_count = failed_count.clone();
        let req = request_visible_tiles.clone();
        let area_weak = area.downgrade();
        zoom_in.connect_clicked(move |_| {
            zoom.set((zoom.get() + 1).min(9));
            failed_count.set(0);
            req();
            if let Some(a) = area_weak.upgrade() {
                a.queue_draw();
            }
        });
    }

    // Play/Pause + Slider + Local time label
    let play_btn = gtk::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .tooltip_text("Play radar loop")
        .css_classes(["touch-icon"])
        .build();
    let slider = gtk::Scale::with_range(
        gtk::Orientation::Horizontal,
        0.0,
        (RADAR_MINUTES_AGO.len() - 1) as f64,
        1.0,
    );
    slider.set_hexpand(true);
    slider.set_draw_value(false);
    slider.set_value((RADAR_MINUTES_AGO.len() - 1) as f64);

    {
        let frame = frame.clone();
        let time_weak = time_label.downgrade();
        let req = request_visible_tiles.clone();
        let area_weak = area.downgrade();
        slider.connect_value_changed(move |s| {
            let idx = (s.value().round() as usize).min(RADAR_MINUTES_AGO.len() - 1);
            frame.set(idx);
            if let Some(lbl) = time_weak.upgrade() {
                lbl.set_label(&radar_frame_label(base_now, idx, utc_offset_sec));
            }
            req();
            if let Some(a) = area_weak.upgrade() {
                a.queue_draw();
            }
        });
    }

    let timer_id: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    {
        let playing = playing.clone();
        let frame = frame.clone();
        let slider_weak = slider.downgrade();
        let timer_id = timer_id.clone();
        play_btn.connect_clicked(move |btn| {
            if playing.get() {
                playing.set(false);
                btn.set_icon_name("media-playback-start-symbolic");
                if let Some(id) = timer_id.borrow_mut().take() {
                    id.remove();
                }
            } else {
                playing.set(true);
                btn.set_icon_name("media-playback-pause-symbolic");
                let frame = frame.clone();
                let slider_weak = slider_weak.clone();
                let id = glib::timeout_add_local(std::time::Duration::from_millis(650), move || {
                    let Some(s) = slider_weak.upgrade() else {
                        return glib::ControlFlow::Break;
                    };
                    let next = (frame.get() + 1) % RADAR_MINUTES_AGO.len();
                    s.set_value(next as f64);
                    glib::ControlFlow::Continue
                });
                *timer_id.borrow_mut() = Some(id);
            }
        });
    }

    // Break all channels/timers cleanly on close (#15)
    dialog.connect_closed({
        let timer_id = timer_id.clone();
        let tx = tx.clone();
        let surfaces = surfaces.clone();
        move |_| {
            tx.close();
            if let Some(id) = timer_id.borrow_mut().take() {
                id.remove();
            }
            surfaces.borrow_mut().clear();
        }
    });

    let controls = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .css_classes(["radar-controls"])
        .build();
    controls.append(&play_btn);
    controls.append(&slider);
    controls.append(&time_label);

    let footer = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .margin_start(14)
        .margin_end(14)
        .margin_bottom(10)
        .build();
    let credit = gtk::Label::builder()
        .label("Radar: IEM NEXRAD · Map © OpenStreetMap contributors © CARTO")
        .css_classes(["meta-label"])
        .xalign(0.0)
        .wrap(true)
        .build();
    footer.append(&status_label);
    footer.append(&credit);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&area);
    body.append(&controls);
    body.append(&footer);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    request_visible_tiles();
    dialog.present(Some(parent));
}

fn decode_png_to_surface(bytes: Vec<u8>) -> Option<cairo::ImageSurface> {
    let gbytes = glib::Bytes::from_owned(bytes);
    let tex = gdk::Texture::from_bytes(&gbytes).ok()?;
    let w = tex.width();
    let h = tex.height();
    if w <= 0 || h <= 0 {
        return None;
    }
    let stride = w * 4;
    let mut buf = vec![0u8; (stride * h) as usize];
    tex.download(&mut buf, stride as usize);
    cairo::ImageSurface::create_for_data(buf, cairo::Format::ARgb32, w, h, stride).ok()
}
