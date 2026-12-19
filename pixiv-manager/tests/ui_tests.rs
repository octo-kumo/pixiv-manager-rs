//! Fixture coverage for the shared gallery. Render and input tests live in desktop/tests.rs.
use pixiv_manager::search::{Catalog, Scope, SearchPlan, SearchSpec};
use pixivj_rs::model::*;
fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{}",
        env!("CARGO_MANIFEST_DIR"),
        name
    ))
    .expect("fixture missing")
}

fn parse<T: serde::de::DeserializeOwned>(name: &str) -> T {
    serde_json::from_str(&fixture(name)).expect("fixture parse")
}

fn recommended_illusts() -> Vec<Illustration> {
    let rec: RecommendedIllusts = parse("recommended.json");
    rec.illusts
}

fn multi_page_detail() -> IllustDetail {
    parse("detail_multi.json")
}

fn comments_fixture() -> Vec<Comment> {
    let c: Comments = parse("comments.json");
    c.comments
}

fn user_detail_fixture() -> UserDetail {
    parse("user_detail.json")
}

fn user_illusts_fixture() -> Vec<Illustration> {
    let u: UserIllusts = parse("user_illusts.json");
    u.illusts
}

fn bookmarks_fixture() -> Vec<Illustration> {
    let b: SearchedIllusts = parse("bookmarks.json");
    b.illusts
}

#[test]
fn gallery_renders_fixture_illusts() {
    for works in [
        recommended_illusts(),
        bookmarks_fixture(),
        user_illusts_fixture(),
    ] {
        let n = works.len();
        let index = Default::default();
        let catalog = Catalog::new(works, vec![], &index);
        let plan = SearchPlan::compile(
            "",
            SearchSpec {
                scope: Scope::Bookmarks,
                ..Default::default()
            },
        )
        .unwrap();
        let hits = plan.execute(&catalog, &index, &Default::default(), || false);
        assert_eq!(hits.len(), n);
        assert!(n > 0);
        for hit in hits {
            assert_eq!(catalog.documents[hit.row].work.id, hit.key.id);
        }
    }
}
#[test]
fn viewer_multipage_artist_and_comments() {
    assert!(multi_page_detail().illust.page_count() > 1);
    assert!(user_detail_fixture().user.id > 0);
    assert!(!comments_fixture().is_empty());
}
