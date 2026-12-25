mod app;
mod renderer;
mod theme;
mod workers;

use anyhow::Result;
use camino::Utf8PathBuf;
use crossterm::{
    cursor,
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::backend::CrosstermBackend;
use rosey_core::{config_path, init_fallback_tracing, init_tracing, load_config};
use std::{io::Write, sync::mpsc::Receiver, time::Duration};

use app::{AppState, ManualEditTarget, PendingDelete, Screen, SortColumn};
use workers::{
    cleanup_after_move, drain_worker_messages, has_destination_conflicts, inspect_last_journal,
    maybe_start_auto_plan, request_plan, save_settings, start_manual_provider_search, start_move,
    start_scan, WorkerMessage,
};

/// Restore the terminal even when the application panics or returns early.
fn restore_terminal() {
    let mut stdout = std::io::stdout();
    let _ = disable_raw_mode();
    let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture, cursor::Show);
    let _ = stdout.flush();
}

struct TerminalSession;

impl TerminalSession {
    fn start() -> Result<Self> {
        enable_raw_mode()?;
        if let Err(error) = execute!(std::io::stdout(), EnterAlternateScreen, EnableMouseCapture) {
            let _ = disable_raw_mode();
            return Err(error.into());
        }
        Ok(Self)
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        default_hook(info);
    }));
}

fn main() -> Result<()> {
    let config = load_config();
    if let Err(err) = init_tracing(&config) {
        eprintln!("Warning: failed to initialize Rosey logging: {err}");
        init_fallback_tracing();
    }
    install_panic_hook();

    let mut args = std::env::args().skip(1);
    let source_arg = args.next().map(Utf8PathBuf::from);
    let movies_arg = args.next().map(Utf8PathBuf::from);
    let tv_arg = args.next().map(Utf8PathBuf::from);

    let source_path =
        resolve_path(source_arg, &config.paths.source).unwrap_or_else(|| Utf8PathBuf::from(""));
    let movies_target = resolve_path(movies_arg, &config.paths.movies);
    let tv_target = resolve_path(tv_arg, &config.paths.tv);

    tracing::info!(
        config_path = %config_path().display(),
        source = %source_path,
        movies_target = movies_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
        tv_target = tv_target.as_ref().map(|p| p.as_str()).unwrap_or(""),
        dry_run = config.behavior.dry_run,
        conflict_policy = %config.behavior.conflict_policy,
        theme = %config.ui.theme,
        "rosey tui starting"
    );

    let mut app = AppState::new(&config, source_path, movies_target, tv_target);

    let session = TerminalSession::start()?;
    let backend = CrosstermBackend::new(std::io::stdout());
    let mut terminal = ratatui::Terminal::new(backend)?;

    app.add_log("Rosey TUI started");

    let tick_rate = Duration::from_millis(100);
    let result = run_app(&mut terminal, &mut app, tick_rate);

    drop(session);
    result?;
    Ok(())
}

fn resolve_path(value: Option<Utf8PathBuf>, config_value: &str) -> Option<Utf8PathBuf> {
    value.or_else(|| {
        if config_value.is_empty() {
            None
        } else {
            Some(Utf8PathBuf::from(config_value))
        }
    })
}

fn run_app(
    terminal: &mut ratatui::Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut AppState,
    tick_rate: Duration,
) -> Result<()> {
    let mut worker_rx: Option<Receiver<WorkerMessage>> = None;

    loop {
        app.tick();
        drain_worker_messages(app, &mut worker_rx);
        maybe_start_auto_plan(app, &mut worker_rx);
        terminal.draw(|f| renderer::render(f, app)).map_err(|e| anyhow::anyhow!("{e}"))?;

        if app.should_quit {
            return Ok(());
        }

        if event::poll(tick_rate)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Release {
                    continue;
                }

                if app.settings_edit.is_some() {
                    match key.code {
                        KeyCode::Esc => {
                            app.settings_edit = None;
                            app.add_log("Settings edit cancelled");
                        }
                        KeyCode::Enter => match app.apply_settings_edit() {
                            Ok(()) => {
                                app.add_log("Settings field updated");
                                app.set_operation(
                                    "Settings updated",
                                    "Press w or s on Settings to save to rosey.json.",
                                );
                            }
                            Err(err) => {
                                app.add_log(format!("Settings edit failed: {err}"));
                                app.set_operation("Settings edit failed", err);
                            }
                        },
                        KeyCode::Backspace => app.settings_edit_backspace(),
                        KeyCode::Char(c) => app.settings_edit_push_char(c),
                        _ => {}
                    }
                    continue;
                }

                if app.manual_edit.is_some() {
                    match key.code {
                        KeyCode::Esc => {
                            app.manual_edit = None;
                            app.manual_search_running = false;
                            app.add_log("Manual identification cancelled");
                        }
                        KeyCode::Enter => {
                            if app.manual_search_running {
                                app.set_manual_search_status(
                                    "Online search is still running. Wait for results or press Esc.",
                                );
                                continue;
                            }
                            let target_after = app.manual_edit.as_ref().map(|edit| edit.target);
                            if app.has_manual_provider_selection() {
                                app.apply_manual_provider_selection();
                                app.add_log("Provider identification applied");
                            } else {
                                app.apply_manual_edit();
                                app.add_log("Manual identification applied");
                            }

                            match target_after {
                                Some(ManualEditTarget::Scanned { scan_index }) => {
                                    if app.begin_review_next_unresolved(scan_index) {
                                        let next = app
                                            .manual_edit
                                            .as_ref()
                                            .and_then(|edit| match edit.target {
                                                ManualEditTarget::Scanned { scan_index } => app
                                                    .scan_results
                                                    .get(scan_index)
                                                    .map(|result| result.path.to_string()),
                                                ManualEditTarget::Planned { .. } => None,
                                            })
                                            .unwrap_or_default();
                                        app.add_log(format!("Review continuing with {next}"));
                                        if !app.manual_has_provider_results() {
                                            if let Some(rx) = start_manual_provider_search(app) {
                                                worker_rx = Some(rx);
                                            }
                                        }
                                        continue;
                                    }
                                    app.add_log(
                                        "Review finished: no more unresolved scanned files",
                                    );
                                }
                                Some(ManualEditTarget::Planned { item_index }) => {
                                    if app.begin_review_next_planned_unresolved(item_index) {
                                        let next = app
                                            .manual_edit
                                            .as_ref()
                                            .and_then(|edit| match edit.target {
                                                ManualEditTarget::Planned { item_index } => app
                                                    .identified_items
                                                    .get(item_index)
                                                    .map(|item| {
                                                        item.media_item.source_path.to_string()
                                                    }),
                                                ManualEditTarget::Scanned { .. } => None,
                                            })
                                            .unwrap_or_default();
                                        app.add_log(format!("Review continuing with {next}"));
                                        if !app.manual_has_provider_results() {
                                            if let Some(rx) = start_manual_provider_search(app) {
                                                worker_rx = Some(rx);
                                            }
                                        }
                                        continue;
                                    }
                                    app.add_log(
                                        "Review finished: no more unresolved planned items",
                                    );
                                }
                                None => {}
                            }

                            app.set_operation(
                                "Identification updated",
                                "Identification changes were applied.",
                            );
                        }
                        KeyCode::Tab => app.manual_next_field(),
                        KeyCode::F(5) => {
                            if let Some(rx) = start_manual_provider_search(app) {
                                worker_rx = Some(rx);
                            }
                        }
                        KeyCode::Up => app.manual_select_provider_result(-1),
                        KeyCode::Down => app.manual_select_provider_result(1),
                        KeyCode::Backspace => app.manual_backspace(),
                        KeyCode::Char(c) => app.manual_push_char(c),
                        _ => {}
                    }
                    continue;
                }

                if app.pending_delete.is_some() {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => {
                            match app.confirm_pending_delete() {
                                Ok(()) => app.add_log("Delete action confirmed"),
                                Err(err) => {
                                    app.add_log(format!("Delete action failed: {err}"));
                                    app.set_operation("Delete failed", err);
                                }
                            }
                        }
                        KeyCode::Char('D')
                            if matches!(
                                app.pending_delete,
                                Some(PendingDelete::PlanItem { .. })
                            ) =>
                        {
                            match app.delete_pending_plan_file_from_disk() {
                                Ok(()) => {
                                    app.add_log("Source file deleted from plan removal dialog")
                                }
                                Err(err) => {
                                    app.add_log(format!("Source file delete failed: {err}"));
                                    app.set_operation("Delete failed", err);
                                }
                            }
                        }
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            app.cancel_pending_delete();
                            app.add_log("Delete action cancelled");
                        }
                        _ => {}
                    }
                    continue;
                }

                if app.pending_cleanup {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => {
                            app.pending_cleanup = false;
                            cleanup_after_move(app);
                        }
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            app.pending_cleanup = false;
                            app.set_operation("Cleanup cancelled", "No files were deleted.");
                            app.add_log("Cleanup cancelled");
                        }
                        _ => {}
                    }
                    continue;
                }

                if app.show_confirmation {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => {
                            app.show_confirmation = false;
                            worker_rx = start_move(app);
                            app.add_log("Move confirmed and executed");
                        }
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            app.show_confirmation = false;
                            app.add_log("Move cancelled");
                        }
                        _ => {}
                    }
                    continue;
                }

                if app.filter_input_active {
                    match key.code {
                        KeyCode::Esc => {
                            app.filter_input_active = false;
                            app.search_query.clear();
                            app.rebuild_filtered();
                        }
                        KeyCode::Enter => {
                            app.filter_input_active = false;
                        }
                        KeyCode::Backspace => {
                            app.search_query.pop();
                            app.rebuild_filtered();
                        }
                        KeyCode::Char(c) => {
                            app.search_query.push(c);
                            app.rebuild_filtered();
                        }
                        _ => {}
                    }
                    continue;
                }

                if key.code == KeyCode::Esc && !app.search_query.is_empty() {
                    app.search_query.clear();
                    app.rebuild_filtered();
                    app.set_operation("Filter cleared", "Showing the full move plan.");
                    app.add_log("Plan filter cleared");
                    continue;
                }

                match key.code {
                    KeyCode::Char('q') => {
                        if app.is_busy() {
                            app.add_log("Finish or wait for the active operation before quitting");
                            app.set_operation(
                                "Operation running",
                                "Quit is disabled while Rosey is scanning, planning, or moving.",
                            );
                        } else {
                            app.should_quit = true;
                        }
                    }
                    KeyCode::Char('?') => {
                        app.current_screen = if app.current_screen == Screen::Help {
                            Screen::Dashboard
                        } else {
                            Screen::Help
                        };
                    }
                    KeyCode::Char('1') => app.current_screen = Screen::Dashboard,
                    KeyCode::Char('2') => app.current_screen = Screen::ScanResults,
                    KeyCode::Char('3') => app.current_screen = Screen::PlanPreview,
                    KeyCode::Char('4') => app.current_screen = Screen::TransferQueue,
                    KeyCode::Char('5') => app.current_screen = Screen::LogsRecovery,
                    KeyCode::Char('6') => app.current_screen = Screen::Settings,
                    KeyCode::Char('7') => app.current_screen = Screen::Doctor,
                    KeyCode::Char('8') => app.current_screen = Screen::Help,
                    KeyCode::Char('o') | KeyCode::Char('O')
                        if app.current_screen == Screen::Doctor && !app.is_busy() =>
                    {
                        app.refresh_doctor();
                        app.add_log("Doctor checks refreshed");
                    }
                    KeyCode::Up if app.current_screen == Screen::Doctor => {
                        app.doctor_scroll_up(1);
                    }
                    KeyCode::Down if app.current_screen == Screen::Doctor => {
                        app.doctor_scroll_down(1);
                    }
                    KeyCode::PageUp if app.current_screen == Screen::Doctor => {
                        app.doctor_scroll_up(8);
                    }
                    KeyCode::PageDown if app.current_screen == Screen::Doctor => {
                        app.doctor_scroll_down(8);
                    }
                    KeyCode::Char('w')
                    | KeyCode::Char('W')
                    | KeyCode::Char('s')
                    | KeyCode::Char('S')
                        if app.current_screen == Screen::Settings =>
                    {
                        save_settings(app);
                    }
                    KeyCode::Char('e') | KeyCode::Char('E')
                        if app.current_screen == Screen::Settings && !app.is_busy() =>
                    {
                        app.begin_settings_edit();
                    }
                    KeyCode::Char('s') if !app.is_busy() => {
                        app.plan_after_scan = false;
                        worker_rx = start_scan(app);
                    }
                    KeyCode::Char('p') if !app.is_busy() => {
                        worker_rx = request_plan(app);
                    }
                    KeyCode::Char('m') if !app.identified_items.is_empty() && !app.is_busy() => {
                        if !app.search_query.is_empty() {
                            app.set_operation(
                                "Move blocked",
                                "A plan filter is active. Press Esc to clear it before moving.",
                            );
                            app.add_log("Move blocked: clear the plan filter before moving");
                        } else if app.conflict_policy_ask && has_destination_conflicts(app) {
                            app.current_screen = Screen::TransferQueue;
                            app.set_operation(
                                "Conflict policy needed",
                                "Destination conflicts found. Press c to choose Skip, Replace, or Keep Both before moving.",
                            );
                            app.add_log(
                                "Move blocked: conflict policy is Ask and destination conflicts exist",
                            );
                        } else if app.dry_run {
                            worker_rx = start_move(app);
                        } else {
                            app.show_confirmation = true;
                        }
                    }
                    KeyCode::Char('d') => {
                        if app.is_busy() {
                            app.add_log("Cannot change dry-run mode during an active operation");
                        } else {
                            app.dry_run = !app.dry_run;
                            app.add_log(format!("Dry-run mode: {}", app.dry_run));
                        }
                    }
                    KeyCode::Char('c') => {
                        if app.is_busy() {
                            app.add_log("Cannot change conflict policy during an active operation");
                        } else {
                            app.next_conflict_policy();
                            app.add_log(format!(
                                "Conflict policy: {}",
                                app.get_conflict_policy_name()
                            ));
                        }
                    }
                    KeyCode::Char('r')
                        if app.current_screen == Screen::LogsRecovery && !app.is_busy() =>
                    {
                        inspect_last_journal(app);
                    }
                    KeyCode::Char('x')
                        if app.current_screen == Screen::TransferQueue && !app.is_busy() =>
                    {
                        if app.dry_run {
                            app.set_operation(
                                "Cleanup skipped",
                                "Cleanup is disabled in dry-run mode.",
                            );
                            app.add_log("Cleanup skipped: dry-run mode");
                        } else {
                            app.pending_cleanup = true;
                            app.set_operation(
                                "Confirm cleanup",
                                "Press y to delete matching source files and empty directories.",
                            );
                            app.add_log("Cleanup confirmation opened");
                        }
                    }
                    KeyCode::Char('/') => {
                        app.filter_input_active = true;
                        app.current_screen = Screen::PlanPreview;
                    }
                    KeyCode::Char('i')
                        if app.current_screen == Screen::PlanPreview
                            && !app.filtered_items.is_empty()
                            && !app.is_busy() =>
                    {
                        app.begin_manual_edit();
                        if !app.manual_has_provider_results() {
                            if let Some(rx) = start_manual_provider_search(app) {
                                worker_rx = Some(rx);
                            }
                        }
                    }
                    KeyCode::Char('i')
                        if app.current_screen == Screen::ScanResults && !app.is_busy() =>
                    {
                        match app.begin_manual_edit_from_scan() {
                            Ok(()) => {
                                app.add_log("Manual identify opened for scanned file");
                                if let Some(rx) = start_manual_provider_search(app) {
                                    worker_rx = Some(rx);
                                }
                            }
                            Err(err) => {
                                app.add_log(format!("Manual identify unavailable: {err}"));
                                app.set_operation("Identify unavailable", err);
                            }
                        }
                    }
                    KeyCode::Char('a')
                        if app.current_screen == Screen::PlanPreview
                            && !app.show_group_mode
                            && !app.is_busy() =>
                    {
                        match app.accept_selected_suggestion() {
                            Ok(summary) => {
                                app.set_operation("Suggestion accepted", summary.clone());
                                app.add_log(summary);
                            }
                            Err(err) => {
                                app.set_operation("No suggestion", err);
                            }
                        }
                    }
                    KeyCode::Char('A')
                        if app.current_screen == Screen::PlanPreview
                            && !app.show_group_mode
                            && !app.is_busy() =>
                    {
                        let accepted = app.accept_all_high_confidence_suggestions(80);
                        let summary = if accepted > 0 {
                            format!("Accepted {accepted} high-confidence suggestion(s)")
                        } else {
                            "No >=80% suggestions available to accept".to_string()
                        };
                        app.set_operation("Suggestions", summary.clone());
                        app.add_log(summary);
                    }
                    KeyCode::Char('n')
                        if app.current_screen == Screen::PlanPreview
                            && !app.is_busy()
                            && app.needs_review_count() > 0 =>
                    {
                        if app.select_next_needs_review() {
                            let detail = app
                                .selected_plan_item()
                                .map(|item| item.media_item.source_path.to_string())
                                .unwrap_or_default();
                            app.set_operation(
                                "Needs review",
                                format!("{detail} is below the confidence threshold; press i to fix it."),
                            );
                        }
                    }
                    KeyCode::Delete
                        if app.current_screen == Screen::PlanPreview && !app.is_busy() =>
                    {
                        match app.request_remove_selected_plan_item() {
                            Ok(()) => {
                                if app.pending_delete.is_some() {
                                    app.add_log("Plan item removal confirmation opened");
                                }
                            }
                            Err(err) => {
                                app.add_log(format!("Plan item removal unavailable: {err}"));
                                app.set_operation("Remove unavailable", err);
                            }
                        }
                    }
                    KeyCode::Delete
                        if app.current_screen == Screen::ScanResults && !app.is_busy() =>
                    {
                        match app.request_delete_selected_scan_directory() {
                            Ok(()) => {
                                if app.pending_delete.is_some() {
                                    app.add_log("Scan directory delete confirmation opened");
                                }
                            }
                            Err(err) => {
                                app.add_log(format!("Scan directory delete unavailable: {err}"));
                                app.set_operation("Delete unavailable", err);
                            }
                        }
                    }
                    KeyCode::Char('+') | KeyCode::Char('=') if app.confidence_threshold < 100 => {
                        app.confidence_threshold += 10;
                        app.add_log(format!("Confidence threshold: {}", app.confidence_threshold));
                    }
                    KeyCode::Char('-') if app.confidence_threshold >= 10 => {
                        app.confidence_threshold -= 10;
                        app.add_log(format!("Confidence threshold: {}", app.confidence_threshold));
                    }
                    KeyCode::Up if app.current_screen == Screen::Settings => {
                        app.settings_previous_field();
                    }
                    KeyCode::Down if app.current_screen == Screen::Settings => {
                        app.settings_next_field();
                    }
                    KeyCode::Up if app.current_screen == Screen::ScanResults => {
                        app.scan_previous_item();
                    }
                    KeyCode::Down if app.current_screen == Screen::ScanResults => {
                        app.scan_next_item();
                    }
                    KeyCode::Up
                        if app.current_screen == Screen::PlanPreview && app.selected_index > 0 =>
                    {
                        app.selected_index -= 1;
                    }
                    KeyCode::Down
                        if app.current_screen == Screen::PlanPreview
                            && app.selected_index + 1 < app.filtered_items.len() =>
                    {
                        app.selected_index += 1;
                    }
                    KeyCode::Char('t') => {
                        app.toggle_sort(SortColumn::Title);
                    }
                    KeyCode::Char('y') => {
                        app.toggle_sort(SortColumn::Year);
                    }
                    KeyCode::Char('k') => {
                        app.toggle_sort(SortColumn::Kind);
                    }
                    KeyCode::Char('C') => {
                        app.toggle_sort(SortColumn::Confidence);
                    }
                    KeyCode::Char('G') => {
                        if app.current_screen == Screen::PlanPreview
                            && !app.identified_items.is_empty()
                        {
                            app.toggle_show_group_mode();
                            app.add_log(format!("TV show group mode: {}", app.show_group_mode));
                        }
                    }
                    KeyCode::Enter
                        if app.current_screen == Screen::PlanPreview && app.show_group_mode =>
                    {
                        if app.expanded_show_index == Some(app.selected_show_index) {
                            app.expanded_show_index = None;
                            app.add_log("Collapsed show detail");
                        } else {
                            app.expanded_show_index = Some(app.selected_show_index);
                            app.add_log("Expanded show detail");
                        }
                    }
                    KeyCode::Up
                        if app.current_screen == Screen::PlanPreview
                            && app.show_group_mode
                            && app.selected_show_index > 0 =>
                    {
                        app.selected_show_index -= 1;
                    }
                    KeyCode::Down
                        if app.current_screen == Screen::PlanPreview
                            && app.show_group_mode
                            && app.selected_show_index + 1 < app.tv_shows.len() =>
                    {
                        app.selected_show_index += 1;
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::IdentifiedItem;
    use crate::workers::plan_complete_detail;
    use camino::Utf8PathBuf;
    use rosey_core::{MediaItem, RoseyConfig, Score};
    use rosey_fs::ScanResult;
    use std::time::Duration;

    fn test_app(source_path: Utf8PathBuf) -> AppState {
        AppState::new(
            &RoseyConfig::default(),
            source_path,
            Some(Utf8PathBuf::from("/movies")),
            Some(Utf8PathBuf::from("/tv")),
        )
    }

    #[test]
    fn request_plan_starts_scan_when_scan_is_not_complete() {
        let temp_root =
            std::env::temp_dir().join(format!("rosey-auto-plan-test-{}", std::process::id()));
        std::fs::create_dir_all(&temp_root).unwrap();
        let source = Utf8PathBuf::from_path_buf(temp_root.clone()).unwrap();
        let mut app = test_app(source);

        let mut worker_rx = request_plan(&mut app);

        assert!(worker_rx.is_some());
        assert!(app.plan_after_scan);
        assert!(app.scan_running);
        assert_eq!(app.current_screen, Screen::ScanResults);

        for _ in 0..100 {
            drain_worker_messages(&mut app, &mut worker_rx);
            if worker_rx.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let _ = std::fs::remove_dir_all(temp_root);
    }

    #[test]
    fn auto_plan_starts_after_requested_scan_completes() {
        let mut app = test_app(Utf8PathBuf::from("/source"));
        app.plan_after_scan = true;
        app.scan_complete = true;
        app.scan_results.push(ScanResult {
            path: Utf8PathBuf::from("/source/Movie.2020.mkv"),
            is_video: true,
            size_bytes: 1_000,
            error: None,
        });
        let mut worker_rx = None;

        maybe_start_auto_plan(&mut app, &mut worker_rx);

        assert!(worker_rx.is_some());
        assert!(!app.plan_after_scan);
        assert!(app.plan_running);
        assert_eq!(app.current_screen, Screen::PlanPreview);

        for _ in 0..100 {
            drain_worker_messages(&mut app, &mut worker_rx);
            if worker_rx.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn move_skips_items_below_confidence_threshold() {
        let mut app = test_app(Utf8PathBuf::from("/source"));
        app.identified_items.push(
            IdentifiedItem::planned(
                MediaItem::unknown(Utf8PathBuf::from("/source/Clip.mkv")),
                Score { confidence: 10, reasons: Vec::new() },
                Utf8PathBuf::from("/movies/Clip.mkv"),
            )
            .needs_review(true),
        );
        app.dry_run = true;

        assert_eq!(app.needs_review_count(), 1);
        assert!(start_move(&mut app).is_none());
        assert!(app.transfer_queue.is_empty());
        assert!(!app.transfer_running);
    }

    #[test]
    fn destination_conflicts_ignore_needs_review_items() {
        let mut app = test_app(Utf8PathBuf::from("/source"));
        app.identified_items.push(
            IdentifiedItem::planned(
                MediaItem::unknown(Utf8PathBuf::from("/source/Clip.mkv")),
                Score { confidence: 10, reasons: Vec::new() },
                Utf8PathBuf::from("/definitely/not/a/real/media/path/Clip.mkv"),
            )
            .needs_review(true),
        );

        assert!(!has_destination_conflicts(&app));
    }

    #[test]
    fn plan_complete_detail_reports_review_count() {
        let detail = plan_complete_detail(2, 1, 3, 0, Duration::from_millis(1500));

        assert!(detail.contains("2 items planned from 3 files"));
        assert!(detail.contains("1 need review"));
    }

    #[test]
    fn select_next_needs_review_moves_selection() {
        let mut app = test_app(Utf8PathBuf::from("/source"));
        app.identified_items.push(
            IdentifiedItem::planned(
                MediaItem::unknown(Utf8PathBuf::from("/source/Good.mkv")),
                Score { confidence: 90, reasons: Vec::new() },
                Utf8PathBuf::from("/movies/Good.mkv"),
            )
            .needs_review(false),
        );
        app.identified_items.push(
            IdentifiedItem::planned(
                MediaItem::unknown(Utf8PathBuf::from("/source/Weak.mkv")),
                Score { confidence: 10, reasons: Vec::new() },
                Utf8PathBuf::from("/movies/Weak.mkv"),
            )
            .needs_review(true),
        );
        app.rebuild_filtered();
        app.selected_index = 0;

        assert!(app.select_next_needs_review());
        assert!(app.selected_plan_item().is_some_and(|item| item.needs_review));
        assert_eq!(app.needs_review_count(), 1);
    }

    #[test]
    fn review_next_unresolved_skips_resolved_and_non_video_files() {
        let mut app = test_app(Utf8PathBuf::from("/source"));
        app.confidence_threshold = 40;
        app.scan_results.push(ScanResult {
            path: Utf8PathBuf::from("/source/Resolved.mkv"),
            is_video: true,
            size_bytes: 1_000,
            error: None,
        });
        app.scan_results.push(ScanResult {
            path: Utf8PathBuf::from("/source/notes.txt"),
            is_video: false,
            size_bytes: 10,
            error: None,
        });
        app.scan_results.push(ScanResult {
            path: Utf8PathBuf::from("/source/Broken.mkv"),
            is_video: true,
            size_bytes: 1_000,
            error: Some("unreadable".to_string()),
        });
        app.scan_results.push(ScanResult {
            path: Utf8PathBuf::from("/source/Unresolved.mkv"),
            is_video: true,
            size_bytes: 1_000,
            error: None,
        });
        app.identified_items.push(
            IdentifiedItem::planned(
                MediaItem::unknown(Utf8PathBuf::from("/source/Resolved.mkv")),
                Score { confidence: 90, reasons: Vec::new() },
                Utf8PathBuf::from("/movies/Resolved.mkv"),
            )
            .needs_review(false),
        );

        assert!(app.begin_review_next_unresolved(0));
        assert!(matches!(
            &app.manual_edit.as_ref().expect("overlay open").target,
            ManualEditTarget::Scanned { scan_index } if *scan_index == 3
        ));
        assert_eq!(app.selected_scan_index, 3);

        assert!(!app.begin_review_next_unresolved(3));
    }

    #[test]
    fn review_next_unresolved_treats_low_confidence_as_unresolved() {
        let mut app = test_app(Utf8PathBuf::from("/source"));
        app.confidence_threshold = 40;
        app.scan_results.push(ScanResult {
            path: Utf8PathBuf::from("/source/Weak.mkv"),
            is_video: true,
            size_bytes: 1_000,
            error: None,
        });
        app.scan_results.push(ScanResult {
            path: Utf8PathBuf::from("/source/Next.mkv"),
            is_video: true,
            size_bytes: 1_000,
            error: None,
        });
        app.identified_items.push(
            IdentifiedItem::planned(
                MediaItem::unknown(Utf8PathBuf::from("/source/Weak.mkv")),
                Score { confidence: 10, reasons: Vec::new() },
                Utf8PathBuf::from("/movies/Weak.mkv"),
            )
            .needs_review(true),
        );

        assert!(app.begin_review_next_unresolved(0));
        assert!(matches!(
            &app.manual_edit.as_ref().expect("overlay open").target,
            ManualEditTarget::Scanned { scan_index } if *scan_index == 1
        ));
    }
}

#[cfg(test)]
mod show_asset_tests {
    use super::workers::show_assets_for_moved_shows;
    use camino::Utf8PathBuf;
    use rosey_core::{
        IdentifiedEpisode, MediaItem, MediaKind, Score, ShowAsset, ShowAssetKind, TvSeason, TvShow,
    };
    use std::collections::HashSet;

    fn test_show(source: &str) -> TvShow {
        let source = Utf8PathBuf::from(source);
        let episode = IdentifiedEpisode {
            item: MediaItem {
                kind: MediaKind::Episode,
                source_path: source.clone(),
                title: Some("Show".into()),
                year: Some(2020),
                season: Some(1),
                episodes: vec![1],
                part: None,
                date: None,
                sidecars: Vec::new(),
                nfo: Default::default(),
            },
            score: Score { confidence: 50, reasons: Vec::new() },
            destination: Utf8PathBuf::from("/tv/Show/Season 01/S01E01.mkv"),
        };

        TvShow {
            title: "Show".into(),
            year: Some(2020),
            tmdb_id: None,
            tvdb_id: None,
            imdb_id: None,
            source_root: Utf8PathBuf::from("/source/Show"),
            seasons: vec![TvSeason {
                season_number: 1,
                episodes: vec![episode],
                season_assets: Vec::new(),
            }],
            show_assets: vec![
                ShowAsset {
                    source_path: Utf8PathBuf::from("/source/Show/poster.jpg"),
                    asset_kind: ShowAssetKind::Poster,
                    destination: Utf8PathBuf::from("/tv/Show/poster.jpg"),
                },
                ShowAsset {
                    source_path: Utf8PathBuf::from("/source/Show/banner.jpg"),
                    asset_kind: ShowAssetKind::Banner,
                    destination: Utf8PathBuf::from("Show/banner.jpg"),
                },
            ],
            confidence: 50,
            reasons: Vec::new(),
        }
    }

    #[test]
    fn show_assets_move_only_after_every_episode_moved() {
        let show = test_show("/source/Show/Season 01/S01E01.mkv");
        let mut moved = HashSet::new();

        assert!(show_assets_for_moved_shows(std::slice::from_ref(&show), &moved).is_empty());

        moved.insert(Utf8PathBuf::from("/source/Show/Season 01/S01E01.mkv"));
        let assets = show_assets_for_moved_shows(&[show], &moved);

        assert_eq!(assets.len(), 1, "relative destinations must not be moved");
        assert_eq!(assets[0].1, Utf8PathBuf::from("/tv/Show/poster.jpg"));
    }
}
