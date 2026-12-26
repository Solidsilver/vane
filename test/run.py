"""Runs Vane inside headless phoc across Spokane scenarios (phone + wide desktop + sheets)."""
import os, pathlib, subprocess, sys, time

LOOK = pathlib.Path("/look")
bad = []

def shot(name, scene="snow", dark=True, span="12h", lane="precip", sheet="", scrub=None, width=None, height=None, layer="", tap=""):
    env = dict(
        os.environ,
        WEATHER_FONTS="/fonts",
        WEATHER_LOOK_SCENE=scene,
        WEATHER_LOOK_SPAN=span,
        WEATHER_LOOK_LANE=lane,
        ADW_DEBUG_COLOR_SCHEME="prefer-dark" if dark else "default",
    )
    if sheet:
        env["WEATHER_LOOK_SHEET"] = sheet
    if layer:
        env["WEATHER_LOOK_LAYER"] = layer
    if tap:
        env["WEATHER_LOOK_TAP"] = tap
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
    shot("spokane-map-wide", sheet="map", layer="radar", width=1200, height=760, tap="46.95,-117.9")
    shot("spokane-map-wide-light", sheet="map", layer="wind", dark=False, width=1200, height=760)
    print("FAILED: " + ", ".join(bad) if bad else "PASSED")
    sys.exit()

shot("spokane-snow-dark", scene="snow", dark=True, span="12h", lane="precip")
shot("spokane-snow-light", scene="snow", dark=False, span="12h", lane="precip")
shot("spokane-scrubbed", scene="snow", dark=True, span="12h", lane="precip", scrub=4)
shot("spokane-2d-dark", scene="snow", dark=True, span="2d", lane="precip")
shot("spokane-10d-dark", scene="snow", dark=True, span="10d", lane="precip")
shot("spokane-smoke-aqi", scene="smoke", dark=True, span="12h", lane="aqi")
shot("spokane-storm-wind", scene="storm", dark=True, span="12h", lane="wind")
shot("spokane-offline", scene="offline", dark=True, span="12h", lane="precip")
shot("missoula-uncached", scene="uncached", dark=True)
shot("spokane-places-sheet", scene="snow", dark=True, sheet="places")
shot("spokane-places-light", scene="snow", dark=False, sheet="places")
shot("spokane-alert-sheet", scene="snow", dark=True, sheet="alert")

# The map: every layer, both themes, a tapped point, and a tapped warning
shot("spokane-map-radar", sheet="map", layer="radar")
shot("spokane-map-radar-light", sheet="map", layer="radar", dark=False)
shot("spokane-map-satellite", sheet="map", layer="satellite")
shot("spokane-map-satellite-light", sheet="map", layer="satellite", dark=False)
shot("spokane-map-smoke", sheet="map", layer="smoke")
shot("spokane-map-smoke-light", sheet="map", layer="smoke", dark=False)
shot("spokane-map-wind", sheet="map", layer="wind")
shot("spokane-map-wind-light", sheet="map", layer="wind", dark=False)
shot("spokane-map-point", sheet="map", layer="radar", tap="46.95,-117.9")
shot("spokane-map-alert", sheet="map", layer="radar", tap="46.9,-118.8")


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
