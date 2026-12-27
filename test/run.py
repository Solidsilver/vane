"""Runs Vane inside headless phoc across Spokane scenarios (phone + wide desktop + sheets)."""
import os, pathlib, subprocess, sys, time

LOOK = pathlib.Path("/look")
bad = []

def shot(name, scene="snow", dark=True, span="12h", lane="precip", sheet="", scrub=None, width=None, height=None, layer="", tap="", step=None, gusts=False, menu=False, details=False, clock="24"):
    env = dict(
        os.environ,
        WEATHER_FONTS="/fonts",
        WEATHER_LOOK_SCENE=scene,
        WEATHER_LOOK_SPAN=span,
        WEATHER_LOOK_LANE=lane,
        ADW_DEBUG_COLOR_SCHEME="prefer-dark" if dark else "default",
    )
    env["WEATHER_LOOK_CLOCK"] = clock
    if sheet:
        env["WEATHER_LOOK_SHEET"] = sheet
    if layer:
        env["WEATHER_LOOK_LAYER"] = layer
    if tap:
        env["WEATHER_LOOK_TAP"] = tap
    if step is not None:
        env["WEATHER_LOOK_STEP"] = str(step)
    if menu:
        env["WEATHER_LOOK_MENU"] = "1"
    if details:
        env["WEATHER_LOOK_OPEN"] = "1"
    if gusts:
        env["WEATHER_LOOK_GUSTS"] = "1"
    if scrub is not None:
        env["WEATHER_LOOK_SCRUB"] = str(scrub)
    if width:
        env["WEATHER_LOOK_WIDTH"] = str(width)
    if height:
        env["WEATHER_LOOK_HEIGHT"] = str(height)

    app = subprocess.Popen(["/tmp/vane"], env=env, stderr=subprocess.PIPE, text=True)
    time.sleep(3.0 if sheet == "map" else 2.0)
    if app.poll() is not None:
        bad.append(f"{name}: exited early ({app.returncode})")
    subprocess.run(["grim", str(LOOK / f"{name}.png")], check=True)
    app.terminate()
    err = app.communicate()[1]
    errors = [l for l in err.splitlines() if l and "MESA" not in l and "libEGL" not in l and "portal" not in l]
    print(f"{name}: ok" if not errors else f"{name}:\n  " + "\n  ".join(errors), flush=True)
    if any("CRITICAL" in l or "panicked" in l or "WARNING" in l for l in errors):
        bad.append(name)

if "wide" in sys.argv:
    # A desktop-sized window, run by its own compositor
    shot("spokane-map-wide", sheet="map", layer="precip", width=1200, height=760, tap="46.95,-117.9")
    shot("spokane-map-wide-light", sheet="map", layer="speed", gusts=True, dark=False, width=1200, height=760)
    shot("spokane-12-hour-wide", clock="12", width=1200, height=760)
    print("FAILED: " + ", ".join(bad) if bad else "PASSED")
    sys.exit()

shot("spokane-snow-dark", scene="snow", dark=True, span="12h", lane="precip")
shot("spokane-snow-light", scene="snow", dark=False, span="12h", lane="precip")
shot("spokane-scrubbed", scene="snow", dark=True, span="12h", lane="precip", scrub=4)
shot("spokane-2d-dark", scene="snow", dark=True, span="2d", lane="precip")
shot("spokane-10d-dark", scene="snow", dark=True, span="10d", lane="precip")
shot("spokane-12-hour", clock="12")
shot("spokane-12-hour-2d", span="2d", clock="12")
shot("spokane-12-hour-map", sheet="map", layer="smoke", clock="12")
shot("spokane-12-hour-alert", sheet="alert", clock="12")
shot("spokane-smoke-aqi", scene="smoke", dark=True, span="12h", lane="aqi")
shot("spokane-storm-wind", scene="storm", dark=True, span="12h", lane="wind")
shot("spokane-offline", scene="offline", dark=True, span="12h", lane="precip")
shot("missoula-uncached", scene="uncached", dark=True)
shot("spokane-places-sheet", scene="snow", dark=True, sheet="places")
shot("spokane-places-light", scene="snow", dark=False, sheet="places")
shot("spokane-alert-sheet", scene="snow", dark=True, sheet="alert")

# The map: every color in both themes, past and future, a tapped point, and a tapped warning.
# Steps are 10 minutes up to 12 (now), then hours.
shot("spokane-map", sheet="map")
for dark, end in [(True, ""), (False, "-light")]:
    shot("spokane-map-precip" + end, sheet="map", layer="precip", dark=dark)
    shot("spokane-map-precip-later" + end, sheet="map", layer="precip", step=19, dark=dark)
    shot("spokane-map-clouds" + end, sheet="map", layer="clouds", dark=dark)
    shot("spokane-map-smoke" + end, sheet="map", layer="smoke", dark=dark)
    shot("spokane-map-smoke-later" + end, sheet="map", layer="smoke", step=16, dark=dark)
    shot("spokane-map-temp" + end, sheet="map", layer="temp", dark=dark)
    shot("spokane-map-speed" + end, sheet="map", layer="speed", step=21, gusts=True, dark=dark)
shot("spokane-map-clouds-later", sheet="map", layer="clouds", step=20)
shot("spokane-map-point", sheet="map", layer="precip", step=6, tap="46.95,-117.9")
shot("spokane-map-point-edge", sheet="map", layer="precip", tap="47.0,-115.6", dark=False)
shot("spokane-map-point-near", sheet="map", layer="temp", tap="47.55,-117.3")
shot("spokane-map-alert", sheet="map", layer="precip", tap="46.9,-118.8")
shot("spokane-map-alert-details", sheet="map", layer="precip", tap="46.9,-118.8", details=True)
shot("spokane-map-menu", sheet="map", layer="smoke", menu=True)
shot("spokane-map-menu-light", sheet="map", menu=True, dark=False)


def map_is_freed():
    """Opens the map, plays and zooms it, closes it, and expects every reference gone."""
    env = dict(os.environ, WEATHER_FONTS="/fonts", WEATHER_LOOK_SCENE="snow", WEATHER_LOOK_SHEET="map", WEATHER_LOOK_LEAK="1")
    app = subprocess.Popen(["/tmp/vane"], env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    time.sleep(4.0)
    app.terminate()
    freed = "map freed" in app.communicate()[0]
    print("map freed on close" if freed else "map leaked after close", flush=True)
    if not freed:
        bad.append("map leak")


map_is_freed()


def window_is_freed():
    """Closes the main window and expects its state gone before the app exits."""
    env = dict(os.environ, WEATHER_FONTS="/fonts", WEATHER_LOOK_SCENE="snow", WEATHER_LOOK_CLOSE="1")
    try:
        out = subprocess.run(["/tmp/vane"], env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, timeout=10).stdout
    except subprocess.TimeoutExpired:
        out = "did not exit"
    freed = "window freed" in out
    print("window freed on close" if freed else "window leaked after close", flush=True)
    if not freed:
        bad.append("window leak")


window_is_freed()

print("FAILED: " + ", ".join(bad) if bad else "PASSED")
