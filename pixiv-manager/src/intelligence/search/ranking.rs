use super::{Candidate, Index, Labels};
use std::collections::HashMap;

pub(super) type Weights<'a> = Vec<(&'a str, f32)>;

// Both text and image vectors are L2-normalized by the corresponding encoder.
// Independent accumulators let LLVM vectorize without fast-math reassociation.
pub(super) fn cosine(a: &[f32], b: &[f32]) -> Result<f32, String> {
    if a.len() != b.len() {
        return Err("Embedding dimensions differ; rebuild the selected local index".into());
    }
    let mut lanes = [0.0_f32; 8];
    let mut a = a.chunks_exact(8);
    let mut b = b.chunks_exact(8);
    for (x, y) in a.by_ref().zip(b.by_ref()) {
        for i in 0..8 {
            lanes[i] += x[i] * y[i];
        }
    }
    Ok(lanes.into_iter().sum::<f32>()
        + a.remainder()
            .iter()
            .zip(b.remainder())
            .map(|(x, y)| x * y)
            .sum::<f32>())
}

fn top_five(scores: &mut Weights<'_>) {
    let order = |a: &(&str, f32), b: &(&str, f32)| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0));
    if scores.len() > 5 {
        scores.select_nth_unstable_by(5, order);
        scores.truncate(5);
    }
    scores.sort_unstable_by(order);
}

pub(super) fn keywords<'a>(index: &'a Index, query: &[f32]) -> Result<Weights<'a>, String> {
    let mut scores = Vec::with_capacity(index.keyword_vectors.len());
    for (tag, vector) in &index.keyword_vectors {
        let similarity = cosine(query, vector)?;
        if similarity > 0.0 {
            scores.push((tag.as_str(), similarity));
        }
    }
    top_five(&mut scores);
    if let Some(&(_, best)) = scores.first() {
        let mut sum = 0.0;
        for (_, s) in &mut scores {
            *s = ((*s - best) / 0.02).exp();
            sum += *s;
        }
        for (_, s) in &mut scores {
            *s /= sum;
        }
    }
    Ok(scores)
}

#[derive(Default)]
struct Frequency {
    visual: f32,
    gallery: f32,
    count: usize,
}

/// Distinctive tags in the first 32 visual candidates compared with the
/// collection as a whole. Keep low scores as soft evidence, not hard labels.
fn feedback<'a>(index: &'a Index, rows: &[Candidate<'a>]) -> Weights<'a> {
    // No background population to compare against if the whole gallery fits
    // in the feedback window. In that case common labels drown out the query.
    if index.pages.len() <= 32 {
        return Vec::new();
    }
    let mut frequencies: HashMap<&str, Frequency> = HashMap::new();
    let mut total = 0.0;
    for (rank, row) in rows.iter().take(32).enumerate() {
        if row.visual.is_none() {
            break;
        }
        let weight = 1.0 / (rank + 4) as f32;
        total += weight;
        for label in row.labels.iter() {
            frequencies.entry(label.name).or_default().visual += weight * label.score;
        }
    }
    if frequencies.is_empty() {
        return vec![];
    }
    for page in &index.pages {
        for label in Labels::new(index, page).iter() {
            if let Some(stats) = frequencies.get_mut(label.name) {
                stats.gallery += label.score;
                stats.count += usize::from(label.score >= 0.2);
            }
        }
    }
    let mut scores = Vec::new();
    for (name, stats) in frequencies {
        if stats.count < 3 {
            continue;
        }
        let base = stats.gallery / index.pages.len() as f32;
        let excess = stats.visual / total - base;
        if excess > f32::EPSILON {
            let signal_sq = excess * excess / (0.02 + base * (1.0 - base));
            scores.push((name, signal_sq));
        }
    }
    top_five(&mut scores);
    let sum = scores.iter().map(|(_, s)| s).sum::<f32>().max(1e-6);
    for (_, score) in &mut scores {
        *score /= sum;
    }
    scores
}

/// Exact lexical concepts lead. Leave room for E5 before filling remaining
/// slots with visual suggestions. Duplicate evidence gets one chip.
pub(super) fn suggestions(
    terms: &[String],
    visual: &[(&str, f32)],
    keywords: &[(&str, f32)],
) -> Vec<String> {
    let mut result = Vec::new();
    for name in terms.iter().map(String::as_str).chain(
        visual
            .iter()
            .take(3)
            .chain(keywords.iter().take(2))
            .chain(visual)
            .chain(keywords)
            .map(|&(s, _)| s),
    ) {
        if !result.iter().any(|s| s == name) {
            result.push(name.to_owned());
            if result.len() == 5 {
                break;
            }
        }
    }
    result
}

// Dense cosine, learned distances and classifier confidences have unrelated
// scales. Fuse ranks instead of scores. Missing/zero sparse matches get no vote.
fn vote(rows: &mut [Candidate<'_>], channel: impl Fn(&Candidate<'_>) -> Option<f32>) {
    rows.sort_unstable_by(|a, b| {
        channel(b)
            .partial_cmp(&channel(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.page.key.cmp(&b.page.key))
    });
    let mut previous = None;
    let mut weight = 0.0;
    for (rank, row) in rows.iter_mut().enumerate() {
        let Some(value) = channel(row) else {
            break;
        };
        if previous != Some(value) {
            previous = Some(value);
            weight = 1.0 / (30 + rank) as f32;
        }
        row.score += weight;
    }
}

pub(super) fn rank<'a>(
    index: &'a Index,
    rows: &mut Vec<Candidate<'a>>,
    terms: &'a [String],
    keywords: &[(&'a str, f32)],
    dense: bool,
    anchored: bool,
) -> (Weights<'a>, Vec<String>) {
    let visual = if dense {
        vote(rows, |row| row.visual);
        feedback(index, rows)
    } else {
        vec![]
    };
    let suggestions = suggestions(terms, &visual, keywords);
    // E5 augments autocomplete. Only substitute its scores for feedback when
    // there is no image-text encoder, so it cannot swamp the visual ranking.
    let mut weights: Weights<'_> = terms.iter().map(|s| (s.as_str(), 1.0)).collect();
    weights.extend_from_slice(if dense { &visual } else { keywords });
    if anchored {
        vote(rows, |row| row.anchor);
    }
    if !weights.is_empty() {
        for row in rows.iter_mut() {
            row.sparse = row
                .labels
                .iter()
                .map(|label| {
                    weights
                        .iter()
                        .filter(|(name, _)| *name == label.name)
                        .map(|(_, weight)| weight * label.score)
                        .sum::<f32>()
                })
                .sum();
        }
        if dense || anchored {
            vote(rows, |row| (row.sparse > 0.0).then_some(row.sparse));
        } else {
            for row in rows.iter_mut() {
                row.score = row.sparse;
            }
        }
    }
    rows.retain(|row| row.score > 0.0);
    (weights, suggestions)
}
