use camino::Utf8PathBuf;
use rosey_core::{
    score_identification, score_identification_result, IdentificationResult, MediaItem, MediaKind,
};
use std::collections::BTreeMap;

fn movie_item() -> MediaItem {
    MediaItem {
        kind: MediaKind::Movie,
        source_path: Utf8PathBuf::from("/media/The Matrix (1999)/The Matrix (1999).mkv"),
        title: Some("The Matrix".to_string()),
        year: Some(1999),
        season: None,
        episodes: Vec::new(),
        part: None,
        date: None,
        sidecars: Vec::new(),
        nfo: BTreeMap::new(),
    }
}

fn scored(item: MediaItem) -> rosey_core::Score {
    score_identification_result(&IdentificationResult {
        item,
        reasons: Vec::new(),
        errors: Vec::new(),
        suggestions: Vec::new(),
    })
}

#[test]
fn path_only_tmdb_id_does_not_inflate_confidence() {
    let mut item = movie_item();
    item.nfo.insert("tmdbid".to_string(), Some("603".to_string()));
    item.nfo.insert("_id_source".to_string(), Some("path".to_string()));

    let score = scored(item);

    assert_eq!(
        score.confidence, 40,
        "path tag must not add ID points but a parsed title/year reaches yellow: {score:?}"
    );
    assert!(
        score.reasons.iter().any(|reason| reason.contains("unconfirmed")),
        "expected an unconfirmed-provenance reason, got {:?}",
        score.reasons
    );
    assert!(score.confidence < 70, "unconfirmed path tag must not reach green");
}

#[test]
fn path_only_tmdb_id_with_nfo_title_stays_below_green() {
    let mut item = movie_item();
    item.nfo.insert("title".to_string(), Some("The Matrix".to_string()));
    item.nfo.insert("tmdbid".to_string(), Some("603".to_string()));
    item.nfo.insert("_id_source".to_string(), Some("path".to_string()));

    let score = scored(item);

    assert_eq!(score.confidence, 40, "nfo title plus year is parse-tier confidence");
    assert!(score.confidence < 70);
}

#[test]
fn nfo_tmdb_id_is_trusted() {
    let mut item = movie_item();
    item.nfo.insert("title".to_string(), Some("The Matrix".to_string()));
    item.nfo.insert("tmdbid".to_string(), Some("603".to_string()));

    let score = scored(item);

    assert_eq!(score.confidence, 85);
    assert!(score.reasons.iter().any(|reason| reason.contains("TMDB ID from NFO")));
}

#[test]
fn provider_confirmed_tmdb_id_is_trusted() {
    let mut item = movie_item();
    item.nfo.insert("title".to_string(), Some("The Matrix".to_string()));
    item.nfo.insert("tmdbid".to_string(), Some("603".to_string()));
    item.nfo.insert("_id_source".to_string(), Some("path".to_string()));
    item.nfo.insert("_source".to_string(), Some("identification".to_string()));

    let score = scored(item);

    assert_eq!(score.confidence, 85);
    assert!(score.reasons.iter().any(|reason| reason.contains("TMDB ID from identification")));
}

#[test]
fn unknown_media_scores_zero() {
    let mut item = movie_item();
    item.kind = MediaKind::Unknown;

    let score = score_identification(&item);

    assert_eq!(score.confidence, 0);
}
