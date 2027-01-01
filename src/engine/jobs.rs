use super::{batch::Batch, Event, JobEnd, JobEvent, JobId, JobSink, Sink};
use crate::site::http::Http;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Weak},
};
use tokio::{sync::Mutex, task::JoinSet};
use tokio_util::sync::CancellationToken;

enum JobState {
    Running(CancellationToken),
    /// Keeps the unfinished work for a retry.
    Finished(Batch),
}

/// Every download job the user has not removed.
pub(super) struct Jobs {
    http: Http,
    sink: Sink,
    states: HashMap<JobId, JobState>,
    tasks: JoinSet<(JobId, Batch, JobEnd)>,
    /// Jobs in one directory could write the same `.part` file, so each
    /// directory has a lock. Running jobs own the locks; the map only finds them.
    directories: HashMap<String, Weak<Mutex<()>>>,
    shutdown: CancellationToken,
}

impl Jobs {
    pub(super) fn new(http: Http, sink: Sink) -> Self {
        Self {
            http,
            sink,
            states: HashMap::new(),
            tasks: JoinSet::new(),
            directories: HashMap::new(),
            shutdown: CancellationToken::new(),
        }
    }

    pub(super) fn start(&mut self, id: JobId, mut batch: Batch) {
        let cancel = self.shutdown.child_token();
        self.states.insert(id, JobState::Running(cancel.clone()));
        let lock = self.directory_lock(batch.directory());
        let http = self.http.clone();
        let sink = JobSink {
            id,
            sink: self.sink.clone(),
        };
        self.tasks.spawn(async move {
            let end = batch.run(&http, &lock, &cancel, &sink).await;
            (id, batch, end)
        });
    }

    pub(super) fn retry(&mut self, id: JobId) {
        match self.states.remove(&id) {
            Some(JobState::Finished(batch)) => self.start(id, batch),
            Some(running) => {
                self.states.insert(id, running);
            }
            None => {}
        }
    }

    pub(super) fn cancel(&self, id: JobId) {
        if let Some(JobState::Running(cancel)) = self.states.get(&id) {
            cancel.cancel();
        }
    }

    pub(super) fn remove(&mut self, id: JobId) {
        if let Some(JobState::Finished(_)) = self.states.get(&id) {
            self.states.remove(&id);
        }
    }

    pub(super) fn any_running(&self) -> bool {
        !self.tasks.is_empty()
    }

    /// Waits for the next job to end and keeps its unfinished work. The batch is
    /// stored before the UI hears of the end, so a retry always finds it.
    pub(super) async fn reap(&mut self) {
        match self.tasks.join_next().await {
            Some(Ok((id, batch, end))) => {
                self.states.insert(id, JobState::Finished(batch));
                self.sink.send(Event::Job {
                    id,
                    event: JobEvent::Finished(end),
                });
            }
            Some(Err(error)) => tracing::error!(%error, "download task failed"),
            None => {}
        }
    }

    pub(super) async fn shutdown(mut self) {
        self.shutdown.cancel();
        while self.tasks.join_next().await.is_some() {}
    }

    /// Ignores case, because the default Windows and macOS file systems do.
    fn directory_lock(&mut self, directory: &Path) -> Arc<Mutex<()>> {
        self.directories.retain(|_, lock| lock.strong_count() > 0);
        let key = directory.to_string_lossy().to_lowercase();
        if let Some(lock) = self.directories.get(&key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        self.directories.insert(key, Arc::downgrade(&lock));
        lock
    }
}
