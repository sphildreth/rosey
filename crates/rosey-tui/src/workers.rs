use crate::app::{
    AppState, IdentifiedItem, ManualProviderResult, Screen, TransferItem, TransferState,
};
use camino::Utf8PathBuf;
use rosey_core::{
    config_path, plan_path, save_config, score_identification_result, IdentifyOptions, MediaKind,
    TvShow,
};
use rosey_fs::{
    move_file_transactional_journaled, move_with_sidecars_journaled, scan_with_progress,
    MoveAction, OperationJournal, ScanOptions, ScanResult,
};
use rosey_metadata::{BatchIdentifier, ProviderManager};
use std::{
    fs,
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

pub enum WorkerMessage {
    ScanProgress {
        result: ScanResult,
        scanned: usize,
        video_count: usize,
        error_count: usize,
    },
    ScanComplete {
        results: Vec<ScanResult>,
        video_count: usize,
        error_count: usize,
        elapsed: Duration,
    },
    PlanProgress {
        processed: usize,
        total: usize,
        kept: usize,
        current: Utf8PathBuf,
    },
    PlanComplete {
        items: Vec<IdentifiedItem>,
        processed: usize,
        elapsed: Duration,
    },
    MoveProgress {
        index: usize,
        total: usize,
        state: TransferState,
        error: Option<String>,
        source: Utf8PathBuf,
        destination: Utf8PathBuf,
    },
    MoveComplete {
        succeeded: usize,
        total: usize,
        elapsed: Duration,
        journal_path: Option<Utf8PathBuf>,
        assets_moved: usize,
        asset_errors: Vec<String>,
    },
    ManualSearchComplete {
        results: Vec<ManualProviderResult>,
        elapsed: Duration,
    },
    ManualSearchFailed {
        message: String,
    },
}

pub fn start_scan(app: &mut AppState) -> Option<Receiver<WorkerMessage>> {
    if app.source_path.as_str().is_empty() {
        let message =
            "No source path configured. Pass a source path or set paths.source in config."
                .to_string();
        app.scan_error = Some(message.clone());
        app.set_operation("Scan failed", &message);
        app.add_log(message);
        app.current_screen = Screen::ScanResults;
        return None;
    }

    if !app.source_path.exists() {
        let message = format!("Source path does not exist: {}", app.source_path);
        app.scan_error = Some(message.clone());
        app.set_operation("Scan failed", &message);
        app.add_log(message);
        app.current_screen = Screen::ScanResults;
        return None;
    }

    app.scan_running = true;
    app.scan_error = None;
    app.scan_complete = false;
    app.scan_progress = (0, 0);
    app.scan_results.clear();
    app.selected_scan_index = 0;
    app.identified_items.clear();
    app.filtered_items.clear();
    app.transfer_queue.clear();
    app.transfer_progress = (0, 0);
    app.transfer_success_count = 0;
    app.add_log(format!("Scanning: {}", app.source_path));
    app.set_operation("Scanning", format!("Walking {}", app.source_path));
    app.current_screen = Screen::ScanResults;
    tracing::debug!(
        source = %app.source_path,
        max_workers = app.max_workers,
        follow_symlinks = app.follow_symlinks,
        "scan requested"
    );

    let source = app.source_path.clone();
    let max_workers = app.max_workers;
    let follow_symlinks = app.follow_symlinks;
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let started = Instant::now();
        tracing::debug!(source = %source, max_workers, follow_symlinks, "scan worker started");
        let progress_tx = tx.clone();
        let mut scanned = 0;
        let mut video_count = 0;
        let mut error_count = 0;
        let results = scan_with_progress(
            &source,
            ScanOptions { follow_symlinks, max_depth: None, max_workers },
            |result| {
                scanned += 1;
                if result.is_video {
                    video_count += 1;
                }
                if result.error.is_some() {
                    error_count += 1;
                }
                tracing::debug!(
                    path = %result.path,
                    is_video = result.is_video,
                    size_bytes = result.size_bytes,
                    error = result.error.as_deref().unwrap_or(""),
                    scanned,
                    video_count,
                    error_count,
                    "scan result"
                );
                let _ = progress_tx.send(WorkerMessage::ScanProgress {
                    result: result.clone(),
                    scanned,
                    video_count,
                    error_count,
                });
            },
        );
        tracing::debug!(
            source = %source,
            scanned = results.len(),
            video_count,
            error_count,
            elapsed_ms = started.elapsed().as_millis(),
            "scan worker complete"
        );
        let _ = tx.send(WorkerMessage::ScanComplete {
            results,
            video_count,
            error_count,
            elapsed: started.elapsed(),
        });
    });

    Some(rx)
}

pub fn start_plan(app: &mut AppState) -> Option<Receiver<WorkerMessage>> {
    let total = app.scan_results.iter().filter(|r| r.is_video && r.error.is_none()).count();
    if total == 0 {
        app.add_log("No scanned video files to plan");
        app.set_operation("Planning skipped", "Run a scan with video results first.");
        return None;
    }

    app.plan_running = true;
    app.plan_progress = (0, total);
    app.identified_items.clear();
    app.filtered_items.clear();
    app.add_log("Planning: identifying and scoring media files...");
    app.set_operation("Planning", format!("0/{total} files processed"));
    app.current_screen = Screen::PlanPreview;
    tracing::debug!(
        total,
        threshold = app.confidence_threshold,
        movies_root = app.movies_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
        tv_root = app.tv_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
        online_providers = app.config.identification.use_online_providers,
        "plan requested"
    );

    let scan_results = app.scan_results.clone();
    let config = app.config.clone();
    let movies_root = app.movies_target.as_ref().map(|p| p.to_string()).unwrap_or_default();
    let tv_root = app.tv_target.as_ref().map(|p| p.to_string()).unwrap_or_default();
    let threshold = app.confidence_threshold;
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let started = Instant::now();
        tracing::debug!(total, threshold, "plan worker started");
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok();
        let identifier = Arc::new(BatchIdentifier::new(&config));
        let batch_concurrency = config.scanning.concurrency_network.clamp(1, 4);
        let paths: Vec<Utf8PathBuf> = scan_results
            .into_iter()
            .filter(|scan_result| scan_result.is_video && scan_result.error.is_none())
            .map(|scan_result| scan_result.path)
            .collect();

        let identified_results = if let Some(runtime) = runtime.as_ref() {
            let mut kept = 0usize;
            runtime.block_on(identifier.identify_batch(
                paths,
                IdentifyOptions { skip_duration: true },
                batch_concurrency,
                |processed, total, current, ident| {
                    let score = score_identification_result(ident);
                    if score.confidence >= threshold {
                        kept += 1;
                    }
                    let _ = tx.send(WorkerMessage::PlanProgress {
                        processed,
                        total,
                        kept,
                        current: current.to_path_buf(),
                    });
                },
            ))
        } else {
            let mut out = Vec::with_capacity(paths.len());
            let mut kept = 0usize;
            for (idx, path) in paths.into_iter().enumerate() {
                let ident = rosey_core::identify_file_fast(&path, &config);
                let score = score_identification_result(&ident);
                if score.confidence >= threshold {
                    kept += 1;
                }
                let _ = tx.send(WorkerMessage::PlanProgress {
                    processed: idx + 1,
                    total,
                    kept,
                    current: path.clone(),
                });
                out.push((path, ident));
            }
            out
        };

        let mut items = Vec::with_capacity(identified_results.len());
        for (source_path, ident) in identified_results {
            let score = score_identification_result(&ident);
            let item = ident.item;
            let title = item.title.clone().unwrap_or_default();
            let destination = plan_path(&item, movies_root.as_str(), tv_root.as_str());
            let needs_review = score.confidence < threshold;

            tracing::debug!(
                source = %source_path,
                kind = ?item.kind,
                title = %title,
                year = item.year,
                confidence = score.confidence,
                threshold,
                needs_review,
                suggestions = ident.suggestions.len(),
                errors = ident.errors.len(),
                "planned candidate evaluated"
            );

            items.push(
                IdentifiedItem::planned(item, score, destination)
                    .needs_review(needs_review)
                    .with_suggestions(ident.suggestions),
            );
        }

        let processed = items.len();
        tracing::debug!(
            processed,
            kept = items.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "plan worker complete"
        );
        let _ =
            tx.send(WorkerMessage::PlanComplete { items, processed, elapsed: started.elapsed() });
    });

    Some(rx)
}

pub fn request_plan(app: &mut AppState) -> Option<Receiver<WorkerMessage>> {
    if app.scan_complete {
        return start_plan(app);
    }

    app.plan_after_scan = true;
    let rx = start_scan(app);
    if rx.is_some() {
        app.add_log("Plan requested before scan; scanning first");
        app.set_operation(
            "Scanning before plan",
            format!("Walking {} before building the move plan.", app.source_path),
        );
    } else {
        app.plan_after_scan = false;
    }
    rx
}

pub fn maybe_start_auto_plan(app: &mut AppState, worker_rx: &mut Option<Receiver<WorkerMessage>>) {
    if worker_rx.is_some() || !app.plan_after_scan || !app.scan_complete || app.is_busy() {
        return;
    }

    app.plan_after_scan = false;
    app.add_log("Automatic scan complete; starting plan");
    if let Some(rx) = start_plan(app) {
        *worker_rx = Some(rx);
    } else {
        app.add_log("Automatic plan skipped after scan");
    }
}

pub fn start_move(app: &mut AppState) -> Option<Receiver<WorkerMessage>> {
    let items: Vec<IdentifiedItem> =
        app.identified_items.iter().filter(|item| !item.needs_review).cloned().collect();
    let review_count = app.identified_items.len() - items.len();

    if items.is_empty() {
        app.set_operation(
            "Move skipped",
            if review_count > 0 {
                format!(
                    "All {review_count} planned item(s) need review. Fix low-confidence identifications before moving."
                )
            } else {
                "No planned items to move.".to_string()
            },
        );
        app.add_log("Move skipped: nothing above the confidence threshold is planned");
        return None;
    }

    let conflict_policy = app.conflict_policy;
    let dry_run = app.dry_run;
    let total = items.len();
    let shows = app.tv_shows.clone();

    if review_count > 0 {
        app.add_log(format!("Move excludes {review_count} item(s) below the confidence threshold"));
    }

    app.transfer_queue = items
        .iter()
        .map(|item| TransferItem { item: item.clone(), state: TransferState::Pending, error: None })
        .collect();

    app.transfer_progress = (0, app.transfer_queue.len());
    app.transfer_success_count = 0;
    app.transfer_running = true;
    app.current_screen = Screen::TransferQueue;
    app.set_operation(
        if dry_run { "Dry-run transfer" } else { "Moving files" },
        format!("0/{total} items processed"),
    );
    tracing::debug!(
        total,
        dry_run,
        conflict_policy = ?conflict_policy,
        "move requested"
    );

    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let started = Instant::now();
        tracing::debug!(total, dry_run, conflict_policy = ?conflict_policy, "move worker started");
        let mut succeeded = 0;
        let journal = OperationJournal::create_temp("rosey_move").ok();
        let journal_path = journal.as_ref().map(|journal| journal.path().to_path_buf());
        tracing::debug!(
            journal_path = journal_path.as_ref().map(|path| path.as_str()).unwrap_or(""),
            "move journal prepared"
        );

        let mut moved_sources = std::collections::HashSet::new();

        for (index, item) in items.into_iter().enumerate() {
            let result = move_with_sidecars_journaled(
                &item.media_item,
                &item.destination,
                conflict_policy,
                dry_run,
                journal.as_ref(),
            );
            let state = if result.success {
                succeeded += 1;
                moved_sources.insert(item.media_item.source_path.clone());
                if dry_run {
                    TransferState::WouldMove
                } else if !result.skipped.is_empty()
                    && result.moved.is_empty()
                    && result.replaced.is_empty()
                    && result.kept_both.is_empty()
                {
                    TransferState::Skipped
                } else {
                    TransferState::Completed
                }
            } else {
                TransferState::Failed
            };
            tracing::debug!(
                index = index + 1,
                total,
                source = %item.media_item.source_path,
                destination = %item.destination,
                state = ?state,
                success = result.success,
                moved = result.moved.len(),
                skipped = result.skipped.len(),
                replaced = result.replaced.len(),
                kept_both = result.kept_both.len(),
                errors = result.errors.len(),
                "move item processed"
            );

            let _ = tx.send(WorkerMessage::MoveProgress {
                index,
                total,
                state,
                error: result.errors.first().cloned(),
                source: item.media_item.source_path,
                destination: item.destination,
            });
        }

        let mut assets_moved = 0;
        let mut asset_errors = Vec::new();
        for (source, destination) in show_assets_for_moved_shows(&shows, &moved_sources) {
            match move_file_transactional_journaled(
                &source,
                &destination,
                conflict_policy,
                dry_run,
                journal.as_ref(),
            ) {
                Ok((true, action)) => {
                    if !dry_run && !matches!(action, MoveAction::Skipped | MoveAction::WouldMove) {
                        assets_moved += 1;
                    }
                }
                Ok((false, _)) => asset_errors.push(format!("Failed to move show asset {source}")),
                Err(error) => {
                    asset_errors.push(format!("Failed to move show asset {source}: {error}"))
                }
            }
        }

        if let Some(journal) = journal {
            journal.close();
        }

        tracing::debug!(
            succeeded,
            total,
            assets_moved,
            asset_errors = asset_errors.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "move worker complete"
        );
        let _ = tx.send(WorkerMessage::MoveComplete {
            succeeded,
            total,
            elapsed: started.elapsed(),
            journal_path,
            assets_moved,
            asset_errors,
        });
    });

    Some(rx)
}

/// Show/season assets are moved only when every episode of the show moved successfully,
/// so a partially-failed or below-threshold show never leaves orphaned artwork behind.
pub fn show_assets_for_moved_shows(
    shows: &[TvShow],
    moved_sources: &std::collections::HashSet<Utf8PathBuf>,
) -> Vec<(Utf8PathBuf, Utf8PathBuf)> {
    let mut assets = Vec::new();
    for show in shows {
        let episodes: Vec<&rosey_core::IdentifiedEpisode> =
            show.seasons.iter().flat_map(|season| season.episodes.iter()).collect();
        if episodes.is_empty()
            || !episodes.iter().all(|episode| moved_sources.contains(&episode.item.source_path))
        {
            continue;
        }

        assets.extend(
            show.show_assets
                .iter()
                .filter(|asset| asset.destination.is_absolute())
                .map(|asset| (asset.source_path.clone(), asset.destination.clone())),
        );
        for season in &show.seasons {
            assets.extend(
                season
                    .season_assets
                    .iter()
                    .filter(|asset| asset.destination.is_absolute())
                    .map(|asset| (asset.source_path.clone(), asset.destination.clone())),
            );
        }
    }
    assets
}

pub fn start_manual_provider_search(app: &mut AppState) -> Option<Receiver<WorkerMessage>> {
    if app.manual_search_running {
        app.set_manual_search_status("Online search is already running.");
        return None;
    }

    if !app.config.identification.use_online_providers {
        app.set_manual_search_status("Online providers are disabled in config.");
        app.add_log("Manual identify search skipped: online providers disabled");
        return None;
    }

    let has_tmdb = !app.config.providers.tmdb_api_key.trim().is_empty();
    let has_tvdb = !app.config.providers.tvdb_api_key.trim().is_empty();
    if !has_tmdb && !has_tvdb {
        app.set_manual_search_status("No provider API keys are configured.");
        app.add_log("Manual identify search skipped: no provider API keys configured");
        return None;
    }

    let edit = app.manual_edit.as_mut()?;
    let title = edit.title.trim().to_string();
    if title.is_empty() {
        edit.search_status = "Enter a title before searching.".to_string();
        return None;
    }

    let kind = edit.kind;
    let year = edit.year.trim().parse().ok();
    edit.provider_results.clear();
    edit.provider_index = 0;
    edit.search_status = format!("Searching online providers for {title}...");
    app.manual_search_running = true;
    app.set_operation("Searching providers", format!("Looking up {title}"));
    tracing::debug!(title = %title, year, kind = ?kind, "manual provider search requested");

    let config = app.config.clone();
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || {
        let started = Instant::now();
        tracing::debug!(title = %title, year, kind = ?kind, "manual provider search worker started");
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            let _ = tx.send(WorkerMessage::ManualSearchFailed {
                message: "Failed to start async provider runtime".to_string(),
            });
            return;
        };

        let search_title = title.clone();
        let results = runtime.block_on(async move {
            let cache_dir = metadata_cache_dir();
            let mut manager = ProviderManager::new(
                &cache_dir,
                config.providers.cache_ttl_days,
                config.identification.use_online_providers,
            )
            .map_err(|error| {
                format!(
                    "Failed to initialize metadata provider cache at {}: {error}",
                    cache_dir.display()
                )
            })?;

            if !config.providers.tmdb_api_key.trim().is_empty() {
                manager.configure_tmdb(
                    config.providers.tmdb_api_key.clone(),
                    config.providers.tmdb_language.clone(),
                    config.providers.tmdb_region.clone(),
                );
            }
            if !config.providers.tvdb_api_key.trim().is_empty() {
                manager.configure_tvdb(
                    config.providers.tvdb_api_key.clone(),
                    config.providers.tvdb_language.clone(),
                );
            }

            let values = if matches!(kind, MediaKind::Episode | MediaKind::Show) {
                manager.search_tv_all(&search_title, year, true).await
            } else {
                manager.search_movie_all(&search_title, year, true).await
            };

            Ok(values
                .into_iter()
                .take(6)
                .filter_map(|(provider, value)| provider_result_from_value(&provider, value, kind))
                .collect::<Vec<_>>())
        });

        match results {
            Ok(results) => {
                tracing::debug!(
                    title = %title,
                    year,
                    kind = ?kind,
                    results = results.len(),
                    elapsed_ms = started.elapsed().as_millis(),
                    "manual provider search complete"
                );
                let _ = tx.send(WorkerMessage::ManualSearchComplete {
                    results,
                    elapsed: started.elapsed(),
                });
            }
            Err(message) => {
                tracing::debug!(
                    title = %title,
                    year,
                    kind = ?kind,
                    error = %message,
                    elapsed_ms = started.elapsed().as_millis(),
                    "manual provider search failed"
                );
                let _ = tx.send(WorkerMessage::ManualSearchFailed { message });
            }
        }
    });

    Some(rx)
}

pub fn has_destination_conflicts(app: &AppState) -> bool {
    app.identified_items
        .iter()
        .filter(|item| !item.needs_review)
        .any(IdentifiedItem::destination_file_exists)
}

pub fn drain_worker_messages(app: &mut AppState, worker_rx: &mut Option<Receiver<WorkerMessage>>) {
    let Some(rx) = worker_rx.take() else {
        return;
    };

    let mut finished = false;
    loop {
        match rx.try_recv() {
            Ok(message) => {
                if handle_worker_message(app, message) {
                    finished = true;
                }
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                if app.is_busy() {
                    app.scan_running = false;
                    app.plan_running = false;
                    app.transfer_running = false;
                    app.manual_search_running = false;
                    app.plan_after_scan = false;
                    app.scan_error = Some("Background operation ended unexpectedly".to_string());
                    app.set_operation(
                        "Operation interrupted",
                        "The background worker exited before reporting completion.",
                    );
                    app.add_log("Background operation ended unexpectedly");
                }
                finished = true;
                break;
            }
        }
    }

    if !finished {
        *worker_rx = Some(rx);
    }
}

fn handle_worker_message(app: &mut AppState, message: WorkerMessage) -> bool {
    match message {
        WorkerMessage::ScanProgress { result, scanned, video_count, error_count } => {
            app.scan_progress = (scanned, 0);
            app.scan_results.push(result.clone());
            app.set_operation(
                "Scanning",
                format!("{video_count} video files, {error_count} errors found: {}", result.path),
            );
            false
        }
        WorkerMessage::ScanComplete { results, video_count, error_count, elapsed } => {
            let total = results.len();
            app.scan_results = results;
            app.scan_running = false;
            app.scan_complete = true;
            app.scan_progress = (total, total);
            app.selected_scan_index = app.selected_scan_index.min(total.saturating_sub(1));
            app.set_operation(
                "Scan complete",
                format!(
                    "{video_count} video files, {error_count} errors in {}",
                    format_duration(elapsed)
                ),
            );
            app.add_log(format!(
                "Scan complete: {video_count} video files found in {}",
                format_duration(elapsed)
            ));
            app.current_screen = Screen::ScanResults;
            true
        }
        WorkerMessage::PlanProgress { processed, total, kept, current } => {
            app.plan_progress = (processed, total);
            app.set_operation(
                "Planning",
                format!("{processed}/{total} files processed, {kept} kept: {current}"),
            );
            false
        }
        WorkerMessage::PlanComplete { items, processed, elapsed } => {
            let duplicate_count = items.iter().filter(|item| item.is_likely_duplicate()).count();
            let review_count = items.iter().filter(|item| item.needs_review).count();
            app.identified_items = items;
            app.rebuild_filtered();
            app.selected_index = 0;
            if app.show_group_mode {
                app.build_tv_shows_from_items();
                app.selected_show_index = 0;
                app.expanded_show_index = None;
            }
            app.plan_running = false;
            app.plan_progress = (processed, processed);
            app.set_operation(
                "Planning complete",
                plan_complete_detail(
                    app.identified_items.len() - review_count,
                    review_count,
                    processed,
                    duplicate_count,
                    elapsed,
                ),
            );
            app.add_log(format!(
                "Planning complete: {} item(s) planned, {review_count} need review, {} possible duplicate(s) in {}",
                app.identified_items.len() - review_count,
                duplicate_count,
                format_duration(elapsed)
            ));
            app.current_screen = Screen::PlanPreview;
            true
        }
        WorkerMessage::MoveProgress { index, total, state, error, source, destination } => {
            if let Some(item) = app.transfer_queue.get_mut(index) {
                item.state = state;
                item.error = error.clone();
            }
            if matches!(
                state,
                TransferState::Completed | TransferState::WouldMove | TransferState::Skipped
            ) {
                app.transfer_success_count += 1;
            }
            app.transfer_progress = (index + 1, total);
            app.set_operation(
                if app.dry_run { "Dry-run transfer" } else { "Moving files" },
                format!("{}/{} processed: {source} -> {destination}", index + 1, total),
            );
            if let Some(error) = error {
                app.add_log(format!(
                    "[{}/{}] failed: {} -> {} ({})",
                    index + 1,
                    total,
                    source,
                    destination,
                    error
                ));
            } else {
                app.add_log(format!("[{}/{}] {} -> {}", index + 1, total, source, destination));
            }
            false
        }
        WorkerMessage::MoveComplete {
            succeeded,
            total,
            elapsed,
            journal_path,
            assets_moved,
            asset_errors,
        } => {
            app.transfer_running = false;
            app.transfer_success_count = succeeded;
            app.transfer_progress = (total, total);
            app.last_journal_path = journal_path.clone();
            let asset_note = if assets_moved > 0 {
                format!("; {assets_moved} show asset(s) moved")
            } else {
                String::new()
            };
            app.set_operation(
                if app.dry_run { "Dry-run complete" } else { "Move complete" },
                format!(
                    "{succeeded}/{total} succeeded in {}{asset_note}",
                    format_duration(elapsed)
                ),
            );
            app.add_log(format!(
                "Move complete: {succeeded}/{total} succeeded in {}{asset_note}",
                format_duration(elapsed)
            ));
            for error in &asset_errors {
                app.add_log(error.clone());
            }
            if !asset_errors.is_empty() {
                app.set_operation(
                    "Move complete with asset errors",
                    format!(
                        "{succeeded}/{total} succeeded; {} show asset error(s)",
                        asset_errors.len()
                    ),
                );
            }
            if let Some(path) = journal_path {
                app.add_log(format!("Move journal: {path}"));
            }
            app.current_screen = Screen::TransferQueue;
            true
        }
        WorkerMessage::ManualSearchComplete { results, elapsed } => {
            let count = results.len();
            app.manual_search_running = false;
            app.set_manual_search_results(results);
            app.set_operation(
                "Provider search complete",
                format!("{count} result(s) in {}", format_duration(elapsed)),
            );
            app.add_log(format!(
                "Provider search complete: {count} result(s) in {}",
                format_duration(elapsed)
            ));
            true
        }
        WorkerMessage::ManualSearchFailed { message } => {
            app.manual_search_running = false;
            app.set_manual_search_status(message.clone());
            app.set_operation("Provider search failed", message.clone());
            app.add_log(format!("Provider search failed: {message}"));
            true
        }
    }
}

pub fn inspect_last_journal(app: &mut AppState) {
    let Some(path) = app.last_journal_path.clone() else {
        app.recovery_summary = "No move journal is available yet.".to_string();
        app.set_operation("Recovery", app.recovery_summary.clone());
        app.add_log(app.recovery_summary.clone());
        return;
    };

    match OperationJournal::read_entries(&path) {
        Ok(entries) => {
            let incomplete = OperationJournal::find_incomplete_transfers(&entries);
            app.recovery_summary = format!(
                "{} journal entries inspected; {} incomplete transfer(s) found in {}",
                entries.len(),
                incomplete.len(),
                path
            );
            app.set_operation("Recovery inspected", app.recovery_summary.clone());
            app.add_log(app.recovery_summary.clone());
        }
        Err(err) => {
            app.recovery_summary = format!("Failed to read move journal {path}: {err}");
            app.set_operation("Recovery failed", app.recovery_summary.clone());
            app.add_log(app.recovery_summary.clone());
        }
    }
}

pub fn cleanup_after_move(app: &mut AppState) {
    if app.dry_run {
        app.set_operation("Cleanup skipped", "Cleanup is disabled in dry-run mode.");
        app.add_log("Cleanup skipped: dry-run mode");
        return;
    }

    let mut directories = std::collections::BTreeSet::new();
    for transfer in &app.transfer_queue {
        if transfer.state == TransferState::Completed {
            if let Some(parent) = transfer.item.media_item.source_path.parent() {
                directories.insert(parent.to_path_buf());
            }
        }
    }

    if directories.is_empty() {
        app.set_operation("Cleanup skipped", "No completed live moves to clean up.");
        app.add_log("Cleanup skipped: no completed live moves");
        return;
    }

    let mut deleted_files = 0;
    let mut removed_dirs = 0;
    let patterns = app.config.behavior.auto_delete_patterns.clone();

    for directory in &directories {
        deleted_files += delete_matching_files(directory, &patterns);
    }

    for directory in directories.iter().rev() {
        removed_dirs += remove_empty_directories(directory, &app.source_path);
    }

    let summary = format!(
        "Cleanup complete: {deleted_files} pattern file(s) deleted, {removed_dirs} empty directories removed"
    );
    app.set_operation("Cleanup complete", summary.clone());
    app.add_log(summary);
}

fn delete_matching_files(directory: &camino::Utf8Path, patterns: &[String]) -> usize {
    let Ok(entries) = fs::read_dir(directory.as_std_path()) else {
        return 0;
    };
    let mut count = 0;

    for entry in entries.flatten() {
        let Ok(path) = Utf8PathBuf::from_path_buf(entry.path()) else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        if patterns.iter().any(|pattern| pattern_matches(pattern, name))
            && fs::remove_file(path.as_std_path()).is_ok()
        {
            count += 1;
        }
    }

    count
}

fn pattern_matches(pattern: &str, name: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();

    if let Some(ext) = pattern.strip_prefix("*.") {
        return name.rsplit_once('.').map(|(_, candidate)| candidate == ext).unwrap_or(false);
    }

    pattern == name
}

fn remove_empty_directories(directory: &camino::Utf8Path, stop_at: &camino::Utf8Path) -> usize {
    // Never climb without a configured source root; an empty `stop_at` would make
    // every ancestor look "inside" the source tree.
    if stop_at.as_str().is_empty() {
        return 0;
    }

    let mut count = 0;
    let mut current = directory.to_path_buf();

    loop {
        if current == stop_at || !current.starts_with(stop_at) {
            break;
        }
        let is_empty = fs::read_dir(current.as_std_path())
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if !is_empty {
            break;
        }
        if fs::remove_dir(current.as_std_path()).is_err() {
            break;
        }
        count += 1;
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent.to_path_buf();
    }

    count
}

pub fn save_settings(app: &mut AppState) {
    app.sync_settings_to_config();
    let path = config_path();

    match save_config(&app.config) {
        Ok(()) => {
            let detail = format!("Saved settings to {}", path.display());
            app.set_operation("Settings saved", detail.clone());
            app.add_log(detail);
        }
        Err(err) => {
            let detail = format!("Failed to save settings to {}: {}", path.display(), err);
            app.set_operation("Settings save failed", detail.clone());
            app.add_log(detail);
        }
    }
}

fn metadata_cache_dir() -> std::path::PathBuf {
    config_path()
        .parent()
        .map(|path| path.join("cache"))
        .unwrap_or_else(|| std::path::PathBuf::from(".").join("cache"))
}

fn provider_result_from_value(
    provider: &str,
    value: serde_json::Value,
    requested_kind: MediaKind,
) -> Option<ManualProviderResult> {
    let id = value
        .get("id")
        .or_else(|| value.get("tvdb_id"))
        .or_else(|| value.get("thetvdb_id"))
        .and_then(|id| {
        id.as_u64().map(|id| id.to_string()).or_else(|| id.as_str().map(ToString::to_string))
    })?;
    let is_tv = matches!(requested_kind, MediaKind::Episode | MediaKind::Show);
    let title = value
        .get(if is_tv { "name" } else { "title" })
        .or_else(|| value.get("name"))
        .or_else(|| value.get("title"))
        .and_then(|title| title.as_str())
        .filter(|title| !title.is_empty())?
        .to_string();
    let year = value
        .get(if is_tv { "first_air_date" } else { "release_date" })
        .or_else(|| value.get("year"))
        .and_then(|date| {
            date.as_u64()
                .and_then(|year| u16::try_from(year).ok())
                .or_else(|| date.as_str()?.get(0..4)?.parse().ok())
        });

    Some(ManualProviderResult {
        provider: provider.to_string(),
        id,
        kind: requested_kind,
        title,
        year,
    })
}

fn format_duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1_000 {
        format!("{millis}ms")
    } else {
        format!("{:.1}s", millis as f64 / 1_000.0)
    }
}

pub fn plan_complete_detail(
    item_count: usize,
    review_count: usize,
    processed: usize,
    duplicate_count: usize,
    elapsed: Duration,
) -> String {
    let duplicate_suffix = if duplicate_count > 0 {
        format!(", {duplicate_count} possible duplicate(s)")
    } else {
        String::new()
    };
    let review_suffix = if review_count > 0 {
        format!(", {review_count} need review (press n)")
    } else {
        String::new()
    };
    format!(
        "{item_count} items planned from {processed} files{review_suffix}{duplicate_suffix} in {}",
        format_duration(elapsed)
    )
}
