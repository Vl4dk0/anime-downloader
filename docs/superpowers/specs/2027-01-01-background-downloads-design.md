# Background downloads — Design Spec

Date: 2027-01-01
Extends: `2026-10-12-gui-app-design.md`

## Goal

Starting a download must not hold the user on a progress screen. They keep
browsing and can download several series at the same time.

## Video page parsing

The site's file page names its button `a.video-dl-btn.primary`; the former
`a.download-btn` is gone. Both are `<a download href="….mp4">`. Select on that
meaning (`a[download][href$=".mp4"]`), not on a styling class.

## Approaches

| Approach | Trade-off |
|---|---|
| Independent concurrent jobs, shared download limit (chosen) | Every series progresses; total load on the site stays fixed |
| Queue, one series at a time | Simpler, but not "different anime at once" |
| Independent jobs, each with its own limit | Load on the site grows with each job |

## Engine

- The UI assigns each job a `JobId`. `StartDownload`, `RetryFailed`, `Cancel` and
  all job/file events carry it. File ids stay unique within a job.
- `Remove` drops a finished job's retained batch. `Shutdown` cancels everything
  when the app closes.
- Any number of jobs run together. One FIFO semaphore with
  `DOWNLOAD_CONCURRENCY` (4) permits is shared by all transfers, so jobs take turns
  fairly. A file counts as started only after it gets a permit.
- Jobs that write to the same series directory never overlap, because they could
  write the same `.part` file. A later one waits for the earlier one, compares paths
  case-insensitively, holds no download permit while waiting, and can be cancelled.
- Cancelling a job must not block the request loop or affect other jobs.
- A panicked job ends as finished with a visible error; it never stays "running".

## UI

- Download starts the job and returns to the catalog, with search text kept.
- While any job exists, the catalog and series screens show a bottom bar: how many
  series are downloading, files done / total, a progress bar, failures if any, and
  a "View downloads" button.
- The downloads screen lists every job, newest first: badge, title, status, overall
  progress, active files, failures with their reasons. Each job has its own
  Cancel, or Resume / Retry failed, Open folder and Remove once finished.
  "Clear finished" removes finished jobs that have no failures and were not
  cancelled. "Back to catalog" is always available.
- A job waiting for its directory says so.

## Out of scope

Remembering jobs between app launches, pausing, reordering, speed limits.
