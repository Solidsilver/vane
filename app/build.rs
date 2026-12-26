fn main() {
    glib_build_tools::compile_resources(&["data"], "data/weather.gresource.xml", "weather.gresource");
}
