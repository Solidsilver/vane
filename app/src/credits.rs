//! Where the data comes from, with the links its licenses ask for.
use adw::prelude::*;

const SOURCES: [(&str, &str); 6] = [
    (
        "Forecast and air quality",
        "<a href=\"https://open-meteo.com/\">Open-Meteo.com</a> \
         (<a href=\"https://creativecommons.org/licenses/by/4.0/\">CC BY 4.0</a>), with air quality from \
         <a href=\"https://ads.atmosphere.copernicus.eu/\">CAMS</a>. Vane works out the ranges and averages \
         between points.",
    ),
    (
        "Alerts and measurements",
        "<a href=\"https://www.weather.gov/\">National Weather Service</a>",
    ),
    (
        "Radar and satellite",
        "NOAA, via <a href=\"https://mesonet.agron.iastate.edu/\">Iowa Environmental Mesonet</a>",
    ),
    (
        "Smoke",
        "<a href=\"https://www.ospo.noaa.gov/products/land/hms.html\">NOAA Hazard Mapping System</a>, \
         and <a href=\"https://ads.atmosphere.copernicus.eu/\">CAMS</a> for the hours ahead",
    ),
    (
        "Map",
        "<a href=\"https://www.naturalearthdata.com/\">Natural Earth</a> and US Census Bureau",
    ),
    (
        "Town names",
        "<a href=\"https://www.geonames.org/\">GeoNames</a> \
         (<a href=\"https://creativecommons.org/licenses/by/4.0/\">CC BY 4.0</a>, simplified)",
    ),
];

/// One source to a line, as a settings group.
pub fn group() -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Data and licenses")
        .css_classes(["credits"])
        .build();
    for (name, text) in SOURCES {
        let row = adw::ActionRow::builder()
            .title(name)
            .subtitle(text)
            .subtitle_lines(0)
            .build();
        group.add(&row);
    }
    group
}

pub fn present(parent: &impl IsA<gtk::Widget>) {
    let content = gtk::Box::builder().css_classes(["sheet-content"]).build();
    let group = group();
    group.set_title("");
    group.set_hexpand(true);
    content.append(&group);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&content)
        .vexpand(true)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let page = adw::ToolbarView::new();
    page.add_top_bar(&adw::HeaderBar::new());
    page.set_content(Some(&scroll));
    adw::Dialog::builder()
        .title("Data and licenses")
        .content_width(400)
        .child(&page)
        .build()
        .present(Some(parent));
}
