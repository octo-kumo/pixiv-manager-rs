//! Reproducible synthetic baseline. Run optimized with
//! cargo test --locked -p pixiv-manager --test library_workload --config 'profile.test.opt-level=3' -- --ignored --nocapture
use pixiv_manager::{
    app::query::{Context, Query},
    intelligence::{Index, Results},
    io::library::BookmarkLibrary,
    search::{Catalog, SearchPlan, SearchSpec},
    test_util::mock_illust,
};
use std::{fs, hint::black_box, time::Instant};

#[test]
#[ignore = "100k work storage and search benchmark"]
fn storage_and_queries() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("bookmarks.json");
    let dir = file.with_extension("store");
    let mut library = BookmarkLibrary::default();
    library.full_rebuild((1..=100_000).map(mock_illust).collect());
    let baseline = serde_json::to_vec_pretty(&library).unwrap();
    fs::write(&file, &baseline).unwrap();
    drop(library);
    let mut migrated = BookmarkLibrary::try_load(&file).unwrap();
    let inventory = || {
        fs::read_dir(&dir)
            .unwrap()
            .map(|f| {
                let f = f.unwrap();
                (f.file_name(), f.metadata().unwrap().len())
            })
            .collect::<std::collections::HashMap<_, _>>()
    };
    let before = inventory();
    let active: u64 = before.values().sum();
    migrated.merge(vec![mock_illust(100001)]);
    let start = Instant::now();
    migrated.save_atomic(&file).unwrap();
    let save = start.elapsed();
    let delta: u64 = inventory()
        .iter()
        .filter(|(key, _)| *key == "current" || !before.contains_key(*key))
        .map(|(_, size)| size)
        .sum();
    println!(
        "JSON {} bytes, blocks {active}, single addition {delta} bytes in {save:?}",
        baseline.len()
    );
    let index = Index::default();
    let catalog = Catalog::new(migrated.illusts, vec![], &index);
    let expression = "views:>1000 pages:>2";
    let context = Context {
        now: chrono::Utc::now(),
        downloaded: &catalog.downloaded,
    };
    let old = Query::parse(expression);
    let plan = SearchPlan::compile(expression, SearchSpec::default()).unwrap();
    let mut times = vec![];
    for _ in 0..11 {
        let start = Instant::now();
        let old_rows: Vec<_> = catalog
            .documents
            .iter()
            .filter(|d| old.matches(&d.work, &context))
            .map(|d| d.work.id)
            .collect();
        let baseline = start.elapsed();
        let start = Instant::now();
        let result = plan.execute(&catalog, &index, &Results::default(), || false);
        let elapsed = start.elapsed();
        assert!(old_rows.iter().copied().eq(result.iter().map(|h| h.key.id)));
        let start = Instant::now();
        black_box(catalog.suggestions("#tag", 4));
        times.push([baseline, elapsed, start.elapsed()]);
    }
    for i in 0..3 {
        times.sort_by_key(|t| t[i]);
        println!(
            "{} median {:?}",
            ["existing metadata", "unified metadata", "suggestions"][i],
            times[5][i]
        )
    }
}

#[test]
#[ignore = "synthetic desktop search timings at three library sizes"]
fn desktop_queries() {
    use pixiv_manager::intelligence::{Page, PageKey};
    for n in [1_000, 10_000, 100_000] {
        let index = Index {
            pages: (1..=n)
                .map(|id| Page {
                    key: PageKey { id, page: 0 },
                    path: Default::default(),
                    width: 500,
                    height: 500,
                    tags: vec![],
                    embedding: vec![],
                    identity: vec![],
                })
                .collect(),
            ..Default::default()
        };
        let works = (1..=n)
            .map(|id| {
                let mut w = mock_illust(id);
                w.tags[0].name = format!("tag_{}", id % 1000);
                w
            })
            .collect();
        let start = Instant::now();
        let catalog = Catalog::new(works, vec![], &index);
        println!("{n} works, catalog {:?}", start.elapsed());
        for expr in [
            "#",
            "#ca",
            "order:date",
            "views:>1000 pages:>2",
            "+#tag_42",
            "cat",
        ] {
            let plan = SearchPlan::compile(expr, SearchSpec::default()).unwrap();
            let mut times = vec![];
            for _ in 0..11 {
                let start = Instant::now();
                if expr.starts_with('#') {
                    black_box(catalog.suggestions(expr, expr.len()));
                } else {
                    black_box(plan.execute(&catalog, &index, &Results::default(), || false));
                }
                times.push(start.elapsed());
            }
            times.sort_unstable();
            println!("{expr} median {:?}", times[5]);
        }
    }
}
