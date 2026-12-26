"""Runs linux-weather inside headless phoc across Spokane scenarios (phone + wide desktop + sheets)."""
import os, pathlib, subprocess, time

LOOK = pathlib.Path("/look")
bad = []

def shot(name, scene="snow", dark=True, span="12h", lane="precip", sheet="", scrub=None, width=None, height=None):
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
    if scrub is not None:
        env["WEATHER_LOOK_SCRUB"] = str(scrub)
    if width:
        env["WEATHER_LOOK_WIDTH"] = str(width)
    if height:
        env["WEATHER_LOOK_HEIGHT"] = str(height)

    app = subprocess.Popen(["/tmp/linux-weather"], env=env, stderr=subprocess.PIPE, text=True)
    time.sleep(2.0)
    if app.poll() is not None:
        bad.append(f"{name}: exited early ({app.returncode})")
    subprocess.run(["grim", str(LOOK / f"{name}.png")], check=True)
    app.terminate()
    err = app.communicate()[1]
    errors = [l for l in err.splitlines() if l and "MESA" not in l and "libEGL" not in l and "portal" not in l]
    print(f"{name}: ok" if not errors else f"{name}:\n  " + "\n  ".join(errors), flush=True)
    if any("CRITICAL" in l or "panicked" in l or "WARNING" in l for l in errors):
        bad.append(name)

shot("spokane-snow-dark", scene="snow", dark=True, span="12h", lane="precip")
shot("spokane-snow-light", scene="snow", dark=False, span="12h", lane="precip")
shot("spokane-scrubbed", scene="snow", dark=True, span="12h", lane="precip", scrub=4)
shot("spokane-2d-dark", scene="snow", dark=True, span="2d", lane="precip")
shot("spokane-10d-dark", scene="snow", dark=True, span="10d", lane="precip")
shot("spokane-smoke-aqi", scene="smoke", dark=True, span="12h", lane="aqi")
shot("spokane-storm-wind", scene="storm", dark=True, span="12h", lane="wind")
shot("spokane-offline", scene="offline", dark=True, span="12h", lane="precip")
shot("spokane-places-sheet", scene="snow", dark=True, sheet="places")
shot("spokane-places-light", scene="snow", dark=False, sheet="places")
shot("spokane-alert-sheet", scene="snow", dark=True, sheet="alert")

print("FAILED: " + ", ".join(bad) if bad else "PASSED")
