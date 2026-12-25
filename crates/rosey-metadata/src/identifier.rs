use camino::{Utf8Path, Utf8PathBuf};
use rosey_core::{
    config_path, extract_imdb_id_from_path, extract_tmdb_id_from_path, identify_file_with_options,
    IdentificationResult, IdentifyOptions, MediaKind, ProviderSuggestion, RoseyConfig,
};
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::ProviderManager;

/// Identifies files with optional online provider enrichment.
///
/// Reuse one `BatchIdentifier` across a batch of files so the provider cache
/// database and provider clients are opened once instead of per file.
pub struct BatchIdentifier {
    config: RoseyConfig,
    manager: Option<ProviderManager>,
    manager_error: Option<String>,
}

impl BatchIdentifier {
    /// Build an identifier for a batch. Provider setup failures are deferred to
    /// each `identify` call so offline identification keeps working.
    pub fn new(config: &RoseyConfig) -> Self {
        if !config.identification.use_online_providers {
            return Self { config: config.clone(), manager: None, manager_error: None };
        }

        let has_tmdb = !config.providers.tmdb_api_key.trim().is_empty();
        let has_tvdb = !config.providers.tvdb_api_key.trim().is_empty();
        if !has_tmdb && !has_tvdb {
            return Self { config: config.clone(), manager: None, manager_error: None };
        }

        match build_manager(config, has_tmdb, has_tvdb) {
            Ok(manager) => {
                Self { config: config.clone(), manager: Some(manager), manager_error: None }
            }
            Err(error) => {
                Self { config: config.clone(), manager: None, manager_error: Some(error) }
            }
        }
    }

    /// Identify one file, enriching the offline result with provider data when
    /// online providers are configured.
    pub async fn identify(
        &self,
        path: &Utf8Path,
        options: IdentifyOptions,
    ) -> IdentificationResult {
        let mut result = identify_file_with_options(path, &self.config, options);

        let Some(manager) = self.manager.as_ref() else {
            if let Some(error) = &self.manager_error {
                result.errors.push(error.clone());
            }
            return result;
        };

        if manager.has_tmdb() {
            if let Some(tmdb_id) = extract_tmdb_id_from_path(path.as_str()) {
                if let Some(movie) = manager.get_movie_by_id(&tmdb_id, true).await {
                    if movie.get("id").is_some() {
                        apply_tmdb_movie(&mut result, &tmdb_id, &movie);
                        return result;
                    }
                }

                if let Some(tv) = manager.get_tv_by_id(&tmdb_id, true).await {
                    if tv.get("id").is_some() {
                        apply_tmdb_tv(&mut result, &tmdb_id, &tv);
                        return result;
                    }
                }

                result.reasons.push(format!("TMDB ID {tmdb_id} from path - API lookup failed"));
            } else if let Some(imdb_id) = extract_imdb_id_from_path(path.as_str()) {
                if let Some(found) = manager.find_by_imdb_id(&imdb_id, true).await {
                    if let Some(movie) = found
                        .get("movie_results")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| arr.first())
                    {
                        if let Some(tmdb_id) = movie.get("id").and_then(value_to_string) {
                            apply_tmdb_movie(&mut result, &tmdb_id, movie);
                            result.item.nfo.insert("imdbid".to_string(), Some(imdb_id.clone()));
                            result.reasons.push(format!(
                                "IMDB ID {imdb_id} from path - definitive movie identification"
                            ));
                            return result;
                        }
                    }

                    if let Some(tv) = found
                        .get("tv_results")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| arr.first())
                    {
                        if let Some(tmdb_id) = tv.get("id").and_then(value_to_string) {
                            apply_tmdb_tv(&mut result, &tmdb_id, tv);
                            result.item.nfo.insert("imdbid".to_string(), Some(imdb_id.clone()));
                            result.reasons.push(format!(
                                "IMDB ID {imdb_id} from path - definitive TV show identification"
                            ));
                            return result;
                        }
                    }
                }

                result.reasons.push(format!("IMDB ID {imdb_id} from path - API lookup failed"));
            }
        }

        auto_identify_movie_from_search(&mut result, manager).await;
        auto_identify_tv_from_search(&mut result, manager).await;
        result
    }

    /// Identify a batch of files with bounded concurrency, preserving input order
    /// while invoking `on_progress` as each file finishes.
    pub async fn identify_batch<F>(
        self: &Arc<Self>,
        paths: Vec<Utf8PathBuf>,
        options: IdentifyOptions,
        concurrency: usize,
        mut on_progress: F,
    ) -> Vec<(Utf8PathBuf, IdentificationResult)>
    where
        F: FnMut(usize, usize, &Utf8Path, &IdentificationResult),
    {
        let total = paths.len();
        if total == 0 {
            return Vec::new();
        }

        let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
        let mut join_set = JoinSet::new();

        for (index, path) in paths.into_iter().enumerate() {
            let identifier = Arc::clone(self);
            let permit_pool = Arc::clone(&semaphore);
            join_set.spawn(async move {
                let _permit = permit_pool.acquire_owned().await;
                let result = identifier.identify(&path, options).await;
                (index, path, result)
            });
        }

        let mut slots: Vec<Option<(Utf8PathBuf, IdentificationResult)>> = vec![None; total];
        let mut completed = 0;

        while let Some(joined) = join_set.join_next().await {
            if let Ok((index, path, result)) = joined {
                completed += 1;
                on_progress(completed, total, &path, &result);
                slots[index] = Some((path, result));
            }
        }

        slots.into_iter().flatten().collect()
    }
}

pub async fn identify_file_with_metadata(
    path: &Utf8Path,
    config: &RoseyConfig,
    options: IdentifyOptions,
) -> IdentificationResult {
    BatchIdentifier::new(config).identify(path, options).await
}

fn build_manager(
    config: &RoseyConfig,
    has_tmdb: bool,
    has_tvdb: bool,
) -> Result<ProviderManager, String> {
    let cache_dir = metadata_cache_dir();
    let mut manager = ProviderManager::new(
        &cache_dir,
        config.providers.cache_ttl_days,
        config.identification.use_online_providers,
    )
    .map_err(|error| {
        format!("Failed to initialize metadata provider cache at {}: {error}", cache_dir.display())
    })?;

    if has_tmdb {
        manager.configure_tmdb(
            config.providers.tmdb_api_key.clone(),
            config.providers.tmdb_language.clone(),
            config.providers.tmdb_region.clone(),
        );
    }
    if has_tvdb {
        manager.configure_tvdb(
            config.providers.tvdb_api_key.clone(),
            config.providers.tvdb_language.clone(),
        );
    }

    Ok(manager)
}

fn metadata_cache_dir() -> PathBuf {
    config_path()
        .parent()
        .map(|path| path.join("cache"))
        .unwrap_or_else(|| PathBuf::from(".").join("cache"))
}

fn apply_tmdb_movie(result: &mut IdentificationResult, tmdb_id: &str, movie: &Value) {
    result.item.kind = MediaKind::Movie;
    result.item.title = movie
        .get("title")
        .and_then(|title| title.as_str())
        .filter(|title| !title.is_empty())
        .map(ToString::to_string)
        .or_else(|| result.item.title.clone());
    result.item.year = movie
        .get("release_date")
        .and_then(|date| year_from_date(date.as_str()?))
        .or(result.item.year);
    result.item.season = None;
    result.item.episodes.clear();
    result.item.date = None;
    result.item.nfo.insert("tmdbid".to_string(), Some(tmdb_id.to_string()));
    result.item.nfo.insert("_source".to_string(), Some("identification".to_string()));
    if let Some(title) = result.item.title.clone() {
        result.item.nfo.insert("title".to_string(), Some(title));
    }
    result.reasons.push(format!("TMDB ID {tmdb_id} from path - definitive movie identification"));
}

#[derive(Debug, Clone)]
struct ProviderMatchCandidate {
    provider: String,
    id: String,
    title: String,
    original_title: Option<String>,
    year: Option<u16>,
    popularity: f64,
    vote_count: u64,
}

async fn auto_identify_movie_from_search(
    result: &mut IdentificationResult,
    manager: &ProviderManager,
) {
    if result.item.kind != MediaKind::Movie
        || result.item.nfo.contains_key("tmdbid")
        || result.item.nfo.contains_key("tvdbid")
    {
        return;
    }

    let Some(title) = parsed_search_title(result).map(str::to_string) else {
        return;
    };
    let parsed_norm = normalize_title_for_match(&title);
    let year = result.item.year;

    let raw_matches = match year {
        Some(y) => {
            let with_year = manager.search_movie_all(&title, Some(y), true).await;
            if with_year.is_empty() {
                manager.search_movie_all(&title, None, true).await
            } else {
                with_year
            }
        }
        None => manager.search_movie_all(&title, None, true).await,
    };

    let matches: Vec<ProviderMatchCandidate> = raw_matches
        .into_iter()
        .filter_map(|(provider, v)| provider_match_candidate(provider, v))
        .collect();
    if matches.is_empty() {
        return;
    }

    let selected = select_movie_candidate(&parsed_norm, year, &matches);
    if let Some((matched, reason)) = selected {
        apply_provider_movie(result, matched, reason);
    } else {
        result.suggestions = build_suggestions(&parsed_norm, year, MediaKind::Movie, &matches);
    }
}

fn select_movie_candidate(
    parsed_norm: &str,
    year: Option<u16>,
    matches: &[ProviderMatchCandidate],
) -> Option<(ProviderMatchCandidate, String)> {
    if let Some(y) = year {
        if matches.len() == 1 {
            let single = &matches[0];
            if candidate_matches_title(parsed_norm, single)
                || single.year.is_some_and(|cy| cy.abs_diff(y) <= 1)
            {
                return Some((
                    single.clone(),
                    "single provider result matched parsed movie search".to_string(),
                ));
            }
        }

        let mut exact_year_matches: Vec<&ProviderMatchCandidate> = matches
            .iter()
            .filter(|c| candidate_matches_title(parsed_norm, c) && c.year == Some(y))
            .collect();
        if exact_year_matches.len() == 1 {
            return Some((
                exact_year_matches[0].clone(),
                "provider result exactly matched parsed title/year".to_string(),
            ));
        }
        if exact_year_matches.len() > 1 {
            exact_year_matches.sort_by(|a, b| {
                b.vote_count.cmp(&a.vote_count).then_with(|| b.popularity.total_cmp(&a.popularity))
            });
            return Some((
                exact_year_matches[0].clone(),
                "provider result matched parsed title/year (highest vote count)".to_string(),
            ));
        }

        let near_year_matches: Vec<&ProviderMatchCandidate> = matches
            .iter()
            .filter(|c| {
                candidate_matches_title(parsed_norm, c)
                    && c.year.is_some_and(|cy| cy.abs_diff(y) <= 1)
            })
            .collect();
        if near_year_matches.len() == 1 {
            return Some((
                near_year_matches[0].clone(),
                "provider result matched parsed title within 1 year".to_string(),
            ));
        }

        return None;
    }

    if matches.len() == 1 {
        return Some((
            matches[0].clone(),
            "single provider result matched parsed movie search".to_string(),
        ));
    }

    let mut exact_title_matches: Vec<&ProviderMatchCandidate> =
        matches.iter().filter(|c| candidate_matches_title(parsed_norm, c)).collect();
    if exact_title_matches.len() == 1 {
        return Some((
            exact_title_matches[0].clone(),
            "provider result uniquely matched parsed movie title".to_string(),
        ));
    }

    if exact_title_matches.len() > 1 {
        exact_title_matches.sort_by(|a, b| {
            b.vote_count.cmp(&a.vote_count).then_with(|| b.popularity.total_cmp(&a.popularity))
        });
        let top = exact_title_matches[0];
        let second = exact_title_matches[1];
        if top.vote_count >= 100 && top.vote_count >= second.vote_count.saturating_mul(5) {
            return Some((
                top.clone(),
                "provider result matched parsed movie title with decisive vote lead".to_string(),
            ));
        }
    }

    None
}

async fn auto_identify_tv_from_search(
    result: &mut IdentificationResult,
    manager: &ProviderManager,
) {
    if !matches!(result.item.kind, MediaKind::Episode | MediaKind::Show)
        || result.item.nfo.contains_key("tmdbid")
        || result.item.nfo.contains_key("tvdbid")
    {
        return;
    }

    let Some(title) = parsed_search_title(result).map(str::to_string) else {
        return;
    };
    let parsed_norm = normalize_title_for_match(&title);
    let year = result.item.year;

    let matches = manager
        .search_tv_all(&title, year, true)
        .await
        .into_iter()
        .filter_map(|(provider, value)| provider_match_candidate(provider, value))
        .collect::<Vec<_>>();
    if matches.is_empty() {
        return;
    }

    // A wrong show pick would organize episodes into the wrong series, so the
    // no-year case only auto-selects an unambiguous single result.
    let selected = if matches.len() == 1 {
        Some((matches[0].clone(), "single provider result matched parsed show search".to_string()))
    } else if year.is_some() {
        matches.iter().find(|matched| exact_show_match(&parsed_norm, year, matched)).cloned().map(
            |matched| {
                (matched, "provider result exactly matched parsed show title/year".to_string())
            },
        )
    } else {
        None
    };

    if let Some((matched, reason)) = selected {
        apply_provider_tv(result, matched, reason);
    } else {
        result.suggestions = build_suggestions(&parsed_norm, year, result.item.kind, &matches);
    }
}

fn parsed_search_title(result: &IdentificationResult) -> Option<&str> {
    result.item.title.as_deref().filter(|title| !title.trim().is_empty())
}

fn provider_match_candidate(provider: String, value: Value) -> Option<ProviderMatchCandidate> {
    let id = provider_id(&value)?;
    let title = provider_title(&value)?;
    let original_title = provider_original_title(&value);
    let year = provider_year(&value);
    let popularity = value.get("popularity").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let vote_count = value.get("vote_count").and_then(|v| v.as_u64()).unwrap_or(0);
    Some(ProviderMatchCandidate {
        provider,
        id,
        title,
        original_title,
        year,
        popularity,
        vote_count,
    })
}

fn provider_original_title(value: &Value) -> Option<String> {
    ["original_title", "original_name"]
        .into_iter()
        .find_map(|key| value.get(key))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(ToString::to_string)
}

fn build_suggestions(
    parsed_norm: &str,
    parsed_year: Option<u16>,
    kind: MediaKind,
    matches: &[ProviderMatchCandidate],
) -> Vec<ProviderSuggestion> {
    let mut ranked: Vec<(u8, u64, ProviderSuggestion)> = matches
        .iter()
        .map(|cand| {
            let score = score_suggestion(parsed_norm, parsed_year, cand);
            (
                score,
                cand.vote_count,
                ProviderSuggestion {
                    provider: cand.provider.clone(),
                    id: cand.id.clone(),
                    kind,
                    title: cand.title.clone(),
                    year: cand.year,
                    score,
                },
            )
        })
        .collect();

    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, _, suggestion) in ranked {
        if seen.insert((suggestion.provider.clone(), suggestion.id.clone())) {
            out.push(suggestion);
            if out.len() >= 5 {
                break;
            }
        }
    }
    out
}

fn score_suggestion(
    parsed_norm: &str,
    parsed_year: Option<u16>,
    cand: &ProviderMatchCandidate,
) -> u8 {
    let exact_title = candidate_matches_title(parsed_norm, cand);
    let title_norm = normalize_title_for_match(&cand.title);
    let orig_norm = cand.original_title.as_deref().map(normalize_title_for_match);
    let partial_title = !parsed_norm.is_empty()
        && ((title_norm.contains(parsed_norm) || parsed_norm.contains(&title_norm))
            || orig_norm
                .as_deref()
                .is_some_and(|o| o.contains(parsed_norm) || parsed_norm.contains(o)));

    let exact_year = parsed_year.is_some() && cand.year == parsed_year;
    let near_year = parsed_year.is_some_and(|py| cand.year.is_some_and(|cy| cy.abs_diff(py) <= 1));

    if exact_title && exact_year {
        95
    } else if exact_title && near_year {
        90
    } else if exact_title && parsed_year.is_none() {
        85
    } else if exact_title {
        75
    } else if partial_title && exact_year {
        80
    } else if partial_title && near_year {
        72
    } else if partial_title {
        65
    } else if exact_year {
        60
    } else {
        50
    }
}

fn apply_provider_movie(
    result: &mut IdentificationResult,
    matched: ProviderMatchCandidate,
    reason: String,
) {
    result.item.kind = MediaKind::Movie;
    result.item.title = Some(matched.title.clone());
    result.item.year = matched.year.or(result.item.year);
    result.item.season = None;
    result.item.episodes.clear();
    result.item.date = None;

    let id_key = if matched.provider == "tvdb" { "tvdbid" } else { "tmdbid" };
    result.item.nfo.insert(id_key.to_string(), Some(matched.id.clone()));
    result.item.nfo.insert("title".to_string(), Some(matched.title.clone()));
    result.item.nfo.insert("_source".to_string(), Some("identification".to_string()));
    result.item.nfo.insert("_provider".to_string(), Some(matched.provider.clone()));
    result.reasons.push(format!(
        "{} movie search selected {} ({}) - {reason}",
        matched.provider.to_uppercase(),
        matched.title,
        matched.year.map(|year| year.to_string()).unwrap_or_else(|| "?".to_string())
    ));
}

fn apply_provider_tv(
    result: &mut IdentificationResult,
    matched: ProviderMatchCandidate,
    reason: String,
) {
    result.item.title = Some(matched.title.clone());
    result.item.year = matched.year.or(result.item.year);

    let id_key = if matched.provider == "tvdb" { "tvdbid" } else { "tmdbid" };
    result.item.nfo.insert(id_key.to_string(), Some(matched.id.clone()));
    result.item.nfo.insert("title".to_string(), Some(matched.title.clone()));
    result.item.nfo.insert("_source".to_string(), Some("identification".to_string()));
    result.item.nfo.insert("_provider".to_string(), Some(matched.provider.clone()));
    result.reasons.push(format!(
        "{} show search selected {} ({}) - {reason}",
        matched.provider.to_uppercase(),
        matched.title,
        matched.year.map(|year| year.to_string()).unwrap_or_else(|| "?".to_string())
    ));
}

fn provider_id(value: &Value) -> Option<String> {
    ["id", "tvdb_id", "thetvdb_id"]
        .into_iter()
        .find_map(|key| value.get(key))
        .and_then(value_to_string)
}

fn provider_title(value: &Value) -> Option<String> {
    ["title", "name"]
        .into_iter()
        .find_map(|key| value.get(key))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(ToString::to_string)
}

fn provider_year(value: &Value) -> Option<u16> {
    ["release_date", "first_air_date", "firstAired", "aired"]
        .into_iter()
        .find_map(|key| value.get(key).and_then(|value| value.as_str()).and_then(year_from_date))
        .or_else(|| {
            ["year", "release_year", "first_air_year"]
                .into_iter()
                .find_map(|key| value.get(key))
                .and_then(value_to_year)
        })
}

fn value_to_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToString::to_string)
        .or_else(|| value.as_u64().map(|id| id.to_string()))
        .filter(|id| !id.is_empty())
}

fn value_to_year(value: &Value) -> Option<u16> {
    if let Some(year) = value.as_u64().and_then(|year| u16::try_from(year).ok()) {
        return Some(year);
    }
    value.as_str().and_then(|year| year.get(0..4)?.parse().ok())
}

fn candidate_matches_title(parsed_norm: &str, matched: &ProviderMatchCandidate) -> bool {
    !parsed_norm.is_empty()
        && (normalize_title_for_match(&matched.title) == parsed_norm
            || matched
                .original_title
                .as_deref()
                .is_some_and(|orig| normalize_title_for_match(orig) == parsed_norm))
}

fn exact_show_match(
    parsed_norm: &str,
    year: Option<u16>,
    matched: &ProviderMatchCandidate,
) -> bool {
    if !candidate_matches_title(parsed_norm, matched) {
        return false;
    }

    match (year, matched.year) {
        (Some(parsed), Some(provider)) => parsed == provider,
        _ => true,
    }
}

fn normalize_title_for_match(title: &str) -> String {
    let replaced = title.replace('&', " and ");
    let mut out = String::with_capacity(replaced.len());
    for ch in replaced.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            continue;
        }
        match ch {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' | 'Ā' =>
            {
                out.push('a');
            }
            'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'É' | 'È' | 'Ê' | 'Ë' | 'Ē' | 'Ė' | 'Ę' =>
            {
                out.push('e');
            }
            'í' | 'ì' | 'î' | 'ï' | 'ī' | 'į' | 'Í' | 'Ì' | 'Î' | 'Ï' | 'Ī' | 'Į' => {
                out.push('i');
            }
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' | 'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' | 'Ō' =>
            {
                out.push('o');
            }
            'ú' | 'ù' | 'û' | 'ü' | 'ū' | 'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ū' => out.push('u'),
            'ñ' | 'ń' | 'Ñ' | 'Ń' => out.push('n'),
            'ç' | 'ć' | 'č' | 'Ç' | 'Ć' | 'Č' => out.push('c'),
            'ý' | 'ÿ' | 'Ý' | 'Ÿ' => out.push('y'),
            'ž' | 'ź' | 'ż' | 'Ž' | 'Ź' | 'Ż' => out.push('z'),
            'š' | 'ś' | 'Š' | 'Ś' => out.push('s'),
            'ř' | 'Ř' => out.push('r'),
            'ť' | 'Ť' => out.push('t'),
            'ď' | 'đ' | 'ð' | 'Ď' | 'Đ' | 'Ð' => out.push('d'),
            'ľ' | 'ĺ' | 'ł' | 'Ľ' | 'Ĺ' | 'Ł' => out.push('l'),
            'ß' => out.push_str("ss"),
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'þ' | 'Þ' => out.push_str("th"),
            _ => {}
        }
    }
    out
}

fn apply_tmdb_tv(result: &mut IdentificationResult, tmdb_id: &str, tv: &Value) {
    result.item.kind = MediaKind::Episode;
    result.item.title = tv
        .get("name")
        .and_then(|title| title.as_str())
        .filter(|title| !title.is_empty())
        .map(ToString::to_string)
        .or_else(|| result.item.title.clone());
    result.item.year = tv
        .get("first_air_date")
        .and_then(|date| year_from_date(date.as_str()?))
        .or(result.item.year);
    result.item.nfo.insert("tmdbid".to_string(), Some(tmdb_id.to_string()));
    result.item.nfo.insert("_source".to_string(), Some("identification".to_string()));
    if let Some(title) = result.item.title.clone() {
        result.item.nfo.insert("title".to_string(), Some(title));
    }
    result.reasons.push(format!("TMDB ID {tmdb_id} from path - definitive TV show identification"));
}

fn year_from_date(date: &str) -> Option<u16> {
    date.get(0..4)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderCache;
    use rosey_core::{score_identification_result, RoseyConfig};
    use serde_json::json;
    use std::ffi::OsString;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
    }

    #[cfg(not(windows))]
    fn config_env_key() -> &'static str {
        "XDG_CONFIG_HOME"
    }

    #[cfg(windows)]
    fn config_env_key() -> &'static str {
        "APPDATA"
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn set_env_var(key: &'static str, value: &std::path::Path) -> EnvVarGuard {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        EnvVarGuard { key, previous }
    }

    fn tmdb_scope(key: &str) -> String {
        format!("en-US|US|{key}")
    }

    fn provider_enabled_config() -> RoseyConfig {
        let mut config = RoseyConfig::default();
        config.identification.use_online_providers = true;
        config.identification.movies_always_in_own_directory = false;
        config.providers.tmdb_api_key = "test-key".into();
        config
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    #[tokio::test]
    async fn disabled_metadata_extracts_path_tmdb_id() {
        let mut config = RoseyConfig::default();
        config.identification.use_online_providers = false;
        config.identification.movies_always_in_own_directory = false;

        let result = identify_file_with_metadata(
            Utf8Path::new("/media/[tmdbid-603] The Matrix (1999).mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        )
        .await;

        assert_eq!(result.item.kind, MediaKind::Movie);
        assert_eq!(result.item.title.as_deref(), Some("The Matrix"));
        assert_eq!(result.item.nfo.get("path_tmdbid").and_then(|id| id.as_deref()), Some("603"));
        assert!(
            !result.item.nfo.contains_key("tmdbid"),
            "providers are disabled, so the path tag must stay unconfirmed"
        );
        assert_eq!(
            result.item.nfo.get("_id_source").and_then(|source| source.as_deref()),
            Some("path")
        );
        assert!(result.reasons.iter().any(|r| r.contains("TMDB ID from directory name")));
        // Providers are disabled, so the path tag is unconfirmed and must not score
        // highly enough to auto-select the item.
        let score = score_identification_result(&result);
        assert!(score.confidence < 70, "unconfirmed path tag scored {}", score.confidence);
    }

    #[test]
    fn unsupported_cache_without_migrator_still_identifies_from_session_cache() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let _migrator =
            set_env_var("ROSEY_DECENTDB_MIGRATE", &temp_dir.path().join("missing-migrator"));
        let _reset = set_env_var("ROSEY_DECENTDB_RESET_ON_UNSUPPORTED", std::path::Path::new("0"));
        let cache_path = metadata_cache_dir().join("provider_cache.ddb");
        drop(ProviderCache::open(&cache_path, 30).unwrap());
        // Mark a disposable database as an unsupported format to exercise migration failure.
        let mut original = std::fs::read(&cache_path).unwrap();
        original[16..20].copy_from_slice(&11_u32.to_le_bytes());
        std::fs::write(&cache_path, &original).unwrap();
        let wal_path = cache_path.with_extension("ddb.wal");
        let original_wal = std::fs::read(&wal_path).unwrap();

        let runtime = runtime();
        let config = provider_enabled_config();
        let identifier = runtime.block_on(async { BatchIdentifier::new(&config) });
        identifier
            .manager
            .as_ref()
            .expect("an unavailable disk cache must not disable providers")
            .cache
            .set(
                "tmdb",
                "movie",
                &tmdb_scope("603"),
                &json!({"id": 603, "title": "The Matrix", "release_date": "1999-03-31"}),
            )
            .unwrap();

        let result = runtime.block_on(identifier.identify(
            Utf8Path::new("/media/[tmdbid-603] The Matrix (1999).mkv"),
            IdentifyOptions { skip_duration: true },
        ));

        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.item.title.as_deref(), Some("The Matrix"));
        assert!(result.reasons.iter().any(|reason| reason.contains("definitive movie")));
        assert_eq!(std::fs::read(&cache_path).unwrap(), original);
        assert_eq!(std::fs::read(&wal_path).unwrap(), original_wal);
    }

    #[test]
    fn provider_cache_confirms_path_tmdb_movie() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "movie",
                &tmdb_scope("603"),
                &json!({
                    "id": 603,
                    "title": "The Matrix",
                    "release_date": "1999-03-31"
                }),
            )
            .unwrap();

        let mut config = provider_enabled_config();
        config.identification.movies_always_in_own_directory = false;

        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/[tmdbid-603] The Matrix (1999).mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));
        let score = score_identification_result(&result);

        assert_eq!(result.item.kind, MediaKind::Movie);
        assert_eq!(result.item.title.as_deref(), Some("The Matrix"));
        assert_eq!(result.item.year, Some(1999));
        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("603"));
        assert!(score.confidence >= 70);
    }

    #[test]
    fn provider_search_auto_selects_single_movie_result() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Carry On Regardless_1961"),
                &json!([
                    {
                        "id": 12345,
                        "title": "Carry On Regardless",
                        "release_date": "1961-03-31"
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();

        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Carry.On.Regardless.1961.1080p.WEBRip.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.kind, MediaKind::Movie);
        assert_eq!(result.item.title.as_deref(), Some("Carry On Regardless"));
        assert_eq!(result.item.year, Some(1961));
        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("12345"));
    }

    #[test]
    fn provider_search_auto_selects_exact_movie_result() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Problemista_2023"),
                &json!([
                    {
                        "id": 1,
                        "title": "Problem Child",
                        "release_date": "1990-07-27"
                    },
                    {
                        "id": 2,
                        "title": "Problemista",
                        "release_date": "2023-03-13"
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();

        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Problemista.2023.1080p.WEBRip.x265.10bit.AAC5.1.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.title.as_deref(), Some("Problemista"));
        assert_eq!(result.item.year, Some(2023));
        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("2"));
    }

    #[test]
    fn provider_search_auto_selects_single_show_result() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_tv",
                &tmdb_scope("Firefly_"),
                &json!([
                    {
                        "id": 17975,
                        "name": "Firefly",
                        "first_air_date": "2002-12-20"
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();

        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Firefly/Season 01/Firefly - S01E01 - Serenity.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.kind, MediaKind::Episode);
        assert_eq!(result.item.title.as_deref(), Some("Firefly"));
        assert_eq!(result.item.season, Some(1));
        assert_eq!(result.item.episodes, vec![1]);
        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("17975"));
        assert!(result.reasons.iter().any(|r| r.contains("show search selected Firefly")));
    }

    #[test]
    fn provider_search_auto_selects_exact_show_result() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_tv",
                &tmdb_scope("Battlestar Galactica_2004"),
                &json!([
                    {
                        "id": 11559,
                        "name": "Battlestar Galactica",
                        "first_air_date": "1978-09-17"
                    },
                    {
                        "id": 19783,
                        "name": "Battlestar Galactica",
                        "first_air_date": "2004-10-18"
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();

        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new(
                "/media/Battlestar Galactica (2004)/Season 02/Battlestar Galactica - S02E01.mkv",
            ),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.kind, MediaKind::Episode);
        assert_eq!(result.item.year, Some(2004));
        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("19783"));
    }

    #[test]
    fn provider_search_rejects_ambiguous_show_without_year() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_tv",
                &tmdb_scope("Battlestar Galactica_"),
                &json!([
                    {
                        "id": 11559,
                        "name": "Battlestar Galactica",
                        "first_air_date": "1978-09-17"
                    },
                    {
                        "id": 19783,
                        "name": "Battlestar Galactica",
                        "first_air_date": "2004-10-18"
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();

        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new(
                "/media/Battlestar Galactica/Season 02/Battlestar Galactica - S02E01.mkv",
            ),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.kind, MediaKind::Episode);
        assert!(!result.item.nfo.contains_key("tmdbid"));
        assert!(result.reasons.iter().all(|r| !r.contains("show search selected")));
    }

    #[test]
    fn extracts_year_from_provider_dates() {
        assert_eq!(year_from_date("1999-03-31"), Some(1999));
        assert_eq!(year_from_date("bad"), None);
    }

    #[test]
    fn provider_search_auto_selects_movie_without_year_when_single_hit() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Inception_"),
                &json!([
                    {
                        "id": 27205,
                        "title": "Inception",
                        "release_date": "2010-07-16",
                        "vote_count": 35000
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();
        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Inception.1080p.BluRay.x264-SPARKS.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.kind, MediaKind::Movie);
        assert_eq!(result.item.title.as_deref(), Some("Inception"));
        assert_eq!(result.item.year, Some(2010));
        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("27205"));
    }

    #[test]
    fn provider_search_auto_selects_movie_without_year_by_decisive_vote_lead() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Heat_"),
                &json!([
                    {
                        "id": 949,
                        "title": "Heat",
                        "release_date": "1995-12-15",
                        "vote_count": 7000
                    },
                    {
                        "id": 50001,
                        "title": "Heat",
                        "release_date": "1986-03-13",
                        "vote_count": 120
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();
        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Heat.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("949"));
        assert_eq!(result.item.year, Some(1995));
    }

    #[test]
    fn provider_search_handles_one_year_drift_diacritics_ampersand_and_original_title() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        // Year-filtered search returns empty (not cached), so BatchIdentifier falls back to no-year search.
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Amelie_"),
                &json!([
                    {
                        "id": 194,
                        "title": "Amélie",
                        "original_title": "Le Fabuleux Destin d'Amélie Poulain",
                        "release_date": "2001-04-25",
                        "vote_count": 11000
                    }
                ]),
            )
            .unwrap();
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Fast and Furious_2009"),
                &json!([
                    {
                        "id": 13804,
                        "title": "Fast & Furious",
                        "release_date": "2009-04-02",
                        "vote_count": 7200
                    }
                ]),
            )
            .unwrap();
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Parasite_2019"),
                &json!([
                    {
                        "id": 496243,
                        "title": "기생충",
                        "original_title": "Parasite",
                        "release_date": "2019-05-30",
                        "vote_count": 17000
                    },
                    {
                        "id": 999999,
                        "title": "Parasite",
                        "release_date": "1982-03-12",
                        "vote_count": 50
                    }
                ]),
            )
            .unwrap();

        let mut config = provider_enabled_config();
        // Avoid live HTTP call for Amelie_2002 by disabling network after checking? No:
        // reqwest will fail fast if offline or we can test without hitting network by putting Amelie_2002 = []?
        // Wait: ProviderCache returns empty array only if cached as non-empty. Let's put an empty vec?
        // ProviderManager::search_movie checks `cached.as_array()` so caching `[]` returns `[]` cleanly!
        cache.set("tmdb", "search_movie", &tmdb_scope("Amelie_2002"), &json!([])).unwrap();
        config.providers.tmdb_api_key = "test-key".into();

        let runtime = runtime();
        let amelie = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Amelie.2002.1080p.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));
        assert_eq!(amelie.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("194"));

        let fast = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Fast.and.Furious.2009.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));
        assert_eq!(fast.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("13804"));

        let parasite = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Parasite.2019.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));
        assert_eq!(parasite.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("496243"));
    }

    #[test]
    fn provider_cache_confirms_path_imdb_id() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "find_by_imdb",
                &tmdb_scope("tt0133093"),
                &json!({
                    "movie_results": [
                        {
                            "id": 603,
                            "title": "The Matrix",
                            "release_date": "1999-03-31"
                        }
                    ],
                    "tv_results": []
                }),
            )
            .unwrap();

        let config = provider_enabled_config();
        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/[imdbid-tt0133093] The Matrix (1999).mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert_eq!(result.item.kind, MediaKind::Movie);
        assert_eq!(result.item.nfo.get("tmdbid").and_then(|id| id.as_deref()), Some("603"));
        assert_eq!(result.item.nfo.get("imdbid").and_then(|id| id.as_deref()), Some("tt0133093"));
        assert!(score_identification_result(&result).confidence >= 70);
    }

    #[test]
    fn ambiguous_movie_search_populates_ranked_suggestions() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let cache = ProviderCache::open(metadata_cache_dir(), 30).unwrap();
        cache
            .set(
                "tmdb",
                "search_movie",
                &tmdb_scope("Dune_"),
                &json!([
                    {
                        "id": 841,
                        "title": "Dune",
                        "release_date": "1984-12-14",
                        "vote_count": 3000
                    },
                    {
                        "id": 438631,
                        "title": "Dune",
                        "release_date": "2021-09-15",
                        "vote_count": 12000
                    }
                ]),
            )
            .unwrap();

        let config = provider_enabled_config();
        let runtime = runtime();
        let result = runtime.block_on(identify_file_with_metadata(
            Utf8Path::new("/media/Dune.mkv"),
            &config,
            IdentifyOptions { skip_duration: true },
        ));

        assert!(!result.item.nfo.contains_key("tmdbid"));
        assert_eq!(result.suggestions.len(), 2);
        assert_eq!(result.suggestions[0].id, "438631");
        assert_eq!(result.suggestions[0].score, 85);
    }

    #[test]
    fn identify_batch_preserves_order_and_reports_progress() {
        let _guard = env_lock();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let _env = set_env_var(config_env_key(), temp_dir.path());
        let config = RoseyConfig::default();
        let identifier = Arc::new(BatchIdentifier::new(&config));

        let paths = vec![
            Utf8PathBuf::from("/media/First.Movie.2020.mkv"),
            Utf8PathBuf::from("/media/Second.Movie.2021.mkv"),
            Utf8PathBuf::from("/media/Third.Show.S01E01.mkv"),
        ];

        let mut progress_steps = Vec::new();
        let runtime = runtime();
        let results = runtime.block_on(identifier.identify_batch(
            paths.clone(),
            IdentifyOptions { skip_duration: true },
            2,
            |done, total, _, _| {
                progress_steps.push((done, total));
            },
        ));

        assert_eq!(results.len(), 3);
        assert_eq!(results[0].0, paths[0]);
        assert_eq!(results[1].0, paths[1]);
        assert_eq!(results[2].0, paths[2]);
        assert_eq!(progress_steps, vec![(1, 3), (2, 3), (3, 3)]);
    }
}
