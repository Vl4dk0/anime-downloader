use super::{JobEnd, JobEvent, JobSink, Phase};
use crate::{
    download::{self, Outcome, Progress},
    site::{self, html::Entry, http::Http, Season},
};
use anyhow::Context;
use futures::{stream, FutureExt, StreamExt};
use std::{
    collections::{HashMap, HashSet},
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Clone)]
enum WorkKind {
    Listing(Url),
    Episode(Entry),
}
#[derive(Clone)]
struct Work {
    id: usize,
    name: String,
    kind: WorkKind,
}

/// The work of one job. `pending` owns every unfinished item, so stopping at any
/// stage keeps it for a retry.
pub(super) struct Batch {
    directory: PathBuf,
    pending: Vec<Work>,
    next_id: usize,
    seen: HashSet<Url>,
    destinations: HashMap<String, Url>,
}
impl Batch {
    pub(super) fn new(seasons: Vec<Season>, directory: PathBuf) -> Self {
        let pending: Vec<_> = seasons
            .into_iter()
            .enumerate()
            .map(|(id, season)| Work {
                id,
                name: season.label,
                kind: WorkKind::Listing(season.url),
            })
            .collect();
        Self {
            directory,
            next_id: pending.len(),
            pending,
            seen: HashSet::new(),
            destinations: HashMap::new(),
        }
    }

    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    fn work(&mut self, name: String, kind: WorkKind) -> Work {
        let work = Work {
            id: self.next_id,
            name,
            kind,
        };
        self.next_id += 1;
        work
    }

    /// Dropping the work on cancellation also frees its directory lock and
    /// download permits. A panic is caught here to keep the batch retryable.
    pub(super) async fn run(
        &mut self,
        http: &Http,
        directory_lock: &Mutex<()>,
        cancel: &CancellationToken,
        sink: &JobSink,
    ) -> JobEnd {
        let work = async {
            let _writing = match directory_lock.try_lock() {
                Ok(guard) => guard,
                Err(_) => {
                    sink.send(JobEvent::Phase(Phase::WaitingForDirectory));
                    directory_lock.lock().await
                }
            };
            process_batch(http, self, cancel, sink).await
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => JobEnd::Cancelled,
            result = AssertUnwindSafe(work).catch_unwind() => result.unwrap_or(JobEnd::Crashed),
        }
    }
}

async fn process_batch(
    http: &Http,
    batch: &mut Batch,
    cancel: &CancellationToken,
    sink: &JobSink,
) -> JobEnd {
    sink.send(JobEvent::Phase(Phase::Discovering));
    let directory = batch.directory.clone();
    if let Err(error) = tokio::fs::create_dir_all(&directory)
        .await
        .with_context(|| format!("create {}", directory.display()))
    {
        sink.send(JobEvent::Queued {
            total: batch.pending.len(),
        });
        for work in &batch.pending {
            fail(sink, work, format!("{error:#}"));
        }
        return JobEnd::Completed;
    }
    let (listings, mut episodes): (Vec<_>, Vec<_>) = batch
        .pending
        .clone()
        .into_iter()
        .partition(|work| matches!(work.kind, WorkKind::Listing(_)));
    let mut discovery = stream::iter(listings.into_iter().map(|work| async move {
        let result = match &work.kind {
            WorkKind::Listing(url) => site::series::episodes(http, url, cancel).await,
            WorkKind::Episode(_) => Err(anyhow::anyhow!("expected a listing task")),
        };
        (work, result)
    }))
    .buffer_unordered(site::DISCOVERY_CONCURRENCY);
    let mut listing_failures = Vec::new();
    while let Some((work, result)) = discovery.next().await {
        if cancel.is_cancelled() {
            return JobEnd::Cancelled;
        }
        match result {
            Ok(found) => {
                batch.pending.retain(|pending| pending.id != work.id);
                for episode in found.episodes {
                    if batch.seen.insert(episode.url.clone()) {
                        let work = batch.work(episode.name.clone(), WorkKind::Episode(episode));
                        batch.pending.push(work.clone());
                        episodes.push(work);
                    }
                }
                for (url, error) in found.failed_pages {
                    let work = batch.work(format!("Listing: {url}"), WorkKind::Listing(url));
                    batch.pending.push(work.clone());
                    listing_failures.push((work, error));
                }
            }
            Err(error) => {
                listing_failures.push((work, format!("{error:#}")));
            }
        }
    }
    sink.send(JobEvent::Queued {
        total: batch.pending.len(),
    });
    for (work, error) in listing_failures {
        fail(sink, &work, error);
    }
    let mut resolved = stream::iter(episodes.into_iter().map(|work| async move {
        let result = match &work.kind {
            WorkKind::Episode(entry) => site::series::resolve(http, &entry.url, cancel).await,
            WorkKind::Listing(_) => Err(anyhow::anyhow!("expected an episode task")),
        };
        (work, result)
    }))
    .buffer_unordered(site::DISCOVERY_CONCURRENCY);
    let mut downloads = Vec::new();
    let mut scheduled = HashSet::new();
    while let Some((work, result)) = resolved.next().await {
        if cancel.is_cancelled() {
            return JobEnd::Cancelled;
        }
        let result = result.and_then(|url| {
            let raw = url.path_segments().and_then(|mut parts| parts.next_back()).context("video URL has no filename")?;
            let name = download::safe_name(raw)?;
            let key = name.to_ascii_lowercase();
            let dest = directory.join(name);
            if let Some(previous) = batch.destinations.get(&key) {
                anyhow::ensure!(previous == &url, "different videos share filename {}; cannot store both in the flat output folder", dest.display());
            }
            // One pending transfer remains responsible for retries of a shared video.
            if !scheduled.insert(key.clone()) {
                return Ok(None);
            }
            batch.destinations.insert(key, url.clone());
            Ok(Some((url, dest)))
        });
        match result {
            Ok(Some((url, dest))) => downloads.push((work, url, dest)),
            Ok(None) => {
                sink.send(JobEvent::FileSkipped { id: work.id });
                batch.pending.retain(|pending| pending.id != work.id);
            }
            Err(error) => {
                fail(sink, &work, format!("{error:#}"));
            }
        }
    }
    sink.send(JobEvent::Phase(Phase::Downloading));
    let mut transfers =
        stream::iter(downloads.into_iter().map(|(work, url, dest)| async move {
            let name = dest
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| work.name.clone());
            let result =
                async {
                    let _permit = http
                        .downloads
                        .acquire()
                        .await
                        .context("acquire download slot")?;
                    download::download(&http.client, &url, &dest, cancel, |progress| match progress
                    {
                        Progress::Started { size, bytes } => {
                            sink.send(JobEvent::FileStarted {
                                id: work.id,
                                name: name.clone(),
                                size,
                            });
                            sink.send(JobEvent::FileProgress { id: work.id, bytes });
                        }
                        Progress::Bytes(bytes) => {
                            sink.send(JobEvent::FileProgress { id: work.id, bytes })
                        }
                    })
                    .await
                }
                .await;
            (work, result)
        }))
        .buffer_unordered(site::DOWNLOAD_CONCURRENCY);
    while let Some((work, result)) = transfers.next().await {
        if cancel.is_cancelled() {
            return JobEnd::Cancelled;
        }
        match result {
            Ok(outcome) => {
                match outcome {
                    Outcome::Downloaded => sink.send(JobEvent::FileDone { id: work.id }),
                    Outcome::Skipped => sink.send(JobEvent::FileSkipped { id: work.id }),
                    Outcome::Cancelled => return JobEnd::Cancelled,
                }
                batch.pending.retain(|pending| pending.id != work.id);
            }
            Err(error) => {
                fail(sink, &work, format!("{error:#}"));
            }
        }
    }
    JobEnd::Completed
}

fn fail(sink: &JobSink, work: &Work, error: String) {
    sink.send(JobEvent::FileFailed {
        id: work.id,
        name: work.name.clone(),
        error,
    });
}
