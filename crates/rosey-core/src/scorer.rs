use crate::models::{IdentificationResult, MediaItem, MediaKind, Score, TvShow};

pub fn score_identification(item: &MediaItem) -> Score {
    let result = IdentificationResult {
        item: item.clone(),
        reasons: Vec::new(),
        errors: Vec::new(),
        suggestions: Vec::new(),
    };
    score_identification_result(&result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdProvenance {
    /// An ID parsed from a sidecar `.nfo` file.
    Nfo,
    /// An ID confirmed by a provider or provider cache lookup.
    Confirmed,
    /// An ID parsed from the directory or file name and not yet confirmed.
    Path,
}

fn id_provenance(item: &MediaItem) -> IdProvenance {
    if item.nfo.get("_source").and_then(|value| value.as_deref()) == Some("identification") {
        IdProvenance::Confirmed
    } else if item.nfo.get("_id_source").and_then(|value| value.as_deref()) == Some("path") {
        IdProvenance::Path
    } else {
        IdProvenance::Nfo
    }
}

fn id_label(provenance: IdProvenance) -> &'static str {
    match provenance {
        IdProvenance::Nfo => "NFO",
        IdProvenance::Confirmed => "identification",
        IdProvenance::Path => "path",
    }
}

pub fn score_identification_result(result: &IdentificationResult) -> Score {
    let mut confidence: i16 = 0;
    let mut reasons: Vec<String> = Vec::new();
    let item = &result.item;

    if item.kind == MediaKind::Unknown {
        reasons.push("Unknown media type".to_string());
        return Score { confidence: 0, reasons };
    }

    if !item.nfo.is_empty() {
        let provenance = id_provenance(item);
        let label = id_label(provenance);

        // Path-embedded IDs are unconfirmed metadata. They must never raise the score
        // enough to auto-move a file; only NFO IDs and provider-confirmed IDs do.
        let has_imdb = item.nfo.get("imdbid").and_then(|v| v.as_ref()).is_some();
        let has_tmdb = item.nfo.get("tmdbid").and_then(|v| v.as_ref()).is_some();
        let has_tvdb = item.nfo.get("tvdbid").and_then(|v| v.as_ref()).is_some();

        if provenance == IdProvenance::Path {
            if has_imdb {
                reasons.push("IMDB ID from path (unconfirmed)".to_string());
            } else if has_tmdb {
                reasons.push("TMDB ID from path (unconfirmed)".to_string());
            } else if has_tvdb {
                reasons.push("TVDB ID from path (unconfirmed)".to_string());
            }
        } else if has_imdb {
            confidence += 50;
            reasons.push(format!("IMDB ID from {label}"));
        } else if has_tmdb {
            confidence += 45;
            reasons.push(format!("TMDB ID from {label}"));
        } else if has_tvdb {
            confidence += 40;
            reasons.push(format!("TVDB ID from {label}"));
        }
    }

    if item.title.is_some() {
        if item.nfo.get("title").and_then(|v| v.as_ref()).is_some() {
            let label = if item.nfo.get("_source").and_then(|value| value.as_deref())
                == Some("identification")
            {
                "identification"
            } else {
                "NFO"
            };
            confidence += 20;
            reasons.push(format!("Title from {label}"));
        } else {
            // A parsed title is the core offline signal; title + year (movies) or
            // title + season/episode (episodes) must reach the yellow band without
            // any external ID (ADR-0008).
            confidence += 20;
            reasons.push("Title from filename".to_string());
        }
    } else {
        confidence -= 20;
        reasons.push("No title identified".to_string());
    }

    if matches!(item.kind, MediaKind::Movie | MediaKind::Show) {
        if let Some(year) = item.year {
            confidence += 20;
            reasons.push(format!("Year identified: {year}"));
        } else {
            confidence -= 10;
            reasons.push("No year found".to_string());
        }
    }

    if item.kind == MediaKind::Episode {
        if let (Some(season), Some(episode)) = (item.season, item.episodes.first()) {
            confidence += 20;
            reasons.push(format!("Season/episode identified: S{season:02}E{episode:02}"));
        } else if let Some(date) = &item.date {
            confidence += 20;
            reasons.push(format!("Date episode identified: {date}"));
        } else {
            confidence -= 15;
            reasons.push("No season/episode information".to_string());
        }

        if item.nfo.get("episode_title").and_then(|v| v.as_ref()).is_some() {
            confidence += 10;
            reasons.push("Episode title from NFO".to_string());
        }
    }

    if let Some(part) = item.part {
        confidence += 5;
        reasons.push(format!("Part {part} identified"));
    }

    if !result.errors.is_empty() {
        confidence -= 5 * result.errors.len() as i16;
        reasons.push(format!("{} error(s) during identification", result.errors.len()));
    }

    Score { confidence: confidence.clamp(0, 100) as u8, reasons }
}

pub fn score_show(show: &TvShow) -> Score {
    if show.seasons.is_empty() {
        return Score { confidence: 0, reasons: vec!["Empty show with no episodes".to_string()] };
    }

    let episode_count: usize = show.seasons.iter().map(|s| s.episodes.len()).sum();
    if episode_count == 0 {
        return Score { confidence: 0, reasons: vec!["Show has no episodes".to_string()] };
    }

    let total_confidence: i16 = show
        .seasons
        .iter()
        .flat_map(|s| s.episodes.iter())
        .map(|ep| ep.score.confidence as i16)
        .sum();
    let avg_confidence = total_confidence / episode_count as i16;

    let mut confidence = avg_confidence;
    let mut reasons = Vec::new();

    reasons.push(format!(
        "TV show: {} season(s), {} episode(s)",
        show.seasons.len(),
        episode_count
    ));

    if show.seasons.len() > 1 {
        confidence += 10;
        reasons.push("Multiple seasons identified".to_string());
    }

    if show.tmdb_id.is_some() {
        confidence += 15;
        reasons.push("Show TMDB ID available".to_string());
    }

    if show.tvdb_id.is_some() {
        confidence += 10;
        reasons.push("Show TVDB ID available".to_string());
    }

    if show.imdb_id.is_some() {
        confidence += 10;
        reasons.push("Show IMDB ID available".to_string());
    }

    if show.year.is_some() {
        confidence += 5;
        reasons.push("Show year identified".to_string());
    }

    let min_episode_confidence = show
        .seasons
        .iter()
        .flat_map(|s| s.episodes.iter())
        .map(|ep| ep.score.confidence)
        .min()
        .unwrap_or(0);

    reasons.push(format!(
        "Episode confidence: avg {}, min {}",
        avg_confidence, min_episode_confidence
    ));

    Score { confidence: confidence.clamp(0, 100) as u8, reasons }
}
