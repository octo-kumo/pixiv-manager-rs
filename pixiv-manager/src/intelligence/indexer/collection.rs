//! A portable character collection contains descriptors, not paths, IDs or images.
//! Keep imported references distinct from corrections to the user's own pages.
use super::{models, search, AppPaths, Index, Pack, Store};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Collection {
    revision: String,
    pub(crate) characters: BTreeMap<String, Vec<Vec<f32>>>,
    #[serde(default)]
    pub(crate) aliases: BTreeMap<String, String>,
}

const MAX_SIZE: u64 = 64 * 1024 * 1024;

impl Collection {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let data: Self =
            serde_json::from_slice(bytes).map_err(|e| format!("Invalid character file: {e}"))?;
        if data.revision != models::revision(Pack::Ccip) {
            return Err("Character collection needs a different CCIP revision".into());
        }
        let valid = |name: &str| {
            !name.is_empty()
                && name.len() <= 256
                && !name.chars().any(char::is_control)
                && name == search::canonical(name)
        };
        for (name, vectors) in &data.characters {
            if !valid(name)
                || vectors.is_empty()
                || !vectors
                    .iter()
                    .all(|v| super::super::runtime::valid_identity(v))
            {
                return Err(format!("Invalid CCIP character or descriptor: {name}"));
            }
        }
        for (alias, target) in &data.aliases {
            if !valid(alias)
                || data.characters.contains_key(alias)
                || !data.characters.contains_key(target)
            {
                return Err(format!("Ambiguous or unknown character alias: {alias}"));
            }
        }
        Ok(data)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.characters.keys().map(String::as_str)
    }
}

fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SIZE {
        return Err(std::io::Error::other("Character file exceeds 64 MiB"));
    }
    Ok(bytes)
}

impl Store {
    pub(super) fn collection(&self) -> Result<Collection, String> {
        match read_file(&self.collection_path()) {
            Ok(bytes) => Collection::parse(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Collection::default()),
            Err(e) => Err(format!("Cannot load character collection: {e}")),
        }
    }
}

/// Replace only the imported set. Validate the entire file before publishing it.
pub fn import(paths: &AppPaths, gallery: &Path, source: Option<&Path>) -> Result<(), String> {
    let store = Store::open(paths, gallery)?.ok_or("Gallery directory not found")?;
    let _guard = store.lock("characters")?;
    let bytes = if let Some(path) = source {
        let bytes = read_file(path).map_err(|e| e.to_string())?;
        Collection::parse(&bytes)?;
        bytes
    } else {
        serde_json::to_vec(&Collection {
            revision: models::revision(Pack::Ccip).into(),
            ..Collection::default()
        })
        .map_err(|e| e.to_string())?
    };
    crate::io::write_atomic_private(&store.collection_path(), &bytes).map_err(|e| e.to_string())
}

pub fn export(index: &Index, destination: &Path) -> Result<(), String> {
    let mut data = Collection {
        revision: models::revision(Pack::Ccip).into(),
        ..Collection::default()
    };
    for (key, edit) in &index.edits {
        if edit.references.is_empty() {
            continue;
        }
        let Some(page) = index.page(*key).filter(|p| !p.identity.is_empty()) else {
            continue;
        };
        for name in &edit.references {
            data.characters
                .entry(name.clone())
                .or_default()
                .push(page.identity.clone());
        }
    }
    if data.characters.is_empty() {
        return Err("Index CCIP features and mark character references before exporting".into());
    }
    let bytes = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_SIZE {
        return Err("Character collection exceeds 64 MiB".into());
    }
    crate::io::write_atomic_private(destination, &bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incompatible_character_collections_are_rejected() {
        let mut data = Collection {
            revision: models::revision(Pack::Ccip).into(),
            ..Collection::default()
        };
        data.characters
            .insert("new_hero".into(), vec![vec![0.1; 768]]);
        data.aliases.insert("新角色".into(), "new_hero".into());
        let parse = |data: &Collection| Collection::parse(&serde_json::to_vec(data).unwrap());
        assert_eq!(parse(&data).unwrap().aliases["新角色"], "new_hero");
        data.characters.get_mut("new_hero").unwrap()[0].pop();
        assert!(parse(&data).is_err());
        data.characters.clear();
        assert!(parse(&data).is_err());
        data.aliases.clear();
        data.revision = "different".into();
        assert!(parse(&data).is_err());
    }
}
