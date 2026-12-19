//! Provider-specific download layout and opt-in read-only network checks.
use pixiv_manager::media::{bilibili_key, is_bilibili, native_id, provider_of, Provider};
#[test]
fn download_dirs_and_scanner_namespace_bilibili_items() {
    let dir = tempfile::tempdir().expect("temp dir");
    let key = bilibili_key(1205134739172753431);
    let path = pixiv_manager::core::download_dir(dir.path(), key, "title");
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        "bl_1205134739172753431"
    );
    std::fs::create_dir_all(&path).unwrap();

    let ids = pixiv_manager::core::scan_downloaded_ids(dir.path());
    assert!(ids.contains(&key));
    assert_eq!(native_id(key), 1205134739172753431);
    assert_eq!(provider_of(key), Provider::Bilibili);
    assert!(is_bilibili(key));

    let (local, dirs) =
        pixiv_manager::core::scan_local_illusts(dir.path(), &std::collections::HashSet::new());
    assert!(local.iter().any(|i| i.id == key));
    assert_eq!(dirs.get(&key), Some(&path));
}
#[test]
#[ignore]
fn live_bilibili_smoke() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../bilibili_cookies.txt");
    assert!(path.is_file(), "expected {}", path.display());
    let creds = pixiv_manager::bilibili::cookies::load_cookies_file(&path).expect("cookies parse");
    let client = pixiv_manager::bilibili::BilibiliApiClient::new(creds, None).expect("client");
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        client.nav().await.expect("nav()");

        // Fixed-user feed (the uid from the request).
        let space = client
            .space_feed(2105955, None)
            .await
            .expect("space_feed()");
        assert!(!space.items.is_empty(), "space feed has image dynamics");
        let first = &space.items[0];
        eprintln!("first create_date: {:?}", first.create_date);
        assert!(first.create_date.is_some(), "dynamic has a timestamp");
        assert!(first.meta_pages[0]
            .image_urls
            .original
            .as_deref()
            .unwrap()
            .starts_with("https://"));
        assert!(first
            .provider_data
            .as_ref()
            .and_then(|d| d.comment_oid.as_ref())
            .is_some());
        eprintln!("space feed: {} image dynamics", space.items.len());

        // Following feed pagination.
        let following = client.following_feed(1).await.expect("following_feed(1)");
        let following2 = client.following_feed(2).await.expect("following_feed(2)");
        assert!(!following.items.is_empty());
        assert!(!following2.items.is_empty());
        eprintln!(
            "following: page1 {} items, page2 {} items",
            following.items.len(),
            following2.items.len()
        );

        // Detail by id round-trips to the same namespaced id.
        let detail = client
            .dynamic(pixiv_manager::media::native_id(first.id))
            .await
            .expect("dynamic()");
        assert_eq!(detail.id, first.id);

        // Comments (page 1).
        let oid = first
            .provider_data
            .as_ref()
            .and_then(|d| d.comment_oid.clone())
            .unwrap();
        let comments = client.comments(&oid, 1).await.expect("comments()");
        eprintln!("first dynamic has {} comments", comments.comments.len());
        assert!(!comments.comments.is_empty());

        // The original image downloads over https.
        let url = first.meta_pages[0]
            .image_urls
            .original
            .clone()
            .expect("orig");
        let resp = reqwest::Client::new()
            .get(&url)
            .header("User-Agent", pixiv_manager::bilibili::USER_AGENT)
            .send()
            .await
            .expect("media request");
        assert!(resp.status().is_success(), "media status {}", resp.status());
        eprintln!(
            "media download ok ({} bytes)",
            resp.content_length().unwrap_or(0)
        );
    });
}

#[tokio::test]
async fn renewal_status_is_a_single_read_and_rejects_unknown_state() {
    use pixiv_manager::bilibili::{cookies::parse_netscape, BilibiliApiClient, BilibiliError};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn check(body: &str) -> Result<bool, BilibiliError> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let creds=parse_netscape(".bilibili.com\tTRUE\t/\tTRUE\t0\tSESSDATA\tfixture\n.bilibili.com\tTRUE\t/\tTRUE\t0\tDedeUserID\t17\n").unwrap();
        let api = BilibiliApiClient::new_with_base(
            creds,
            None,
            format!("http://{}", listener.local_addr().unwrap()),
        )
        .unwrap();
        let server = async {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "GET /x/passport-login/web/cookie/info HTTP/1.1\r\n");
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let reply=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
            stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, api.needs_refresh()).1
        })
        .await
        .unwrap()
    }
    assert!(check(r#"{"code":0,"data":{"refresh":true}}"#)
        .await
        .unwrap());
    assert!(!check(r#"{"code":0,"data":{"refresh":false}}"#)
        .await
        .unwrap());
    assert!(matches!(
        check(r#"{"code":0,"data":{}}"#).await,
        Err(BilibiliError::Decode(_))
    ));
    assert!(matches!(
        check(r#"{"code":-101,"message":"expired"}"#).await,
        Err(BilibiliError::Auth(_))
    ));
}
