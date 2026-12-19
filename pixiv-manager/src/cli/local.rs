use crate::intelligence::{
    indexer,
    library::{download_client, Correction, QuerySession},
    models, search, Backend, Pack, PageKey, Progress,
};
use crate::io::{config::try_load_config, paths::AppPaths};
use clap::{Args, Subcommand, ValueEnum};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Args)]
pub struct Local {
    /// Gallery directory (defaults to the current application setting)
    #[arg(long, global = true)]
    gallery: Option<PathBuf>,
    #[arg(long, global = true)]
    backend: Option<Backend>,
    /// Input quality for new predictions. Higher settings upgrade existing previews.
    #[arg(long, global = true)]
    quality: Option<crate::intelligence::Quality>,
    /// Run query encoding and reference matching on the CPU even when indexing on a GPU
    #[arg(long, global = true)]
    cpu_queries: bool,
    /// Override the configured image encoder for this operation
    #[arg(long, global = true)]
    vision: Option<Vision>,
    /// Disable anime tags, or enable them with --tagging true
    #[arg(long, global = true, action = clap::ArgAction::Set)]
    tagging: Option<bool>,
    /// Add PixAI to Haruka
    #[arg(long, global = true)]
    ensemble: bool,
    /// Use CCIP character embeddings and references
    #[arg(long, global = true)]
    characters: bool,
    /// Embed keywords using multilingual E5
    #[arg(long, global = true)]
    keywords: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, ValueEnum)]
enum Vision {
    Off,
    Compact,
    Base,
    Large,
}

#[derive(Subcommand)]
enum Command {
    /// Exchange local CCIP character descriptors without sharing gallery images
    References {
        #[command(subcommand)]
        action: References,
    },
    /// List optional packs and their installation status
    Models,
    /// Install, update, or verify and repair packs (e.g. cpu compact)
    Install {
        #[arg(required = true)]
        packs: Vec<Pack>,
    },
    /// Remove a pack without deleting corrections or the search index
    Remove { pack: Pack },
    /// Index changed pages; Ctrl+C pauses after the current work unit
    Index {
        #[arg(long)]
        rebuild: bool,
    },
    /// Natural language, auto:tag, -auto:tag, character:name or similar:id:page
    Search {
        #[arg(default_value = "", allow_hyphen_values = true)]
        query: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Complete a local tag, translation, or character name
    Suggest { prefix: String },
    /// Print predicted and corrected tags for a namespaced ID and zero-based page
    Tags {
        id: u64,
        #[arg(long, default_value_t = 0)]
        page: usize,
    },
    /// Correct tags or mark a named character reference on a zero-based page
    Edit {
        id: u64,
        operation: Correction,
        tag: String,
        #[arg(long, default_value_t = 0)]
        page: usize,
    },
}

#[derive(Subcommand)]
enum References {
    /// Show imported characters and locally marked pages
    List,
    /// Replace imported characters with a downloaded CCIP JSON collection
    Import { path: PathBuf },
    /// Save only the locally marked references
    Export { path: PathBuf },
    /// Remove imported characters without deleting local corrections
    Clear,
}

fn progress(p: Progress) {
    eprint!("\r{}: {}/{}        ", p.stage, p.done, p.total);
}

pub async fn run(args: Local) -> Result<(), String> {
    let paths = AppPaths::discover();
    let config = try_load_config()?.unwrap_or_default();
    let gallery = args
        .gallery
        .or(config.gallery_path)
        .unwrap_or_else(crate::core::default_gallery_dir);
    let mut options = config.local_ai;
    if let Some(quality) = args.quality {
        options.quality = quality
    }
    if let Some(backend) = args.backend {
        options.backend = backend;
    }
    options.cpu_queries |= args.cpu_queries;
    if let Some(vision) = args.vision {
        options.vision = match vision {
            Vision::Off => None,
            Vision::Compact => Some(Pack::Compact),
            Vision::Base => Some(Pack::Base),
            Vision::Large => Some(Pack::Large),
        };
    }
    if let Some(on) = args.tagging {
        options.tagging = on;
    }
    options.ensemble |= args.ensemble;
    if args.ensemble && args.tagging.is_none() {
        options.tagging = true;
    }
    options.characters |= args.characters;
    options.keywords |= args.keywords;
    let cancelled = Arc::new(AtomicBool::new(false));
    if matches!(
        args.command,
        Command::Install { .. } | Command::Index { .. }
    ) {
        let flag = cancelled.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                flag.store(true, Ordering::Relaxed);
            }
        });
    }
    match args.command {
        Command::References { action } => {
            use indexer::collection;
            options.characters = true;
            match action {
                References::Import { path } => collection::import(&paths, &gallery, Some(&path))?,
                References::Clear => collection::import(&paths, &gallery, None)?,
                References::Export { path } => {
                    collection::export(&indexer::load(&paths, &gallery, &options)?, &path)?
                }
                References::List => {
                    let index = indexer::load(&paths, &gallery, &options)?;
                    for name in index.collection.names() {
                        println!("imported\t{name}");
                    }
                    for (key, edit) in &index.edits {
                        for name in &edit.references {
                            println!("{}:{}\t{name}", key.id, key.page);
                        }
                    }
                }
            }
        }
        Command::Models => {
            for pack in models::packs() {
                let name = pack.to_possible_value().expect("visible pack");
                let status = if models::installed(&paths, pack) {
                    "installed"
                } else {
                    "available"
                };
                println!(
                    "{}\t{status}\t{} bytes\t{}",
                    name.get_name(),
                    models::size(pack),
                    models::title(pack)
                );
            }
        }
        Command::Install { packs } => {
            let client = download_client(config.proxy.as_deref())?;
            for pack in packs {
                if !models::packs().contains(&pack) {
                    return Err(format!("{pack:?} not available for this platform"));
                }
                models::install(&paths, pack, &client, &cancelled, progress).await?;
                eprintln!("\nReady: {}", models::title(pack));
            }
        }
        Command::Remove { pack } => {
            if !models::packs().contains(&pack) {
                return Err(format!("{pack:?} not available for this platform"));
            }
            models::uninstall(&paths, pack)?;
        }
        Command::Index { rebuild } => {
            let index = tokio::task::spawn_blocking(move || {
                indexer::run(&paths, &gallery, &options, rebuild, &cancelled, progress)
            })
            .await
            .map_err(|e| e.to_string())??;
            eprintln!("\n{} pages indexed", index.pages.len());
        }
        Command::Search { query, limit, json } => {
            let index = indexer::load(&paths, &gallery, &options)?;
            let (mut results, note) =
                QuerySession::default().run(&paths, options.query_backend(), &index, &query)?;
            if let Some(note) = note {
                eprintln!("{note}");
            }
            results.hits.truncate(limit);
            if json {
                serde_json::to_writer(std::io::stdout().lock(), &results)
                    .map_err(|e| e.to_string())?;
                println!();
            } else {
                for hit in results.hits {
                    if let Some(page) = index.page(hit.key) {
                        println!(
                            "{}:{}\t{}\t{}",
                            hit.key.id,
                            hit.key.page,
                            page.path.display(),
                            hit.matches.join(", ")
                        );
                    }
                }
            }
        }
        Command::Suggest { prefix } => {
            let index = indexer::load(&paths, &gallery, &options)?;
            for tag in search::suggest(&index, &prefix) {
                println!("{}", search::display(&tag));
            }
        }
        Command::Tags { id, page } => {
            let index = indexer::load(&paths, &gallery, &options)?;
            let page = index.page(PageKey { id, page }).ok_or("Page not indexed")?;
            for tag in search::effective_tags(&index, page) {
                println!(
                    "{:.3}\t{}\t{}",
                    tag.score,
                    if tag.character { "character" } else { "tag" },
                    search::display(&tag.name)
                );
            }
        }
        Command::Edit {
            id,
            page,
            operation,
            tag,
        } => {
            let index = indexer::load(&paths, &gallery, &options)?;
            let key = PageKey { id, page };
            let edits = index.correction(key, operation, &tag)?;
            indexer::edit_checked(
                &paths,
                &gallery,
                key,
                index.edits.get(&key).unwrap_or(&Default::default()),
                &edits,
            )?;
        }
    }
    Ok(())
}
