use super::{filters::Plan, Engine, Index, Page};

#[derive(Clone, Copy, Default)]
pub(super) struct Evidence<'a> {
    pub distance: Option<f32>,
    pub estimate: Option<(&'a str, f32)>,
}

pub(super) fn requested(index: &Index, plan: &Plan, words: &[String]) -> bool {
    index
        .collection
        .names()
        .any(|name| plan.mentions(name, false) || words.iter().any(|w| w == name))
        || index.edits.values().any(|edit| {
            edit.references
                .iter()
                .any(|name| plan.mentions(name, false) || words.contains(name))
        })
}

#[derive(Default)]
struct Nearest<'a> {
    winner: Option<(&'a str, f32)>,
    other: Option<f32>,
}

impl<'a> Nearest<'a> {
    fn consider(&mut self, name: &'a str, distance: f32) {
        match self.winner {
            None => self.winner = Some((name, distance)),
            Some((best, d)) if best == name => self.winner = Some((best, d.min(distance))),
            Some((_, d)) if distance < d => {
                self.other = Some(d);
                self.winner = Some((name, distance));
            }
            _ => self.other = Some(self.other.map_or(distance, |d| d.min(distance))),
        }
    }

    fn accepted(self) -> Option<(&'a str, f32)> {
        let (name, d) = self.winner?;
        // Margin is against the next *different* character, not another
        // reference for the winner. Never turn an estimate into a saved label.
        (d < 0.08 && self.other.map_or(true, |other| other - d >= 0.03)).then_some((name, d))
    }
}

/// The learned CCIP metric emits an N×N matrix, not a cosine similarity.
/// Tile both axes so even a large reference library has bounded working space.
pub(super) fn compare<'a>(
    index: &'a Index,
    engine: &mut Engine,
    identity: Option<&'a Page>,
    infer: bool,
) -> Result<Vec<Evidence<'a>>, String> {
    struct Reference<'a> {
        vector: &'a [f32],
        key: Option<super::PageKey>,
        names: &'a [String],
    }
    let mut references = Vec::new();
    if let Some(source) = identity {
        references.push(Reference {
            vector: &source.identity,
            key: Some(source.key),
            names: &[],
        });
    }
    if infer {
        for (name, vectors) in &index.collection.characters {
            references.extend(vectors.iter().map(|v| Reference {
                vector: v,
                key: None,
                names: std::slice::from_ref(name),
            }));
        }
        for page in &index.pages {
            if page.identity.is_empty() {
                continue;
            }
            if let Some(edit) = index
                .edits
                .get(&page.key)
                .filter(|e| !e.references.is_empty())
            {
                references.push(Reference {
                    vector: &page.identity,
                    key: Some(page.key),
                    names: &edit.references,
                });
            }
        }
    }
    if references.is_empty() {
        return Ok(Vec::new());
    }

    let mut evidence = vec![Evidence::default(); index.pages.len()];
    let mut rows = Vec::with_capacity(64);
    let mut vectors = Vec::with_capacity(128);
    let mut candidates = index
        .pages
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.identity.is_empty());
    loop {
        rows.clear();
        rows.extend(candidates.by_ref().take(references.len().clamp(8, 64)));
        if rows.is_empty() {
            break;
        }
        let mut nearest: [Nearest<'_>; 64] = std::array::from_fn(|_| Nearest::default());
        for refs in references.chunks(64) {
            vectors.clear();
            vectors.extend(rows.iter().map(|(_, p)| p.identity.as_slice()));
            vectors.extend(refs.iter().map(|r| r.vector));
            let distances = engine.distances(&vectors)?;
            for (i, &(row, page)) in rows.iter().enumerate() {
                let start = i * vectors.len() + rows.len();
                for (reference, &distance) in refs.iter().zip(&distances[start..]) {
                    if Some(page.key) == reference.key {
                        continue;
                    }
                    if reference.names.is_empty() {
                        evidence[row].distance = Some(distance);
                    } else {
                        for name in reference.names {
                            nearest[i].consider(name, distance);
                        }
                    }
                }
            }
        }
        for (&(row, _), best) in rows.iter().zip(nearest) {
            evidence[row].estimate = best.accepted();
        }
    }
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_references_do_not_hide_ambiguous_identities() {
        let mut nearest = Nearest::default();
        for (name, d) in [("a", 0.1), ("b", 0.04), ("b", 0.02), ("a", 0.045)] {
            nearest.consider(name, d);
        }
        assert_eq!(nearest.accepted(), None);
        let mut nearest = Nearest::default();
        for (name, d) in [("a", 0.1), ("b", 0.04), ("b", 0.02)] {
            nearest.consider(name, d);
        }
        assert_eq!(nearest.accepted(), Some(("b", 0.02)));
        let mut unknown = Nearest::default();
        unknown.consider("a", 0.08);
        assert_eq!(unknown.accepted(), None);
    }
}
