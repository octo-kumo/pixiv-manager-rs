use super::{models, AppPaths, Pack, Tag};
use serde::Deserialize;
use std::{collections::HashMap, fs};

// Keep weak evidence until after blending; hard filters are a search concern.
const RAW_MIN: f32 = 0.005;
const BLENDED_MIN: f32 = 0.05;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Category {
    General,
    Character,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Haruka {
    img_size: usize,
    total_tags: usize,
    idx_to_tag: HashMap<usize, String>,
    tag_to_category: HashMap<String, Category>,
}

#[derive(Deserialize)]
struct PixaiRow {
    tag_id: usize,
    name: String,
    category: u8,
}

#[derive(Default)]
pub(super) struct Vocabulary {
    pub(super) width: usize,
    labels: HashMap<String, (usize, bool)>,
}

impl Vocabulary {
    fn insert(&mut self, id: usize, mut name: String, character: bool) -> Result<(), String> {
        if name == "isekaijoucho" {
            name = "isekai_joucho".into();
        }
        if name.is_empty() || self.labels.insert(name, (id, character)).is_some() {
            return Err("Empty or duplicate tag in the vocabulary".into());
        }
        Ok(())
    }

    fn read(paths: &AppPaths, pack: Pack) -> Result<Self, String> {
        let mut vocab = Self::default();
        if pack == Pack::Haruka {
            let bytes =
                fs::read(models::file(paths, pack, "tags.json")).map_err(|e| e.to_string())?;
            let metadata: Haruka = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            if metadata.img_size != 448
                || metadata.total_tags != 98_782
                || metadata.total_tags != metadata.idx_to_tag.len()
            {
                return Err("Incompatible Haruka vocabulary".into());
            }
            vocab.width = metadata.total_tags;
            for (id, name) in metadata.idx_to_tag {
                if id >= vocab.width {
                    return Err(format!("Out-of-range Haruka tag id {id}"));
                }
                let character = match metadata.tag_to_category.get(&name) {
                    Some(Category::General) => false,
                    Some(Category::Character) => true,
                    Some(Category::Other) => continue,
                    None => return Err(format!("Missing category for Haruka tag {id}")),
                };
                vocab.insert(id, name, character)?;
            }
        } else {
            let mut reader = csv::Reader::from_path(models::file(paths, pack, "tags.csv"))
                .map_err(|e| e.to_string())?;
            for row in reader.deserialize::<PixaiRow>() {
                let row = row.map_err(|e| e.to_string())?;
                if row.tag_id != vocab.width {
                    return Err(format!(
                        "Unexpected PixAI tag id {} at {}",
                        row.tag_id, vocab.width
                    ));
                }
                vocab.width += 1;
                if matches!(row.category, 0 | 4) {
                    vocab.insert(row.tag_id, row.name, row.category == 4)?;
                }
            }
            if vocab.width != 30_877 {
                return Err("Incompatible PixAI vocabulary".into());
            }
        }
        Ok(vocab)
    }

    pub(super) fn load<'a>(
        cache: &'a mut Option<Self>,
        paths: &AppPaths,
        pack: Pack,
    ) -> Result<&'a Self, String> {
        if let Some(vocab) = cache {
            return Ok(vocab);
        }
        let vocab = Self::read(paths, pack).map_err(|e| format!("{pack:?} vocabulary: {e}"))?;
        Ok(cache.insert(vocab))
    }

    pub(super) fn decode(&self, scores: &[f32], logits: bool) -> Result<Vec<Tag>, String> {
        if scores.len() != self.width {
            return Err(format!(
                "Expected {} tag scores, received {}",
                self.width,
                scores.len()
            ));
        }
        let floor = if logits {
            (RAW_MIN / (1.0 - RAW_MIN)).ln()
        } else {
            RAW_MIN
        };
        let mut tags = Vec::new();
        for (name, &(id, character)) in &self.labels {
            let value = scores[id];
            if !value.is_finite() || (!logits && !(0.0..=1.0).contains(&value)) {
                return Err(format!("Invalid tag score at index {id}"));
            }
            if value >= floor {
                let score = if logits {
                    1.0 / (1.0 + (-value).exp())
                } else {
                    value
                };
                tags.push(Tag {
                    name: name.clone(),
                    score,
                    character,
                });
            }
        }
        sort(&mut tags);
        Ok(tags)
    }

    fn supports(&self, name: &str, character: bool) -> bool {
        self.labels
            .get(name)
            .is_some_and(|&(_, kind)| kind == character)
    }
}

fn sort(tags: &mut [Tag]) {
    tags.sort_unstable_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.name.cmp(&b.name))
    });
}

pub(super) fn blend(haruka: &Vocabulary, pixai: &Vocabulary, a: &[Tag], b: &[Tag]) -> Vec<Tag> {
    // A missing score is zero only when that model supports the class. The
    // same spelling in a different category is not evidence against a tag.
    let mut scores = HashMap::with_capacity(a.len() + b.len());
    for tag in a.iter().chain(b) {
        *scores
            .entry((tag.name.as_str(), tag.character))
            .or_insert(0.0) += tag.score;
    }
    let mut tags = Vec::new();
    for ((name, character), sum) in scores {
        let shared = haruka.supports(name, character) && pixai.supports(name, character);
        let score = if shared { sum * 0.5 } else { sum };
        if score >= BLENDED_MIN {
            tags.push(Tag {
                name: name.into(),
                score,
                character,
            });
        }
    }
    sort(&mut tags);
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shared_classes_are_discounted_for_abstention() {
        let haruka = Vocabulary {
            width: 3,
            labels: HashMap::from([
                ("shared".into(), (0, false)),
                ("exclusive".into(), (1, true)),
                ("weak".into(), (2, false)),
            ]),
        };
        let pixai = Vocabulary {
            width: 2,
            labels: HashMap::from([("shared".into(), (0, false)), ("weak".into(), (1, false))]),
        };
        let a = haruka.decode(&[0.0, 0.0, -3.9], true).unwrap();
        let b = pixai.decode(&[0.001, 0.09], false).unwrap();
        let mixed = blend(&haruka, &pixai, &a, &b);
        assert_eq!(mixed[0].name, "exclusive");
        assert!(mixed[0].character);
        assert_eq!(mixed[0].score, 0.5);
        assert_eq!(mixed[1].name, "shared");
        assert_eq!(mixed[1].score, 0.25);
        assert_eq!(mixed[2].name, "weak");
        assert!((0.05..0.06).contains(&mixed[2].score));
    }
}
