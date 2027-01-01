use super::{
    jobs::{ActiveFile, FileState, Job, JobStatus, Tally},
    theme::{self, Palette, SPACE_LG, SPACE_MD, SPACE_SM},
    widgets, App, LocalEvent, Screen,
};
use anime_downloader::engine::{JobEnd, JobId, Phase, Request};
use eframe::egui::{self, vec2, Align, Align2, FontId, Layout, Margin, Rect, RichText, Sense, Ui};
use std::path::PathBuf;

const FILE_ROW_HEIGHT: f32 = 40.0;
const HEADER_ROW_HEIGHT: f32 = 30.0;
const SIZE_WIDTH: f32 = 140.0;
const SPEED_WIDTH: f32 = 90.0;
const BAR_HEIGHT: f32 = 8.0;
const MB: f64 = 1_048_576.0;

/// Column rects of the file table, shared by the header and every row so they
/// stay aligned.
struct Columns {
    name: Rect,
    bar: Rect,
    size: Rect,
    speed: Rect,
}

impl Columns {
    fn new(row: Rect) -> Self {
        let inner = row.shrink2(vec2(SPACE_LG, 0.0));
        let column = |left: f32, right: f32| {
            Rect::from_min_max(
                egui::pos2(left, inner.top()),
                egui::pos2(right, inner.bottom()),
            )
        };
        let speed = column(inner.right() - SPEED_WIDTH, inner.right());
        let size = column(speed.left() - SIZE_WIDTH, speed.left());
        let bar_width = (inner.width() * 0.22).clamp(80.0, 220.0);
        let bar = column(size.left() - SPACE_LG - bar_width, size.left() - SPACE_LG);
        let name = column(inner.left(), bar.left() - SPACE_LG);
        Self {
            name,
            bar,
            size,
            speed,
        }
    }
}

#[derive(Clone, Copy)]
enum JobAction {
    Cancel,
    Retry,
    OpenFolder,
    Remove,
}

impl App {
    /// Keeps downloads in sight and one click away while the user browses.
    pub(super) fn downloads_bar(&mut self, ctx: &egui::Context) {
        if self.jobs.is_empty() {
            return;
        }
        let tally = self
            .jobs
            .iter()
            .map(Job::tally)
            .fold(Tally::default(), Tally::add);
        let running = self.jobs.iter().filter(|job| job.is_running()).count();
        let mut text = match running {
            0 => "No active downloads".to_owned(),
            n => format!("Downloading {n} series"),
        };
        if tally.total > 0 {
            text += &format!(" · {} / {} files", tally.completed(), tally.total);
        }
        if tally.failed > 0 {
            text += &format!(" · {} failed", tally.failed);
        }
        egui::TopBottomPanel::bottom("downloads_bar")
            .frame(theme::header_frame(ctx))
            .show(ctx, |ui| {
                overall_bar(ui, &tally);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::small_button(ui, "View downloads").clicked() {
                            self.screen = Screen::Downloads;
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            if running > 0 {
                                ui.spinner();
                            }
                            ui.add(egui::Label::new(text).truncate());
                        });
                    });
                });
            });
    }

    pub(super) fn downloads_view(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("header")
            .frame(theme::header_frame(ctx))
            .show(ctx, |ui| {
                if widgets::small_button(ui, "Back to catalog").clicked() {
                    self.screen = Screen::Catalog;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Downloads").heading().strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.jobs.iter().any(Job::is_clearable)
                            && widgets::small_button(ui, "Clear finished").clicked()
                        {
                            self.clear_finished();
                        }
                    });
                });
            });
        let mut action = None;
        egui::CentralPanel::default()
            .frame(theme::body_frame(ctx))
            .show(ctx, |ui| {
                if self.jobs.is_empty() {
                    return widgets::status(ui, false, "No downloads.");
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for job in self.jobs.iter().rev() {
                            ui.push_id(job.id, |ui| {
                                if let Some(chosen) = job_section(
                                    ui,
                                    job,
                                    self.opening_folder,
                                    &mut self.pending_link,
                                ) {
                                    action = Some((job.id, chosen));
                                }
                            });
                        }
                    });
            });
        if let Some((id, action)) = action {
            self.act_on_job(ctx, id, action);
        }
    }

    fn act_on_job(&mut self, ctx: &egui::Context, id: JobId, action: JobAction) {
        let Some(job) = self.job_mut(id) else {
            return;
        };
        match action {
            JobAction::Cancel => {
                job.status = JobStatus::Cancelling;
                self.send(Request::Cancel(id));
            }
            JobAction::Retry => {
                job.restart();
                self.send(Request::RetryFailed(id));
            }
            JobAction::OpenFolder => {
                let directory = job.directory.clone();
                self.open_folder(ctx, directory);
            }
            JobAction::Remove => {
                self.jobs.retain(|job| job.id != id);
                self.send(Request::Remove(id));
            }
        }
    }

    fn clear_finished(&mut self) {
        let (cleared, kept) = std::mem::take(&mut self.jobs)
            .into_iter()
            .partition(Job::is_clearable);
        self.jobs = kept;
        for job in cleared {
            self.send(Request::Remove(job.id));
        }
    }

    fn open_folder(&mut self, ctx: &egui::Context, folder: PathBuf) {
        self.opening_folder = true;
        let sender = self.local_sender.clone();
        let context = ctx.clone();
        if let Some(runtime) = &self.runtime {
            runtime.spawn_blocking(move || {
                let result = opener::open(&folder)
                    .map_err(|error| format!("Open {}: {error}", folder.display()));
                let _ = sender.send(LocalEvent::OpenResult(result));
                context.request_repaint();
            });
        }
    }
}

fn overall_bar(ui: &mut Ui, tally: &Tally) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR_HEIGHT), Sense::hover());
    widgets::progress_bar(ui, rect, tally.fraction());
}

fn status_text(status: JobStatus, tally: &Tally) -> String {
    match status {
        JobStatus::Running(Phase::WaitingForDirectory) => {
            "Waiting for another download to the same folder…".into()
        }
        JobStatus::Running(Phase::Discovering) => "Discovering episodes…".into(),
        JobStatus::Running(Phase::Downloading) if tally.active == 0 => {
            "Waiting for a download to start…".into()
        }
        JobStatus::Running(Phase::Downloading) => "Downloading".into(),
        JobStatus::Cancelling => "Cancelling…".into(),
        JobStatus::Finished(JobEnd::Cancelled) => {
            "Cancelled. Partial files are kept for resuming.".into()
        }
        JobStatus::Finished(JobEnd::Crashed) => {
            "Stopped by an internal error. Resume to continue.".into()
        }
        JobStatus::Finished(JobEnd::Completed) => format!(
            "Finished · Downloaded {} · Skipped {} · Failed {}",
            tally.done, tally.skipped, tally.failed
        ),
    }
}

fn job_section(
    ui: &mut Ui,
    job: &Job,
    opening_folder: bool,
    pending_link: &mut Option<String>,
) -> Option<JobAction> {
    let tally = job.tally();
    let mut action = None;
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                action = job_buttons(ui, job.status, tally.failed, opening_folder);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    widgets::badge(ui, job.series.kind);
                    ui.add(
                        egui::Label::new(RichText::new(&job.series.title).size(18.0).strong())
                            .truncate(),
                    );
                });
            });
        });
        ui.horizontal(|ui| {
            widgets::site_link(ui, "Series page", job.series.url.as_str(), pending_link);
            let folder = format!("Saving to {}", job.directory.display());
            ui.add(egui::Label::new(RichText::new(folder).weak()).truncate());
        });
        overall_bar(ui, &tally);
        ui.horizontal(|ui| {
            if job.is_running() {
                ui.spinner();
            }
            ui.label(status_text(job.status, &tally));
            if tally.total > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(format!("{} / {}", tally.completed(), tally.total));
                });
            }
        });
    });
    if tally.active > 0 {
        table_header(ui);
        for file in job.files.values() {
            if let FileState::Active(file) = file {
                active_row(ui, file);
            }
        }
    }
    if tally.failed > 0 {
        padded(ui, |ui| failure_rows(ui, job, tally.failed));
    }
    let line = ui.visuals().widgets.inactive.bg_stroke;
    let bottom = ui.cursor().top();
    ui.painter().hline(ui.max_rect().x_range(), bottom, line);
    ui.add_space(SPACE_SM);
    action
}

fn job_buttons(
    ui: &mut Ui,
    status: JobStatus,
    failed: usize,
    opening_folder: bool,
) -> Option<JobAction> {
    let mut action = None;
    let mut button = |ui: &mut Ui, enabled: bool, text: &str, chosen: JobAction| {
        ui.add_enabled_ui(enabled, |ui| {
            if widgets::small_button(ui, text).clicked() {
                action = Some(chosen);
            }
        });
    };
    let JobStatus::Finished(end) = status else {
        let cancellable = matches!(status, JobStatus::Running(_));
        button(ui, cancellable, "Cancel", JobAction::Cancel);
        return action;
    };
    button(ui, true, "Remove", JobAction::Remove);
    button(ui, !opening_folder, "Open folder", JobAction::OpenFolder);
    if end != JobEnd::Completed {
        button(ui, true, "Resume", JobAction::Retry);
    } else if failed > 0 {
        button(ui, true, "Retry failed", JobAction::Retry);
    }
    action
}

/// Inset to the screen padding; file rows span the full width and pad themselves.
fn padded(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .inner_margin(Margin::symmetric(SPACE_LG as i8, SPACE_MD as i8))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = SPACE_SM;
            ui.set_width(ui.available_width());
            add(ui);
        });
}

fn table_header(ui: &mut Ui) {
    let (rect, _) = widgets::row(ui, HEADER_ROW_HEIGHT, Sense::hover());
    let columns = Columns::new(rect);
    let muted = Palette::of(ui.visuals()).muted;
    let font = FontId::proportional(13.0);
    for (text, x, align) in [
        ("File", columns.name.left(), Align2::LEFT_CENTER),
        ("Progress", columns.bar.left(), Align2::LEFT_CENTER),
        ("Size", columns.size.right(), Align2::RIGHT_CENTER),
        ("Speed", columns.speed.right(), Align2::RIGHT_CENTER),
    ] {
        ui.painter().text(
            egui::pos2(x, rect.center().y),
            align,
            text,
            font.clone(),
            muted,
        );
    }
}

fn active_row(ui: &mut Ui, file: &ActiveFile) {
    let (rect, _) = widgets::row(ui, FILE_ROW_HEIGHT, Sense::hover());
    let columns = Columns::new(rect);
    let fg = Palette::of(ui.visuals()).fg;
    let name = widgets::truncated(ui, &file.name, columns.name.width());
    let name_pos = egui::pos2(columns.name.left(), rect.center().y - name.size().y / 2.0);
    ui.painter().galley(name_pos, name, fg);
    let fraction = file
        .size
        .filter(|size| *size > 0)
        .map(|size| file.bytes as f32 / size as f32)
        .unwrap_or(0.0);
    let bar = Rect::from_center_size(columns.bar.center(), vec2(columns.bar.width(), BAR_HEIGHT));
    widgets::progress_bar(ui, bar, fraction);
    let total = file
        .size
        .map(|size| format!("{:.1}", size as f64 / MB))
        .unwrap_or_else(|| "?".into());
    let mono = FontId::monospace(14.0);
    widgets::paint_text_right(
        ui,
        columns.size.right_center(),
        &format!("{:.1} / {total} MB", file.bytes as f64 / MB),
        mono.clone(),
        false,
    );
    widgets::paint_text_right(
        ui,
        columns.speed.right_center(),
        &format!("{:.1} MB/s", file.speed() / MB),
        mono,
        true,
    );
}

/// Failures stay visible instead of collapsed: they need the owner's decision
/// (retry or check the site), so hiding them would hide the outcome.
fn failure_rows(ui: &mut Ui, job: &Job, count: usize) {
    ui.label(RichText::new(format!("Failed ({count})")).strong());
    for file in job.files.values() {
        if let FileState::Failed { name, error } = file {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add(egui::Label::new(name).truncate());
                ui.label(RichText::new(error).weak().small());
            });
        }
    }
}
