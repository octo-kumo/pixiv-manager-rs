//! Offline page retrieval. All query evidence comes from the selected local
//! index or a user's corrections, never from provider tags or search APIs.
mod aliases;
mod filters;
mod identity;
mod ranking;
#[cfg(test)]
mod tests;

use super::{runtime::Engine, Edits, Hit, Index, Pack, Page, PageKey, Results, Tag};
pub(crate) use aliases::tag_prefix;
pub use aliases::{canonical, display, suggest};
use filters::{Anchor, Plan};
pub(crate) use ranking::cosine;
use std::collections::HashSet;

#[derive(Clone, Copy)]
enum Origin {
    Prediction,
    Added,
    Reference,
    Estimate,
}

#[derive(Clone, Copy)]
struct Label<'a> {
    name: &'a str,
    character: bool,
    score: f32,
    origin: Origin,
}

impl Label<'_> {
    fn confirmed(&self, ensemble: bool) -> bool {
        // Balanced calibration cutoffs for Haruka Large and Haruka + PixAI.
        // The index keeps lower scores for soft lexical and visual feedback.
        self.score
            > match (ensemble, self.character) {
                (false, false) => 0.48,
                (false, true) => 0.63,
                (true, false) => 0.36,
                (true, true) => 0.51,
            }
    }
}

/// A borrowed, query-local overlay. User changes always supersede predictions.
#[derive(Clone, Copy)]
struct Labels<'a> {
    tags: &'a [Tag],
    edits: Option<&'a Edits>,
    estimate: Option<(&'a str, f32)>,
}

impl<'a> Labels<'a> {
    fn new(index: &'a Index, page: &'a Page) -> Self {
        Self {
            tags: &page.tags,
            edits: index.edits.get(&page.key),
            estimate: None,
        }
    }

    fn infer(&mut self, estimate: Option<(&'a str, f32)>, ensemble: bool) {
        let Some((name, distance)) = estimate else {
            return;
        };
        if self.edits.is_some_and(|e| {
            !e.references.is_empty()
                || e.add.contains_key(name)
                || e.remove.iter().any(|s| s == name)
        }) {
            return;
        }
        if !self
            .iter()
            .any(|l| l.name == name && l.character && l.confirmed(ensemble))
        {
            self.estimate = Some((name, distance));
        }
    }

    fn iter(self) -> impl Iterator<Item = Label<'a>> {
        let predicted = self.tags.iter().filter_map(move |tag| {
            if self.edits.is_some_and(|e| {
                e.remove.contains(&tag.name)
                    || e.add.contains_key(&tag.name)
                    || e.references.contains(&tag.name)
            }) || self.estimate.is_some_and(|(name, _)| name == tag.name)
            {
                return None;
            }
            Some(Label {
                name: &tag.name,
                character: tag.character,
                score: tag.score,
                origin: Origin::Prediction,
            })
        });
        let manual = self.edits.into_iter().flat_map(|e| {
            let added = e
                .add
                .iter()
                .filter(move |(key, _)| !e.references.contains(key))
                .map(|(key, &character)| Label {
                    name: key,
                    character,
                    score: 1.0,
                    origin: Origin::Added,
                });
            let references = e.references.iter().map(|key| Label {
                name: key,
                character: true,
                score: 1.0,
                origin: Origin::Reference,
            });
            added.chain(references)
        });
        let inferred = self.estimate.map(|(name, d)| Label {
            name,
            character: true,
            score: 1.0 - d,
            origin: Origin::Estimate,
        });
        predicted.chain(manual).chain(inferred)
    }
}

/// Tags shown on the page and accepted by explicit filters. CCIP estimates
/// are deliberately not returned as if the user had confirmed the identity.
pub fn effective_tags(index: &Index, page: &Page) -> Vec<Tag> {
    let mut tags: Vec<_> = Labels::new(index, page)
        .iter()
        .filter(|l| l.confirmed(index.ensemble))
        .map(|l| Tag {
            name: l.name.to_owned(),
            character: l.character,
            score: l.score,
        })
        .collect();
    tags.sort_unstable_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.name.cmp(&b.name))
    });
    tags
}

/// Sorted once per index load so typing does not rescan every prediction.
pub fn vocabulary(index: &Index) -> Vec<String> {
    let mut names = HashSet::new();
    names.extend(index.collection.names());
    for page in &index.pages {
        for label in Labels::new(index, page)
            .iter()
            .filter(|l| l.confirmed(index.ensemble))
        {
            names.insert(label.name);
        }
    }
    let mut words: Vec<_> = names.into_iter().map(str::to_owned).collect();
    words.sort_unstable();
    words
}

fn text_encoder(index: &Index) -> Option<Pack> {
    index
        .vision
        .filter(|_| index.pages.iter().any(|p| !p.embedding.is_empty()))
}

pub fn needs_engine(index: &Index, query: &str) -> bool {
    let Ok(mut plan) = Plan::parse(query) else {
        return false;
    };
    plan.resolve_aliases(index);
    if matches!(plan.anchor, Some(Anchor::Identity(_)))
        || (!plan.text.is_empty()
            && (text_encoder(index).is_some() || !index.keyword_vectors.is_empty()))
    {
        return true;
    }
    (!index.collection.characters.is_empty()
        || index.edits.values().any(|e| !e.references.is_empty()))
        && identity::requested(index, &plan, &aliases::lexical(index, &plan.text))
        && index.pages.iter().any(|p| !p.identity.is_empty())
}

struct Candidate<'a> {
    page: &'a Page,
    labels: Labels<'a>,
    hard: f32,
    anchor: Option<f32>,
    visual: Option<f32>,
    sparse: f32,
    score: f32,
}

impl Candidate<'_> {
    fn hit(self, plan: &Plan, weights: &[(&str, f32)]) -> Hit {
        let mut matches = Vec::new();
        if self.visual.is_some() {
            matches.push("visual".to_owned());
        }
        match plan.anchor {
            Some(Anchor::Identity(_)) => matches.push("CCIP similarity".to_owned()),
            Some(Anchor::Similar(_)) => matches.push("image similarity".to_owned()),
            None => (),
        }
        if weights.is_empty() && !plan.has_positive_tags() {
            return Hit {
                key: self.page.key,
                score: self.score,
                matches,
            };
        }
        for label in self.labels.iter() {
            if !plan.mentions(label.name, true)
                && !weights.iter().any(|(name, _)| *name == label.name)
            {
                continue;
            }
            matches.push(match label.origin {
                Origin::Prediction => label.name.to_owned(),
                Origin::Added => format!("{} (manual)", label.name),
                Origin::Reference => format!("{} (reference)", label.name),
                Origin::Estimate => format!("{} (CCIP estimate)", label.name),
            });
        }
        Hit {
            key: self.page.key,
            score: self.score,
            matches,
        }
    }
}

pub fn search(
    index: &Index,
    query: &str,
    mut engine: Option<&mut Engine>,
) -> Result<Results, String> {
    let mut plan = Plan::parse(query)?;
    plan.resolve_aliases(index);
    plan.count_pages(index);
    let source = |key: PageKey| {
        index.pages.iter().find(|p| p.key == key).ok_or_else(|| {
            format!(
                "Reference page {}:{} isn't in the local index",
                key.id, key.page
            )
        })
    };
    let mut identity = None;
    let mut similar = None;
    match plan.anchor {
        Some(Anchor::Identity(key)) => {
            let page = source(key)?;
            if page.identity.is_empty() {
                return Err(
                    "Index character features with CCIP before searching by identity".into(),
                );
            }
            if engine.is_none() {
                return Err(
                    "Identity search requires the CCIP distance model and a local runtime".into(),
                );
            }
            identity = Some(page);
        }
        Some(Anchor::Similar(key)) => {
            let page = source(key)?;
            if page.embedding.is_empty() {
                return Err("Index image embeddings before searching by similarity".into());
            }
            similar = Some(page);
        }
        None => (),
    }
    let text = !plan.text.is_empty();
    let terms = aliases::lexical(index, &plan.text);
    let infer = identity::requested(index, &plan, &terms);
    let encoder = if text { text_encoder(index) } else { None };
    if plan.semantic && (encoder.is_none() || engine.is_none()) {
        return Err("semantic: requires an indexed image encoder and a local runtime".into());
    }
    let mut evidence = Vec::new();
    let mut query_vector = None;
    let mut keywords = Vec::new();
    if let Some(runtime) = engine.as_mut() {
        if identity.is_some() || infer {
            evidence = identity::compare(index, runtime, identity, infer)?;
        }
        if text && !index.keyword_vectors.is_empty() {
            let query = runtime.text(Pack::E5, &plan.text)?;
            keywords = ranking::keywords(index, &query)?;
        }
        if let Some(pack) = encoder {
            query_vector = Some(runtime.text(pack, &plan.text)?);
        }
    }
    if text
        && plan.anchor.is_none()
        && query_vector.is_none()
        && keywords.is_empty()
        && terms.is_empty()
    {
        return Ok(Results::default());
    }
    let mut rows = Vec::with_capacity(index.pages.len());
    for (i, page) in index.pages.iter().enumerate() {
        if similar
            .or(identity)
            .is_some_and(|p| p.key.id == page.key.id)
        {
            continue;
        }
        let info = evidence.get(i).copied().unwrap_or_default();
        let mut labels = Labels::new(index, page);
        labels.infer(info.estimate, index.ensemble);
        let Some(hard) = plan.filter(page, labels, index.ensemble) else {
            continue;
        };
        let anchor = if let Some(reference) = similar {
            if page.embedding.is_empty() {
                continue;
            }
            Some(ranking::cosine(&page.embedding, &reference.embedding)?)
        } else if identity.is_some() {
            let Some(d) = info.distance else {
                continue;
            };
            Some(1.0 - d)
        } else {
            None
        };
        let visual = match &query_vector {
            Some(q) if !page.embedding.is_empty() => Some(ranking::cosine(q, &page.embedding)?),
            _ => None,
        };
        rows.push(Candidate {
            page,
            labels,
            hard,
            anchor,
            visual,
            sparse: 0.0,
            score: 0.0,
        });
    }
    let (weights, suggestions) = if text {
        ranking::rank(
            index,
            &mut rows,
            &terms,
            &keywords,
            query_vector.is_some(),
            plan.anchor.is_some(),
        )
    } else {
        for row in &mut rows {
            row.score = row.anchor.unwrap_or(row.hard);
        }
        (Vec::new(), Vec::new())
    };
    // Choose a post's best page before applying an explicit order override.
    rows.sort_unstable_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.hard.total_cmp(&a.hard))
            .then_with(|| a.page.key.cmp(&b.page.key))
    });
    let mut seen = HashSet::with_capacity(rows.len());
    rows.retain(|row| seen.insert(row.page.key.id));
    if !plan.sort.is_empty() {
        rows.sort_by(|a, b| plan.compare(a.page, b.page));
    }
    let hits = rows
        .into_iter()
        .map(|row| row.hit(&plan, &weights))
        .collect();
    Ok(Results { hits, suggestions })
}
