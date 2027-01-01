//! Checks the real site's layout on a random sample, so each run covers other pages.

use anime_downloader::site::{
    catalog,
    http::{build_client, Http},
    series, Series,
};
use anyhow::{ensure, Context, Result};
use reqwest::header::{CONTENT_TYPE, RANGE};
use std::hash::{BuildHasher, RandomState};
use tokio_util::sync::CancellationToken;

const SAMPLE: usize = 4;

fn pick<T>(mut items: Vec<T>) -> Option<T> {
    let random = RandomState::new().hash_one(items.len());
    let index = random.checked_rem(items.len() as u64)?;
    Some(items.swap_remove(index as usize))
}

/// Follows one random season and episode down to the first byte of the video.
async fn walk(http: &Http, series: &Series) -> Result<String> {
    let cancel = CancellationToken::new();
    let seasons = series::seasons(http, series, &cancel).await?;
    let season = pick(seasons).context("no seasons")?;
    let found = series::episodes(http, &season.url, &cancel)
        .await
        .with_context(|| format!("season {}", season.url))?;
    ensure!(
        found.failed_pages.is_empty(),
        "failed pages: {:?}",
        found.failed_pages
    );
    let episode = pick(found.episodes).context("no episodes")?;
    let video = series::resolve(http, &episode.url, &cancel)
        .await
        .with_context(|| format!("episode {}", episode.url))?;
    let response = http
        .client
        .get(video.clone())
        .header(RANGE, "bytes=0-0")
        .send()
        .await?
        .error_for_status()?;
    let kind = response.headers().get(CONTENT_TYPE);
    ensure!(
        kind.is_some_and(|kind| kind.as_bytes().starts_with(b"video/")),
        "{video} is {kind:?}, not a video"
    );
    Ok(format!("{} / {}", season.label, episode.name))
}

#[tokio::test]
#[ignore = "needs the real site"]
async fn random_series_lead_to_a_video() {
    let http = build_client().unwrap();
    let cancel = CancellationToken::new();
    let mut catalog = Vec::new();
    for (kind, name, root) in catalog::SECTIONS {
        match catalog::load_section(&http, kind, root, &cancel).await {
            Ok(series) => catalog.extend(series),
            Err(error) => println!("{name} catalog unavailable: {error:#}"),
        }
    }
    assert!(catalog.len() >= SAMPLE, "only {} series", catalog.len());
    let sample: Vec<_> = (0..SAMPLE)
        .map(|_| {
            let index = pick((0..catalog.len()).collect()).unwrap();
            catalog.swap_remove(index)
        })
        .collect();
    let results = futures::future::join_all(sample.iter().map(|series| walk(&http, series))).await;
    let mut failures = 0;
    for (series, result) in sample.iter().zip(results) {
        match result {
            Ok(episode) => println!("ok    {}: {episode}", series.title),
            Err(error) => {
                failures += 1;
                println!("FAIL  {} ({}): {error:#}", series.title, series.url);
            }
        }
    }
    assert_eq!(failures, 0, "{failures} of {SAMPLE} series failed");
}
