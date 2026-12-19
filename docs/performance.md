# Desktop performance and scaling

These measurements use synthetic data on Linux. The baseline includes the
workspace's existing viewer and allocator changes. Timings are elapsed time
unless the table explicitly says CPU time. Machine load, image sizes and
library contents affect the results.

## Search and gallery

| Action | 1,000 after | 10,000 after | 100,000 after | 100,000 before |
| --- | ---: | ---: | ---: | ---: |
| Suggest tags for `#` | 28 µs | 15 µs | 16 µs | 203 µs |
| Require `+#tag_42` | 0.26 µs | 1.57 µs | 11.8 µs | 11.38 ms |
| Filter `views:>1000 pages:>2` | 20 µs | 121 µs | 1.75 ms | 6.40 ms |
| Order by date | 24 µs | 164 µs | 4.43 ms | 8.77 ms |
| Smart search for `cat` | 0.36 ms | 1.87 ms | 27.45 ms | 29.78 ms |
| Redraw the same warm gallery | 2.33 ms | 2.41 ms | 2.49 ms | 4.40 ms |

Search columns count works. The workload uses one indexed page per work,
1,000 numbered tags and one shared tag. The numbered tag matches one work
in 1,000. Search timings are medians of 11 runs of the catalog operations
with no model inference. Dates start in reverse of the requested order.
Building the 100,000-work catalog took 58 ms in this run, excluding file
discovery and index loading.

The redraw row varies the number of entries in each of the selection,
bookmark override and recent download collections. It uses a fixed 100-work
gallery with warm thumbnails, 56 tile hits per redraw including layout
measurements and 31 redraws per median. This is a stress test of the GPUI
render path. It excludes display presentation and real image decoding.

### Where the work goes

- **Typing** runs completion on the UI thread. Ordinary tag counts are
  collected once during catalog construction. A prefix lookup walks matching
  tag names. Source-specific counts still inspect matching tag occurrences.
  A newer edit invalidates queued searches. Background workers check for
  cancellation before dispatch, during scanning and before sorting.
- **Filtering** starts with the shortest mandatory exact tag list when it
  is smaller than the catalog. The candidate rows retain catalog order and
  still undergo source, page, exclusion and metadata checks. A wildcard
  narrows the tag dictionary by its literal prefix. A leading wildcard can
  still inspect the entire dictionary.
- **Browsing and sorting** reuse the first indexed page stored on each
  document. Numeric filters scan works linearly. Sorting can cost
  O(H log H) for H hits. Broad Smart queries still compute relationships
  across tags and score candidate pages. Each extra concept adds work.
- **Scrolling and hovering** read status for the requested tiles and
  prefetch nearby rows, with up to eight outstanding thumbnail keys.
  Cached previews need only a 12-byte format check before the decoder
  opens the file. Mouse movement requests a parallax redraw only when
  pointer parallax is enabled.
- **Saving** uses independent FIFO queues for transfers and account
  changes. Each pending save retains the work it needs. A replaced library
  can be released while the save is waiting. Once a scan confirms the
  same downloaded pages, the temporary path map can drop its copy.
- **Queueing a selection** scans the search results on a worker to preserve
  their order. Inserting S IDs into a queue holding Q pending and failed
  IDs takes O(Q + S) expected time using one membership set. Previously
  each insertion scanned the growing queue. Inserting 50,000 distinct IDs
  into an empty queue took 1.37 ms versus 128.73 ms before. This single
  measurement excludes selection, disk persistence and downloads.
- **Progress** uses one 100 ms timer while transfers need monitoring.
  Changes to a visible bar can trigger a redraw. Stalled transfers do
  not drive a frame loop. Settings samples progress separately every
  200 ms. During Resume it reloads the queue after committed changes.
- **Loading more online results** indexes only new works. Each page adds
  its documents, tag occurrences, suggestion counts and local image data
  to the current feed. Earlier rows keep their positions. With no query
  or an unchanged filter based on tags or fixed metadata, the gallery
  also appends just the new matches. Ranking, explicit sorting, relative
  age filters and the date-ordered Bilibili users feed still evaluate
  the combined results. Changing the query while a page loads also runs
  the new query over the full feed. A local inventory refresh, bookmark
  change or settings change can trigger a one-time rebuild on the next
  request to reconcile older rows.

The continuous pagination workload loads 2,000 synthetic pages of 50
distinct works each, with an empty local library and no query. It times
fixture generation, page preparation and publication in a single loop.
It excludes provider latency, worker scheduling and rendering. The
median time per page was 60 µs at 1,000 works, 38 µs at 10,000 and
36 µs at 100,000. Each figure is the median of five runs, using the
last 20 pages at each checkpoint within a run. Occasional collection
growth can still make an individual page slower.

## Memory and CPU checks

A Linux development build ran under Xvfb at 1120×820 using isolated fixture
bookmarks and 480×600 generated JPEGs. The process consumed 0.02 CPU seconds
during three idle seconds and 1.48 CPU seconds over a 2.47-second sequence
of eight wheel steps down, eight up and a settling pause. These figures
include the renderer and exclude the X server.

After warming the viewer, three batches of 15 Home, Enter and Escape cycles
used 0.68, 0.63 and 0.71 CPU seconds. Resident memory went from 315 MiB
to 333, 319 and 319 MiB at the batch boundaries. Four more idle seconds
showed no further growth. This short run revisited one local work.
It cannot exclude leaks in GPU allocations, live feeds or model sessions.

Regression tests check that a queued save releases the old library,
the viewer drops local decoded pages on close and an oversized original
cannot flush smaller cache entries. Compressed originals and recent feed
snapshots remain intentionally cached. The mock profiler's 60 searches
over 10,000 works reported 35.63 MB peak live memory and 1.14 MB live
after the scenario. Those allocator figures cover a separate headless
process.

## Reproduce the checks

Run the optimized synthetic workloads from the workspace root.

```sh
cargo test --locked --offline -p pixiv-manager --config 'profile.test.opt-level=3' --test library_workload --bin pixiv-manager desktop_ -- --ignored --nocapture
```

Run the mock allocation profiler and the Linux desktop interaction check
with a disposable profile.

```sh
cargo run --locked --offline -p pixiv-manager --features profiling --example profiler -- --cpu 0 --out target/perf-mock
cargo build --locked --offline -p pixiv-manager --bin pixiv-manager
bash scripts/smoke-gpui.sh
```

The smoke script checks screenshots and interaction behavior. The process
CPU and resident memory samples above were recorded separately.
