use super::*;
use crate::media::twitter_key;

fn page(id: u64, number: usize, tags: &[(&str, f32)]) -> Page {
    Page {
        key: PageKey { id, page: number },
        path: Default::default(),
        width: 1500,
        height: 900,
        tags: tags
            .iter()
            .map(|&(name, score)| Tag {
                name: name.to_owned(),
                score,
                character: false,
            })
            .collect(),
        embedding: vec![],
        identity: vec![],
    }
}

#[test]
fn exactly_one_matching_page_per_post_and_no_cross_page_conjunctions() {
    let index = Index {
        pages: vec![
            page(1, 0, &[("white_hair", 0.55), ("glasses", 0.65)]),
            page(1, 1, &[("white_hair", 0.8)]),
            page(2, 0, &[("white_hair", 0.9), ("glasses", 0.8)]),
            page(3, 0, &[("white_hair", 0.96)]),
            page(3, 1, &[("looking_back", 0.93)]),
        ],
        ..Index::default()
    };
    let hits = search(&index, "+\"white hair\" -auto:メガネ", None)
        .unwrap()
        .hits;
    assert_eq!(
        hits.iter().map(|h| h.key).collect::<Vec<_>>(),
        [index.pages[3].key, index.pages[1].key]
    );
    assert!(search(&index, "auto:白髪 +回眸", None)
        .unwrap()
        .hits
        .is_empty());
    // The same concepts in prose are soft; Chinese doesn't need spaces.
    let result = search(&index, "回头看的白发少女", None).unwrap();
    assert_eq!(result.suggestions, ["looking_back", "white_hair"]);
    assert_eq!(result.hits[0].key, index.pages[3].key);
    assert!(search(&index, "completely unseen concept", None)
        .unwrap()
        .hits
        .is_empty());
    assert!(search(&index, "semantic:\"white hair\"", None).is_err());
}

#[test]
fn native_id_precision_and_namespaces_survive_local_metatags() {
    let id = 1_777_777_777_777_777_000;
    let index = Index {
        pages: vec![
            page(id, 0, &[]),
            page(twitter_key(id), 0, &[]),
            page(twitter_key(id), 1, &[]),
            page(twitter_key(id + 1), 0, &[]),
        ],
        ..Index::default()
    };
    let query = format!("source:x is:landscape width:>=1k mpixels:1..2 id:{id}");
    let hits = search(&index, &query, None).unwrap().hits;
    assert_eq!(
        hits.iter().map(|h| h.key.id).collect::<Vec<_>>(),
        [twitter_key(id)]
    );
    let hits = search(&index, "-source:pixiv ~is:multi ~pages:>10", None)
        .unwrap()
        .hits;
    assert_eq!(
        hits.iter().map(|h| h.key.id).collect::<Vec<_>>(),
        [twitter_key(id)]
    );
    assert!(search(&index, "user:someone", None).is_err());
    assert!(search(&index, "is:no_such_flag", None).is_err());
}

#[test]
fn corrections_override_soft_evidence_and_calibrated_cutoffs_are_strict() {
    let mut p = page(
        1,
        0,
        &[("snow", 0.48), ("rain", 0.99), ("hatsune_miku", 0.63)],
    );
    p.tags[2].character = true;
    let mut index = Index {
        pages: vec![p],
        ..Index::default()
    };
    let edits = index.edits.entry(index.pages[0].key).or_default();
    edits.remove.push("rain".into());
    edits.add.insert("sunset".into(), false);
    assert_eq!(
        effective_tags(&index, &index.pages[0])
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["sunset"]
    );
    assert!(search(&index, "rain", None).unwrap().hits.is_empty());
    assert!(search(&index, "character:夕焼け", None)
        .unwrap()
        .hits
        .is_empty());
    assert_eq!(
        search(&index, "auto:日落", None).unwrap().hits[0].matches,
        ["sunset (manual)"]
    );
    index.ensemble = true;
    index.vocabulary = vocabulary(&index);
    assert_eq!(suggest(&index, "-character:初音"), ["hatsune_miku"]);
    assert_eq!(
        search(&index, "character:ミク +雪", None).unwrap().hits[0].matches,
        ["snow", "hatsune_miku"]
    );
}

#[test]
fn inferred_character_is_not_saved_and_user_rejection_wins() {
    let mut index = Index {
        pages: vec![page(1, 0, &[]), page(2, 0, &[])],
        ..Index::default()
    };
    index.pages[0].identity = vec![1.0];
    index.pages[1].identity = vec![0.8];
    index
        .edits
        .entry(index.pages[0].key)
        .or_default()
        .references
        .push("new_face".into());
    let query = "character:new_face";
    assert!(needs_engine(&index, query));
    let hits = search(&index, query, None).unwrap().hits;
    assert_eq!(hits[0].matches, ["new_face (reference)"]);
    let plan = Plan::parse(query).unwrap();
    let p = &index.pages[1];
    let mut labels = Labels::new(&index, p);
    labels.infer(Some(("new_face", 0.01)), false);
    let hard = plan.filter(p, labels, false).unwrap();
    let row = Candidate {
        page: p,
        labels,
        hard,
        visual: None,
        anchor: None,
        sparse: 0.0,
        score: hard,
    };
    assert_eq!(row.hit(&plan, &[]).matches, ["new_face (CCIP estimate)"]);
    assert!(effective_tags(&index, p).is_empty());
    index
        .edits
        .entry(p.key)
        .or_default()
        .remove
        .push("new_face".into());
    let mut labels = Labels::new(&index, p);
    labels.infer(Some(("new_face", 0.01)), false);
    assert_eq!(plan.filter(p, labels, false), None);
}

#[test]
fn similarity_uses_the_requested_page_not_the_source_post_or_runtime() {
    let mut index = Index {
        pages: vec![
            page(1, 0, &[]),
            page(1, 1, &[]),
            page(2, 0, &[]),
            page(3, 0, &[]),
            page(4, 0, &[]),
        ],
        vision: Some(Pack::Base),
        ..Index::default()
    };
    index.pages[0].embedding = vec![1.0, 0.0];
    index.pages[1].embedding = vec![0.0, 1.0];
    index.pages[2].embedding = vec![1.0, 0.0];
    index.pages[3].embedding = vec![0.6, 0.8];
    assert!(!needs_engine(&index, "similar:1:1"));
    let hits = search(&index, "similar:1:1", None).unwrap().hits;
    assert_eq!(hits.iter().map(|h| h.key.id).collect::<Vec<_>>(), [3, 2]);
    assert!(search(&index, "similar:1:2", None).is_err());
    assert!(search(&index, "identity:1", None).is_err());
    assert!(search(&index, "similar:1:1:0", None).is_err());
}

#[test]
fn distinctive_top_32_tags_boost_rank_but_do_not_filter() {
    let mut index = Index::default();
    for id in 0..64 {
        let mut tags = vec![("signature", 1.0)];
        if (2..=4).contains(&id) {
            tags.push(("scarf", 0.9));
        }
        if id >= 32 {
            tags.push(("sun", 0.95));
        }
        index.pages.push(page(id, 0, &tags));
    }
    let mut rows = index
        .pages
        .iter()
        .map(|p| Candidate {
            page: p,
            labels: Labels::new(&index, p),
            hard: 1.0,
            anchor: None,
            visual: Some(1.0 - p.key.id as f32 / 64.0),
            sparse: 0.0,
            score: 0.0,
        })
        .collect::<Vec<_>>();
    let (_, suggestions) = ranking::rank(&index, &mut rows, &[], &[], true, false);
    assert_eq!(suggestions, ["scarf"]);
    let best = rows
        .iter()
        .max_by(|a, b| a.score.total_cmp(&b.score))
        .unwrap();
    assert_eq!(best.page.key.id, 2);
    assert!(rows
        .iter()
        .any(|row| row.page.key.id == 0 && row.score > 0.0));
}

#[test]
fn keyword_suggestions_reserve_space_for_semantic_synonyms() {
    let index = Index {
        keyword_vectors: vec![
            ("hat".into(), vec![0.8, 0.6]),
            ("glasses".into(), vec![1.0, 0.0]),
        ],
        ..Index::default()
    };
    let keywords = ranking::keywords(&index, &[1.0, 0.0]).unwrap();
    let visual = [
        ("hat", 0.5),
        ("scarf", 0.25),
        ("shirt", 0.15),
        ("hood", 0.1),
    ];
    let suggestions = ranking::suggestions(&["hat".into()], &visual, &keywords);
    assert_eq!(suggestions, ["hat", "scarf", "shirt", "glasses", "hood"]);
}
