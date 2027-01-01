use anime_downloader::{
    engine::{JobEnd, JobEvent, JobId, Phase},
    site::Series,
};
use std::{collections::BTreeMap, path::PathBuf, time::Instant};

/// What the screens show of one download job, built from its engine events.
pub(super) struct Job {
    pub id: JobId,
    pub series: Series,
    pub directory: PathBuf,
    pub status: JobStatus,
    /// Zero until discovery has counted the files.
    pub total: usize,
    pub files: BTreeMap<usize, FileState>,
}

#[derive(Clone, Copy)]
pub(super) enum JobStatus {
    Running(Phase),
    Cancelling,
    Finished(JobEnd),
}

pub(super) enum FileState {
    Active(ActiveFile),
    Done,
    Skipped,
    Failed { name: String, error: String },
}

pub(super) struct ActiveFile {
    pub name: String,
    pub size: Option<u64>,
    pub bytes: u64,
    sampled_bytes: u64,
    sampled_at: Instant,
    speed: f64,
}

#[derive(Default)]
pub(super) struct Tally {
    pub total: usize,
    pub active: usize,
    pub done: usize,
    pub skipped: usize,
    pub failed: usize,
}

impl Job {
    pub fn new(id: JobId, series: Series, directory: PathBuf) -> Self {
        Self {
            id,
            series,
            directory,
            status: JobStatus::Running(Phase::Discovering),
            total: 0,
            files: BTreeMap::new(),
        }
    }

    /// A retry reports on its remaining files only.
    pub fn restart(&mut self) {
        self.status = JobStatus::Running(Phase::Discovering);
        self.total = 0;
        self.files.clear();
    }

    pub fn is_running(&self) -> bool {
        !matches!(self.status, JobStatus::Finished(_))
    }

    /// Nothing is left that the user could resume or needs to read.
    pub fn is_clearable(&self) -> bool {
        matches!(self.status, JobStatus::Finished(JobEnd::Completed)) && self.tally().failed == 0
    }

    pub fn tally(&self) -> Tally {
        let mut tally = Tally {
            total: self.total,
            ..Tally::default()
        };
        for file in self.files.values() {
            match file {
                FileState::Active(_) => tally.active += 1,
                FileState::Done => tally.done += 1,
                FileState::Skipped => tally.skipped += 1,
                FileState::Failed { .. } => tally.failed += 1,
            }
        }
        tally
    }

    pub fn apply(&mut self, event: JobEvent) {
        match event {
            JobEvent::Phase(phase) => {
                if let JobStatus::Running(current) = &mut self.status {
                    *current = phase;
                }
            }
            JobEvent::Queued { total } => self.total = total,
            JobEvent::FileStarted { id, name, size } => {
                self.files
                    .insert(id, FileState::Active(ActiveFile::new(name, size)));
            }
            JobEvent::FileProgress { id, bytes } => {
                if let Some(FileState::Active(file)) = self.files.get_mut(&id) {
                    file.advance(bytes);
                }
            }
            JobEvent::FileDone { id } => {
                self.files.insert(id, FileState::Done);
            }
            JobEvent::FileSkipped { id } => {
                self.files.insert(id, FileState::Skipped);
            }
            JobEvent::FileFailed { id, name, error } => {
                self.files.insert(id, FileState::Failed { name, error });
            }
            JobEvent::Finished(end) => {
                self.files
                    .retain(|_, file| !matches!(file, FileState::Active(_)));
                self.status = JobStatus::Finished(end);
            }
        }
    }
}

impl ActiveFile {
    fn new(name: String, size: Option<u64>) -> Self {
        Self {
            name,
            size,
            bytes: 0,
            sampled_bytes: 0,
            sampled_at: Instant::now(),
            speed: 0.0,
        }
    }

    fn advance(&mut self, bytes: u64) {
        let elapsed = self.sampled_at.elapsed().as_secs_f64();
        if self.bytes == 0 || bytes < self.sampled_bytes {
            self.sampled_bytes = bytes;
            self.sampled_at = Instant::now();
            self.speed = 0.0;
        } else if elapsed >= 0.3 {
            self.speed = bytes.saturating_sub(self.sampled_bytes) as f64 / elapsed;
            self.sampled_bytes = bytes;
            self.sampled_at = Instant::now();
        }
        self.bytes = bytes;
    }

    /// Bytes per second; a stalled transfer reads as zero.
    pub fn speed(&self) -> f64 {
        if self.sampled_at.elapsed().as_secs() > 3 {
            0.0
        } else {
            self.speed
        }
    }
}

impl Tally {
    pub fn add(self, other: Self) -> Self {
        Self {
            total: self.total + other.total,
            active: self.active + other.active,
            done: self.done + other.done,
            skipped: self.skipped + other.skipped,
            failed: self.failed + other.failed,
        }
    }

    pub fn completed(&self) -> usize {
        self.done + self.skipped + self.failed
    }

    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        self.completed() as f32 / self.total as f32
    }
}
