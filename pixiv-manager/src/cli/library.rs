use crate::{
    intelligence::library::QuerySession,
    io::paths::AppPaths,
    library::Library,
    search::{Mode, Scope, SearchPlan, SearchSpec},
};

#[derive(clap::Args)]
pub struct LibraryQuery {
    #[arg(default_value = "", allow_hyphen_values = true)]
    query: String,
    #[arg(long, default_value = "bookmarks")]
    scope: Scope,
    #[arg(long, default_value = "smart")]
    mode: Mode,
    /// Verify active and recovery generations before searching
    #[arg(long)]
    verify: bool,
    /// Print the matching artwork count only
    #[arg(long)]
    count: bool,
    #[arg(long, default_value_t = 50)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

impl LibraryQuery {
    pub fn run(self) -> Result<(), String> {
        let paths = AppPaths::discover();
        let plan = SearchPlan::compile(
            &self.query,
            SearchSpec {
                scope: self.scope,
                mode: self.mode,
                ..Default::default()
            },
        )?;
        if self.verify {
            let n = crate::io::report::verify(&paths)?;
            eprintln!("Verified {n} collection generations");
        }
        let data = Library::load(&paths)?;
        if let Some(note) = data.warning {
            eprintln!("{note}");
        }
        let ranking = if plan.intelligence.is_empty() {
            Default::default()
        } else {
            let (results, warning) = QuerySession::default().run(
                &paths,
                data.settings.local_ai.query_backend(),
                &data.index,
                &plan.intelligence,
            )?;
            if let Some(note) = warning {
                eprintln!("{note}");
            }
            results
        };
        let hits = plan.execute(&data.catalog, &data.index, &ranking, || false);
        if self.count {
            println!("{}", hits.len());
        } else if self.json {
            let results: Vec<_> = hits
                .iter()
                .take(self.limit)
                .map(|hit| {
                    serde_json::json!({
                        "artwork": &data.catalog.documents[hit.row].work,
                        "page":hit.key.page,
                        "reasons":&hit.reasons
                    })
                })
                .collect();
            serde_json::to_writer(std::io::stdout().lock(), &results).map_err(|e| e.to_string())?;
            println!();
        } else {
            for hit in hits.iter().take(self.limit) {
                let work = &data.catalog.documents[hit.row].work;
                println!(
                    "{}\t{}\t{}",
                    work.id,
                    hit.key.page,
                    work.title.as_deref().unwrap_or_default()
                );
            }
        }
        Ok(())
    }
}
