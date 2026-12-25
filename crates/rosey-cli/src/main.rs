use anyhow::Result;
use camino::Utf8PathBuf;
use clap::{Parser, Subcommand, ValueEnum};
use rosey_core::{
    build_and_resolve_tv_shows, compare_person_movies, config_path, init_fallback_tracing,
    init_tracing, load_config, parse_person_reference, run_doctor,
    save_config as save_rosey_config, score_identification_result, score_show, ConfidenceBand,
    ConfidenceThresholds, ConflictPolicy, DoctorReport, DoctorStatus, IdentifyOptions,
    LibraryMovieMatchKind, MediaItem, MediaKind, MissingPersonMoviesReport, PersonIdentity,
    PersonReference, Planner, RoseyConfig, Score, TvShow,
};
use rosey_fs::{
    format_bytes, index_movie_library, move_show_journaled, move_with_sidecars_journaled,
    MovieLibraryIndexOptions, OperationJournal, Scanner,
};
use rosey_metadata::{BatchIdentifier, ProviderCache, ProviderManager};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Parser)]
#[command(name = "rosey", version)]
#[command(about = "Rosey media organizer CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    Scan {
        root: Option<Utf8PathBuf>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        max_workers: Option<usize>,
    },

    Identify {
        path: Utf8PathBuf,
        #[arg(long)]
        json: bool,
    },

    Doctor {
        #[arg(long)]
        json: bool,
    },

    Cache {
        #[command(subcommand)]
        action: CacheAction,
        #[arg(long, global = true)]
        json: bool,
    },

    MissingByPerson {
        person: String,
        #[arg(long)]
        movies: Option<Utf8PathBuf>,
        #[arg(long)]
        max_workers: Option<usize>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        include_owned: bool,
    },

    Run {
        source: Option<Utf8PathBuf>,
        #[arg(long)]
        movies_target: Option<Utf8PathBuf>,
        #[arg(long)]
        tv_target: Option<Utf8PathBuf>,
        #[arg(long, conflicts_with = "no_dry_run")]
        dry_run: bool,
        #[arg(long)]
        no_dry_run: bool,
        #[arg(long)]
        max_workers: Option<usize>,
        #[arg(long)]
        confidence: Option<u8>,
        #[arg(long, value_enum)]
        conflict_policy: Option<ConflictPolicyArg>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        save_config: bool,
        #[arg(long)]
        group_shows: bool,
    },
}

#[derive(Debug, Subcommand)]
enum CacheAction {
    Stats,
    Clear {
        /// Only remove entries whose TTL has expired.
        #[arg(long)]
        expired_only: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ConflictPolicyArg {
    Skip,
    Replace,
    KeepBoth,
}

impl From<ConflictPolicyArg> for ConflictPolicy {
    fn from(arg: ConflictPolicyArg) -> Self {
        match arg {
            ConflictPolicyArg::Skip => ConflictPolicy::Skip,
            ConflictPolicyArg::Replace => ConflictPolicy::Replace,
            ConflictPolicyArg::KeepBoth => ConflictPolicy::KeepBoth,
        }
    }
}

#[derive(Debug, Serialize)]
struct IdentifyOutput {
    path: Utf8PathBuf,
    kind: String,
    title: Option<String>,
    year: Option<u16>,
    season: Option<u16>,
    episodes: Vec<u16>,
    part: Option<u16>,
    date: Option<String>,
    tmdb_id: Option<String>,
    /// Path-embedded TMDB ID that has not been confirmed by a provider lookup.
    path_tmdb_id: Option<String>,
    /// Path-embedded IMDb ID that has not been confirmed by a provider lookup.
    path_imdb_id: Option<String>,
    nfo_path: Option<Utf8PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
struct RunResultItem {
    item: MediaItem,
    score: Score,
    destination: Utf8PathBuf,
}

#[derive(Debug, Clone, Serialize)]
struct RunOutput {
    green: Vec<RunResultItem>,
    yellow: Vec<RunResultItem>,
    red: Vec<RunResultItem>,
    needs_review: Vec<RunResultItem>,
    tv_shows: Vec<TvShow>,
    dry_run: bool,
    moved: usize,
    errors: Vec<String>,
    journal_path: Option<Utf8PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = load_config();
    if let Err(err) = init_tracing(&config) {
        eprintln!("Warning: failed to initialize Rosey logging: {err}");
        init_fallback_tracing();
    }

    tracing::info!(
        config_path = %rosey_core::config_path().display(),
        command = ?cli.command,
        "rosey cli starting"
    );

    match cli.command {
        Commands::Scan { root, json, max_workers } => {
            let Some(root) = resolve_config_path(root, &config.paths.source) else {
                eprintln!("Error: No source directory specified. Provide SOURCE or set paths.source in config.");
                std::process::exit(2);
            };
            let max_workers = resolve_max_workers(max_workers, &config);
            tracing::info!(
                root = %root,
                max_workers,
                follow_symlinks = config.scanning.follow_symlinks,
                json,
                "cli scan started"
            );
            let scanner = Scanner::new(max_workers, config.scanning.follow_symlinks);
            let results = scanner.scan(&root);
            tracing::info!(root = %root, results = results.len(), "cli scan complete");
            for result in &results {
                tracing::debug!(
                    path = %result.path,
                    is_video = result.is_video,
                    size_bytes = result.size_bytes,
                    error = result.error.as_deref().unwrap_or(""),
                    "cli scan result"
                );
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else {
                for result in &results {
                    println!("{} ({})", result.path, format_bytes(result.size_bytes));
                }
            }
        }

        Commands::Identify { path, json } => {
            if !path.exists() {
                eprintln!("Error: Path does not exist: {path}");
                std::process::exit(1);
            }
            tracing::info!(path = %path, json, "cli identify started");
            let ident =
                BatchIdentifier::new(&config).identify(&path, IdentifyOptions::default()).await;
            let item = ident.item;
            let nfo_path = rosey_core::find_nfo_for_file(&path);
            tracing::debug!(
                path = %path,
                kind = ?item.kind,
                title = item.title.as_deref().unwrap_or(""),
                year = item.year,
                errors = ident.errors.len(),
                "cli identify complete"
            );

            let output = IdentifyOutput {
                path: path.clone(),
                kind: match item.kind {
                    MediaKind::Movie => "movie".to_string(),
                    MediaKind::Episode => "episode".to_string(),
                    _ => "unknown".to_string(),
                },
                title: item.title,
                year: item.year,
                season: item.season,
                episodes: item.episodes,
                part: item.part,
                date: item.date,
                tmdb_id: item.nfo.get("tmdbid").cloned().flatten(),
                path_tmdb_id: item.nfo.get("path_tmdbid").cloned().flatten(),
                path_imdb_id: item.nfo.get("path_imdbid").cloned().flatten(),
                nfo_path,
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                println!("{output:#?}");
            }
        }

        Commands::Doctor { json } => {
            tracing::info!(json, "cli doctor started");
            let report = run_doctor(&config);
            tracing::info!(
                status = ?report.overall,
                errors = report.errors(),
                warnings = report.warnings(),
                "cli doctor complete"
            );
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_doctor_report(&report);
            }

            if report.errors() > 0 {
                std::process::exit(1);
            }
        }

        Commands::Cache { action, json } => {
            let cache = ProviderCache::open(metadata_cache_dir(), config.providers.cache_ttl_days)?;
            match action {
                CacheAction::Stats => {
                    let stats = cache.stats()?;
                    tracing::info!(
                        total = stats.total,
                        expired = stats.expired,
                        "cli cache stats complete"
                    );
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "total": stats.total,
                                "expired": stats.expired,
                                "path": metadata_cache_dir(),
                            }))?
                        );
                    } else {
                        println!("Provider cache: {}", metadata_cache_dir().display());
                        println!("Entries: {}", stats.total);
                        println!("Expired: {}", stats.expired);
                    }
                }
                CacheAction::Clear { expired_only } => {
                    let removed = if expired_only {
                        cache.clear_expired()?
                    } else {
                        let stats = cache.stats()?;
                        cache.clear_all()?;
                        stats.total
                    };
                    tracing::info!(removed, expired_only, "cli cache clear complete");
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "removed": removed,
                                "expired_only": expired_only,
                                "path": metadata_cache_dir(),
                            }))?
                        );
                    } else {
                        println!(
                            "Removed {removed} cache entr{}",
                            if removed == 1 { "y" } else { "ies" }
                        );
                    }
                }
            }
        }

        Commands::MissingByPerson { person, movies, max_workers, json, include_owned } => {
            let Some(movies_root) = resolve_config_path(movies, &config.paths.movies) else {
                eprintln!("Error: No movies directory specified. Provide --movies or set paths.movies in config.");
                std::process::exit(2);
            };
            if !movies_root.exists() {
                eprintln!("Error: Movies directory does not exist: {movies_root}");
                std::process::exit(1);
            }
            if config.providers.tmdb_api_key.trim().is_empty() {
                eprintln!(
                    "Error: TMDB API key is required. Set providers.tmdb_api_key in rosey.json."
                );
                std::process::exit(2);
            }

            let person_ref = match parse_person_reference(&person) {
                Ok(person_ref) => person_ref,
                Err(message) => {
                    eprintln!("Error: {message}");
                    std::process::exit(2);
                }
            };
            let max_workers = resolve_max_workers(max_workers, &config);

            tracing::info!(
                person = %person,
                movies_root = %movies_root,
                max_workers,
                json,
                "cli missing-by-person started"
            );

            let mut manager =
                ProviderManager::new(metadata_cache_dir(), config.providers.cache_ttl_days, true)?;
            manager.configure_tmdb(
                config.providers.tmdb_api_key.clone(),
                config.providers.tmdb_language.clone(),
                config.providers.tmdb_region.clone(),
            );

            let person_identity = match resolve_person_identity(&manager, person_ref).await {
                Some(person_identity) => person_identity,
                None => {
                    eprintln!("Error: Could not resolve person from {person}");
                    std::process::exit(1);
                }
            };
            let credits = manager.get_person_movie_credits(&person_identity.tmdb_id, true).await;
            let library_movies = index_movie_library(
                &movies_root,
                MovieLibraryIndexOptions {
                    follow_symlinks: config.scanning.follow_symlinks,
                    max_workers,
                },
            );

            let report = compare_person_movies(person_identity, credits, library_movies);
            tracing::info!(
                missing = report.missing.len(),
                owned = report.owned.len(),
                credits = report.credits_scanned,
                library_movies = report.library_movies_scanned,
                "cli missing-by-person complete"
            );

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_missing_person_movies(&report, include_owned);
            }
        }

        Commands::Run {
            source,
            movies_target,
            tv_target,
            dry_run,
            no_dry_run,
            max_workers,
            confidence,
            conflict_policy,
            json,
            save_config,
            group_shows,
        } => {
            let source_cli = source.clone();
            let movies_target_cli = movies_target.clone();
            let tv_target_cli = tv_target.clone();
            let Some(source) = resolve_config_path(source, &config.paths.source) else {
                eprintln!("Error: No source directory specified. Provide SOURCE or set paths.source in config.");
                std::process::exit(2);
            };
            let movies_target = movies_target.or_else(|| optional_path(&config.paths.movies));
            let tv_target = tv_target.or_else(|| optional_path(&config.paths.tv));
            if group_shows && tv_target.is_none() {
                eprintln!("Error: --group-shows requires --tv-target or paths.tv in config.");
                std::process::exit(2);
            }
            let actually_dry_run = resolve_dry_run(&config, dry_run, no_dry_run);
            let max_workers = resolve_max_workers(max_workers, &config);
            let confidence = resolve_confidence(confidence, &config);
            let conflict_policy =
                resolve_conflict_policy(conflict_policy, &config.behavior.conflict_policy);

            if !source.exists() {
                tracing::error!(source = %source, "cli run source path does not exist");
                eprintln!("Error: Source directory does not exist: {source}");
                std::process::exit(1);
            }

            if save_config {
                let config_to_save = apply_cli_paths_to_config(
                    &config,
                    source_cli.as_ref(),
                    movies_target_cli.as_ref(),
                    tv_target_cli.as_ref(),
                );
                save_rosey_config(&config_to_save)?;
            }

            tracing::info!(
                source = %source,
                movies_target = movies_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
                tv_target = tv_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
                dry_run = actually_dry_run,
                max_workers,
                confidence,
                conflict_policy = ?conflict_policy,
                json,
                "cli run started"
            );

            let scanner = Scanner::new(max_workers, config.scanning.follow_symlinks);
            let scan_results = scanner.scan(&source);
            tracing::debug!(source = %source, results = scan_results.len(), "cli run scan complete");
            let video_files: Vec<_> =
                scan_results.into_iter().filter(|r| r.is_video && r.error.is_none()).collect();
            tracing::debug!(video_files = video_files.len(), "cli run filtered scan results");

            if video_files.is_empty() {
                tracing::info!(source = %source, "cli run found no video files");
                if json {
                    let output = RunOutput {
                        green: Vec::new(),
                        yellow: Vec::new(),
                        red: Vec::new(),
                        needs_review: Vec::new(),
                        tv_shows: Vec::new(),
                        dry_run: actually_dry_run,
                        moved: 0,
                        errors: Vec::new(),
                        journal_path: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&output)?);
                } else {
                    println!("No video files found in {source}");
                }
                return Ok(());
            }

            let mut results: Vec<RunResultItem> = Vec::new();
            let mut needs_review: Vec<RunResultItem> = Vec::new();
            let identifier = Arc::new(BatchIdentifier::new(&config));
            let batch_concurrency = config.scanning.concurrency_network.clamp(1, 4);
            let paths: Vec<Utf8PathBuf> =
                video_files.iter().map(|scan_result| scan_result.path.clone()).collect();
            let identified = identifier
                .identify_batch(
                    paths,
                    IdentifyOptions::default(),
                    batch_concurrency,
                    |_, _, _, _| {},
                )
                .await;

            for (source_path, ident) in identified {
                let score = score_identification_result(&ident);
                let item = ident.item;
                tracing::debug!(
                    source = %source_path,
                    kind = ?item.kind,
                    title = item.title.as_deref().unwrap_or(""),
                    year = item.year,
                    confidence = score.confidence,
                    threshold = confidence,
                    errors = ident.errors.len(),
                    "cli run identified candidate"
                );

                let destination = rosey_core::plan_path(
                    &item,
                    movies_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
                    tv_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
                );
                tracing::debug!(
                    source = %source_path,
                    destination = %destination,
                    confidence = score.confidence,
                    "cli run planned candidate"
                );

                if score.confidence < confidence {
                    tracing::debug!(
                        source = %source_path,
                        confidence = score.confidence,
                        threshold = confidence,
                        "cli run queued candidate for review"
                    );
                    needs_review.push(RunResultItem { item, score, destination });
                    continue;
                }

                results.push(RunResultItem { item, score, destination });
            }

            let mut tv_shows: Vec<TvShow> = Vec::new();
            if group_shows {
                let tv_root_str = tv_target.as_ref().map(|p| p.as_str()).unwrap_or("");
                let planner = Planner {
                    movies_root: movies_target.clone().unwrap_or_default(),
                    tv_root: tv_target.clone().unwrap_or_default(),
                };
                let items_with_scores: Vec<(MediaItem, Score)> =
                    results.iter().map(|r| (r.item.clone(), r.score.clone())).collect();
                tv_shows = build_and_resolve_tv_shows(&items_with_scores, &planner, tv_root_str);
            }

            let (green, yellow, red) =
                partition_by_confidence(&results, &config.identification.confidence_thresholds);

            if !json {
                print_run_plan(&results, &needs_review, &tv_shows, &config);
            }

            let mut moved = 0usize;
            let mut errors: Vec<String> = Vec::new();
            let mut journal_path: Option<Utf8PathBuf> = None;

            if actually_dry_run {
                tracing::info!(planned = results.len(), "cli run dry-run complete");
                if !json {
                    println!("DRY-RUN mode — no files were moved");
                }
            } else {
                let journal = OperationJournal::create_temp("rosey_move").ok();
                journal_path = journal.as_ref().map(|journal| journal.path().to_path_buf());
                if let Some(path) = &journal_path {
                    tracing::info!(journal = %path, "cli run journal ready");
                }

                for result in &results {
                    if group_shows && matches!(result.item.kind, MediaKind::Episode) {
                        continue;
                    }
                    if result.item.source_path == result.destination {
                        let message = format!(
                            "Refusing to move {}: destination equals source (configure a target root)",
                            result.item.source_path
                        );
                        if !json {
                            eprintln!("Move error: {message}");
                        }
                        errors.push(message);
                        continue;
                    }

                    let move_result = move_with_sidecars_journaled(
                        &result.item,
                        &result.destination,
                        conflict_policy,
                        false,
                        journal.as_ref(),
                    );
                    tracing::debug!(
                        source = %result.item.source_path,
                        destination = %result.destination,
                        success = move_result.success,
                        moved = move_result.moved.len(),
                        skipped = move_result.skipped.len(),
                        replaced = move_result.replaced.len(),
                        kept_both = move_result.kept_both.len(),
                        errors = move_result.errors.len(),
                        "cli run move result"
                    );

                    if move_result.success {
                        let changed = !move_result.moved.is_empty()
                            || !move_result.replaced.is_empty()
                            || !move_result.kept_both.is_empty();
                        if changed {
                            moved += 1;
                            if !json {
                                let effective = move_result
                                    .moved
                                    .first()
                                    .or_else(|| move_result.kept_both.first())
                                    .or_else(|| move_result.replaced.first())
                                    .unwrap_or(&result.destination);
                                println!("Moved: {effective}");
                            }
                        } else if !json {
                            println!("Skipped: {}", result.destination);
                        }
                    } else {
                        for err in &move_result.errors {
                            eprintln!("Move error: {err}");
                        }
                        errors.extend(move_result.errors.clone());
                    }
                }

                if !tv_shows.is_empty() {
                    let planner = Planner {
                        movies_root: movies_target.clone().unwrap_or_default(),
                        tv_root: tv_target.clone().unwrap_or_default(),
                    };
                    for show in &tv_shows {
                        let show_result = move_show_journaled(
                            show,
                            &planner,
                            conflict_policy,
                            false,
                            journal.as_ref(),
                        );
                        let show_moved = show_result
                            .episode_results
                            .iter()
                            .filter(|episode| episode.move_result.success)
                            .count();
                        moved += show_moved;
                        tracing::debug!(
                            show_title = %show.title,
                            moved = show_moved,
                            errors = show_result.total_errors,
                            "cli run move_show result"
                        );
                        if show_result.errors.is_empty() {
                            if !json {
                                println!(
                                    "Moved show: {} ({}) — {} episode(s)",
                                    show.title,
                                    show.year.map(|y| y.to_string()).unwrap_or_default(),
                                    show_moved,
                                );
                            }
                        } else {
                            eprintln!(
                                "Move errors for show {}: {} errors",
                                show.title, show_result.total_errors
                            );
                            for err in &show_result.errors {
                                eprintln!("  {err}");
                            }
                            errors.extend(show_result.errors.clone());
                        }
                    }
                }

                if let Some(journal) = journal {
                    journal.close();
                }
            }

            let output = RunOutput {
                green,
                yellow,
                red,
                needs_review,
                tv_shows,
                dry_run: actually_dry_run,
                moved,
                errors: errors.clone(),
                journal_path,
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                println!("Move summary: {moved} item(s) moved; {} error(s)", errors.len());
                if let Some(path) = &output.journal_path {
                    println!("Journal: {path}");
                }
            }

            if !errors.is_empty() {
                tracing::error!(errors = errors.len(), "cli run finished with move errors");
                std::process::exit(1);
            }
        }
    }

    Ok(())
}

async fn resolve_person_identity(
    manager: &ProviderManager,
    person_ref: PersonReference,
) -> Option<PersonIdentity> {
    match person_ref {
        PersonReference::Tmdb { id } => {
            Some(PersonIdentity { tmdb_id: id, name: None, imdb_id: None })
        }
        PersonReference::Imdb { id } => manager.find_tmdb_person_by_imdb_id(&id, true).await,
    }
}

fn partition_by_confidence(
    results: &[RunResultItem],
    thresholds: &ConfidenceThresholds,
) -> (Vec<RunResultItem>, Vec<RunResultItem>, Vec<RunResultItem>) {
    let high = thresholds.green.max(thresholds.yellow);
    let low = thresholds.green.min(thresholds.yellow);
    let green: Vec<_> = results.iter().filter(|r| r.score.confidence >= high).cloned().collect();
    let yellow: Vec<_> =
        results.iter().filter(|r| (low..high).contains(&r.score.confidence)).cloned().collect();
    let red: Vec<_> = results.iter().filter(|r| r.score.confidence < low).cloned().collect();
    (green, yellow, red)
}

fn confidence_label(confidence: u8, thresholds: &ConfidenceThresholds) -> &'static str {
    match configured_confidence_band(confidence, thresholds) {
        ConfidenceBand::Green => "GREEN",
        ConfidenceBand::Yellow => "YELLOW",
        ConfidenceBand::Red => "RED",
    }
}

fn resolve_config_path(value: Option<Utf8PathBuf>, config_value: &str) -> Option<Utf8PathBuf> {
    value.or_else(|| optional_path(config_value))
}

fn optional_path(value: &str) -> Option<Utf8PathBuf> {
    (!value.is_empty()).then(|| Utf8PathBuf::from(value))
}

fn resolve_dry_run(_config: &RoseyConfig, _dry_run: bool, no_dry_run: bool) -> bool {
    !no_dry_run
}

fn resolve_max_workers(value: Option<usize>, config: &RoseyConfig) -> usize {
    value.unwrap_or(config.scanning.concurrency_local)
}

fn resolve_confidence(value: Option<u8>, config: &RoseyConfig) -> u8 {
    value.unwrap_or(config.identification.confidence_thresholds.yellow)
}

fn resolve_conflict_policy(
    override_policy: Option<ConflictPolicyArg>,
    config_policy: &str,
) -> ConflictPolicy {
    override_policy.map(Into::into).unwrap_or_else(|| match config_policy {
        "replace" => ConflictPolicy::Replace,
        "keep_both" => ConflictPolicy::KeepBoth,
        _ => ConflictPolicy::Skip,
    })
}

fn apply_cli_paths_to_config(
    config: &RoseyConfig,
    source: Option<&Utf8PathBuf>,
    movies_target: Option<&Utf8PathBuf>,
    tv_target: Option<&Utf8PathBuf>,
) -> RoseyConfig {
    let mut config = config.clone();

    if let Some(source) = source {
        config.paths.source = source.to_string();
    }
    if let Some(movies_target) = movies_target {
        config.paths.movies = movies_target.to_string();
    }
    if let Some(tv_target) = tv_target {
        config.paths.tv = tv_target.to_string();
    }

    config
}

fn configured_confidence_band(confidence: u8, thresholds: &ConfidenceThresholds) -> ConfidenceBand {
    let high = thresholds.green.max(thresholds.yellow);
    let low = thresholds.green.min(thresholds.yellow);

    if confidence >= high {
        ConfidenceBand::Green
    } else if confidence >= low {
        ConfidenceBand::Yellow
    } else {
        ConfidenceBand::Red
    }
}

fn format_item_info(item: &MediaItem) -> String {
    match item.kind {
        MediaKind::Movie => {
            format!(
                "{} ({})",
                item.title.as_deref().unwrap_or("?"),
                item.year.map(|y| y.to_string()).unwrap_or_else(|| "?".to_string())
            )
        }
        MediaKind::Episode => {
            if let Some(season) = item.season {
                if !item.episodes.is_empty() {
                    let ep_str = format!("S{:02}E{:02}", season, item.episodes[0]);
                    format!("{} - {ep_str}", item.title.as_deref().unwrap_or("?"))
                } else if let Some(ref date) = item.date {
                    format!("{} - {date}", item.title.as_deref().unwrap_or("?"))
                } else {
                    item.title.clone().unwrap_or_else(|| "Unknown".to_string())
                }
            } else if let Some(ref date) = item.date {
                format!("{} - {date}", item.title.as_deref().unwrap_or("?"))
            } else {
                item.title.clone().unwrap_or_else(|| "Unknown".to_string())
            }
        }
        _ => item.title.clone().unwrap_or_else(|| "Unknown".to_string()),
    }
}

fn metadata_cache_dir() -> PathBuf {
    config_path()
        .parent()
        .map(|path| path.join("cache"))
        .unwrap_or_else(|| PathBuf::from(".").join("cache"))
}

fn print_run_plan(
    results: &[RunResultItem],
    needs_review: &[RunResultItem],
    tv_shows: &[TvShow],
    config: &RoseyConfig,
) {
    println!("Results: {} items", results.len());
    let (green, yellow, red) =
        partition_by_confidence(results, &config.identification.confidence_thresholds);
    println!("Green: {}, Yellow: {}, Red: {}", green.len(), yellow.len(), red.len());
    println!();

    for item in results {
        let label =
            confidence_label(item.score.confidence, &config.identification.confidence_thresholds);
        let info = format_item_info(&item.item);
        println!("[{label}] {:3}% | {info}", item.score.confidence);
        println!("  Source: {}", item.item.source_path);
        println!("  Dest:   {}", item.destination);
        if !item.score.reasons.is_empty() {
            println!("  Reasons: {}", item.score.reasons.join("; "));
        }
        println!();
    }

    if !needs_review.is_empty() {
        println!("Needs review: {} item(s) below the confidence threshold", needs_review.len());
        println!();
        for item in needs_review {
            println!("[REVIEW] {:3}% | {}", item.score.confidence, format_item_info(&item.item));
            println!("  Source: {}", item.item.source_path);
            println!("  Suggested dest: {}", item.destination);
            if !item.score.reasons.is_empty() {
                println!("  Reasons: {}", item.score.reasons.join("; "));
            }
            println!();
        }
    }

    if !tv_shows.is_empty() {
        println!("TV Shows: {}", tv_shows.len());
        for show in tv_shows {
            let show_score = score_show(show);
            let year_str = show.year.map(|y| y.to_string()).unwrap_or_else(|| "?".to_string());
            let show_label = confidence_label(
                show_score.confidence,
                &config.identification.confidence_thresholds,
            );
            println!(
                "[{show_label}] {:3}% | {} ({}) — {} season(s), {} episode(s)",
                show_score.confidence,
                show.title,
                year_str,
                show.seasons.len(),
                show.total_episodes(),
            );
            if !show_score.reasons.is_empty() {
                println!("  Reasons: {}", show_score.reasons.join("; "));
            }
            for season in &show.seasons {
                println!(
                    "  Season {:02}: {} episode(s)",
                    season.season_number,
                    season.episodes.len(),
                );
                for ep in &season.episodes {
                    println!("    {} -> {}", ep.item.source_path, ep.destination);
                }
            }
            if !show.show_assets.is_empty() {
                println!("  Show assets: {} file(s)", show.show_assets.len());
                for asset in &show.show_assets {
                    println!(
                        "    {:?}: {} -> {}",
                        asset.asset_kind, asset.source_path, asset.destination
                    );
                }
            }
            println!();
        }
    }
}

fn print_missing_person_movies(report: &MissingPersonMoviesReport, include_owned: bool) {
    let person = report
        .person
        .name
        .as_deref()
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("TMDB person {}", report.person.tmdb_id));

    println!("Person: {person}");
    if let Some(imdb_id) = &report.person.imdb_id {
        println!("IMDb: {imdb_id}");
    }
    println!("TMDB: {}", report.person.tmdb_id);
    println!("Library movies scanned: {}", report.library_movies_scanned);
    println!("Credits scanned: {}", report.credits_scanned);
    println!("Owned: {}", report.owned.len());
    println!("Missing: {}", report.missing.len());
    println!();

    if report.missing.is_empty() {
        println!("No missing movies found.");
    } else {
        println!("Missing movies:");
        for credit in &report.missing {
            println!("  {}", format_person_credit(credit));
        }
    }

    if include_owned {
        println!();
        println!("Owned movies:");
        for owned in &report.owned {
            println!(
                "  {} -> {} ({})",
                format_person_credit(&owned.credit),
                owned.library_movie.source_path,
                match_kind_label(owned.match_kind)
            );
        }
    }
}

fn format_person_credit(credit: &rosey_core::PersonMovieCredit) -> String {
    let year = credit.year.map(|year| year.to_string()).unwrap_or_else(|| "?".to_string());
    let role = credit
        .character
        .as_deref()
        .filter(|character| !character.is_empty())
        .map(|character| format!(" as {character}"))
        .unwrap_or_default();

    format!("{} ({}) [tmdbid-{}]{}", credit.title, year, credit.tmdb_id, role)
}

fn match_kind_label(kind: LibraryMovieMatchKind) -> &'static str {
    match kind {
        LibraryMovieMatchKind::TmdbId => "tmdb id",
        LibraryMovieMatchKind::ImdbId => "imdb id",
        LibraryMovieMatchKind::TitleYear => "title/year",
    }
}

fn print_doctor_report(report: &DoctorReport) {
    println!(
        "Rosey Doctor: {} ({} errors, {} warnings)",
        doctor_status_label(report.overall),
        report.errors(),
        report.warnings()
    );
    println!("Config: {}", report.config_path);
    println!();

    for check in &report.checks {
        println!("[{}] {} - {}", doctor_status_label(check.status), check.name, check.message);
        if let Some(detail) = &check.detail {
            println!("      {detail}");
        }
    }
}

fn doctor_status_label(status: DoctorStatus) -> &'static str {
    match status {
        DoctorStatus::Ok => "OK",
        DoctorStatus::Warn => "WARN",
        DoctorStatus::Error => "ERROR",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;

    #[test]
    fn config_defaults_fill_missing_cli_values() {
        let mut config = RoseyConfig::default();
        config.paths.source = "/config/source".into();
        config.paths.movies = "/config/movies".into();
        config.paths.tv = "/config/tv".into();
        config.behavior.dry_run = false;
        config.behavior.conflict_policy = "replace".into();
        config.scanning.concurrency_local = 12;
        config.identification.confidence_thresholds.green = 83;

        assert_eq!(
            optional_path(&config.paths.movies).as_deref(),
            Some(Utf8Path::new("/config/movies"))
        );
        assert_eq!(optional_path(&config.paths.tv).as_deref(), Some(Utf8Path::new("/config/tv")));
        assert_eq!(
            resolve_config_path(None, &config.paths.source).as_deref(),
            Some(Utf8Path::new("/config/source"))
        );
        assert!(resolve_dry_run(&config, false, false));
        assert_eq!(resolve_max_workers(None, &config), 12);
        assert_eq!(resolve_confidence(None, &config), 40);
        assert_eq!(
            resolve_conflict_policy(None, &config.behavior.conflict_policy),
            ConflictPolicy::Replace
        );
        assert_eq!(config.scanning.concurrency_local, 12);
        assert_eq!(config.identification.confidence_thresholds.green, 83);
    }

    #[test]
    fn cli_overrides_config_when_present() {
        let config = RoseyConfig::default();
        assert_eq!(
            resolve_config_path(Some(Utf8PathBuf::from("/cli/source")), &config.paths.source)
                .as_deref(),
            Some(Utf8Path::new("/cli/source"))
        );
        assert!(resolve_dry_run(&config, true, false));
        assert!(!resolve_dry_run(&config, true, true));
        assert_eq!(resolve_max_workers(Some(19), &config), 19);
        assert_eq!(resolve_confidence(Some(61), &config), 61);
        assert_eq!(
            resolve_conflict_policy(
                Some(ConflictPolicyArg::KeepBoth),
                &config.behavior.conflict_policy
            ),
            ConflictPolicy::KeepBoth
        );
        assert_eq!(resolve_conflict_policy(None, "ask"), ConflictPolicy::Skip);
    }

    #[test]
    fn apply_cli_paths_to_config_only_overrides_explicit_values() {
        let mut config = RoseyConfig::default();
        config.paths.source = "/config/source".into();
        config.paths.movies = "/config/movies".into();
        config.paths.tv = "/config/tv".into();

        let updated = apply_cli_paths_to_config(
            &config,
            Some(&Utf8PathBuf::from("/cli/source")),
            None,
            Some(&Utf8PathBuf::from("/cli/tv")),
        );

        assert_eq!(updated.paths.source, "/cli/source");
        assert_eq!(updated.paths.movies, "/config/movies");
        assert_eq!(updated.paths.tv, "/cli/tv");
    }
}
