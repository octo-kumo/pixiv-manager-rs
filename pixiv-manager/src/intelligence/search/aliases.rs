use super::{vocabulary, Index};
use crate::app::query::split_tokens;
use std::{borrow::Cow, collections::HashMap, sync::OnceLock};

struct Dictionary {
    names: HashMap<String, &'static str>,
    translations: HashMap<&'static str, (&'static str, &'static str)>,
}

// Canonical Danbooru label, Chinese, Japanese, then optional search synonyms.
fn dictionary() -> &'static Dictionary {
    static DICTIONARY: OnceLock<Dictionary> = OnceLock::new();
    DICTIONARY.get_or_init(|| {
        let mut names = HashMap::new();
        let mut translations = HashMap::new();
        for line in include_str!("general.tsv")
            .lines()
            .chain(include_str!("characters.tsv").lines())
        {
            let mut fields = line.split('\t');
            let key = fields.next().unwrap();
            let zh = fields.next().unwrap();
            let ja = fields.next().unwrap();
            translations.insert(key, (zh, ja));
            for alias in [zh, ja].into_iter().chain(fields) {
                names.insert(normalize(alias), key);
            }
        }
        Dictionary {
            names,
            translations,
        }
    })
}

fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c == '_' || c.is_whitespace() {
            space = !out.is_empty();
        } else if c != '"' {
            if space {
                out.push('_');
                space = false;
            }
            out.extend(c.to_lowercase());
        }
    }
    out
}

pub fn canonical(tag: &str) -> String {
    let normalized = normalize(tag);
    match dictionary().names.get(&normalized) {
        Some(key) => (*key).to_owned(),
        None => normalized,
    }
}

pub(crate) fn tag_prefix(prefix: &str) -> impl Iterator<Item = &'static str> + '_ {
    let mut names: Vec<_> = dictionary()
        .translations
        .keys()
        .copied()
        .filter(|key| key.starts_with(prefix))
        .collect();
    names.sort_unstable_by_key(|name| (name.len(), *name));
    names.into_iter().take(6)
}

pub fn display(tag: &str) -> String {
    let english = tag.replace('_', " ");
    match dictionary().translations.get(tag) {
        Some((zh, ja)) => format!("{english} · {zh} · {ja}"),
        None => english,
    }
}

fn names(index: &Index) -> Cow<'_, [String]> {
    if index.vocabulary.is_empty() {
        Cow::Owned(vocabulary(index))
    } else {
        Cow::Borrowed(&index.vocabulary)
    }
}

// Longest matching phrases, not a bag of their sub-words. Asian text needs
// no spaces; avoid matching short English words in the middle of other words.
pub(super) fn lexical(index: &Index, text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let tags = names(index);
    let query = normalize(text);
    let dictionary = dictionary();
    let max_bytes = tags.iter().map(String::len).max().unwrap_or(0).max(128);
    let mut terms = Vec::new();
    let mut pos = 0;
    while pos < query.len() {
        let rest = &query[pos..];
        let first = rest.chars().next().unwrap();
        let mut found = None;
        if !first.is_ascii_alphanumeric()
            || pos == 0
            || !query.as_bytes()[pos - 1].is_ascii_alphanumeric()
        {
            for (i, c) in rest.char_indices() {
                let end = i + c.len_utf8();
                if end > max_bytes {
                    break;
                }
                if c.is_ascii_alphanumeric()
                    && rest
                        .as_bytes()
                        .get(end)
                        .is_some_and(u8::is_ascii_alphanumeric)
                {
                    continue;
                }
                let part = &rest[..end];
                if part != query
                    && (i == 0
                        || matches!(
                            part,
                            "the"
                                | "and"
                                | "one"
                                | "two"
                                | "out"
                                | "her"
                                | "she"
                                | "has"
                                | "red"
                                | "top"
                                | "for"
                                | "see"
                                | "you"
                                | "art"
                                | "can"
                                | "off"
                                | "eye"
                                | "air"
                        ))
                {
                    continue;
                }
                let key = dictionary.names.get(part).copied().unwrap_or(part);
                let key = index
                    .collection
                    .aliases
                    .get(key)
                    .map_or(key, String::as_str);
                if let Ok(j) = tags.binary_search_by(|tag| tag.as_str().cmp(key)) {
                    found = Some((end, j));
                }
            }
        }
        if let Some((end, j)) = found {
            if !terms.contains(&tags[j]) {
                terms.push(tags[j].clone());
            }
            pos += end;
        } else {
            pos += first.len_utf8();
        }
    }
    terms
}

/// Fast, model-free completions for typing. Semantic suggestions are returned
/// separately with the search results, never by the UI keystroke path.
pub fn suggest(index: &Index, prefix: &str) -> Vec<String> {
    let Some(last) = split_tokens(prefix).pop() else {
        return vec![];
    };
    let body = last.trim_start_matches(['-', '+', '~']);
    let partial = match body.split_once(':') {
        Some(("auto" | "character", value)) => value,
        Some(_) => return vec![],
        None => body,
    };
    let partial = normalize(partial);
    if partial.is_empty() {
        return vec![];
    }
    let phrase = normalize(prefix);
    let tags = names(index);
    let mut matches = HashMap::new();
    let mut consider = |key, candidate: &str| {
        let rank = if candidate == phrase || candidate == partial {
            0
        } else if candidate.starts_with(&phrase) {
            1
        } else if candidate.starts_with(&partial) {
            2
        } else if candidate.contains(&partial) {
            3
        } else {
            return;
        };
        let entry = matches.entry(key).or_insert(rank);
        *entry = rank.min(*entry);
    };
    for tag in tags.iter() {
        consider(tag.as_str(), tag);
    }
    for (alias, tag) in &index.collection.aliases {
        consider(tag, alias);
    }
    for (alias, tag) in &dictionary().names {
        if tags.binary_search_by(|t| t.as_str().cmp(tag)).is_ok() {
            consider(*tag, alias);
        }
    }
    let mut sorted: Vec<_> = matches.into_iter().collect();
    sorted.sort_unstable_by_key(|&(tag, rank)| (rank, tag.len(), tag));
    sorted
        .into_iter()
        .take(8)
        .map(|(name, _)| name.to_owned())
        .collect()
}
