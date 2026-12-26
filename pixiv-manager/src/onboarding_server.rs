//! Lightweight HTTP server for Pixiv token capture during onboarding.
//!
//! Uses only `std::net::TcpListener` — no external HTTP dependencies.
//! The server binds to 127.0.0.1 on a random port, serves a single HTML
//! page describing the Pixiv OAuth PKCE login flow, and accepts a POST
//! with the callback URL (or a refresh token) captured from the browser.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub(crate) const PIXIV_CALLBACK_URL: &str =
    "https://app-api.pixiv.net/web/v1/users/auth/pixiv/callback";

/// Only the final redirect carries an authorization code. In particular, the
/// accounts page's return_to URL contains the challenge for starting a login.
pub(crate) fn extract_oauth_code(input: &str) -> Option<String> {
    let input = input.trim();
    let (base, _) = input.split_once('?')?;
    if !matches!(base, PIXIV_CALLBACK_URL | "pixiv://account/login") {
        return None;
    }
    reqwest::Url::parse(input)
        .ok()?
        .query_pairs()
        .find_map(|(key, value)| {
            (key == "code" && !value.trim().is_empty()).then(|| value.into_owned())
        })
}

/// Placeholder in [`HTML_PAGE`] replaced with the Pixiv login URL.
const LOGIN_URL_PLACEHOLDER: &str = "__LOGIN_URL__";

/// Placeholder in [`HTML_PAGE`] replaced with a per-session nonce path segment,
/// so only a page served by *this* server run can submit a token.
const NONCE_PLACEHOLDER: &str = "__NONCE__";

const HTML_PAGE: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>Pixiv Manager — Login</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  body {
    font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif;
    background: #1e1e2e; color: #cdd6f4;
    display: flex; justify-content: center; align-items: center;
    min-height: 100vh; padding: 20px;
  }
  .card {
    background: #313244; border-radius: 12px; padding: 32px;
    max-width: 560px; width: 100%; box-shadow: 0 4px 24px rgba(0,0,0,0.3);
  }
  h1 { font-size: 20px; margin-bottom: 8px; color: #89b4fa; }
  p { margin: 4px 0; font-size: 14px; }
  .step { margin: 16px 0; padding: 14px; background: #45475a; border-radius: 8px; }
  .step-num { display: inline-block; width: 24px; height: 24px; background: #89b4fa;
    color: #1e1e2e; border-radius: 50%; text-align: center; line-height: 24px;
    font-weight: bold; font-size: 13px; margin-right: 8px; }
  a { color: #89b4fa; }
  code { background: #1e1e2e; padding: 2px 6px; border-radius: 4px; font-size: 12px;
    word-break: break-all; }
  .callback { display: block; margin: 12px 0; padding: 10px; line-height: 1.5; }
  .login-btn {
    display: inline-block; background: #89b4fa; color: #1e1e2e; text-decoration: none;
    padding: 12px 24px; border-radius: 6px; font-size: 15px; font-weight: 600;
    margin: 8px 0;
  }
  .login-btn:hover { background: #74c7ec; }
  input[type="text"] {
    width: 100%; padding: 10px; border: 1px solid #585b70; border-radius: 6px;
    background: #1e1e2e; color: #cdd6f4; font-size: 13px; margin: 8px 0;
  }
  button {
    background: #89b4fa; color: #1e1e2e; border: none; padding: 10px 24px;
    border-radius: 6px; font-size: 14px; font-weight: 600; cursor: pointer;
  }
  button:hover { background: #74c7ec; }
  .success { display: none; color: #a6e3a1; margin-top: 16px; }
  .error { color: #f38ba8; margin-top: 8px; font-size: 13px; display: none; }
</style>
</head>
<body>
<div class="card">
  <h1>🔑 Pixiv Manager — Login</h1>
  <p>Authorize Pixiv Manager by logging in with your Pixiv account.</p>

  <div class="step">
    <span class="step-num">1</span>
    Open Pixiv in a new tab. Before finishing sign-in, open Developer Tools
    (<code>F12</code>) in that tab, select <strong>Network</strong> and enable
    <strong>Preserve log</strong> or <strong>Persist Logs</strong>.
    <br>
    <a href="__LOGIN_URL__" target="_blank" rel="noopener" class="login-btn">Log in with Pixiv</a>
  </div>

  <div class="step">
    <span class="step-num">2</span>
    After signing in, filter <strong>Network</strong> by <code>callback</code>.
    Select the request that looks like this.
    <code class="callback">__CALLBACK_URL__?code=...</code>
    Copy the full <strong>Request URL</strong>, including your <code>code=</code>
    value. The <code>post-redirect</code> page in the address bar is an earlier step.
    <p>You can also use the <code>pixiv://account/login?code=...</code> link
    from the <strong>Location</strong> response header.</p>
  </div>

  <div class="step" id="submission">
    <span class="step-num">3</span>
    Paste the full URL or just the <code>code</code> value and click Continue.
    <input type="text" id="token" placeholder="Paste the callback URL or code...">
    <button onclick="submitToken(this)">Continue</button>
    <div class="error" id="error" role="alert"></div>
  </div>

  <div class="success" id="success">
    ✅ Link received. Return to Pixiv Manager to check your sign-in status.
  </div>
</div>
<script>
async function submitToken(button) {
  const input = document.getElementById('token');
  const error = document.getElementById('error');
  const token = input.value.trim();
  if (!token) {
    error.textContent = 'Please paste the callback URL.';
    error.style.display = 'block';
    return;
  }
  error.style.display = 'none';
  button.disabled = true;
  const response = await fetch('/token/__NONCE__', {
    method: 'POST',
    headers: { 'Content-Type': 'text/plain' },
    body: token
  }).catch(() => null);
  if (!response?.ok) {
    if (response?.status === 422) {
      error.textContent = 'In Network, filter by callback and copy the full Request URL from your browser. It must include code=.';
      input.select();
    } else {
      error.textContent = response
        ? 'Submission rejected. Start sign-in again in the app.'
        : 'Could not reach Pixiv Manager. Start sign-in again in the app.';
    }
    error.style.display = 'block';
    button.disabled = false;
    return;
  }
  input.value = '';
  document.getElementById('submission').hidden = true;
  document.getElementById('success').style.display = 'block';
}
</script>
</body>
</html>"#;

/// Start the token capture server, returns the URL and a channel receiver for the token.
///
/// The receiver is `mpsc::Receiver<String>` — IMPORTANT: do NOT call `.recv()` directly
/// inside an async task, as it blocks the async runtime.
/// Use `tokio::task::spawn_blocking(move || rx.recv().ok())` instead.
pub fn start_server(login_url: &str) -> (String, mpsc::Receiver<String>) {
    start_cancellable(login_url, Default::default()).expect("Failed to bind onboarding server")
}

pub(crate) fn start_cancellable(
    login_url: &str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<(String, mpsc::Receiver<String>)> {
    // Per-session, unpredictable path segment: only a page served by THIS
    // server run (or someone who knows the secret URL) can submit a token, so
    // an unrelated local webpage can't inject/overwrite the pending one.
    use rand::RngExt;
    let mut nonce_bytes = [0u8; 16];
    rand::rng().fill(&mut nonce_bytes);
    let nonce: String = nonce_bytes.iter().map(|b| format!("{:02x}", b)).collect();

    let html = HTML_PAGE
        .replace(LOGIN_URL_PLACEHOLDER, login_url)
        .replace("__CALLBACK_URL__", PIXIV_CALLBACK_URL)
        .replace(NONCE_PLACEHOLDER, &nonce);

    log::info!("[onboarding] Starting TCP server on 127.0.0.1:0...");
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let url = format!("http://127.0.0.1:{}", addr.port());
    log::info!("[onboarding] Server listening on {}", url);

    let expected_host = format!("127.0.0.1:{}", addr.port());

    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        log::info!("[onboarding] Server thread started, waiting for connections...");
        // Non-blocking accept loop with a small sleep so the thread doesn't
        // spin. It is a detached thread — it dies with the process, so it
        // never prevents the app from exiting.
        while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    log::info!(
                        "[onboarding] Connection from {}",
                        stream
                            .peer_addr()
                            .map(|a| a.to_string())
                            .unwrap_or_else(|_| "unknown".into())
                    );
                    if handle_connection(stream, &tx, &html, &nonce, &expected_host).is_some() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => {
                    log::warn!("[onboarding] Accept error, stopping: {}", e);
                    break;
                }
            }
        }
        log::info!("[onboarding] Server thread ended");
    });

    Ok((url, rx))
}

/// Stop accepting connections after the first accepted submission.
fn handle_connection(
    mut stream: TcpStream,
    token_tx: &mpsc::Sender<String>,
    html: &str,
    nonce: &str,
    expected_host: &str,
) -> Option<()> {
    log::debug!("[onboarding] handle_connection: reading request...");
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    log::debug!("[onboarding] Request line: {}", request_line.trim());

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        log::warn!("[onboarding] Malformed request: {:?}", parts);
        return None;
    }
    let method = parts[0];
    let path = parts[1];

    // Read headers to find content-length (and the Host header, used to
    // reject requests that don't target the bound address).
    let mut content_length = 0;
    let mut host = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim().to_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(stripped) = line.strip_prefix("content-length:") {
            content_length = stripped.trim().parse().unwrap_or(0);
            log::debug!("[onboarding] Content-Length: {}", content_length);
        }
        if let Some(stripped) = line.strip_prefix("host:") {
            host = stripped.trim().to_string();
        }
    }

    let token_path = format!("/token/{}", nonce);
    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            log::info!("[onboarding] Serving HTML page ({} bytes)", html.len());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(response.as_bytes());
            log::debug!("[onboarding] HTML page sent");
            None
        }
        ("POST", p) if p == token_path => {
            log::info!(
                "[onboarding] POST {} received, content_length={}",
                p,
                content_length
            );
            // Defense-in-depth against requests that don't target the bound
            // address (the per-session nonce path is the primary gate).
            if host != expected_host {
                log::warn!(
                    "[onboarding] Rejected POST with Host {:?} (expected {})",
                    host,
                    expected_host
                );
                let response =
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(response.as_bytes());
                return None;
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).ok()?;
            let token = String::from_utf8_lossy(&body).trim().to_string();
            // Log length only — never the token itself (or even a prefix).
            log::info!("[onboarding] Token parsed (len={})", token.len());

            if token.is_empty() {
                let _ = stream.write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return None;
            }
            // Keep waiting on the same PKCE session for a corrected link. A
            // URL must never fall through to the bare code/refresh token path.
            if (token.contains("://") || token.contains('?'))
                && extract_oauth_code(&token).is_none()
            {
                let _ = stream.write_all(
                    b"HTTP/1.1 422 Unprocessable Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return None;
            }
            // Acknowledge delivery to the app. Pixiv verification happens there.
            let response = if token_tx.send(token).is_ok() {
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK"
            } else {
                "HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = stream.write_all(response.as_bytes());
            Some(())
        }
        _ => {
            log::warn!("[onboarding] Unknown route: {} {}", method, path);
            let response =
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(response.as_bytes());
            None
        }
    }
}
