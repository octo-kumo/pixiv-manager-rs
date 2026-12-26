//! Offline artwork search. Provider pagination and online query parameters are independent.
mod relevance;
use crate::{
    app::{
        query::{self, Cond, Kind, Query},
        sort::{SortDirection, SortKey},
    },
    intelligence::{
        search::{canonical, effective_tags},
        Index, PageKey, Results,
    },
};
use pixivj_rs::model::Illustration;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Range,
};

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Scope {
    #[default]
    Bookmarks,
    Downloads,
    Extra,
    Combined,
}
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Mode {
    #[default]
    Smart,
    Strict,
    Substring,
}
#[derive(Clone)]
pub struct SearchSpec {
    pub scope: Scope,
    pub mode: Mode,
    pub provider: bool,
    pub translations: bool,
    pub automatic: bool,
    pub corrections: bool,
}
impl Default for SearchSpec {
    fn default() -> Self {
        Self {
            scope: Scope::Bookmarks,
            mode: Mode::Smart,
            provider: true,
            translations: true,
            automatic: true,
            corrections: true,
        }
    }
}

impl SearchSpec {
    fn mask(&self) -> u8 {
        PROVIDER * u8::from(self.provider)
            + TRANSLATED * u8::from(self.translations)
            + AUTO * u8::from(self.automatic)
            + EDIT * u8::from(self.corrections)
    }
    fn smart_bookmarks(&self) -> bool {
        self.scope == Scope::Bookmarks && self.mode == Mode::Smart
    }
}

pub struct SearchDocument {
    pub work: Illustration,
    pub bookmarked: bool,
    text: String,
    first_page: usize,
    multiple_pages: bool,
}
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub row: usize,
    pub key: PageKey,
    pub score: f32,
    pub reasons: Vec<String>,
}
type FeedOrder = (
    std::cmp::Reverse<Option<chrono::DateTime<chrono::Utc>>>,
    usize,
);

#[derive(Default)]
pub struct Catalog {
    pub documents: Vec<SearchDocument>,
    pub downloaded: HashSet<u64>,
    bookmarks: usize,
    bookmark_ids: std::sync::OnceLock<HashSet<u64>>,
    translations: HashMap<String, HashSet<String>>,
    tags: BTreeMap<String, Postings>,
    attributes: BTreeMap<String, usize>,
    pub palettes: HashMap<u64, Vec<[u8; 3]>>,
    // Multi-user feeds interleave dates across requests. Keep row offsets
    // stable even when a newer post belongs ahead of an earlier page.
    chronological: BTreeSet<FeedOrder>,
}
const PROVIDER: u8 = 1;
const TRANSLATED: u8 = 2;
const AUTO: u8 = 4;
const EDIT: u8 = 8;
const CHARACTER: u8 = 16;

#[derive(Default)]
struct Postings {
    items: Vec<Posting>,
    works: usize,
}

struct Posting {
    row: usize,
    page: Option<usize>,
    source: u8,
    confidence: f32,
}
impl Catalog {
    /// Build the membership set only for a library used alongside an online feed.
    pub fn bookmark_ids(&self) -> &HashSet<u64> {
        self.bookmark_ids.get_or_init(|| {
            self.documents
                .iter()
                .filter(|d| d.bookmarked)
                .map(|d| d.work.id)
                .collect()
        })
    }

    pub fn new(bookmarks: Vec<Illustration>, downloads: Vec<Illustration>, index: &Index) -> Self {
        let mut seen = HashSet::new();
        let mut catalog = Self {
            downloaded: downloads.iter().map(|i| i.id).collect(),
            ..Self::default()
        };
        for (mut work, bookmarked) in bookmarks
            .into_iter()
            .map(|i| (i, true))
            .chain(downloads.into_iter().map(|i| (i, false)))
        {
            if !seen.insert(work.id) {
                continue;
            }
            work.is_bookmarked = Some(bookmarked);
            let row = catalog.documents.len();
            catalog.bookmarks += usize::from(bookmarked);
            let mut add = |tag: String, page, source, confidence| {
                let posts = catalog.tags.entry(tag).or_default();
                // Provider, translated and page tags for a work are contiguous.
                if posts.items.last().map(|p| p.row) != Some(row) {
                    posts.works += 1;
                }
                posts.items.push(Posting {
                    row,
                    page,
                    source,
                    confidence,
                });
            };
            for tag in &work.tags {
                let name = canonical(&tag.name);
                if let Some(t) = &tag.translated_name {
                    let translation = canonical(t);
                    if bookmarked
                        && name != translation
                        && !name.is_empty()
                        && !translation.is_empty()
                    {
                        catalog
                            .translations
                            .entry(name.clone())
                            .or_default()
                            .insert(translation.clone());
                        catalog
                            .translations
                            .entry(translation.clone())
                            .or_default()
                            .insert(name.clone());
                    }
                    add(translation, None, TRANSLATED, 1.)
                }
                add(name, None, PROVIDER, 1.);
            }
            let pages = index.post(work.id);
            for page in pages {
                let edits = index.edits.get(&page.key);
                for tag in effective_tags(index, page) {
                    let manual = edits.is_some_and(|e| {
                        e.add.contains_key(&tag.name) || e.references.contains(&tag.name)
                    });
                    let source = if manual { EDIT } else { AUTO };
                    add(
                        canonical(&tag.name),
                        Some(page.key.page),
                        source | if tag.character { CHARACTER } else { 0 },
                        tag.score,
                    );
                }
            }
            if let Some(user) = &work.user {
                *catalog
                    .attributes
                    .entry(format!("user:{}", user.name.replace(' ', "_")))
                    .or_default() += 1;
            }
            for tool in &work.tools {
                *catalog
                    .attributes
                    .entry(format!("tool:{}", tool.replace(' ', "_")))
                    .or_default() += 1;
            }
            let text = format!(
                "{}\n{}\n{}\n{}",
                work.title.as_deref().unwrap_or_default(),
                work.caption.as_deref().unwrap_or_default(),
                work.user.as_ref().map_or("", |u| u.name.as_str()),
                work.user
                    .as_ref()
                    .and_then(|u| u.account.as_deref())
                    .unwrap_or_default()
            )
            .to_lowercase()
            .replace('_', " ");
            catalog.documents.push(SearchDocument {
                work,
                bookmarked,
                text,
                first_page: pages.first().map_or(0, |p| p.key.page),
                multiple_pages: pages.len() > 1,
            });
        }
        catalog
    }

    pub(crate) fn order_feed_by_date(&mut self) {
        self.chronological = self
            .documents
            .iter()
            .enumerate()
            .map(|(row, doc)| (std::cmp::Reverse(doc.work.create_date), row))
            .collect();
    }

    /// Merge a disjoint provider page. Feed bookmarks are flags on individual
    /// documents, separate from the offline bookmark prefix used for relevance.
    pub(crate) fn append_feed(&mut self, page: Self) {
        let offset = self.documents.len();
        self.chronological.extend(
            page.chronological
                .into_iter()
                .map(|(date, row)| (date, offset + row)),
        );
        if let Some(ids) = self.bookmark_ids.get_mut() {
            ids.extend(
                page.documents
                    .iter()
                    .filter(|d| d.bookmarked)
                    .map(|d| d.work.id),
            );
        }
        self.documents.extend(page.documents);
        self.downloaded.extend(page.downloaded);
        self.palettes.extend(page.palettes);
        for (tag, mut posts) in page.tags {
            let dest = self.tags.entry(tag).or_default();
            dest.works += posts.works;
            for post in &mut posts.items {
                post.row += offset;
            }
            dest.items.extend(posts.items);
        }
        for (name, count) in page.attributes {
            *self.attributes.entry(name).or_default() += count;
        }
    }

    pub fn suggestions(&self, text: &str, cursor: usize) -> Vec<(String, usize)> {
        self.completions(text, cursor).1
    }

    /// Return the exact replacement span as well as the suggestions. A natural
    /// phrase can span several words, but never crosses a filter or a pill.
    pub fn completions(&self, text: &str, cursor: usize) -> (Range<usize>, Vec<(String, usize)>) {
        let Some(span) = fragment(text, cursor) else {
            return (cursor..cursor, vec![]);
        };
        let token = &text[span.start..cursor];
        if token.contains(['#', ':', '"', '*']) {
            return (span, self.token_suggestions(token));
        }
        let mut starts = vec![span.start];
        for _ in 1..6 {
            let rest = text[..*starts.last().unwrap()].trim_end();
            let Some(prev) = fragment(rest, rest.len()) else {
                break;
            };
            if rest[prev.clone()].contains(['#', ':', '"', '*']) {
                break;
            }
            starts.push(prev.start);
        }
        for start in starts.into_iter().rev() {
            let phrase = &text[start..cursor];
            let body = phrase.trim_start_matches(['-', '~', '+']);
            if body.is_empty() {
                continue;
            }
            let sign = &phrase[..phrase.len() - body.len()];
            let key = canonical(body);
            let mut tags = self.token_suggestions(&format!("{sign}#{key}"));
            if tags.is_empty() && key.len() >= 2 {
                // Even a new library can complete common tags from the bundled vocabulary.
                tags.extend(
                    crate::intelligence::search::tag_prefix(&key)
                        .map(|name| (format!("{sign}#{name}"), 0)),
                );
            }
            if start == span.start {
                tags.extend(self.token_suggestions(token));
                tags.truncate(8);
            }
            if !tags.is_empty() {
                return (start..span.end, tags);
            }
        }
        (span, vec![])
    }

    fn token_suggestions(&self, token: &str) -> Vec<(String, usize)> {
        let body = token.trim_start_matches(['-', '~', '+']);
        let prefix = &token[..token.len() - body.len()];
        for marker in [
            "#",
            "auto:",
            "character:",
            "provider:",
            "translation:",
            "correction:",
        ] {
            if let Some(part) = body.strip_prefix(marker) {
                let key = part.to_lowercase();
                let mut matches = Vec::new();
                for (name, posts) in self
                    .tags
                    .range(key.clone()..)
                    .take_while(|(n, _)| n.starts_with(&key))
                {
                    if marker == "#" {
                        matches.push((name, posts.works));
                        continue;
                    }
                    let mut last = None;
                    let n = posts
                        .items
                        .iter()
                        .filter(|p| match marker {
                            "character:" => p.source & CHARACTER != 0,
                            "auto:" => p.source & AUTO != 0,
                            "provider:" => p.source & PROVIDER != 0,
                            "translation:" => p.source & TRANSLATED != 0,
                            "correction:" => p.source & EDIT != 0,
                            _ => true,
                        })
                        .filter(|p| last.replace(p.row) != Some(p.row))
                        .count();
                    if n > 0 {
                        matches.push((name, n))
                    }
                }
                let rank =
                    |&(name, count): &(&String, usize)| (name != &key, std::cmp::Reverse(count));
                // Only the first eight candidates are displayed. Keep the
                // cut deterministic even for very large libraries.
                let compare = |a: &(&String, usize), b: &(&String, usize)| {
                    rank(a).cmp(&rank(b)).then_with(|| a.0.cmp(b.0))
                };
                if matches.len() > 8 {
                    matches.select_nth_unstable_by(8, compare);
                    matches.truncate(8);
                }
                matches.sort_unstable_by(compare);
                return matches
                    .into_iter()
                    .take(8)
                    .map(|(name, n)| (format!("{prefix}{marker}{name}"), n))
                    .collect();
            }
        }
        if body.starts_with("user:") || body.starts_with("tool:") {
            let lower = body.to_lowercase();
            return self
                .attributes
                .iter()
                .filter(|(name, _)| name.to_lowercase().starts_with(&lower))
                .take(8)
                .map(|(name, n)| (format!("{prefix}{name}"), *n))
                .collect();
        }
        if let Some((field, value)) = body.split_once(':') {
            if value.is_empty()
                && matches!(
                    field,
                    "views"
                        | "pages"
                        | "width"
                        | "height"
                        | "bookmarks"
                        | "bpv"
                        | "sanity"
                        | "ratio"
                )
            {
                return [">", ">=", "<", "<="]
                    .map(|op| (format!("{token}{op}"), 0))
                    .to_vec();
            }
        }
        query::suggest(token, &[])
            .into_iter()
            .take(8)
            .map(|s| (s, 0))
            .collect()
    }
}

pub fn fragment(text: &str, cursor: usize) -> Option<Range<usize>> {
    let left = text.get(..cursor)?;
    let start = left.trim_end_matches(|c: char| !c.is_whitespace()).len();
    if start == cursor {
        return None;
    }
    let end = text[cursor..]
        .find(char::is_whitespace)
        .map_or(text.len(), |offset| cursor + offset);
    Some(start..end)
}
/// The same edit is used by controls and text completion. Only the matching span changes.
pub fn expression_edit(text: &str, prefix: &str, replacement: &str) -> (Range<usize>, String) {
    let mut offset = 0;
    for raw in query::split_tokens(text) {
        let start = offset + text[offset..].find(&raw).unwrap();
        offset = start + raw.len();
        if raw.starts_with(prefix) {
            return (start..offset, replacement.into());
        }
    }
    let space = if text.is_empty() || text.ends_with(char::is_whitespace) || replacement.is_empty()
    {
        ""
    } else {
        " "
    };
    (text.len()..text.len(), format!("{space}{replacement}"))
}
struct Term {
    mode: char,
    tag: String,
    mask: u8,
    character: bool,
}
pub struct SearchPlan {
    spec: SearchSpec,
    metadata: Query,
    tags: Vec<Term>,
    words: Vec<String>,
    pub intelligence: String,
    explicit: bool,
    color: Option<[u8; 3]>,
}
impl SearchPlan {
    pub fn compile(text: &str, spec: SearchSpec) -> Result<Self, String> {
        let mut plan = Self {
            spec,
            metadata: Query::default(),
            tags: vec![],
            words: vec![],
            intelligence: String::new(),
            explicit: false,
            color: None,
        };
        let enabled = plan.spec.mask();
        let smart = plan.spec.smart_bookmarks();
        let mut local = Vec::new();
        for raw in query::split_tokens(text) {
            let (mode, body) = match raw.chars().next() {
                Some(c @ ('-' | '~' | '+')) => (c, &raw[1..]),
                _ => (' ', raw.as_str()),
            };
            let (key, value) = body.split_once(':').unwrap_or(("", body));
            if matches!(key, "colour" | "color") {
                plan.color = Some(
                    crate::app::sort::parse_color(value).ok_or("Expected a six-digit RGB color")?,
                );
                continue;
            }
            if matches!(key, "semantic" | "similar" | "identity") {
                plan.explicit = true;
                local.push(raw);
                continue;
            }
            let (tag, mask) = match key {
                "auto" => (value, AUTO),
                "character" => (value, AUTO | EDIT),
                "provider" => (value, PROVIDER),
                "translation" => (value, TRANSLATED),
                "correction" => (value, EDIT),
                _ if smart && mode == ' ' && body.starts_with('#') && !body.contains('*') => {
                    let tag = &body[1..];
                    if !tag.is_empty() {
                        plan.words.push(body.to_lowercase().replace('_', " "));
                        local.push(tag.to_owned());
                    }
                    continue;
                }
                _ if body.starts_with('#') => (&body[1..], enabled),
                _ => {
                    let Some(token) = Query::parse(&raw).tokens.pop() else {
                        continue;
                    };
                    match &token.kind {
                        Kind::Invalid(e) => return Err(e.clone()),
                        Kind::Include(Cond::Tag(_))
                        | Kind::Exclude(Cond::Tag(_))
                        | Kind::AnyOf(Cond::Tag(_)) => {
                            if mode == ' ' && plan.spec.mode != Mode::Strict && !body.contains('*')
                            {
                                plan.words
                                    .push(body.trim_matches('"').to_lowercase().replace('_', " "));
                                if plan.spec.mode == Mode::Smart {
                                    local.push(raw)
                                }
                                continue;
                            }
                            (body, enabled)
                        }
                        _ => {
                            plan.metadata.tokens.push(token);
                            continue;
                        }
                    }
                }
            };
            plan.tags.push(Term {
                mode,
                tag: canonical(tag),
                mask,
                character: key == "character",
            });
        }
        // Match a multi-word tag while typing, even before the user
        // accepts its pill. Keep the individual words for metadata matches.
        if !smart && plan.words.len() > 1 {
            plan.words.push(plan.words.join(" "));
        }
        // The local model combines predictions and edits. If either is
        // disabled, use just the source-aware catalog for implicit matches.
        if plan.explicit || !smart || (plan.spec.automatic && plan.spec.corrections) {
            plan.intelligence = local.join(" ");
        }
        Ok(plan)
    }

    /// Apply the bookmark order only when the query has no explicit sort.
    pub fn recently_bookmarked(mut self) -> Self {
        if !self
            .metadata
            .tokens
            .iter()
            .any(|t| matches!(t.kind, Kind::Order(..)))
        {
            self.metadata.tokens.push(query::Token {
                raw: "order:added".into(),
                kind: Kind::Order(SortKey::Added, SortDirection::Down),
            });
        }
        self
    }

    /// Independent feed matches can be concatenated in provider order.
    /// Ranking, explicit sorts and time-relative filters need all rows.
    pub fn can_append_page(&self) -> bool {
        self.spec.scope == Scope::Combined
            && self.words.is_empty()
            && self.intelligence.is_empty()
            && self.metadata.tokens.iter().all(|token| match &token.kind {
                Kind::Include(c) | Kind::Exclude(c) | Kind::AnyOf(c) => {
                    !matches!(c, Cond::Num(query::NumField::Age, _))
                }
                _ => false,
            })
    }

    pub fn execute(
        &self,
        catalog: &Catalog,
        index: &Index,
        ranked: &Results,
        cancel: impl Fn() -> bool,
    ) -> Vec<SearchHit> {
        let ctx = query::Context {
            now: chrono::Utc::now(),
            downloaded: &catalog.downloaded,
        };
        let semantic: HashMap<_, _> = ranked
            .hits
            .iter()
            .enumerate()
            .map(|(rank, h)| (h.key, (rank, h)))
            .collect();
        let mut terms = Vec::new();
        let mut required: Option<&[Posting]> = None;
        for term in &self.tags {
            let mut posts = HashSet::new();
            let mut collect = |items: &[Posting]| {
                for p in items {
                    if p.source & term.mask != 0 && (!term.character || p.source & CHARACTER != 0) {
                        posts.insert((p.row, p.page));
                    }
                }
            };
            if let Some((prefix, _)) = term.tag.split_once('*') {
                for (name, posts) in catalog
                    .tags
                    .range(prefix.to_owned()..)
                    .take_while(|(name, _)| name.starts_with(prefix))
                {
                    if query::glob_match(&term.tag, name) {
                        collect(&posts.items)
                    }
                }
            } else if let Some(posts) = catalog.tags.get(&term.tag) {
                if !matches!(term.mode, '-' | '~')
                    && required.map_or(true, |r| posts.items.len() < r.len())
                {
                    required = Some(&posts.items);
                }
                collect(&posts.items)
            }
            if posts.is_empty() && !matches!(term.mode, '-' | '~') {
                return vec![];
            }
            terms.push((term, posts));
        }
        let smart = (self.spec.smart_bookmarks() && !self.words.is_empty())
            .then(|| relevance::Relevance::build(self, catalog, index, &cancel));
        let mut lexical = HashMap::<(usize, Option<usize>), usize>::new();
        for word in self.words.iter().filter(|_| smart.is_none()) {
            let key = canonical(word);
            let mut collect = |posts: &[Posting]| {
                for p in posts {
                    if p.source & self.spec.mask() != 0 {
                        *lexical.entry((p.row, p.page)).or_default() += 1;
                    }
                }
            };
            if self.spec.mode == Mode::Substring {
                for (name, posts) in &catalog.tags {
                    if name.contains(&key) {
                        collect(&posts.items)
                    }
                }
            } else if let Some(posts) = catalog.tags.get(&key) {
                collect(&posts.items)
            }
        }
        let metadata_only =
            terms.is_empty() && self.words.is_empty() && self.intelligence.is_empty();
        // Opening the library or changing just the sort returns the entire
        // scope. Reserve once in that case, without overallocating for filters.
        let unfiltered = metadata_only
            && self
                .metadata
                .tokens
                .iter()
                .all(|t| matches!(t.kind, Kind::Order(..)));
        let capacity = match (unfiltered, self.spec.scope) {
            (true, Scope::Bookmarks) => catalog.bookmarks,
            (true, Scope::Combined) => catalog.documents.len(),
            _ => 0,
        };
        let mut hits = Vec::with_capacity(capacity);
        let mut evidence = Vec::new();
        // Every match must occur in the shortest mandatory posting list.
        // Visit rows in catalog order for stable ties. Source, page and all
        // other constraints still apply below, including wildcard terms.
        let rows: Box<dyn Iterator<Item = usize> + '_> = match required {
            _ if !catalog.chronological.is_empty() => {
                Box::new(catalog.chronological.iter().map(|&(_, row)| row))
            }
            Some(posts) if posts.len() < catalog.documents.len() => {
                let mut last = None;
                Box::new(
                    posts
                        .iter()
                        .map(|p| p.row)
                        .filter(move |&row| last.replace(row) != Some(row)),
                )
            }
            _ => Box::new(0..catalog.documents.len()),
        };
        for (visited, row) in rows.enumerate() {
            if visited % 256 == 0 && cancel() {
                return vec![];
            }
            let doc = &catalog.documents[row];
            let work = &doc.work;
            if (self.spec.scope == Scope::Bookmarks && !doc.bookmarked)
                || (self.spec.scope == Scope::Extra
                    && (doc.bookmarked || !ctx.downloaded.contains(&work.id)))
                || (self.spec.scope == Scope::Downloads && !ctx.downloaded.contains(&work.id))
                || !self.metadata.matches(work, &ctx)
            {
                continue;
            }
            // Catalog construction already found the first indexed page.
            // Only a multi-page ranking needs to look up the rest again.
            let key = PageKey {
                id: work.id,
                page: doc.first_page,
            };
            if metadata_only {
                hits.push(SearchHit {
                    row,
                    key,
                    score: 0.,
                    reasons: Vec::new(),
                });
                continue;
            }
            let score = self
                .words
                .iter()
                .filter(|_| smart.is_none())
                .filter(|w| doc.text.contains(w.as_str()))
                .count();
            let mut best: Option<SearchHit> = None;
            let mut best_lexical = 0;
            let pages = if doc.multiple_pages {
                index.post(work.id)
            } else {
                &[]
            };
            for key in std::iter::once(key).chain(pages.iter().skip(1).map(|p| p.key)) {
                let mut any = None;
                if !terms.iter().all(|(term, set)| {
                    let hit = set.contains(&(row, None)) || set.contains(&(row, Some(key.page)));
                    match term.mode {
                        '-' => !hit,
                        '~' => {
                            any = Some(any.unwrap_or(false) || hit);
                            true
                        }
                        _ => hit,
                    }
                }) || any == Some(false)
                {
                    continue;
                }
                let neural = semantic.get(&key);
                let tags = if lexical.is_empty() {
                    0
                } else {
                    lexical.get(&(row, None)).copied().unwrap_or_default()
                        + lexical
                            .get(&(row, Some(key.page)))
                            .copied()
                            .unwrap_or_default()
                };
                if neural.is_none()
                    && (self.explicit
                        || (smart.is_none() && !self.words.is_empty() && score + tags == 0))
                {
                    continue;
                }
                let mut reasons: Vec<_> = terms
                    .iter()
                    .filter(|(t, set)| {
                        t.mode != '-'
                            && (set.contains(&(row, None)) || set.contains(&(row, Some(key.page))))
                    })
                    .map(|(t, _)| t.tag.clone())
                    .collect();
                let mut relevance = smart.as_ref().map_or(0., |search| {
                    search.score(row, key.page, &doc.text, &mut reasons)
                });
                if smart.is_some() && relevance == 0. && neural.is_none() {
                    continue;
                }
                if score > 0 {
                    reasons.push("Metadata".to_string());
                }
                if tags > 0 {
                    reasons.push("Tags".into());
                }
                if let Some((rank, hit)) = neural {
                    relevance += if smart.is_some() {
                        // The local engine fuses image cosine, soft tags and
                        // identity. Rank keeps its scale independent of model.
                        0.35 / (1. + *rank as f32 / 30.)
                    } else {
                        1. / (61. + *rank as f32)
                    };
                    reasons.extend(hit.matches.iter().cloned());
                }
                if best.as_ref().map_or(true, |b| {
                    b.score < relevance || (b.score == relevance && tags > best_lexical)
                }) {
                    best_lexical = tags;
                    best = Some(SearchHit {
                        row,
                        key,
                        score: relevance,
                        reasons,
                    })
                }
            }
            if let Some(hit) = best {
                if score > 0 || best_lexical > 0 {
                    evidence.push((hits.len(), [score, best_lexical]));
                }
                hits.push(hit);
            }
        }
        if cancel() {
            return vec![];
        }
        // Fuse the metadata and tag rankings with ranked local retrieval. Stable
        // ties preserve collection order. Explicit order terms take precedence.
        if self.spec.mode == Mode::Smart {
            for channel in 0..2 {
                evidence
                    .sort_unstable_by_key(|(i, counts)| (std::cmp::Reverse(counts[channel]), *i));
                for (rank, &(i, counts)) in evidence.iter().enumerate() {
                    if counts[channel] == 0 {
                        break;
                    }
                    hits[i].score += 1. / (61. + rank as f32);
                }
            }
        }
        let mut sort = self.metadata.sort_state();
        sort.color = self.color.or(Some([255, 0, 0]));
        sort.color_level = 5;
        if smart.is_some() || !sort.active.is_empty() || !self.intelligence.is_empty() {
            hits.sort_by(|a, b| {
                let x = &catalog.documents[a.row].work;
                let y = &catalog.documents[b.row].work;
                for (key, dir) in &sort.active {
                    let value = |work| {
                        key.extract_value(work, sort.color, sort.color_level, &catalog.palettes)
                    };
                    let cmp = match key {
                        SortKey::Id => x.id.cmp(&y.id),
                        // Bookmarks lead the catalog, most recently added first.
                        SortKey::Added => b.row.cmp(&a.row),
                        _ => value(x).total_cmp(&value(y)),
                    };
                    if !cmp.is_eq() {
                        return if *dir == SortDirection::Down {
                            cmp.reverse()
                        } else {
                            cmp
                        };
                    }
                }
                b.score.total_cmp(&a.score)
            });
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        intelligence::{Page, Tag},
        media::twitter_key,
        test_util::mock_illust,
    };

    #[test]
    fn scopes_and_mixed_filters_group_the_matching_page() {
        let mut index = Index::default();
        let id = twitter_key(5);
        for page in [0, 3] {
            index.pages.push(Page {
                key: PageKey { id, page },
                path: Default::default(),
                width: 100,
                height: 100,
                tags: vec![Tag {
                    name: if page == 0 { "hat" } else { "blue_hair" }.into(),
                    score: 0.95,
                    character: false,
                }],
                embedding: vec![],
                identity: vec![],
            })
        }
        let mut work = mock_illust(id);
        work.total_view = Some(1234);
        let catalog = Catalog::new(
            vec![mock_illust(5), work],
            vec![mock_illust(id), mock_illust(6)],
            &index,
        );
        let run = |scope, text| {
            SearchPlan::compile(
                text,
                SearchSpec {
                    scope,
                    ..Default::default()
                },
            )
            .unwrap()
            .execute(&catalog, &index, &Results::default(), || false)
        };
        assert_eq!(run(Scope::Bookmarks, "").len(), 2);
        assert_eq!(run(Scope::Combined, "").len(), 3);
        assert_eq!(
            run(Scope::Bookmarks, "blue hair")[0].key,
            PageKey { id, page: 3 }
        );
        assert_eq!(run(Scope::Downloads, "").len(), 2);
        assert_eq!(
            run(Scope::Extra, "")
                .iter()
                .map(|h| h.key.id)
                .collect::<Vec<_>>(),
            [6]
        );
        let text = "猫 views:>20 -blue hai old";
        let (span, matches) = catalog.completions(text, text.find(" old").unwrap());
        assert_eq!(&text[span], "-blue hai");
        assert_eq!(matches[0], ("-#blue_hair".into(), 1));
        assert_eq!(
            Catalog::default().suggestions("blue hair", 9)[0].0,
            "#blue_hair"
        );
        assert_eq!(
            run(
                Scope::Combined,
                "source:twitter auto:blue_hair views:>1000 is:downloaded"
            )[0]
            .key,
            PageKey { id, page: 3 }
        );
        assert!(run(Scope::Bookmarks, "#blue_hair auto:hat").is_empty());
        assert_eq!(run(Scope::Bookmarks, "~#hat ~#blue_hair").len(), 1);
        assert_eq!(run(Scope::Bookmarks, "-#blue_hair #hat")[0].key.page, 0);
        assert_eq!(catalog.suggestions("鳥 -#blu", 9)[0].0, "-#blue_hair");
    }

    #[test]
    fn added_order_follows_the_bookmark_library_not_artwork_dates() {
        // Library order is most recently bookmarked first; dates disagree.
        let works: Vec<_> = [(3, 1), (1, 3), (2, 2)]
            .into_iter()
            .map(|(id, day)| {
                let mut work = mock_illust(id);
                work.create_date = chrono::DateTime::from_timestamp(day * 86_400, 0);
                work
            })
            .collect();
        let catalog = Catalog::new(works, vec![mock_illust(9)], &Index::default());
        let ids = |text, scope| {
            SearchPlan::compile(
                text,
                SearchSpec {
                    scope,
                    ..Default::default()
                },
            )
            .unwrap()
            .recently_bookmarked()
            .execute(&catalog, &Index::default(), &Results::default(), || false)
            .into_iter()
            .map(|h| h.key.id)
            .collect::<Vec<_>>()
        };
        assert_eq!(ids("", Scope::Bookmarks), [3, 1, 2]);
        assert_eq!(ids("order:date", Scope::Bookmarks), [1, 2, 3]);
        assert_eq!(ids("order:bookmarked_asc", Scope::Bookmarks), [2, 1, 3]);
        // Works outside the library rank as the oldest.
        assert_eq!(ids("order:added", Scope::Combined), [3, 1, 2, 9]);
    }

    #[test]
    fn sparse_required_tags_keep_catalog_order_and_distinct_work_counts() {
        let index = Index {
            pages: [3, 7]
                .into_iter()
                .map(|page| Page {
                    key: PageKey { id: 4, page },
                    path: Default::default(),
                    width: 100,
                    height: 100,
                    tags: vec![Tag {
                        name: "rare_cat".into(),
                        score: 1.,
                        character: false,
                    }],
                    embedding: vec![],
                    identity: vec![],
                })
                .collect(),
            ..Default::default()
        };
        let mut items: Vec<_> = (1..=10).rev().map(mock_illust).collect();
        items[1].tags[0].name = "rare_cat".into();
        items[1].tags[0].translated_name = Some("rare_cat".into());
        let catalog = Catalog::new(items, vec![], &index);
        assert_eq!(catalog.suggestions("#rare", 5), [("#rare_cat".into(), 2)]);
        assert_eq!(
            catalog.suggestions("auto:rare", 9),
            [("auto:rare_cat".into(), 1)]
        );
        let run = |query| {
            SearchPlan::compile(query, Default::default())
                .unwrap()
                .execute(&catalog, &index, &Default::default(), || false)
                .into_iter()
                .map(|hit| (hit.key.id, hit.key.page))
                .collect::<Vec<_>>()
        };
        assert_eq!(run("+#rare_cat"), [(9, 0), (4, 3)]);
        assert_eq!(run("+#rare*"), run("+#rare_cat"));
        assert_eq!(run("+#cat auto:rare_cat"), [(4, 3)]);
        assert_eq!(run("provider:rare_cat -#missing"), [(9, 0)]);
        assert_eq!(run("~#missing ~#rare_cat"), [(9, 0), (4, 3)]);
        assert_eq!(run("-#rare_cat").len(), 8);
        assert_eq!(run("")[6], (4, 3));
        assert!(run("+#missing").is_empty());
    }

    #[test]
    fn controls_replace_only_the_target_and_fragment_uses_utf8_offsets() {
        let mut text = "犬  views:>1000  title:\"new york\" order:date".to_string();
        let (range, value) = expression_edit(&text, "views:", "views:>5000");
        text.replace_range(range, &value);
        assert_eq!(text, "犬  views:>5000  title:\"new york\" order:date");
        let query = "犬  ~#blue_eyes  order:date";
        assert_eq!(&query[fragment(query, 10).unwrap()], "~#blue_eyes");
        assert_eq!(fragment(query, 1), None);
    }
}
