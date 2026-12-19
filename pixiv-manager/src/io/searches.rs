//! Small private session records, independent of account preferences.
use super::{blocks, paths::AppPaths};
use serde::{Deserialize, Serialize};
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Searches {
    pub saved: Vec<String>,
    pub recent: Vec<String>,
}
impl Searches {
    pub fn load(paths: &AppPaths) -> Result<Self, String> {
        match std::fs::read(paths.searches_file()) {
            Ok(bytes) => blocks::unpack(&blocks::decode(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn record(paths: &AppPaths, query: String, save: bool) -> Result<Self, String> {
        let file = paths.searches_file();
        let _guard = blocks::lock(&paths.library_dir())?;
        let mut data = Self::load(paths)?;
        if query.trim().is_empty() {
            return Ok(data);
        }
        let items = if save {
            &mut data.saved
        } else {
            &mut data.recent
        };
        if !save && items.first() == Some(&query) {
            return Ok(data);
        }
        let previous = items.iter().position(|q| *q == query);
        if let Some(i) = previous {
            items.remove(i);
        }
        if !save || previous.is_none() {
            items.insert(0, query)
        }
        if !save {
            items.truncate(50);
        }
        let bytes = postcard::to_stdvec(&data).map_err(|e| e.to_string())?;
        super::write_atomic_private(&file, &blocks::encode(&bytes)?).map_err(|e| e.to_string())?;
        Ok(data)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recent_and_saved_are_separate() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(dir.path().into());
        for save in [true, false, false, true] {
            Searches::record(&paths, "猫 #blue_hair".into(), save).unwrap();
        }
        let result = Searches::load(&paths).unwrap();
        assert_eq!(result.recent, ["猫 #blue_hair"]);
        assert!(result.saved.is_empty());
    }
}
