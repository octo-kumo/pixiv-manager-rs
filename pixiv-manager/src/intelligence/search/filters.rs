use super::{canonical, Index, Labels, Page, PageKey};
use crate::{
    app::{
        query::{split_tokens, Cond, Flag, Kind, NumField, Query},
        sort::{SortDirection, SortKey},
    },
    media,
};
use std::{cmp::Ordering, collections::HashMap};

#[derive(Clone, Copy)]
pub(super) enum Anchor {
    Similar(PageKey),
    Identity(PageKey),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Require,
    Exclude,
    Any,
}

enum Filter {
    Tag { name: String, character: bool },
    Id(u64),
    Meta(Cond),
}

#[derive(Default)]
pub(super) struct Plan {
    pub text: String,
    pub semantic: bool,
    pub anchor: Option<Anchor>,
    filters: Vec<(Mode, Filter)>,
    pub sort: Vec<(SortKey, SortDirection)>,
    counts: HashMap<u64, usize>,
}

impl Plan {
    pub fn parse(query: &str) -> Result<Self, String> {
        let mut plan = Self::default();
        for raw in split_tokens(query) {
            let (mode, body) = match raw.as_bytes()[0] {
                b'-' => (Mode::Exclude, &raw[1..]),
                b'~' => (Mode::Any, &raw[1..]),
                b'+' => (Mode::Require, &raw[1..]),
                _ => (Mode::Require, raw.as_str()),
            };
            let explicit = body.len() != raw.len();
            let (kind, value) = body
                .split_once(':')
                .map(|(k, v)| (k.to_ascii_lowercase(), v))
                .unwrap_or((String::new(), body));
            let value = value.trim_matches('"').trim();
            let filter = match kind.as_str() {
                "auto" | "character" => Filter::Tag {
                    name: canonical(value),
                    character: kind == "character",
                },
                "similar" | "identity" => {
                    if mode != Mode::Require || plan.anchor.is_some() {
                        return Err(
                            "Use one positive similar: or identity: reference per search".into(),
                        );
                    }
                    let (id, page) = value.split_once(':').unwrap_or((value, "0"));
                    let invalid =
                        || format!("{kind}: expected a namespaced numeric ID and optional :page");
                    let key = PageKey {
                        id: id.parse().map_err(|_| invalid())?,
                        page: page.parse().map_err(|_| invalid())?,
                    };
                    plan.anchor = Some(if kind == "similar" {
                        Anchor::Similar(key)
                    } else {
                        Anchor::Identity(key)
                    });
                    continue;
                }
                "semantic" => {
                    if mode != Mode::Require || value.is_empty() {
                        return Err("semantic: needs a positive text phrase".into());
                    }
                    plan.semantic = true;
                    plan.append(value);
                    continue;
                }
                _ => {
                    // Reuse the gallery's aliases, comparisons, units, and sort syntax.
                    // Keep equality on large native IDs exact instead of rounding to f64.
                    let parsed = body
                        .contains(':')
                        .then(|| Query::parse(body).tokens.pop())
                        .flatten();
                    match parsed.map(|t| t.kind) {
                        Some(Kind::Invalid(message)) => return Err(message),
                        Some(Kind::Order(
                            key @ (SortKey::Id | SortKey::Pixel | SortKey::Pages),
                            dir,
                        )) if mode == Mode::Require => {
                            plan.sort.push((key, dir));
                            continue;
                        }
                        Some(Kind::Include(
                            cond @ (Cond::Source(_)
                            | Cond::Flag(
                                Flag::Landscape
                                | Flag::Portrait
                                | Flag::Downloaded
                                | Flag::Missing
                                | Flag::Multi,
                            )
                            | Cond::Num(
                                NumField::Width
                                | NumField::Height
                                | NumField::Pixels
                                | NumField::Ratio
                                | NumField::Id
                                | NumField::Pages,
                                _,
                            )),
                        )) => match (kind.as_str(), value.trim_start_matches('=').parse()) {
                            ("id", Ok(id)) => Filter::Id(id),
                            _ => Filter::Meta(cond),
                        },
                        None | Some(Kind::Include(Cond::Tag(_))) if explicit => Filter::Tag {
                            name: canonical(body),
                            character: false,
                        },
                        None | Some(Kind::Include(Cond::Tag(_))) => {
                            plan.append(body.trim_matches('"'));
                            continue;
                        }
                        _ => {
                            return Err(format!("'{raw}' isn't available in the local image index"))
                        }
                    }
                }
            };
            if matches!(&filter, Filter::Tag { name, .. } if name.is_empty()) {
                return Err(format!("'{raw}' needs a tag"));
            }
            plan.filters.push((mode, filter));
        }
        Ok(plan)
    }

    fn append(&mut self, phrase: &str) {
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(phrase);
    }

    pub fn resolve_aliases(&mut self, index: &Index) {
        for (_, filter) in &mut self.filters {
            if let Filter::Tag { name, .. } = filter {
                if let Some(target) = index.collection.aliases.get(name) {
                    name.clone_from(target);
                }
            }
        }
    }

    pub fn count_pages(&mut self, index: &Index) {
        if self.filters.iter().any(|(_, f)| {
            matches!(
                f,
                Filter::Meta(Cond::Flag(Flag::Multi) | Cond::Num(NumField::Pages, _))
            )
        }) || self.sort.iter().any(|(k, _)| *k == SortKey::Pages)
        {
            for page in &index.pages {
                *self.counts.entry(page.key.id).or_default() += 1;
            }
        }
    }

    pub fn has_positive_tags(&self) -> bool {
        self.filters
            .iter()
            .any(|(mode, filter)| *mode != Mode::Exclude && matches!(filter, Filter::Tag { .. }))
    }

    pub fn mentions(&self, tag: &str, positive_only: bool) -> bool {
        self.filters.iter().any(|(mode, filter)| {
            (!positive_only || *mode != Mode::Exclude)
                && matches!(filter, Filter::Tag { name, .. } if name == tag)
        })
    }

    // Require all positive terms and at least one of the optional (~) group.
    // Confidence in an AND is limited by the weakest tag, not a sum of scores.
    pub fn filter(&self, page: &Page, labels: Labels<'_>, ensemble: bool) -> Option<f32> {
        let mut score = 1.0_f32;
        let mut any = None::<f32>;
        for (mode, filter) in &self.filters {
            let matched = match filter {
                Filter::Tag { name, character } => labels
                    .iter()
                    .find(|label| {
                        label.name == name
                            && (!*character || label.character)
                            && label.confirmed(ensemble)
                    })
                    .map(|label| label.score),
                Filter::Id(id) => (media::native_id(page.key.id) == *id).then_some(1.0),
                Filter::Meta(cond) => self.meta(cond, page).then_some(1.0),
            };
            match mode {
                Mode::Require => score = score.min(matched?),
                Mode::Exclude if matched.is_some() => return None,
                Mode::Exclude => (),
                Mode::Any => any = Some(any.unwrap_or_default().max(matched.unwrap_or_default())),
            }
        }
        let score = score.min(any.unwrap_or(1.0));
        (score > 0.0).then_some(score)
    }

    fn meta(&self, cond: &Cond, page: &Page) -> bool {
        let id = page.key.id;
        let (w, h) = (page.width as f64, page.height as f64);
        match cond {
            Cond::Source(provider) => media::provider_of(id) == *provider,
            Cond::Flag(Flag::Landscape) => w > h,
            Cond::Flag(Flag::Portrait) => w < h,
            Cond::Flag(Flag::Downloaded) => true,
            Cond::Flag(Flag::Missing) => false,
            Cond::Flag(Flag::Multi) => self.counts[&id] > 1,
            Cond::Num(field, range) => range.contains(match field {
                NumField::Width => w,
                NumField::Height => h,
                NumField::Pixels => w * h,
                NumField::Ratio => {
                    if h > 0.0 {
                        w / h
                    } else {
                        0.0
                    }
                }
                NumField::Pages => self.counts[&id] as f64,
                NumField::Id => media::native_id(id) as f64,
                _ => unreachable!("unavailable field rejected while parsing"),
            }),
            _ => unreachable!("unavailable metatag rejected while parsing"),
        }
    }

    pub fn compare(&self, a: &Page, b: &Page) -> Ordering {
        for (key, direction) in &self.sort {
            let value = |page: &Page| match key {
                SortKey::Id => page.key.id,
                SortKey::Pixel => page.width as u64 * page.height as u64,
                SortKey::Pages => self.counts[&page.key.id] as u64,
                _ => unreachable!("unavailable sort rejected while parsing"),
            };
            let order = value(a).cmp(&value(b));
            if !order.is_eq() {
                return if *direction == SortDirection::Up {
                    order
                } else {
                    order.reverse()
                };
            }
        }
        Ordering::Equal
    }
}
