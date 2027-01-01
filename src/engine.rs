mod batch;
mod jobs;

use crate::site::{self, http::Http, Kind, Season, Series};
use batch::Batch;
use eframe::egui;
use jobs::Jobs;
use std::{path::PathBuf, sync::mpsc};
use tokio::{runtime::Handle, sync::mpsc as async_mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Chosen by the UI, so it can show a job before the engine reports on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JobId(pub u64);

pub enum Request {
    LoadCatalog,
    LoadSeasons(Series),
    StartDownload {
        id: JobId,
        seasons: Vec<Season>,
        directory: PathBuf,
    },
    /// Runs the unfinished work of a finished job again.
    RetryFailed(JobId),
    Cancel(JobId),
    /// Forgets a finished job; files on disk stay.
    Remove(JobId),
    Shutdown,
}

pub enum Event {
    // Per section, so the list can show whichever source answers first.
    SectionLoaded {
        kind: Kind,
        series: Vec<Series>,
    },
    SectionFailed {
        kind: Kind,
        reason: String,
    },
    SeasonsLoaded {
        series_url: Url,
        seasons: Vec<Season>,
    },
    SeasonsFailed {
        series_url: Url,
        error: String,
    },
    Job {
        id: JobId,
        event: JobEvent,
    },
}

/// File ids are unique within one job only.
#[derive(Debug)]
pub enum JobEvent {
    Phase(Phase),
    Queued {
        total: usize,
    },
    FileStarted {
        id: usize,
        name: String,
        size: Option<u64>,
    },
    FileProgress {
        id: usize,
        bytes: u64,
    },
    FileDone {
        id: usize,
    },
    FileSkipped {
        id: usize,
    },
    FileFailed {
        id: usize,
        name: String,
        error: String,
    },
    /// Always the last event of a run.
    Finished(JobEnd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Another job is writing to the same directory.
    WaitingForDirectory,
    Discovering,
    Downloading,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEnd {
    Completed,
    Cancelled,
    Crashed,
}

#[derive(Clone)]
struct Sink {
    sender: mpsc::Sender<Event>,
    context: egui::Context,
}
impl Sink {
    fn send(&self, event: Event) {
        if self.sender.send(event).is_ok() {
            self.context.request_repaint();
        }
    }
}

#[derive(Clone)]
struct JobSink {
    id: JobId,
    sink: Sink,
}
impl JobSink {
    fn send(&self, event: JobEvent) {
        self.sink.send(Event::Job { id: self.id, event });
    }
}

pub fn start(
    http: Http,
    runtime: &Handle,
    context: egui::Context,
) -> (async_mpsc::UnboundedSender<Request>, mpsc::Receiver<Event>) {
    let (requests, receiver) = async_mpsc::unbounded_channel();
    let (sender, events) = mpsc::channel();
    runtime.spawn(run(http, receiver, Sink { sender, context }));
    (requests, events)
}

async fn run(http: Http, mut requests: async_mpsc::UnboundedReceiver<Request>, sink: Sink) {
    let mut background = JoinSet::new();
    let mut catalog_cancel = CancellationToken::new();
    let mut seasons_cancel = CancellationToken::new();
    let mut jobs = Jobs::new(http.clone(), sink.clone());
    loop {
        tokio::select! {
            () = jobs.reap(), if jobs.any_running() => {}
            Some(result) = background.join_next(), if !background.is_empty() => {
                if let Err(error) = result { tracing::error!(%error, "background request failed"); }
            }
            request = requests.recv() => {
                let Some(request) = request else { break; };
                match request {
                    Request::LoadCatalog => {
                        catalog_cancel.cancel();
                        catalog_cancel = CancellationToken::new();
                        for (kind, _, root) in site::catalog::SECTIONS {
                            background.spawn(load_section(http.clone(), kind, root, catalog_cancel.clone(), sink.clone()));
                        }
                    }
                    Request::LoadSeasons(series) => {
                        seasons_cancel.cancel();
                        seasons_cancel = CancellationToken::new();
                        let cancel = seasons_cancel.clone();
                        let http = http.clone();
                        let sink = sink.clone();
                        background.spawn(async move {
                            let result = site::series::seasons(&http, &series, &cancel).await;
                            if cancel.is_cancelled() { return; }
                            sink.send(match result {
                                Ok(seasons) => Event::SeasonsLoaded { series_url: series.url, seasons },
                                Err(error) => Event::SeasonsFailed { series_url: series.url, error: format!("{error:#}") },
                            });
                        });
                    }
                    Request::StartDownload { id, seasons, directory } => {
                        jobs.start(id, Batch::new(seasons, directory));
                    }
                    Request::RetryFailed(id) => jobs.retry(id),
                    Request::Cancel(id) => jobs.cancel(id),
                    Request::Remove(id) => jobs.remove(id),
                    Request::Shutdown => break,
                }
            }
        }
    }
    catalog_cancel.cancel();
    seasons_cancel.cancel();
    background.abort_all();
    jobs.shutdown().await;
}

async fn load_section(
    http: Http,
    kind: Kind,
    root: &'static str,
    cancel: CancellationToken,
    sink: Sink,
) {
    let result = site::catalog::load_section(&http, kind, root, &cancel).await;
    if cancel.is_cancelled() {
        return;
    }
    sink.send(match result {
        Ok(series) => Event::SectionLoaded { kind, series },
        Err(error) => {
            tracing::warn!(
                ?kind,
                error = format!("{error:#}"),
                "catalog section unavailable"
            );
            Event::SectionFailed {
                kind,
                reason: site::catalog::short_reason(&error),
            }
        }
    });
}
