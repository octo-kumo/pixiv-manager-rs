#[test]
fn test_config_roundtrip() {
    use pixiv_manager::app::state::Settings;

    let settings = Settings {
        refresh_token: Some("test_token_abc".into()),
        gallery_path: Some(std::env::temp_dir().join("test_gallery")),
        grid_size: 250,
        proxy: None,
        ..Default::default()
    };

    let toml_str = toml::to_string_pretty(&settings).expect("serialize");
    let restored: Settings = toml::from_str(&toml_str).expect("deserialize");

    assert_eq!(restored.refresh_token, settings.refresh_token);
    assert_eq!(restored.gallery_path, settings.gallery_path);
    assert_eq!(restored.grid_size, settings.grid_size);
}

// ── Onboarding Server Tests ────────────────────────────────────────────

#[test]
fn test_onboarding_server_starts_and_returns_url() {
    let (url, _rx) = pixiv_manager::onboarding_server::start_server("https://example.com/login");
    assert!(
        url.starts_with("http://127.0.0.1:"),
        "URL should be http://127.0.0.1:PORT, got: {}",
        url
    );
}

fn onboarding_request(addr: &str, request: &str) -> String {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let mut stream = TcpStream::connect(addr).expect("connect to server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn onboarding_endpoint() -> (String, String, std::sync::mpsc::Receiver<String>) {
    let (url, rx) = pixiv_manager::onboarding_server::start_server("https://example.com/login");
    let addr = url.strip_prefix("http://").unwrap();

    // The token endpoint carries a per-session nonce path segment. Fetch the
    // served page and discover it, exactly as a browser would.
    let get = format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    let html = onboarding_request(addr, &get);
    assert!(html.contains("https://app-api.pixiv.net/web/v1/users/auth/pixiv/callback?code=..."));
    let token_path = html
        .lines()
        .find_map(|line| {
            let start = line.find("/token/")?;
            let end = line[start..].find('\'')?;
            Some(line[start..start + end].to_string())
        })
        .unwrap_or_else(|| panic!("nonce path not found in served HTML"));

    (addr.to_owned(), token_path, rx)
}

fn post_callback(addr: &str, path: &str, body: &str) -> String {
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    onboarding_request(addr, &request)
}

#[test]
fn test_onboarding_server_receives_token() {
    let (addr, path, rx) = onboarding_endpoint();
    assert!(post_callback(&addr, &path, "  ").starts_with("HTTP/1.1 400"));
    assert!(rx.try_recv().is_err());

    let callback = "pixiv://account/login?code=fixture&via=login";
    assert!(post_callback(&addr, &path, callback).starts_with("HTTP/1.1 200"));
    assert_eq!(rx.try_recv().unwrap(), callback);
}

#[test]
fn onboarding_keeps_session_open_after_intermediate_pixiv_link() {
    let (addr, path, rx) = onboarding_endpoint();
    let intermediate = concat!(
        "https://accounts.pixiv.net/post-redirect?return_to=",
        "https%3A%2F%2Fapp-api.pixiv.net%2Fweb%2Fv1%2Fusers%2Fauth%2Fpixiv%2Fstart",
        "%3Fcode_challenge%3Dfixture%26code_challenge_method%3DS256"
    );
    for link in [intermediate, "pixiv://account/login?code=&via=login"] {
        assert!(post_callback(&addr, &path, link).starts_with("HTTP/1.1 422"));
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }
    let callback = "https://app-api.pixiv.net/web/v1/users/auth/pixiv/callback?code=fixture";
    assert!(post_callback(&addr, &path, callback).starts_with("HTTP/1.1 200"));
    assert_eq!(rx.try_recv().unwrap(), callback);
}

#[test]
fn onboarding_rejects_submission_after_receiver_closes() {
    let (addr, path, rx) = onboarding_endpoint();
    drop(rx);
    assert!(post_callback(&addr, &path, "fixture").starts_with("HTTP/1.1 410"));
}

#[test]
fn settings_no_longer_persist_filters_or_sort() {
    // Filters/sort are intentionally NOT persisted (a prefilled filter box on
    // launch was a bug). The serialized config must not contain a session
    // table.
    let settings = pixiv_manager::app::state::Settings::default();
    let toml = toml::to_string(&settings).unwrap();
    assert!(!toml.contains("[session]"), "no persisted session table");
    assert!(!toml.contains("search_text"), "no persisted search text");
    assert!(!toml.contains("selected_tags"), "no persisted tags");
}
