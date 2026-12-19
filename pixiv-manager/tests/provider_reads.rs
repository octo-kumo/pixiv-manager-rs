//! Opt-in checks for isolated, exported credentials. The only network
//! operations here are authentication, page reads, and comment reads.
use pixiv_manager::{
    app::services::online::{Feed, Session},
    io::config,
};
#[tokio::test]
#[ignore = "requires an isolated PIXIV_MANAGER_CONFIG_DIR and exported credentials"]
async fn exported_provider_reads() {
    assert!(std::env::var_os("PIXIV_MANAGER_CONFIG_DIR").is_some_and(|v| !v.is_empty()));
    let settings = config::try_load_config().unwrap().unwrap_or_default();
    let mut api = Session::default();
    let feeds = if std::env::var_os("PIXIV_MANAGER_TEST_PIXIV").is_some() {
        vec![Feed::PixivBookmarks, Feed::Following, Feed::Ranking]
    } else {
        vec![
            Feed::Twitter(Default::default()),
            Feed::Likes,
            Feed::Bilibili,
        ]
    };
    let mut failures = 0;
    if feeds.iter().any(|f| matches!(f, Feed::Bilibili)) {
        match api.check_bilibili(&settings).await {
            Ok(due) => eprintln!("Bilibili renewal requested {due}"),
            Err(e) => {
                eprintln!("{e}");
                failures += 1;
            }
        }
    }
    for feed in feeds {
        let label = feed.title();
        match api.page(&settings, &feed, None).await {
            Ok((items, next)) => {
                eprintln!(
                    "{label} returned {} works, pagination {}",
                    items.len(),
                    next.is_some()
                );
                if let Some(work) = items.first() {
                    match api.comments(&settings, work, None).await {
                        Ok(page) => eprintln!("{label} returned {} comments", page.comments.len()),
                        Err(e) => {
                            eprintln!("{label} {e}");
                            failures += 1;
                        }
                    }
                }
                if let Some(cursor) = next {
                    match api.page(&settings, &feed, Some(&cursor)).await {
                        Ok((items, _)) => {
                            eprintln!("{label} second page returned {} works", items.len())
                        }
                        Err(e) => {
                            eprintln!("{label} pagination {e}");
                            failures += 1;
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("{label} {e}");
                failures += 1;
            }
        }
    }
    assert_eq!(failures, 0);
}
