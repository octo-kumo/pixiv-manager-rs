/// Environment variable pointing at a GraphQL override file (highest
/// priority; useful for custom installs and tests).
pub(crate) const GRAPHQL_CONFIG_ENV: &str = "PIXIV_MANAGER_TWITTER_GRAPHQL";

/// Resolve the optional GraphQL-override file: the explicit env var first,
/// then `twitter_graphql.json` next to the config and in the cwd (test builds
/// skip the implicit locations so `cargo test` never reads developer files).
pub(crate) fn resolve_graphql_path() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os(GRAPHQL_CONFIG_ENV) {
        let path = std::path::PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    #[cfg(not(feature = "test-util"))]
    {
        let candidate = crate::io::paths::AppPaths::discover().twitter_graphql_file();
        if candidate.is_file() {
            return Some(candidate);
        }
        let cwd = std::path::PathBuf::from("twitter_graphql.json");
        if cwd.is_file() {
            return Some(cwd);
        }
    }
    None
}

/// The runtime GraphQL config: compiled defaults plus the override file when
/// present. A broken override degrades to the defaults (Twitter keeps
/// working) and is logged.
pub(crate) fn load_graphql_config() -> crate::twitter::graphql::GraphQlConfig {
    use crate::twitter::graphql::GraphQlConfig;
    let Some(path) = resolve_graphql_path() else {
        return GraphQlConfig::compiled();
    };
    match GraphQlConfig::load(&path) {
        Ok(config) => {
            log::info!("[twitter] GraphQL config loaded from {}", path.display());
            config
        }
        Err(e) => {
            log::warn!("[twitter] GraphQL config ignored: {e}");
            GraphQlConfig::compiled()
        }
    }
}

/// Where to persist a refreshed query-id override: the file the client loads
/// (env var / existing file), else `twitter_graphql.json` next to the config.
pub(crate) fn graphql_write_path() -> Option<std::path::PathBuf> {
    resolve_graphql_path().or_else(|| {
        crate::io::config::config_path()
            .and_then(|config| config.parent().map(|dir| dir.join("twitter_graphql.json")))
    })
}
