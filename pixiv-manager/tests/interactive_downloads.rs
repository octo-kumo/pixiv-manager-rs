//! Exercise the actual queue, pooled client, progress and atomic file writes
//! against a loopback server. Neither response finishes before both start.
use pixiv_manager::{
    app::{
        services::online::{Session, Transfers},
        state::Settings,
    },
    core,
    io::{library::DownloadQueue, paths::AppPaths},
    media,
    test_util::mock_illust,
};
use pixivj_rs::model::MetaSinglePage;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::{timeout, Duration},
};

#[test]
fn viewer_keeps_page_numbers_when_an_original_is_missing() {
    let mut work = mock_illust(19);
    work.meta_single_page = None;
    work.meta_pages = serde_json::from_value(serde_json::json!([
        {"image_urls": {"large": "preview.jpg"}},
        {"image_urls": {"original": "second.png"}}
    ]))
    .unwrap();
    assert_eq!(core::original_url(&work, 0), None);
    assert_eq!(core::original_url(&work, 1), Some("second.png"));
    assert_eq!(core::original_url(&work, 2), None);
}

#[tokio::test]
async fn twitter_transfers_overlap_and_report_independent_progress() {
    let gallery = tempfile::tempdir().unwrap();
    let settings = Settings {
        gallery_path: Some(gallery.path().to_owned()),
        ..Default::default()
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut session = Session::default();
    let transfers = Transfers::default();
    let ids = [media::twitter_key(101), media::twitter_key(102)];
    let mut tasks = tokio::task::JoinSet::new();
    for id in ids {
        let mut work = mock_illust(id);
        work.page_count = Some(1);
        work.meta_single_page = Some(MetaSinglePage {
            original_image_url: Some(format!("http://{addr}/{id}.jpg")),
        });
        let mut worker = session.worker(&settings, false).await.unwrap();
        let updates = transfers.clone();
        let settings = settings.clone();
        tasks.spawn(async move { worker.download(&settings, work, updates).await });
    }
    timeout(Duration::from_secs(10), async {
        let mut sockets = vec![];
        for _ in ids {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n1234")
                .await
                .unwrap();
            sockets.push(socket);
        }
        while !ids
            .iter()
            .all(|id| transfers.snapshot().get(id) == Some(&0.5))
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        for mut socket in sockets {
            socket.write_all(b"5678").await.unwrap();
        }
        while let Some(job) = tasks.join_next().await {
            job.unwrap().unwrap();
        }
    })
    .await
    .expect("both downloads should reach 50% before either can finish");
    assert!(transfers.snapshot().is_empty());
    for id in ids {
        let dir = core::download_dir(gallery.path(), id, "");
        let files = core::download_pages(&dir, id).unwrap();
        assert_eq!(std::fs::read(&files[&0]).unwrap(), b"12345678");
    }
    let q = DownloadQueue::open(&AppPaths::discover().download_queue_file()).unwrap();
    assert!(q.remaining.is_empty() && q.failed.is_empty());
}
