# pixiv-manager

> Yun@2026OCT24: hello, this is a AI rewrite of the original pixiv manager i made quite a long time ago
> https://github.com/octo-kumo/pixiv-manager
> this ver is on all measures, an improvement over the original

Pixiv Manager brings Pixiv artwork, Twitter/X photos and Bilibili dynamics
into one desktop gallery. The Rust desktop uses GPUI Kit 1.0.0. The desktop
and CLI share the catalog, local intelligence, search and storage services.

The desktop opens Twitter’s For You timeline. Bookmarks combines all
providers offline, showing recent artwork first and ranking searches by
relevance. Use Pixiv search for online tags, authors and artwork IDs.
Extra shows local artwork without a bookmark. Type a phrase such as
`blue hair` to see tag suggestions, then press Tab to insert a tag. See the
[desktop guide](docs/desktop.md) for search examples, migration, recovery,
testing and performance measurements.

**Back up your application data before upgrading.** Both binaries import
legacy collections at startup. Keep the backup and avoid using the earlier
version to edit the same profile once imported.

## Supported platforms

The target platforms are Linux and Windows x86-64. macOS on Apple Silicon
is experimental and has to be built from source. CI runs the full suite on
Linux. Pushes to `master` also build the Linux and Windows release binaries,
but no tests run on Windows.
The [validation notes](docs/desktop.md#verification) describe what has been
tested locally.

Every GitHub release ships `pixiv-manager-VERSION-x86_64-linux.tar.gz` and a
portable `pixiv-manager-VERSION-x86_64-windows.zip` (GUI + CLI + README, no
installer, unsigned). The Windows executables link the MSVC runtime statically,
so no Visual C++ Redistributable is needed: extract the zip and run. Installed
release builds [update themselves](docs/desktop.md#updates).

To publish a release, set the workspace version in `Cargo.toml`, merge it to
`master` and push a matching tag, such as `v0.1.9`. CI rejects a tag that does
not match the version or is not on `master`.

## Build & run

Use the Rust version pinned in `rust-toolchain`. Windows builds need the
Windows SDK, CMake and NASM. For the Ubuntu development packages, see
[the shared build setup](.github/actions/setup/action.yml).

```bash
cargo build --release --locked
./target/release/pixiv-manager        # GUI
./target/release/pixiv-manager-cli    # CLI (Pixiv)
```

`./install.sh` is the Linux installer (`~/.local/bin` plus a KDE desktop
entry).

Run the same checks as Linux CI with these commands.

```bash
cargo fmt --check
cargo clippy --workspace --locked -- -D warnings
cargo test --workspace --locked
```

`Cargo.lock` is committed, so every platform and release resolves the same
dependency graph.

### Where files live

| | Linux | Windows | macOS |
|---|---|---|---|
| `config.toml` (refresh token, cookie hints) | `~/.config/pixiv-manager/` | `%APPDATA%\pixiv-manager\` | `~/Library/Application Support/pixiv-manager/` |
| Library, queue, colours, metadata, viewer transforms | `~/.local/share/pixiv-manager/library/` | `%LOCALAPPDATA%\pixiv-manager\data\library\` | `~/Library/Application Support/pixiv-manager/data/library/` |
| Image cache (disposable) | `~/.cache/pixiv-manager/` | `%LOCALAPPDATA%\pixiv-manager\cache\` | `~/Library/Caches/pixiv-manager/` |

`PIXIV_MANAGER_CONFIG_DIR` overrides all three with one directory (tests and
portable installs).

## Twitter / X setup

X has no supported API for third-party clients, so the app uses the same
internal GraphQL endpoints as x.com, authenticated with your browser cookies.

1. Export your x.com cookies in Netscape `cookies.txt` format (any "export
   cookies" browser extension works; keep `auth_token`, `ct0` and `twid`).
2. Select **Settings → Accounts → Twitter cookie file** or put
   `twitter_cookies.txt` beside `config.toml`.
3. Open Twitter or Twitter following to browse photos. Choose **Sync Twitter
   likes** in Settings → Accounts to import them into Bookmarks.

Treat cookie exports like passwords. Keep them private and out of version
control. The application reads user exports and never opens the browser's
credential database.

## Bilibili setup

Bilibili's web APIs are used directly with your browser cookies (`SESSDATA`,
`bili_jct` and `DedeUserID`).

1. Export your bilibili.com cookies in Netscape `cookies.txt` format.
2. Choose **Settings → Accounts → Bilibili cookie file** or place
   `bilibili_cookies.txt` beside `config.toml`. Select **Check Bilibili
   session** to reload the export, confirm login and check renewal status.
3. The Bilibili tab shows image dynamics (`DYNAMIC_TYPE_DRAW` / opus posts
   with pictures; videos and text-only posts are skipped) from either:
   - **Following** — everyone you follow (`t.bilibili.com`), or
   - **Users** — a fixed list of user ids you enter in
     **Settings → Accounts → Set users** (e.g. `2105955, 12345678`).

   Reposts resolve to the original post and are attributed to its author.
4. Opening a dynamic shows its images (the original "大图" for the viewer and
   downloads), description, author and comments.

Bilibili has no liked-posts feed, so Bilibili **bookmarks are tracked
locally**: bookmarking a post is a like (a best-effort `thumb` request is
sent) and the post is kept in the local bookmark library, which also feeds
the mixed Bookmarks tab and "Download all". Posts you already liked on
Bilibili are imported into the local library the first time you see them in a
feed.

A cookie export is a snapshot. Bilibili's web client can renew a session
using a separate token (`ac_time_value`) in browser local storage. A browser
can therefore stay logged in while an older export stops working. The check
in Settings only reads session status. It never renews credentials, changes
the export or reads browser storage. If the session expires, export fresh
cookies from the logged-in browser and check again. See the
[community description of Bilibili renewal](https://github.com/pskdje/bilibili-API-collect/blob/main/docs/login/cookie_refresh.md).

## Usage notes

- Hover anywhere on a tile for details. Click to see the full image.
  Use ← and → for pages, Ctrl+← and Ctrl+→ for adjacent works, and F1 for shortcuts.
  Zoom with the wheel and drag the image or mini map to pan. Press `0` to fit
  and `I` to hide or show details and comments.
- Twitter posts have compact tools for combining split images, rotating
  and resetting. Edits leave the original files intact.
- Shift-click starts bookmarking and downloading missing artwork together.
  A line across the top of each tile shows download progress. Set the
  number of concurrent downloads in **Settings → Downloads**.
- Ctrl-click toggles selection. Ctrl+Shift-click selects a range.
  On macOS use ⌘ in place of Ctrl.
- Online feeds load the next page as you reach the bottom. Open **Feed
  loading** (double down arrow) to pause automatic loading, fetch one
  page or load the remaining pages. Recent feeds remember your position.
- The dynamic "Created" timestamp, tile dates and date sorting all
  come from Bilibili's `pub_ts` (string-encoded, as the API sends it).

## Refreshing the Twitter query ids

X rotates the opaque `queryId` values embedded in its web bundle every few
months. When they go stale, Twitter fetches fail with an HTTP 404 and the app
shows an error mentioning that the query id may have rotated.

Choose **Settings → Accounts → Update query IDs**. The app fetches the current
bundles from x.com itself (using your cookies), extracts the ids, writes them
to `twitter_graphql.json`, and reloads the client — no rebuild, no shell
script. The compiled-in defaults remain in
[`pixiv-manager/src/twitter/graphql.rs`](pixiv-manager/src/twitter/graphql.rs).

The override file is resolved in this order:

1. `$PIXIV_MANAGER_TWITTER_GRAPHQL` (explicit path, for custom installs/tests)
2. `twitter_graphql.json` next to `config.toml`
   (`~/.config/pixiv-manager/twitter_graphql.json`)
3. `twitter_graphql.json` in the working directory

Only the operations listed are overridden; everything else keeps its default,
and blank values are ignored. The format:

```json
{
  "queries": {
    "HomeTimeline": "…",
    "HomeLatestTimeline": "…",
    "Likes": "…",
    "TweetDetail": "…",
    "TweetResultByRestId": "…",
    "FavoriteTweet": "…",
    "UnfavoriteTweet": "…",
    "Viewer": "…"
  }
}
```

The optional `features` (JSON object) and `bearer_token` (string) fields are
overridden the same way when present.

### The manual way

If the button fails because X changes its bundle layout, drop the ids into
`twitter_graphql.json` yourself:

```bash
# 1. Find the entry bundle in the home page HTML.
curl -s -A 'Mozilla/5.0' -b twitter_cookies.txt https://x.com/home -o /tmp/x.html
grep -o 'https://abs.twimg.com/responsive-web/client-web/main\.[a-f0-9]*\.js' /tmp/x.html

# 2. Download that main.<hash>.js and grep the pairs it contains:
curl -s -A 'Mozilla/5.0' '<url from step 1>' -o /tmp/x_main.js
grep -o 'queryId:"[^"]*",operationName:"[^"]*"' /tmp/x_main.js | sort -u
```

`Likes`, `TweetDetail`, `TweetResultByRestId`, `FavoriteTweet`,
`UnfavoriteTweet` and `Viewer` live in `main.js`. **`HomeTimeline` and
`HomeLatestTimeline` do not** — they sit in a lazy chunk, referenced by the
webpack maps embedded in `/tmp/x.html` (`<chunk id>:"<chunk name>"` and
`<chunk id>:"<hash>"`). Find the chunk whose name mentions `HomeTimeline`
(e.g. `shared~bundle.Compose~bundle.HomeTimeline~bundle.LoggedInMain`) and
download it as `https://abs.twimg.com/responsive-web/client-web/<name>.<hash>a.js`
(note the trailing `a`), then grep it the same way. Copy the new values into
`twitter_graphql.json` and restart the app.

### Read-only live checks

For a live test, use a private disposable profile containing only the two
Netscape exports. Name them `twitter_cookies.txt` and `bilibili_cookies.txt`.
Set `PIXIV_MANAGER_CONFIG_DIR` to that profile. The following ignored test
reads account status, feeds, likes, pagination and comments.

```bash
cargo test --locked -p pixiv-manager --test provider_reads -- --ignored --nocapture
```
