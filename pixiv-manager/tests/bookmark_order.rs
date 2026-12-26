//! The one-time bookmark order repair runs at startup without user action.
//! Offline: it must only skip providers it cannot reach, never fail them.

use pixiv_manager::app::services::online::Session;
use pixiv_manager::app::state::Settings;
use pixiv_manager::io::library::BookmarkLibrary;
use pixiv_manager::io::paths::AppPaths;
use pixiv_manager::media::twitter_key;
use pixiv_manager::test_util::mock_illust;
use std::sync::atomic::AtomicBool;

#[tokio::test]
async fn repair_waits_for_credentials_and_skips_absent_providers() {
    let paths = AppPaths::discover();
    let marker = paths.bookmark_order_file();
    let save = |ids: &[u64]| {
        let file = paths.bookmarks_file();
        let mut library = BookmarkLibrary::try_load(&file).unwrap();
        for work in library.illusts.clone() {
            library.remove(work.id);
        }
        library.prepend(ids.iter().copied().map(mock_illust).collect());
        library.save_atomic(&file).unwrap();
    };
    let repair = || async {
        Session::default()
            .repair_bookmark_order(&Settings::default(), &AtomicBool::new(false))
            .await
    };

    // Signed out of both providers that have bookmarks: retry next launch.
    save(&[1, twitter_key(2)]);
    assert_eq!(repair().await, Ok(false));
    assert!(!marker.exists());

    // Without Twitter likes there is nothing to repair for Twitter.
    save(&[1]);
    assert_eq!(repair().await, Ok(false));
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "twitter");

    save(&[]);
    assert_eq!(repair().await, Ok(false));
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "twitter\npixiv");
}
