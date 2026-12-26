# Desktop and library guide

```sh
cargo run --release --locked -p pixiv-manager --bin pixiv-manager
cargo run --locked -p pixiv-manager --bin pixiv-manager-cli -- library --verify --count
cargo run --locked -p pixiv-manager --bin pixiv-manager-cli -- library --scope combined --json 'is:downloaded views:>1000 order:bookmarks'
```

For a disposable profile, set `PIXIV_MANAGER_CONFIG_DIR` to a new private
directory and set `gallery_path` in its configuration using the CLI. This
override redirects application data and caches. The artwork directory is
independent. Downloads still write to the configured gallery. Browsing and
indexing scan the gallery without moving artwork.

## Using the desktop

The desktop opens **Twitter** on the For You timeline. Without a cookie file,
the Twitter tab shows a setup message. The local library remains available.
**Bookmarks** combines all three providers, most recently bookmarked first.
**Extra** shows only unbookmarked works stored in the artwork folder.
The CLI also supports `--scope downloads` for all downloaded works and
`--scope combined` for the full library.
Use Settings → Accounts to sign in to Pixiv, choose
exported cookie files, check the Bilibili session and re-read all Pixiv
bookmarks or Twitter likes. Bookmarking or following through the viewer can change a
provider account. The offline library command does not need credentials.

Type a phrase such as `blue hair` in the search field. Use ↑ and ↓ to
choose a suggestion, then Tab or Enter to turn the phrase into a tag.
Escape dismisses suggestions and leaves your words intact. Counts come
from the catalog. Dictionary suggestions can appear before you have
matching artwork. Type `#` to browse popular tags. Use `-#` for exclusions and `~#` for
alternatives. Double-click a pill to edit or click its × to remove it.
Try `provider:sky`, `translation:sky`, `auto:blue_hair`, `character:name`
or `correction:sky` for source-specific matches.

### Syncing bookmarks

**Sync** in the Bookmarks toolbar imports new Pixiv bookmarks and Twitter
likes, then downloads every bookmark that lacks originals in the artwork
folder, including works with only some of their pages. If one provider is
signed out or offline, the other still syncs. A sync reads each list from the
top and stops where the previous one began, then continues an interrupted
import. If no previous sync was recorded, it stops at the first page whose
works are all in the library. It never removes works that you unbookmarked on
the site.

**Read all bookmarks** and **Read all likes** in Settings → Accounts check the
complete list. Use them if older works are missing. To avoid a lockout, they
read one page per second from Pixiv and one every two seconds from Twitter, so
a list of 16,000 likes takes about half an hour or more. If a site limits
requests, the sync stops and the next one continues from the same page.

### Searching bookmarks

In Smart mode, words and selected tags rank results. For example,
`#blue_hair #hat views:>=500 -#glasses` puts works with both tags first.
Partial and related matches follow. The view threshold and exclusion
apply throughout. Use `+#hat` to require a tag or switch to Strict for
exact matches throughout. An explicit `order:` overrides relevance.

Less common terms carry more weight. The search counts a tag and its
translation once, takes prediction confidence and manual corrections
into account, and learns relationships from tags that occur together
more often than expected. A pair on separate pages does not count.
Local keyword and image models add similarity evidence when available.
The best matching page represents each work. The same ranking is available
with the CLI library command in Smart mode and Bookmarks scope.

### Optional image search

Smart ranking of library metadata works offline without a model download.
For visual similarity and text-to-image queries, install **Compact** and
the **CPU** runtime in Settings → Models, then run **Index library**.
New profiles use Compact with the separate taggers disabled. Existing
profiles can select Compact under Settings → Indexing and turn off Haruka,
PixAI, CCIP and keyword vectors to use just this encoder. Changing the
encoder requires indexing its vectors. The full Base and Large models
remain available. Quantization can change rankings.

The two INT8 graphs and tokenizer total 412,354,647 bytes. The Linux CPU
runtime adds 17,244,912 bytes. From the CLI, the equivalent for a fresh
profile is

```sh
pixiv-manager-cli local install cpu compact
pixiv-manager-cli local index
pixiv-manager-cli local search "a red sunset"
```

### Searching Pixiv

**Pixiv search** opens a separate online form. Sign in to Pixiv first.
The local search bar never triggers Pixiv suggestions. In the online form,
typing a tag requests suggestions from Pixiv after a short pause. Choose
a suggestion or use ↑, ↓ and Tab. The form displays translations and sends
the original tag. Use **Exclude** for unwanted tags, **All** or **Any**
to combine included tags, and × to remove a selection. Press Enter to
submit. You can also type expressions such as `sky (clouds OR stars) -rain`.

Choose partial tags, exact tags or title and caption, then set the date
range, AI visibility, translated matches, keyword matching and sort.
Popular sorting requires Pixiv Premium. Shape, minimum bookmarks and
resolution apply locally to loaded pages. Edit these in the gallery bar
and use Feed loading to request more pages if needed. **Artwork ID**
accepts an ID or artwork link. **Author** accepts a name, ID or profile
link. Select a name from the results to browse that artist’s works.

### Gallery

Titles are visible by default. Settings → Gallery controls which rows
appear. Hover anywhere on a tile for dimensions, date and ID. Provider badges
appear in mixed libraries. Click the artist’s name to open their feed. Shift-click adds
a bookmark and downloads missing artwork. A second Shift-click keeps
the bookmark. Ctrl-click toggles selection and Ctrl+Shift-click extends
a range. Use ⌘ on macOS. The grid icon adjusts tile size.

The gallery shows recent bookmarks while the full library scan runs.
A wheel notch moves half a row. Two line up the next row with the top
edge, which briefly lights up in the colours of the tiles. Trackpads
retain pixel scrolling. Page Up and Page Down move one screen of tiles.

Online feeds request more work when two rows or fewer remain below the
viewport, including when the first page fits on screen. The double down
arrow opens **Feed loading**, where you can switch off **Load near the
end** or request a page manually. If three consecutive pages add no
matches, automatic loading pauses and the next page remains available.
**Load all** fetches continuously regardless of viewport position. Use
**Stop** to finish the current request and pause. You can also select
continuous loading when submitting a Pixiv search. Empty pages, duplicate
pages and repeated cursors stop pagination. New pages use your current
filters and sort order.

Click an artist to see their profile and artwork. **About** expands
their biography and website when available. If the provider is
unavailable, the artist page can show works from the local library.
Click a tag in the viewer to search the current gallery, Bookmarks or
Extra, filter another feed, copy the tag or open a prefilled Pixiv search.
Review the online query before submitting it.

Click a tile to fit the original image in the viewer. Zoom with the mouse
wheel or double-click. Drag the image or the rectangle on the bottom-left
map to pan. Click the map to jump to a location. Press 0 to fit again.

| In the viewer | Shortcut |
| --- | --- |
| Previous or next page | ← or →, Page Up or Page Down |
| First or last page | Home or End |
| Previous or next artwork | Ctrl+← or Ctrl+→ |
| Back or forward through viewed works | Alt+← or Alt+→ |
| Toggle details or fullscreen | I or F |
| Show shortcuts or close the viewer | F1 or Escape |

Use ⌘ in place of Ctrl on macOS. For multi-page works, you can also type
a page number into the floating selector and press Enter. The viewer keeps
recent online pages in compressed form and releases their decoded pixels
as you move on. Originals on disk count toward the image cache budget.
Adjust the number of upcoming pages under Settings → Viewer.

On Twitter posts the floating tools combine images side by side or
vertically, rotate a page or combined image, and reset all edits.
**Combine** marks a likely split. Click the active combine icon again to
undo the merge. The app remembers edits without modifying downloaded files.
Click a palette swatch to copy its hex value.

Comments appear
below the artwork details. The sparkles icon opens indexed predictions
and individual corrections. Use Settings to select input
quality, install or verify packs, load an image model, index downloads,
check storage, verify library generations or clear generated previews.

The sliders icon opens filters. Under Matching, choose Smart, Strict or
Partial and select which tag sources to search. The Pixiv and Ranking
tabs hold online options. The clock opens recent and saved searches.
Use the star to save or unsave the current query. The sort menu lets you
change direction, drag rules into priority order or switch to relevance.
Bookmarks defaults to **Recently bookmarked** (`order:added`), the order in
which works were bookmarked; choose **Newest** (`order:date`) for creation
date. Pixiv and Twitter supply that order but no
timestamps. A sync therefore arranges each provider's works in that
provider's order, and works bookmarked in the app go first. A work
bookmarked on the site goes directly after the newer work that the provider
lists before it, or first if there is none. Its place among other providers'
works is approximate. Libraries saved by earlier versions can be out of order.
**Read all** in Settings → Accounts reorders them, unless it is continuing an
interrupted import. In that case, run it again afterwards.
Filters and explicit sorts edit the same expressions you type.
For example, enter `views:>1000 is:downloaded order:bookmarks`. The editor
underlines keywords, comparisons, values, sorts and errors in different
colours. The downloads section lets you queue missing works, change
priorities, retry failures and cancel pending jobs. Type a value from 1 to
12 in **Concurrent downloads**. Progress appears along the top edge of
each downloading tile. F3 toggles a floating overlay with a frame-time
chart, memory, gallery, cache, download and index statistics.

On Linux with glibc, the desktop asks the allocator to return unused memory
every 20 seconds and after automatic indexing. Allow a full interval after
a job finishes when checking memory in F3. The active library and loaded
models still use RAM. To unload a resident image model, choose **Unload**
next to it under Settings → Models.

## Data and recovery

- Both binaries import bookmark libraries, pagination state, the queue
  including failures, palettes, viewer transformations and manual edits into
  versioned stores. The importer recognizes standalone early bookmark arrays.
  Migration is locked across processes. It checks available space, stages
  and reopens the first generation and compares its IDs and ordering. On
  restart, completed stores are skipped. Settings shows source and destination
  sizes for the current migration. Retained sources still occupy disk space.
- The current and previous manifests reference checksummed postcard blocks
  compressed with Zstandard. A damaged current generation can fall back to
  the previous one on read. To avoid overwriting newer data, reload when a
  save reports a conflicting generation.
- Run `library --verify` to check durable collections. **Optimize storage**
  verifies and snapshots collections and removes obsolete blocks. **Recover
  damaged collections** can restore shared blocks and manifests from verified
  copies. It backs up malformed settings before resetting them. Keep a
  separate backup of the full profile. If no intact copy exists, stop writers
  and restore that backup. Verification excludes model weights and caches.
- Metadata and comments import on demand. Existing model receipts and
  character references stay in their supported locations. The first bookmark
  import materializes the collection in memory. Later saves scan it for
  changes. Progress and restart are per collection.
- The persistent image budget defaults to 8 GiB. Generated lossless WebP
  previews use a separate 1 GiB budget with content lookup and segments up
  to 8 MiB. Original artwork and user edits are outside both budgets.
  Provider images still use individual URL-keyed files. Older loose previews
  remain readable. The storage panel reports cache and library sizes.
- `local --quality fast index` and `local --quality balanced index` use
  uncropped 512 and 1024 pixel previews. Use `local --quality original index`
  for original pixels. Missing remote previews require an explicit fetch.
  Indexing reuses compatible predictions, including after a restart.

## Verification

Run the formatting, lint, test and build commands in the README. On Linux,
`scripts/smoke-gpui.sh target/release/pixiv-manager` uses Xvfb, xdotool,
Python 3 and ImageMagick 7. It creates isolated artwork and config, exercises
multi-word completion, wheel zoom and fit, the viewer and settings, and checks
persisted rotation, download concurrency and density. The same run checks
that titles remain visible, two wheel notches align the next row, the
blur covers the last pixel column, and the artist details and tag menu open.
The screenshots remain in the printed directory. The run checks the
pixel changes from mouse and scroll parallax on synthetic gradients and compares the pill
before and after clipboard paste and undo. The GPUI test suite covers
keyboard navigation, IME, selection, layout, caching and viewport math. The
legacy renderer suite is available through `scripts/test-before-rewrite.sh`
in a checkout with the historical commit and cached dependencies. There
is no one-to-one mapping of all earlier GUI tests.

The workspace passed 360 offline tests on Linux with seven opt-in
tests skipped. Earlier platform checks included a Windows MSVC cross-build
and 330 passing Windows GNU tests under Wine. The native Windows and macOS CI jobs still need to
run for this revision. Live provider checks cover read-only Twitter and
Bilibili endpoints. Pixiv login was excluded.

## Measurements

The x86-64 Linux release executables measured 26,286,744 bytes for the
desktop and 9,668,488 bytes for the CLI on a native glibc 2.43 build.
Release builds use size optimization and whole-program LTO, with speed
optimization for JPEG decoding and image resizing. Linux x86-64 GNU
release builds omit unwind tables for the abort-on-panic profile, which
limits crash backtraces. Use the profiling profile for stack traces.
Native builds on glibc 2.36 and above also use ELF relative relocation
tables (RELR) and require a compatible loader. These sizes are for the
executables themselves, without compression.

See [Desktop performance and scaling](performance.md) for search, redraw,
queue and memory measurements with synthetic data.

### Earlier library and indexing benchmarks

```sh
cargo test --locked --offline -p pixiv-manager --test library_workload --config 'profile.test.opt-level=3' -- --ignored --nocapture
```

On 100,000 synthetic works, the original pretty JSON occupied 108,024,967
bytes. The compressed store occupied 2,386,492 bytes. One append published
64,137 bytes in 310 ms. These are logical payload and manifest counts.
They exclude retained originals, filesystem overhead and physical write
amplification. The synthetic records have high redundancy.
The migrated active store was 97.8% smaller. Appending one work wrote
99.94% less than replacing the JSON. Saving still walks the collection
and can take hundreds of milliseconds. The UI schedules this on a worker.

Median cached metadata filtering took 1.66 ms with the prior filter and
1.95 ms with unified search. Both returned identical ordered IDs. Cached
tag suggestions took 0.15 ms. Timings exclude loading, UI and neural encoding.

On an RTX 5060 Ti 16 GB and i5-14600KF, the release CLI indexed 512
copied JPEGs with SigLIP Base on CUDA at original quality. The baseline
at `4e59c11` included the ONNX initialization fix. The final release comparison took
82.99 s before and 18.10 s after, a 4.59× improvement. The same sample in
an earlier run took 54.01 s and 10.09 s (5.36×). A repeat run with
compatible checkpoints took 0.028 s. This includes batched preparation,
inference and persistence. The isolated GPU model run improved from 173
images/s at batch 1 to 225 at batch 16. Model-only speedup was 1.30×.
The result varies with batch size and machine load. Fixed and dynamic
ONNX fixtures were checked on CPU and cosine agreement was checked on CUDA.

Use `scripts/compare-indexing.py --help` for the release comparison. It
requires CUDA, an installed Base pack, a compatible ONNX Runtime library
on `ORT_DYLIB_PATH`, and enough temporary space for two copies of the pack
and a sample of the artwork. It chooses a repeatable sample of 512 first-page
JPEGs under 6 MB, assigns temporary work IDs, and runs each CLI twice. The
original gallery and model files are read only.

For frame measurements set `PIXIV_MANAGER_SMOKE_FPS=1` when running the smoke
script. Install Openbox in addition to its normal dependencies. The script
uses a dedicated X server, moves the mouse across generated tiles, sends
wheel events in both directions, and records the renderer and rolling
120-frame measurements. These count gallery renders in GPUI. Display
presentation latency and physical monitor refresh are outside this test.

The earlier 930×680 build sampled 61–63.5 FPS. Under concurrent host load,
the final release measured 20.1–26.8 FPS at 930×680 and 24.0–26.1 at
1120×820. Repeating with the application and X server pinned to performance
cores gave 38.9–42.5 FPS and 36.2–39.4 FPS respectively. A narrower affinity
at 930×680 yielded 41.7–49.6 FPS. One further unpinned run showed
28.2–29.2 and 29.0–38.1 FPS while CPU contention persisted. These figures do not establish sustained
60 FPS. The earlier and final runs had different levels of CPU contention.

## Updates

Release builds for Linux and Windows ask GitHub for the latest release at
startup and every 12 hours. The request contains no account data. When a newer
version exists, the gallery offers **Update now**, **Later** (until the next
launch) and **Skip version**. An update downloads the archive, compares it with
the SHA-256 that GitHub publishes, and starts the new CLI once to confirm that
it runs on this system. Only then does it replace the desktop program and the
CLI beside it. If a step fails, the installed version stays in place. The new
version runs after **Restart now** or at the next launch.

The checksum detects a damaged download. Releases are not signed, so an update
is as trustworthy as the GitHub account that publishes it. The program folder
must be writable. Builds inside a Cargo `target` directory never update
themselves. Settings → Advanced → Updates has a manual check and turns off the
automatic one.

## Remaining verification

- Native Windows and macOS runners must verify the OS-specific GUI and builds.
  Cross-compiling macOS on this Linux machine stopped at the missing Apple SDK
  and compiler support. Windows MSVC builds linked with missing debug-symbol
  warnings. The Windows CLI started under Wine and verified an empty profile.
- The read-only test never attempts Pixiv sign-in by default. The live run
  checked two Twitter timeline pages, two likes pages, two Bilibili feed
  pages, comments and Bilibili renewal status. Offline tests also cover the
  renewal-due, current, missing-status and expired-login cases.
- A copied five-bookmark profile retained the source IDs and order. The CLI
  marks all five as bookmarked in search output. The gallery scan found
  16,439 unique downloaded works, 16,444 combined works and 20,116 pages.
  A second dimensions-only pass modified zero index files.
- The failure tests cover interrupted publishing, simulated insufficient
  space, corrupt blocks and manifests, stale saves, partial imports and
  lost manifests. Exhausting a physical disk, power loss, every historical
  data layout and concurrent edits across every GUI action remain untested.
- Generated previews are segmented. The provider cache retains loose files.
  Per-process cache limits can temporarily diverge during concurrent use.
  Adaptive batching responds to throughput, interaction and failed batches.
  A single shared allocator enforcing separate RAM and VRAM budgets across
  all sessions is still missing. Embeddings retain full precision.
