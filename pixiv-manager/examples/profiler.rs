//! Headless AI-agent profiler harness (feature = `profiling`).
//!
//! Exercises catalog search and filtering against a local mock
//! Pixiv API + image CDN, uses deterministic gallery fixtures, and writes a
//! profiling report.
//!
//! Usage:
//! ```text
//! cargo run -p pixiv-manager --example profiler --features profiling \
//!     [-- --out profiles/latest --cpu 100 --http 0]
//! ```
//!
//! Options:
//! * `--out <dir>`     report output dir (default `profiles/latest`)
//! * `--cpu <hz>`      CPU sampling frequency (0 = off, default 100)
//! * `--http <port>`   spawn the HTTP control server (0 = ephemeral, default off)
//!
//! Outputs: `report.md`, `report.json`, `flamegraph.svg`, `hotspots.md`.

use pixiv_manager::profiling::begin_session;
use pixivj_rs::api::PixivApiClient;
use pixivj_rs::auth::{LazyTokenRefresher, PixivOAuthClient};
use std::path::PathBuf;
use std::sync::Arc;

// ── Fixtures ────────────────────────────────────────────────────────────

/// Rewrite every URL in a JSON value to point at the mock server, and strip
/// `next_url` (its hostname security check would reject our mock host).
fn rewrite_urls(value: &mut serde_json::Value, base: &str) {
    match value {
        serde_json::Value::String(s) => {
            if s.starts_with("https://") || s.starts_with("http://") {
                // Keep the path after the host so distinct originals stay
                // distinct on the mock.
                let path = s.splitn(4, '/').nth(3).unwrap_or("").to_string();
                *s = format!("{base}/{path}");
            }
        }
        serde_json::Value::Array(a) => {
            for v in a {
                rewrite_urls(v, base);
            }
        }
        serde_json::Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                if k == "next_url" {
                    *v = serde_json::Value::Null;
                } else {
                    rewrite_urls(v, base);
                }
            }
        }
        _ => {}
    }
}

fn fixture_value(name: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(format!(
        "{}/tests/fixtures/{}",
        env!("CARGO_MANIFEST_DIR"),
        name
    ))
    .expect("fixture missing");
    serde_json::from_str(&text).expect("fixture parse")
}

/// Generate a deterministic 256x256 gradient PNG for the mock CDN.
fn cdn_png() -> Vec<u8> {
    use image::ImageEncoder;
    let mut img = image::RgbImage::new(256, 256);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgb([(x * 255 / 255) as u8, (y * 255 / 255) as u8, 128]);
    }
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder
        .write_image(&img, 256, 256, image::ExtendedColorType::Rgb8)
        .expect("png encode");
    out
}

struct MockData {
    api: Vec<(String, String)>, // (prefix, json body)
    png: Vec<u8>,
}

impl MockData {
    fn new(base: &str) -> Self {
        let mut api = Vec::new();
        for (route, fixture) in [
            ("/v1/illust/recommended", "recommended.json"),
            ("/v1/illust/ranking", "recommended.json"),
            ("/v1/illust/detail", "detail_multi.json"),
            ("/v1/illust/comments", "comments.json"),
            ("/v3/illust/comments", "comments.json"),
            ("/v1/user/detail", "user_detail.json"),
            ("/v1/user/illusts", "user_illusts.json"),
            ("/v1/user/bookmarks/illust", "bookmarks.json"),
            ("/v2/illust/follow", "bookmarks.json"),
            ("/v1/search/illust", "bookmarks.json"),
        ] {
            let mut value = fixture_value(fixture);
            rewrite_urls(&mut value, base);
            api.push((route.to_string(), serde_json::to_string(&value).unwrap()));
        }
        // Autocomplete + write-endpoint success bodies.
        api.push(("/v2/search/autocomplete".into(), r#"{"tags":[]}"#.into()));
        api.push(("/v1/illust/bookmark/delete".into(), "{}".into()));
        api.push(("/v1/user/follow/add".into(), "{}".into()));
        api.push(("/v1/user/follow/delete".into(), "{}".into()));
        Self {
            api,
            png: cdn_png(),
        }
    }

    fn route(&self, path: &str) -> (&'static str, &'static str, Vec<u8>) {
        for (prefix, body) in &self.api {
            if path.starts_with(prefix.as_str()) {
                return ("200 OK", "application/json", body.as_bytes().to_vec());
            }
        }
        if path.starts_with('/') {
            return ("200 OK", "image/png", self.png.clone());
        }
        ("404 Not Found", "text/plain", b"nope".to_vec())
    }
}

// ── Mock HTTP server (tokio) ────────────────────────────────────────────

async fn serve_connection(
    mut socket: tokio::net::TcpStream,
    data: Arc<MockData>,
) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    loop {
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 64 * 1024 {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    let path = path.split('?').next().unwrap_or("").to_string();
    let (status, ctype, body) = data.route(&path);
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes()).await?;
    socket.write_all(&body).await?;
    socket.flush().await?;
    Ok(())
}

async fn run_mock(listener: tokio::net::TcpListener, data: Arc<MockData>) {
    while let Ok((socket, _)) = listener.accept().await {
        let data = data.clone();
        tokio::spawn(async move {
            let _ = serve_connection(socket, data).await;
        });
    }
}

async fn run_scenario(api: &PixivApiClient) {
    use pixiv_manager::{
        profiling::Span,
        search::{Catalog, SearchPlan},
    };
    let data = api
        .get_recommended_illusts(&Default::default())
        .await
        .expect("mock response");
    let index = Default::default();
    let mut rows = vec![];
    for n in 0..10000 {
        let mut work = data.illusts[n % data.illusts.len()].clone();
        work.id = n as u64 + 1;
        rows.push(work);
    }
    let catalog = Catalog::new(rows, vec![], &index);
    for _ in 0..10 {
        for expr in [
            "",
            "views:>1000",
            "order:views",
            "is:r18",
            "#cat",
            "order:date",
        ] {
            let hits = {
                let _span = Span::start("search");
                SearchPlan::compile(expr, Default::default())
                    .unwrap()
                    .execute(&catalog, &index, &Default::default(), || false)
            };
            let _span = Span::start("gallery window");
            for hit in hits.iter().take(120) {
                std::hint::black_box(&catalog.documents[hit.row].work.title);
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .try_init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out_dir = PathBuf::from("profiles/latest");
    let mut cpu_hz: i32 = 250;
    let mut http_port: u16 = 0;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out_dir = PathBuf::from(&args[i]);
            }
            "--cpu" => {
                i += 1;
                cpu_hz = args[i].parse()?;
            }
            "--http" => {
                i += 1;
                http_port = args[i].parse()?;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    // Point config/library/cache at a private temp dir (never touch user data).
    let temp = tempfile::tempdir()?;
    std::env::set_var("PIXIV_MANAGER_CONFIG_DIR", temp.path());

    begin_session();

    // Start the mock Pixiv server.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let (mock_port, _mock_handle) = rt.block_on(async {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mock");
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let data = Arc::new(MockData::new(&base));
        let handle = tokio::spawn(run_mock(listener, data.clone()));
        (port, handle)
    });
    println!("mock pixiv server on 127.0.0.1:{mock_port}");

    // Optional HTTP control server (agent-driven captures on a long-running
    // session: `--http 0` binds an ephemeral port and keeps serving until
    // killed, so an agent can curl /profile/stop, /metrics, /report).
    let http_bound = if http_port > 0 {
        let dir = out_dir.clone();
        pixiv_manager::profiling::http::init(dir);
        Some(pixiv_manager::profiling::http::spawn(http_port)?)
    } else {
        None
    };
    if let Some(bound) = http_bound {
        println!("profiling control server on http://127.0.0.1:{bound}");
    }

    let base = format!("http://127.0.0.1:{mock_port}");
    // API client pointed at the mock; token provider pre-seeded so no real
    // OAuth network call happens.
    let refresher = Arc::new(LazyTokenRefresher::new(
        PixivOAuthClient::new().expect("oauth client"),
        "mock-refresh-token".into(),
    ));
    rt.block_on(refresher.update_tokens(
        "mock-access-token".into(),
        "mock-refresh-token".into(),
        3600,
    ));
    refresher.set_user_id(123456789);

    let client = PixivApiClient::new(refresher)?.with_base_url(base);
    // CPU sampling.
    if cpu_hz > 0 {
        pixiv_manager::profiling::cpu::set_frequency(cpu_hz);
        pixiv_manager::profiling::cpu::start()?;
        println!("cpu sampling at {cpu_hz}Hz");
    }

    let scenario_start = std::time::Instant::now();
    rt.block_on(run_scenario(&client));
    println!(
        "scenario ran in {:.2}s ({} update samples, {} view samples)",
        scenario_start.elapsed().as_secs_f64(),
        pixiv_manager::profiling::tracing::snapshot().update.len(),
        pixiv_manager::profiling::tracing::snapshot().view.len(),
    );
    // Collect and write the report.
    let snapshot = pixiv_manager::profiling::tracing::snapshot();
    let mem = pixiv_manager::profiling::memory::snapshot();
    let report = if cpu_hz > 0 {
        pixiv_manager::profiling::cpu::stop()
    } else {
        None
    };
    let (md, _json) = match report {
        Some(report) => {
            pixiv_manager::profiling::report::write_with_cpu(&snapshot, &mem, &report, &out_dir)
        }
        None => pixiv_manager::profiling::report::write(&snapshot, &mem, &out_dir),
    };
    println!("\n=== report written to {} ===\n", out_dir.display());
    println!("{md}");

    // In server mode (`--http`), keep serving so an agent can run extra
    // captures with curl; otherwise exit immediately after the report.
    if http_bound.is_some() {
        println!("\nserver mode: press Ctrl-C to stop");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    Ok(())
}
