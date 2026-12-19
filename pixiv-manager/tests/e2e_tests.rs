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

#[test]
fn test_onboarding_server_receives_token() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let (url, rx) = pixiv_manager::onboarding_server::start_server("https://example.com/login");
    let addr = url.strip_prefix("http://").unwrap();

    // The token endpoint carries a per-session nonce path segment. Fetch the
    // served page and discover it, exactly as a browser would.
    let mut stream = TcpStream::connect(addr).expect("connect to server");
    let get = format!(
        "GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        addr
    );
    stream.write_all(get.as_bytes()).expect("write GET");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    let html = String::from_utf8_lossy(&response);
    let token_path = html
        .lines()
        .find_map(|line| {
            let start = line.find("/token/")?;
            let end = line[start..].find('\'')?;
            Some(line[start..start + end].to_string())
        })
        .unwrap_or_else(|| panic!("nonce path not found in served HTML"));

    // POST the token to the discovered nonce path.
    let mut stream = TcpStream::connect(addr).expect("connect to server");
    let body = "test_token_from_test";
    let request = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
        token_path,
        addr,
        body.len(),
        body
    );
    stream.write_all(request.as_bytes()).expect("write");

    // Read response (don't care about content, just that server responds)
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);

    // Server should have sent the token through the channel
    let received = rx.recv().expect("should receive token");
    assert_eq!(received, "test_token_from_test");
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
