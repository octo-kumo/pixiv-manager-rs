#!/usr/bin/env bash
# Linux interaction check with disposable config, generated images and an isolated X server.
set -euo pipefail
cd "$(dirname "$0")/.."
binary="${1:-target/debug/pixiv-manager}"
test -x "$binary" || { echo "Build pixiv-manager or pass its path as the first argument" >&2; exit 1; }
for executable in xvfb-run xdotool python3 magick; do
    command -v "$executable" >/dev/null || { echo "Missing $executable" >&2; exit 1; }
done
mkdir -p target
report=$(mktemp -d "$PWD/target/gpui-smoke.XXXXXXXX")
echo "Screenshots and log in $report"
export PIXIV_MANAGER_CONFIG_DIR="$report/profile"
mkdir -p "$PIXIV_MANAGER_CONFIG_DIR"/{library,art}
cp pixiv-manager/tests/fixtures/bookmarks.json "$PIXIV_MANAGER_CONFIG_DIR/library/bookmarks.json"
python3 - <<'PY'
import json
import os
import pathlib
import subprocess

root = pathlib.Path(os.environ["PIXIV_MANAGER_CONFIG_DIR"])
gallery = root / "art"
(root / "config.toml").write_text(f'grid_size = 200\nblur_r18 = true\ngallery_path = {json.dumps(str(gallery))}\n')
bookmarks = root / "library/bookmarks.json"
fixture = json.loads(bookmarks.read_text())
works = fixture["illusts"]
# Exercise the blur using a synthetic gradient in the third column.
recent = sorted(works, key=lambda w: w["create_date"], reverse=True)
recent[2]["x_restrict"] = 1
recent[0]["user"]["comment"] = "Illustrations and sketches.<br />New work on Fridays."
# Give the isolated fixture both an exact phrase and a longer completion.
for work in works[::3]:
    work["tags"].append({"name": "blue hair"})
for work in works[1::5]:
    work["tags"].append({"name": "blue hair ribbon"})
bookmarks.write_text(json.dumps(fixture))
for n, work in enumerate(works):
    folder = gallery / str(work["id"])
    folder.mkdir()
    color = f"gradient:#{0x834dec + n*42117:06x}-#{0x234572 + n*432319:06x}"
    subprocess.run(["magick", "-size", "480x600", color, str(folder / "0.jpg")], check=True)
PY

unset WAYLAND_DISPLAY
xvfb-run -a -s "-screen 0 2240x1640x24" bash -seu -- "$binary" "$report" <<'XSERVER'
report=$2
"$1" >"$report/app.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
timeout 30 xdotool search --sync --onlyvisible --name "Pixiv Manager" windowmove 0 0 windowsize 1120 820 windowfocus
capture() {
    sleep "${2:-0.6}"
    kill -0 "$pid"
    magick import -window root -crop 1120x820+0+0 +repage "$report/$1.png"
}
capture startup 2
xdotool mousemove 84 111 click 1
capture gallery 1
# The third gradient has no horizontal detail. Its last column must
# sample the same blurred image as the interior, even next to a bright tile.
test "$(magick "$report/gallery.png" -crop 1x65+885+95 +repage -format '%#' info:)" = \
    "$(magick "$report/gallery.png" -crop 1x65+872+95 +repage -format '%#' info:)"
xdotool mousemove 215 282 click 1
capture artist 1
xdotool mousemove 1040 127 click 1
capture artist-about
test "$(magick "$report/artist.png" -crop 250x45+191+162 +repage -format '%#' info:)" != \
    "$(magick "$report/artist-about.png" -crop 250x45+191+162 +repage -format '%#' info:)"
xdotool mousemove 84 111 click 1
sleep .6
xdotool key F3
capture diagnostics
xdotool key F3
xdotool mousemove 85 338 click 1
capture pixiv
xdotool key Escape
sleep .3
xdotool mousemove 360 220
capture hover 1
xdotool mousemove 350 282
capture caption
# Hovering anywhere on the tile reveals dimensions and ID without a panel.
# The generated image stays below the white-text threshold at every offset.
caption_pixels() {
    magick "$report/$1.png" -crop 210x32+194+214 +repage -colorspace Gray -threshold 90% -format '%[fx:maxima]' info:
}
# F3 leaves the first tile still and adds diagnostics in the far corner.
test "$(caption_pixels gallery)" = "$(caption_pixels diagnostics)"
test "$(caption_pixels gallery)" = 0
# The first title is already visible without hover.
test "$(magick "$report/gallery.png" -crop 150x16+190+255 +repage -colorspace Gray -threshold 85% -format '%[fx:maxima]' info:)" = 1
test "$(caption_pixels hover)" = 1
test "$(caption_pixels caption)" = 1
xdotool mousemove 365 105
capture hover-top 1
test "$(caption_pixels hover-top)" = 1
for frame in hover hover-top; do
    magick "$report/$frame.png" -crop 80x42+292+103 +repage "$report/$frame-crop.png"
done
# A synthetic gradient shifts inside the clipped tile as the mouse moves.
pixels() {
    magick "$report/$1.png" -crop "$2" +repage -format '%#' info:
}
test "$(pixels gallery 190x150+896+592)" != "$(pixels diagnostics 190x150+896+592)"
test "$(pixels gallery 190x150+212+90)" = "$(pixels diagnostics 190x150+212+90)"
test "$(pixels pixiv 190x150+448+185)" != "$(pixels gallery 190x150+448+185)"
if [[ $(pixels hover-crop 80x42+0+0) == "$(pixels hover-top-crop 80x42+0+0)" ]]; then
    echo "No parallax movement in the first tile" >&2
    exit 1
fi
# Compare the same patch of the second tile before and after a wheel notch.
# Its on-screen position moves by half a row (117 px). The scroll crop must also change.
xdotool mousemove 900 175 click 5
capture scrolled 1
test "$(pixels gallery 60x32+478+202)" != "$(pixels scrolled 60x32+478+85)"
xdotool click 5
capture aligned 1
# Two notches place the second row's provider icon at the top of the grid.
badge() {
    magick "$report/$1.png" -crop "20x23+190+$2" +repage -colorspace Gray -threshold 85% -format '%#' info:
}
test "$(badge gallery 299)" = "$(badge aligned 65)"
xdotool click --repeat 2 --delay 80 4
sleep .8
xdotool mousemove 940 30 click 1
capture filters
xdotool key Escape
xdotool mousemove 29 29 click 1
capture collapsed
xdotool mousemove 29 29 click 1
sleep .3
xdotool mousemove 500 30 click 1 type --delay 35 "blue hair"
capture phrase
xdotool key Tab
capture completed
# The left edge of a pill has a blue outline, clear of the end caret.
test "$(pixels phrase 5x16+381+22)" != "$(pixels completed 5x16+381+22)"
xdotool key ctrl+a BackSpace
xdotool type "#"
capture suggestions
xdotool key Return
capture pill
xdotool mousemove 300 204 click 1
capture viewer 1
xdotool mousemove 1038 242 click 1
capture tag-menu
test "$(pixels tag-menu 125x120+955+277)" != "$(pixels viewer 125x120+955+277)"
xdotool mousemove 780 410 click 1
sleep .4
# The image should fit without a scroll container. Zoom around the pointer,
# reset, and check that the same area returns to its exact original position.
xdotool mousemove 330 260 click 4
capture zoom
xdotool key 0
capture fit
test "$(pixels viewer 100x64+290+156)" != "$(pixels zoom 100x64+290+156)"
test "$(pixels viewer 100x64+290+156)" = "$(pixels fit 100x64+290+156)"
# Zoomed images have a movable map in the bottom left.
test "$(pixels zoom 36x60+18+697)" != "$(pixels fit 36x60+18+697)"
xdotool mousemove 1093 126 click 1
capture rotation 1
test -f "$PIXIV_MANAGER_CONFIG_DIR/library/viewer_transforms.store/current"
xdotool mousemove 1093 126 click 1
sleep .4
xdotool key Escape
xdotool mousemove 0 0
capture returned 1
# The left edge is identical after closing a mouse-opened tile.
test "$(pixels returned 2x64+184+118)" = "$(pixels pill 2x64+184+118)"
xdotool mousemove 88 752 click 1
capture settings
xdotool mousemove 1014 80 click 1
capture choices
xdotool mousemove 690 80 click 1
sleep .3
xdotool mousemove 88 258 click 1
capture downloads
xdotool mousemove 987 135 click 1 key ctrl+a type "11"
capture concurrency
grep -q '^download_concurrency = 11$' "$PIXIV_MANAGER_CONFIG_DIR/config.toml"
xdotool key Escape
sleep .4
xdotool mousemove 518 30 click 1 key ctrl+a ctrl+c BackSpace
capture removed
xdotool key ctrl+v
capture paste
xdotool key ctrl+z
capture undo
# Compare the tag text and background, away from the flashing caret.
pill=$(pixels pill 38x14+386+22)
test "$pill" = "$(pixels paste 38x14+386+22)"
test "$pill" != "$(pixels removed 38x14+386+22)"
test "$(pixels removed 38x14+386+22)" = "$(pixels undo 38x14+386+22)"
xdotool key ctrl+a
xdotool type --delay 15 'views:>1000 order:date'
capture syntax
xdotool key ctrl+a BackSpace
xdotool mousemove 83 222 click 1
capture signed-out
xdotool mousemove 1096 30 click 1
sleep .4
xdotool mousemove 1082 105 click 1
capture density 1
grep -q '^grid_size = 225$' "$PIXIV_MANAGER_CONFIG_DIR/config.toml"
test -f "$PIXIV_MANAGER_CONFIG_DIR/library/bookmarks.store/current"
! grep -q 'panicked at' "$report/app.log"
XSERVER

# Optional repeatable scrolling workload against the same disposable profile.
if [[ ${PIXIV_MANAGER_SMOKE_FPS:-0} == 1 ]]; then
    command -v openbox >/dev/null
    export RUST_LOG='pixiv_manager=info,gpui_renderer_wgpu=info'
    for dimensions in '930 680' '1120 820'; do
        xvfb-run -a -s "-screen 0 1440x1024x24" bash -seu -- "$binary" "$report" $dimensions <<'FRAMES'
log="$2/frames-$3.log"
openbox >"$2/openbox.log" 2>&1 &
wm=$!
sleep .4
"$1" >"$log" 2>&1 &
pid=$!
trap 'kill "$pid" "$wm" 2>/dev/null || true' EXIT
timeout 20 xdotool search --sync --onlyvisible --name "Pixiv Manager" windowmove 0 0 windowsize "$3" "$4" windowactivate --sync
sleep 2
xdotool mousemove 84 111 click 1
sleep 1
xdotool mousemove 360 265 key F3
for i in {1..50}; do
    xdotool click --repeat 5 --delay 18 5
    xdotool mousemove_relative -- 140 0
    xdotool click --repeat 5 --delay 18 4
    xdotool mousemove_relative -- -140 0
done
grep 'Gallery frame sample' "$log"
FRAMES
    done
fi
