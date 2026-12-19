//! Operations shared by the CLI and the local gallery. No provider client is involved.
use super::{
    runtime::Engine, search, Backend, Edits, Index, Options, Pack, Page, PageKey, Results,
};
use crate::io::paths::AppPaths;
use std::time::Duration;

pub fn download_client(proxy: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(90))
        .user_agent(concat!("pixiv-manager/", env!("CARGO_PKG_VERSION")));
    if let Some(proxy) = proxy {
        builder = builder.proxy(reqwest::Proxy::all(proxy).map_err(|_| "Invalid download proxy")?);
    }
    builder.build().map_err(|e| e.to_string())
}

impl Options {
    pub fn query_backend(&self) -> Backend {
        if self.cpu_queries {
            Backend::Cpu
        } else {
            self.backend
        }
    }

    pub fn selected(&self, pack: Pack) -> bool {
        match pack {
            Pack::Compact | Pack::Base | Pack::Large => self.vision == Some(pack),
            Pack::Haruka => self.tagging,
            Pack::Pixai => self.ensemble && self.tagging,
            Pack::Ccip => self.characters,
            Pack::E5 => self.keywords,
            _ => false,
        }
    }
}

impl Index {
    pub fn page(&self, key: PageKey) -> Option<&Page> {
        let pages = if self.feed_ranges.is_empty() {
            &self.pages[..]
        } else {
            self.post(key.id)
        };
        pages
            .binary_search_by_key(&key, |p| p.key)
            .ok()
            .map(|i| &pages[i])
    }

    pub fn post(&self, id: u64) -> &[Page] {
        if !self.feed_ranges.is_empty() {
            return self
                .feed_ranges
                .get(&id)
                .map_or(&[], |range| &self.pages[range.clone()]);
        }
        let start = self.pages.partition_point(|p| p.key.id < id);
        let pages = &self.pages[start..];
        &pages[..pages.partition_point(|p| p.key.id == id)]
    }

    pub fn correction(
        &self,
        key: PageKey,
        operation: Correction,
        raw: &str,
    ) -> Result<Edits, String> {
        let page = self.page(key).ok_or("Page not indexed")?;
        let tag = search::canonical(raw.trim());
        if tag.is_empty() || tag.len() > 256 || tag.contains(['"', '\n', '\r', '\0']) {
            return Err("Enter a tag or character name without quotes (1–256 bytes)".into());
        }
        let mut edits = self.edits.get(&key).cloned().unwrap_or_default();
        edits.remove.retain(|t| t != &tag);
        edits.add.remove(&tag);
        if !matches!(operation, Correction::Character | Correction::Reference) {
            edits.references.retain(|t| t != &tag);
        }
        match operation {
            Correction::Remove => edits.remove.push(tag),
            Correction::Reset => (),
            Correction::Reference => {
                if page.identity.is_empty() {
                    return Err(
                        "Enable character references and index this page with CCIP first".into(),
                    );
                }
                if !edits.references.contains(&tag) {
                    edits.references.push(tag);
                }
            }
            Correction::Add | Correction::Character => {
                edits.add.insert(tag, operation == Correction::Character);
            }
        }
        Ok(edits)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Correction {
    Add,
    Character,
    Remove,
    Reference,
    Reset,
}

/// Keep the query model warm without ever loading a runtime to browse existing tags.
#[derive(Default)]
pub struct QuerySession {
    engine: Option<(Backend, Engine)>,
}

impl QuerySession {
    pub fn run(
        &mut self,
        paths: &AppPaths,
        backend: Backend,
        index: &Index,
        query: &str,
    ) -> Result<(Results, Option<String>), String> {
        let mut note = None;
        let engine = if search::needs_engine(index, query) {
            if !self
                .engine
                .as_ref()
                .is_some_and(|(current, _)| *current == backend)
            {
                self.engine = None;
                match Engine::new(paths, backend) {
                    Ok(engine) => self.engine = Some((backend, engine)),
                    Err(e) => note = Some(format!("Tag-only search: {e}")),
                }
            }
            self.engine.as_mut().map(|(_, engine)| engine)
        } else {
            None
        };
        let result = search::search(index, query, engine)?;
        Ok((result, note))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::twitter_key;

    #[test]
    fn corrections_do_not_alias_pages_or_providers() {
        let mut index = Index::default();
        for id in [5, twitter_key(5)] {
            for page in [0, 2] {
                index.pages.push(Page {
                    key: PageKey { id, page },
                    path: Default::default(),
                    width: 200,
                    height: 300,
                    tags: vec![],
                    embedding: vec![],
                    identity: vec![],
                });
            }
        }
        let key = PageKey {
            id: twitter_key(5),
            page: 2,
        };
        let edits = index.correction(key, Correction::Add, "blue hair").unwrap();
        index.edits.insert(key, edits);
        let results = search::search(&index, "auto:blue_hair", None).unwrap();
        assert_eq!(
            results.hits.iter().map(|h| h.key).collect::<Vec<_>>(),
            [key]
        );
        let edits = index
            .correction(key, Correction::Remove, "blue_hair")
            .unwrap();
        index.edits.insert(key, edits);
        assert!(search::search(&index, "auto:blue_hair", None)
            .unwrap()
            .hits
            .is_empty());
        assert!(index
            .correction(key, Correction::Reference, "Miku")
            .is_err());
    }

    #[test]
    fn disabling_vision_round_trips_through_config() {
        let mut settings = crate::app::state::Settings::default();
        settings.local_ai.vision = None;
        let data = toml::to_string(&settings).unwrap();
        let loaded: crate::app::state::Settings = toml::from_str(&data).unwrap();
        assert_eq!(loaded.local_ai.vision, None);
    }
}
