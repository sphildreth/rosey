use rosey_core::{extract_date, extract_episode_info, extract_part, extract_year};

/// The shared fixtures under `tests/fixtures` are part of the repository contract.
/// This test keeps them exercised instead of leaving them as unreferenced files.
#[test]
fn sample_filename_fixtures_parse_as_expected() {
    let fixtures = include_str!("../../../tests/fixtures/filenames/sample_filenames.txt");

    for line in fixtures.lines().map(str::trim).filter(|line| !line.is_empty()) {
        // Every fixture must parse without panicking regardless of expectations.
        let year = extract_year(line);
        let part = extract_part(line);
        let episode = extract_episode_info(line, None);
        let date = extract_date(line);

        match line {
            "The.Matrix.1999.1080p.BluRay.x264.mkv" => assert_eq!(year, Some(1999), "{line}"),
            "Inception.2010.1080p.BluRay.x264-GROUP.mkv" => assert_eq!(year, Some(2010), "{line}"),
            "Example Show S01E01 Pilot.mkv" => {
                let episode = episode.unwrap_or_else(|| panic!("expected episode in {line}"));
                assert_eq!((episode.season, episode.episodes), (1, vec![1]), "{line}");
            }
            "Example.Show.S01E02.mkv" => {
                let episode = episode.unwrap_or_else(|| panic!("expected episode in {line}"));
                assert_eq!((episode.season, episode.episodes), (1, vec![2]), "{line}");
            }
            "Example Show 1x03.mkv" => {
                let episode = episode.unwrap_or_else(|| panic!("expected episode in {line}"));
                assert_eq!((episode.season, episode.episodes), (1, vec![3]), "{line}");
            }
            "Daily Show 2015-03-15.mkv" => {
                assert_eq!(date.map(|date| date.date), Some("2015-03-15".to_string()), "{line}");
            }
            "Movie.Part.2.2005.mkv" => {
                assert_eq!((year, part), (Some(2005), Some(2)), "{line}");
            }
            "Movie Part II.mkv" => assert_eq!(part, Some(2), "{line}"),
            "S02E03 Some Episode Title.mkv" => {
                let episode = episode.unwrap_or_else(|| panic!("expected episode in {line}"));
                assert_eq!((episode.season, episode.episodes), (2, vec![3]), "{line}");
            }
            "Some.Show.Season.01.EP04.mkv" => {
                let episode = episode.unwrap_or_else(|| panic!("expected episode in {line}"));
                assert_eq!((episode.season, episode.episodes), (1, vec![4]), "{line}");
            }
            "Some Show S01E01-E05.mkv" => {
                let episode = episode.unwrap_or_else(|| panic!("expected episode in {line}"));
                assert_eq!(episode.episodes, vec![1, 2, 3, 4, 5], "{line}");
            }
            "12 Monkeys (1995).mkv" => assert_eq!(year, Some(1995), "{line}"),
            "Movie.Vol.2.2010.mkv" => assert_eq!(year, Some(2010), "{line}"),
            other => panic!("unreviewed fixture: {other}"),
        }
    }
}
