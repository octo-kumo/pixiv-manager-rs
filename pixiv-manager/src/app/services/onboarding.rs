use crate::onboarding_server;
use pixivj_rs::auth::{Credential, PixivOAuthClient};
use pixivj_rs::error::PixivError;
use pixivj_rs::model::GrantType;
use std::sync::Arc;
const PIXIV_CALLBACK_URL: &str = "https://app-api.pixiv.net/web/v1/users/auth/pixiv/callback";

pub(crate) fn login_challenge() -> (String, String) {
    let (code_verifier, code_challenge) = generate_pkce();
    let login_url = format!(
        "https://app-api.pixiv.net/web/v1/login?code_challenge={}&code_challenge_method=S256&client=pixiv-android",
        code_challenge
    );
    (code_verifier, login_url)
}

/// A single PKCE exchange for the desktop. The verifier and response stay
/// inside the worker, never in a view, settings draft or log message.
pub async fn sign_in(
    cancel: Arc<std::sync::atomic::AtomicBool>,
    open: impl FnOnce(String) -> bool,
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::TryRecvError;
    crate::io::config::try_load_config()?;
    let (verifier, login) = login_challenge();
    let (url, rx) = onboarding_server::start_cancellable(&login, cancel.clone())
        .map_err(|e| format!("Cannot start local sign-in: {e}"))?;
    if !open(url) {
        cancel.store(true, Ordering::Relaxed);
        return Err("Cannot open browser for Pixiv sign-in".into());
    }
    let started = std::time::Instant::now();
    let input = loop {
        if started.elapsed() > std::time::Duration::from_secs(600) || cancel.load(Ordering::Relaxed)
        {
            cancel.store(true, Ordering::Relaxed);
            return Err("Sign-in cancelled or timed out".into());
        }
        match rx.try_recv() {
            Ok(value) => break value,
            Err(TryRecvError::Empty) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await
            }
            Err(TryRecvError::Disconnected) => return Err("Sign-in listener stopped".into()),
        }
    };
    let token = match extract_oauth_code(&input) {
        Some(code) => exchange_code(code, verifier).await,
        None => validate_or_exchange(input, verifier).await,
    }
    .map_err(|_| "Pixiv could not verify the sign-in. Try again with a fresh login link")?;
    crate::io::config::update_config(|s| s.refresh_token = Some(token))?;
    Ok(())
}

/// Generate a PKCE code_verifier and its S256 code_challenge (RFC 7636).
pub(crate) fn generate_pkce() -> (String, String) {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use rand::RngExt;
    use sha2::{Digest, Sha256};

    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// Extract the `code` query parameter from a pasted Pixiv OAuth callback URL.
/// Handles both the HTTPS callback (`.../users/auth/pixiv/callback?code=...`)
/// and the mobile-app deep link (`pixiv://account/login?code=...`).
/// Returns `None` if the input isn't a callback URL.
pub(crate) fn extract_oauth_code(input: &str) -> Option<String> {
    let input = input.trim().split('#').next()?;
    let (_, query) = input.split_once('?')?;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "code" && !value.is_empty()).then(|| value.to_string())
    })
}

/// Exchange a PKCE auth code for a refresh token (authorization_code grant).
pub(crate) async fn exchange_code(
    code: String,
    code_verifier: String,
) -> Result<String, PixivError> {
    let oauth = PixivOAuthClient::new()?;
    let credential = Credential {
        grant_type: GrantType::AuthorizationCode,
        code: Some(code),
        code_verifier: Some(code_verifier),
        redirect_uri: Some(PIXIV_CALLBACK_URL.to_string()),
        include_policy: Some(true),
        ..Default::default()
    };
    let result = oauth.authenticate(&credential).await?;
    Ok(result.refresh_token)
}

/// Try the pasted string as a refresh token; if Pixiv rejects it, retry as a
/// raw OAuth authorization code (for the `pixiv://` login flow where users
/// paste just the `code` value). Returns the refresh token on success.
pub(crate) async fn validate_or_exchange(
    input: String,
    code_verifier: String,
) -> Result<String, PixivError> {
    let oauth = PixivOAuthClient::new()?;
    match oauth
        .authenticate(&Credential::refresh(input.clone()))
        .await
    {
        Ok(result) => Ok(result.refresh_token),
        Err(_) => exchange_code(input, code_verifier).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_pkce_produces_verifier_and_matching_challenge() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        use sha2::{Digest, Sha256};

        let (verifier, challenge) = generate_pkce();
        // Verifier: 32 random bytes, base64url, no padding.
        assert_eq!(verifier.len(), 43);
        assert!(verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        // Challenge = base64url(sha256(verifier)).
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
        // Two calls produce different verifiers (randomness).
        assert_ne!(verifier, generate_pkce().0);
    }

    #[test]
    fn extract_oauth_code_parses_callback_url() {
        let url =
            "https://app-api.pixiv.net/web/v1/users/auth/pixiv/callback?state=abc&code=secret123";
        assert_eq!(extract_oauth_code(url).as_deref(), Some("secret123"));

        // Fragments (e.g. trailing "#_") must not break parsing.
        let with_fragment = format!("{}#_", url);
        assert_eq!(
            extract_oauth_code(&with_fragment).as_deref(),
            Some("secret123")
        );

        // Parameter order can vary.
        let reversed =
            "https://app-api.pixiv.net/web/v1/users/auth/pixiv/callback?code=xyz&state=abc";
        assert_eq!(extract_oauth_code(reversed).as_deref(), Some("xyz"));

        // The current mobile-app flow uses a pixiv:// deep-link callback.
        let deep_link = "pixiv://account/login?code=deep_code_1&via=login";
        assert_eq!(
            extract_oauth_code(deep_link).as_deref(),
            Some("deep_code_1")
        );
        let deep_link_reversed = "pixiv://account/login?via=login&code=deep_code_2";
        assert_eq!(
            extract_oauth_code(deep_link_reversed).as_deref(),
            Some("deep_code_2")
        );
    }

    #[test]
    fn extract_oauth_code_rejects_non_urls_and_other_urls() {
        // A bare refresh token has no "code=" parameter.
        assert_eq!(extract_oauth_code("my_refresh_token_123"), None);
        // A URL without a query string.
        assert_eq!(
            extract_oauth_code("https://www.pixiv.net/en/artworks/12345"),
            None
        );
        // An empty code value is not accepted.
        assert_eq!(
            extract_oauth_code("https://app-api.pixiv.net/web/v1/users/auth/pixiv/callback?code="),
            None
        );
    }
    #[tokio::test]
    async fn cancelled_sign_in_only_opens_the_loopback_listener() {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = super::sign_in(cancel.clone(), |url| {
            assert!(url.starts_with("http://127.0.0.1:"));
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            true
        })
        .await;
        assert!(result.unwrap_err().contains("cancelled"));
    }
}
