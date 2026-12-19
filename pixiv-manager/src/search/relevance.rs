//! Local bookmark retrieval. Each concept gets one vote per page, even if
//! both the original tag and its translation resolve to the same label.
use super::*;
use crate::intelligence::search::cosine;

type Location = (usize, Option<usize>);

#[derive(Clone, Copy, Default)]
struct Evidence<'a> {
    strength: f32,
    exact: bool,
    tag: &'a str,
}

struct Concept<'a> {
    text: String,
    weight: f32,
    matches: HashMap<Location, Evidence<'a>>,
}

pub(super) struct Relevance<'a> {
    concepts: Vec<Concept<'a>>,
    total: f32,
}

impl Posting {
    fn strength(&self) -> f32 {
        if self.source & EDIT != 0 {
            1.
        } else if self.source & AUTO != 0 {
            self.confidence.clamp(0., 1.) * 0.9
        } else if self.source & TRANSLATED != 0 {
            0.94
        } else {
            0.98
        }
    }
}

// Preserve recognized phrases ("blue hair") as a single concept. A
// frequently occurring word within one shouldn't outvote the whole phrase.
fn phrases(words: &[String], catalog: &Catalog, index: &Index) -> Vec<(String, String)> {
    let mut result = vec![];
    let mut rest = words;
    while !rest.is_empty() {
        for n in (1..=rest.len().min(6)).rev() {
            // Selected tags remain distinct even if their concatenation
            // happens to be another tag.
            if n > 1 && rest[..n].iter().any(|s| s.starts_with('#')) {
                continue;
            }
            let text = rest[..n].join(" ").trim_start_matches('#').to_owned();
            let key = canonical(&text);
            let key = index.collection.aliases.get(&key).cloned().unwrap_or(key);
            if n == 1 || catalog.tags.contains_key(&key) {
                if !key.is_empty() && !result.iter().any(|(_, k)| k == &key) {
                    result.push((text, key));
                }
                rest = &rest[n..];
                break;
            }
        }
    }
    result
}

// Cosine of binary incidence vectors, discounted for chance overlap and
// small sample sizes. A whole-work label can support any of its pages,
// but labels on separate pages cannot create a connection.
fn association(common: usize, a: usize, b: usize, size: f32) -> f32 {
    if common < 2 {
        return 0.;
    }
    let product = a as f32 * b as f32;
    let support = common as f32;
    let excess = (support - product / size).max(0.);
    excess / product.sqrt() * support / (support + 2.)
}

fn partial(key: &str, tag: &str) -> f32 {
    if key.len() < 3 || tag.len() < 3 {
        return 0.;
    }
    if tag.contains(key) {
        if tag.split('_').any(|t| t == key) || !key.is_ascii() {
            return 0.62;
        }
        if tag.starts_with(key) || key.len() >= 5 {
            return 0.38;
        }
    }
    if key.split('_').any(|part| part == tag) {
        return 0.32;
    }
    0.
}

impl<'a> Relevance<'a> {
    pub fn build(
        plan: &SearchPlan,
        catalog: &'a Catalog,
        index: &Index,
        cancel: &impl Fn() -> bool,
    ) -> Self {
        let mut concepts = vec![];
        let size = catalog.bookmarks.max(1) as f32;
        let mask = plan.spec.mask();
        let eligible = |p: &&Posting| p.row < catalog.bookmarks && p.source & mask != 0;
        let phrases = phrases(&plan.words, catalog, index);
        let requested: HashSet<_> = phrases
            .iter()
            .map(|(_, key)| key.as_str())
            .chain(plan.tags.iter().map(|term| term.tag.as_str()))
            .collect();
        for (text, key) in &phrases {
            let mut seed = HashSet::new();
            let mut works = vec![false; catalog.bookmarks];
            let mut df = 0;
            for p in catalog
                .tags
                .get(key)
                .into_iter()
                .flat_map(|posts| &posts.items)
                .filter(eligible)
            {
                seed.insert((p.row, p.page));
                if !works[p.row] {
                    df += 1;
                    works[p.row] = true;
                }
            }
            // Smoothed inverse document frequency. Cap it so a typo or
            // singleton cannot dominate every other concept in the query.
            let weight = 1. + ((size + 1.) / (df as f32 + 1.)).ln().min(4.);
            let vector = index
                .keyword_vectors
                .binary_search_by(|(name, _)| name.cmp(key))
                .ok()
                .map(|i| &index.keyword_vectors[i].1);
            // A translation provided on one work is useful for other
            // occurrences of that original tag, including older imports.
            let translations = catalog
                .translations
                .get(key)
                .filter(|_| plan.spec.translations && plan.spec.provider);
            let mut candidates = vec![];
            for (i, (name, posts)) in catalog.tags.iter().enumerate() {
                if i % 256 == 0 && cancel() {
                    return Self {
                        concepts: vec![],
                        total: 1.,
                    };
                }
                // A requested tag already casts its own vote. Reusing
                // it as a neighbour would reward missing query terms.
                if name != key && requested.contains(name.as_str()) {
                    continue;
                }
                let mut related = 0.;
                if df >= 2 && name != key {
                    let (mut count, mut common) = (0, 0);
                    let (mut last, mut matched) = (None, None);
                    for p in posts.items.iter().filter(eligible) {
                        if last.replace(p.row) != Some(p.row) {
                            count += 1;
                        }
                        if matched != Some(p.row)
                            && works[p.row]
                            && (p.page.is_none()
                                || seed.contains(&(p.row, None))
                                || seed.contains(&(p.row, p.page)))
                        {
                            matched = Some(p.row);
                            common += 1;
                        }
                    }
                    related = association(common, df, count, size);
                }
                if let Some(query) = vector {
                    if let Ok(i) = index.keyword_vectors.binary_search_by(|(k, _)| k.cmp(name)) {
                        let similarity = cosine(query, &index.keyword_vectors[i].1).unwrap_or(0.);
                        // Multilingual E5 similarities have a high baseline.
                        related = related.max(((similarity - 0.80) / 0.20).clamp(0., 1.) * 0.8);
                    }
                }
                let strength = if name == key {
                    1.
                } else if translations.is_some_and(|names| names.contains(name)) {
                    0.90
                } else {
                    partial(key, name).max(related * 0.8)
                };
                if strength >= 0.08 {
                    candidates.push((name, posts, strength));
                }
            }
            // Bound expansion of generic terms. Lexical matches stay available
            // even when a library contains many related tags.
            candidates.sort_by(|a, b| b.2.total_cmp(&a.2));
            let mut matches = HashMap::<Location, Evidence>::new();
            for (rank, (name, posts, strength)) in candidates.into_iter().enumerate() {
                if rank >= 24 && partial(key, name) == 0. {
                    continue;
                }
                for p in posts.items.iter().filter(eligible) {
                    let entry = matches.entry((p.row, p.page)).or_default();
                    let score = strength * p.strength();
                    let exact = name == key;
                    if (exact, score) > (entry.exact, entry.strength) {
                        *entry = Evidence {
                            strength: score,
                            exact,
                            tag: name,
                        };
                    }
                }
            }
            concepts.push(Concept {
                text: text.clone(),
                weight,
                matches,
            });
        }
        let total = concepts.iter().map(|c| c.weight).sum::<f32>().max(1.);
        Self { concepts, total }
    }

    pub fn score(&self, row: usize, page: usize, text: &str, reasons: &mut Vec<String>) -> f32 {
        let mut exact = 0;
        let mut sum = 0.;
        for c in &self.concepts {
            let best = [None, Some(page)]
                .into_iter()
                .filter_map(|p| c.matches.get(&(row, p)))
                .max_by(|a, b| {
                    a.exact
                        .cmp(&b.exact)
                        .then_with(|| a.strength.total_cmp(&b.strength))
                });
            let in_text = text.contains(&c.text);
            let mut strength = if in_text {
                0.65
            } else if c.text.contains(' ') {
                // A phrase recognized as a tag can still be broken up
                // across the title and caption of an untagged work.
                let mut words = c.text.split_whitespace().filter(|word| word.len() >= 3);
                let count = words.clone().count().max(1);
                0.35 * words.by_ref().filter(|word| text.contains(*word)).count() as f32
                    / count as f32
            } else {
                0.
            };
            if let Some(hit) = best {
                if hit.exact {
                    exact += 1;
                    reasons.push(hit.tag.to_owned());
                } else {
                    reasons.push(format!("{} → {}", c.text, hit.tag));
                }
                strength = hit.strength.max(strength);
            }
            if in_text || (strength > 0. && best.is_none()) {
                if best.is_some() {
                    strength += 0.06;
                }
                reasons.push(format!("Metadata · {}", c.text));
            }
            sum += strength * c.weight;
        }
        // Reserve a separate band for complete tag matches. Secondary
        // signals can reorder that band, but cannot push a partial above it.
        sum / self.total
            + if exact > 0 && exact == self.concepts.len() {
                2.
            } else {
                0.
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        intelligence::{Hit, Page, Tag},
        test_util::mock_illust,
    };

    fn work(id: u64, names: &[&str]) -> Illustration {
        let mut item = mock_illust(id);
        item.tags = names
            .iter()
            .map(|name| pixivj_rs::model::Tag {
                name: (*name).into(),
                translated_name: None,
            })
            .collect();
        item
    }
    fn page(id: u64, page: usize, name: &str, score: f32) -> Page {
        Page {
            key: PageKey { id, page },
            path: Default::default(),
            width: 100,
            height: 100,
            tags: vec![Tag {
                name: name.into(),
                score,
                character: false,
            }],
            embedding: vec![],
            identity: vec![],
        }
    }
    fn run(catalog: &Catalog, index: &Index, query: &str, mode: Mode) -> Vec<SearchHit> {
        SearchPlan::compile(
            query,
            SearchSpec {
                mode,
                ..Default::default()
            },
        )
        .unwrap()
        .execute(catalog, index, &Default::default(), || false)
    }

    #[test]
    fn exact_then_distinctive_then_common_even_for_completed_tags() {
        let index = Index::default();
        let mut items: Vec<_> = (1..=10).map(|id| work(id, &["common"])).collect();
        items[0].tags[0].translated_name = Some("common".into());
        items.push(work(11, &["specific"]));
        items.push(work(12, &["specific", "common"]));
        let catalog = Catalog::new(items, vec![], &index);
        for query in ["specific common", "#specific #common"] {
            let hits = run(&catalog, &index, query, Mode::Smart);
            assert_eq!(hits.len(), 12);
            assert_eq!(hits[0].key.id, 12);
            assert_eq!(hits[1].key.id, 11);
            assert_eq!(hits[2].score, hits[3].score);
        }
        assert_eq!(
            run(&catalog, &index, "#specific #common", Mode::Strict).len(),
            1
        );
        assert_eq!(
            run(&catalog, &index, "+#specific #common", Mode::Smart).len(),
            1
        );
        assert_eq!(
            run(
                &catalog,
                &index,
                "#common #specific order:id_asc",
                Mode::Smart
            )[0]
            .key
            .id,
            1
        );
    }

    #[test]
    fn associations_expand_without_models_but_never_relax_filters() {
        let index = Index::default();
        let mut items: Vec<_> = (1..=24).map(|id| work(id, &["ubiquitous"])).collect();
        for id in 1..=4 {
            items[id - 1] = work(id as u64, &["seashore", "tideline", "ubiquitous"]);
        }
        items[4] = work(5, &["tideline", "ubiquitous"]);
        items[5] = work(6, &["tideline", "blocked", "ubiquitous"]);
        let catalog = Catalog::new(items, vec![work(25, &["seashore"])], &index);
        let hits = run(
            &catalog,
            &index,
            "#seashore -#blocked views:>=200 source:pixiv",
            Mode::Smart,
        );
        assert_eq!(
            hits.iter().map(|h| h.key.id).collect::<Vec<_>>(),
            [2, 3, 4, 5]
        );
        assert!(hits[3]
            .reasons
            .iter()
            .any(|reason| reason.contains("tideline")));
        assert!(run(&catalog, &index, "#seashore source:twitter", Mode::Smart).is_empty());
        assert_eq!(
            run(&catalog, &index, "provider:seashore", Mode::Smart).len(),
            4
        );
    }

    #[test]
    fn semantic_distance_and_page_confidence_are_both_used() {
        let index = Index {
            pages: vec![
                page(1, 0, "ocean", 0.51),
                page(1, 1, "ocean", 0.97),
                page(2, 0, "pond", 0.85),
            ],
            keyword_vectors: vec![
                ("ocean".into(), vec![0.98, 0.199]),
                ("pond".into(), vec![0.88, 0.475]),
                ("waterfront".into(), vec![1., 0.]),
            ],
            ..Default::default()
        };
        let catalog = Catalog::new(
            vec![work(2, &[]), work(1, &[]), work(3, &["waterfront"])],
            vec![],
            &index,
        );
        let hits = run(&catalog, &index, "#waterfront", Mode::Smart);
        assert_eq!(hits.iter().map(|h| h.key.id).collect::<Vec<_>>(), [3, 1, 2]);
        assert_eq!(hits[1].key.page, 1);
        let ranked = Results {
            hits: vec![Hit {
                key: PageKey { id: 2, page: 0 },
                score: 1.,
                matches: vec!["visual".into()],
            }],
            suggestions: vec![],
        };
        let plan = SearchPlan::compile("#waterfront", Default::default()).unwrap();
        let hits = plan.execute(&catalog, &index, &ranked, || false);
        assert_eq!(hits[0].key.id, 3);
        assert!(hits
            .iter()
            .any(|hit| hit.reasons.contains(&"visual".to_owned())));
        let plan = SearchPlan::compile(
            "#waterfront",
            SearchSpec {
                automatic: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(plan.intelligence.is_empty());
        assert_eq!(
            plan.execute(&catalog, &index, &Default::default(), || false)
                .len(),
            1
        );
    }

    #[test]
    fn requested_tags_cannot_vote_for_each_other() {
        let index = Index::default();
        let mut items: Vec<_> = (1..=20).map(|id| work(id, &[])).collect();
        items[0] = work(1, &["sailboat", "sunset"]);
        items[1] = work(2, &["sailboat", "sunset"]);
        items[2] = work(3, &["sailboat"]);
        let catalog = Catalog::new(items, vec![], &index);
        let hits = run(&catalog, &index, "#sailboat #sunset", Mode::Smart);
        assert_eq!(hits[2].reasons, ["sailboat"]);
        let required = run(&catalog, &index, "+#sailboat #sunset", Mode::Smart);
        assert_eq!(required.len(), 2);
    }

    #[test]
    fn provider_translations_help_older_bookmarks_and_respect_source_controls() {
        let index = Index::default();
        let older = work(1, &["架空作品"]);
        let mut recent = work(2, &["架空作品"]);
        recent.tags[0].translated_name = Some("Example series".into());
        let catalog = Catalog::new(vec![older, recent], vec![], &index);
        let hits = run(&catalog, &index, "#example_series", Mode::Smart);
        assert_eq!(hits.iter().map(|h| h.key.id).collect::<Vec<_>>(), [2, 1]);
        let plan = SearchPlan::compile(
            "#example_series",
            SearchSpec {
                translations: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(plan
            .execute(&catalog, &index, &Default::default(), || false)
            .is_empty());
    }

    #[test]
    fn separate_pages_cannot_teach_a_spurious_relationship() {
        let index = Index {
            pages: vec![
                page(1, 0, "kayak", 0.9),
                page(1, 1, "pencil", 0.9),
                page(2, 0, "kayak", 0.95),
                page(2, 1, "pencil", 0.9),
            ],
            ..Default::default()
        };
        let mut items: Vec<_> = (1..=12).map(|id| work(id, &[])).collect();
        items[2] = work(3, &["pencil"]);
        let catalog = Catalog::new(items, vec![], &index);
        let hits = run(&catalog, &index, "kayak", Mode::Smart);
        assert_eq!(hits.iter().map(|h| h.key.id).collect::<Vec<_>>(), [2, 1]);
    }
}
