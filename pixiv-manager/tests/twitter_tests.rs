//! Provider-specific download layout and opt-in read-only network checks.
use pixiv_manager::media::{native_id, provider_of, twitter_key, Provider};
use pixiv_manager::twitter::TwitterFeedMode;
#[test]
fn download_dirs_and_scanner_namespace_twitter_items() {
    let dir = tempfile::tempdir().expect("temp dir");
    let key = twitter_key(12345);

    // The download dir for a tweet is tagged (`tw_{native}`), Pixiv keeps the
    // bare numeric id.
    let tw = pixiv_manager::core::download_dir(dir.path(), key, "hello");
    assert_eq!(tw.file_name().unwrap().to_string_lossy(), "tw_12345");
    let pix = pixiv_manager::core::download_dir(dir.path(), 456, "hello");
    assert_eq!(pix.file_name().unwrap().to_string_lossy(), "456");
    std::fs::create_dir_all(&tw).unwrap();
    std::fs::create_dir_all(&pix).unwrap();

    let ids = pixiv_manager::core::scan_downloaded_ids(dir.path());
    assert!(
        ids.contains(&key),
        "twitter dir maps back to the namespaced id"
    );
    assert!(ids.contains(&456), "pixiv dir unchanged");
    assert_eq!(native_id(key), 12345);
    assert_eq!(provider_of(key), Provider::Twitter);
    assert_eq!(provider_of(456), Provider::Pixiv);

    // The Extra tab's local scan recognizes tweets too.
    let (local, dirs) =
        pixiv_manager::core::scan_local_illusts(dir.path(), &std::collections::HashSet::new());
    assert!(local.iter().any(|i| i.id == key));
    assert_eq!(dirs.get(&key), Some(&tw));
}
#[test]
#[ignore]
fn live_twitter_smoke() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../twitter_cookies.txt");
    assert!(path.is_file(), "expected {}", path.display());
    let creds = pixiv_manager::twitter::cookies::load_cookies_file(&path).expect("cookies parse");
    let client = pixiv_manager::twitter::TwitterApiClient::new(creds, None).expect("client");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        client.viewer().await.expect("viewer()");

        let likes = client.likes(None).await.expect("likes()");
        assert!(!likes.items.is_empty(), "likes page has photo tweets");
        assert!(likes.next_cursor.is_some(), "likes page has a next cursor");
        let first = &likes.items[0];
        assert!(first.page_count() >= 1);
        assert!(!first.meta_pages.is_empty());
        assert!(first.meta_pages[0]
            .image_urls
            .original
            .as_deref()
            .unwrap()
            .contains("name=orig"));

        let tweet = client
            .tweet(pixiv_manager::media::native_id(first.id))
            .await
            .expect("tweet()");
        assert_eq!(tweet.id, first.id);

        let (replies, _cursor) = client
            .replies(pixiv_manager::media::native_id(first.id), None)
            .await
            .expect("replies()");
        eprintln!("first like has {} replies", replies.len());

        let home = client
            .home_timeline(TwitterFeedMode::ForYou, None)
            .await
            .expect("home_timeline(ForYou)");
        assert!(!home.items.is_empty(), "home feed has photo tweets");
        let following = client
            .home_timeline(TwitterFeedMode::Following, None)
            .await
            .expect("home_timeline(Following)");
        eprintln!(
            "home: {} photo tweets, following: {} photo tweets",
            home.items.len(),
            following.items.len()
        );

        // The original media URL downloads with the same browser UA the app
        // sends (twimg rejects some library agents).
        let url = first.meta_pages[0]
            .image_urls
            .original
            .clone()
            .expect("orig url");
        let resp = reqwest::Client::new()
            .get(&url)
            .header("User-Agent", pixiv_manager::twitter::USER_AGENT)
            .send()
            .await
            .expect("media request");
        assert!(
            resp.status().is_success(),
            "twimg media status {}",
            resp.status()
        );
    });
}
