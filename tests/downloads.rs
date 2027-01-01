use anime_downloader::{
    engine::{self, Event, JobEnd, JobEvent, JobId, Phase, Request},
    site::{http::build_client, Season},
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::Receiver,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{mpsc::UnboundedSender, watch},
};
use url::Url;

const VIDEO: &str = "first half, second half";
const HALF: usize = VIDEO.len() / 2;

/// A loopback site with one episode per series. Every video stops halfway until
/// the gate opens, which holds its job in the downloading phase.
struct Site {
    root: Url,
    gate: watch::Sender<bool>,
}

impl Site {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let (gate, open) = watch::channel(false);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(respond(stream, open.clone()));
            }
        });
        Self { root, gate }
    }

    fn season(&self, series: &str) -> Season {
        Season {
            label: series.into(),
            number: None,
            url: self.root.join(&format!("{series}/")).unwrap(),
        }
    }
}

async fn respond(mut stream: TcpStream, mut open: watch::Receiver<bool>) -> std::io::Result<()> {
    let (reader, mut writer) = stream.split();
    let mut lines = BufReader::new(reader).lines();
    let request = lines.next_line().await?.unwrap_or_default();
    while lines
        .next_line()
        .await?
        .is_some_and(|line| !line.is_empty())
    {}
    let path = request.split(' ').nth(1).unwrap_or_default();
    let body = if path.ends_with(".mp4") {
        VIDEO
    } else if path.ends_with(".mp4.php") {
        r#"<a download href="01.mp4">Download</a>"#
    } else {
        r#"<div class="directory-list"><a class="directory-item" href="01.mp4.php">01</a></div>"#
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(&body.as_bytes()[..HALF]).await?;
    if body == VIDEO {
        let _ = open.wait_for(|open| *open).await;
    }
    writer.write_all(&body.as_bytes()[HALF..]).await
}

struct Engine {
    requests: UnboundedSender<Request>,
    events: Receiver<Event>,
}

impl Engine {
    fn start() -> Self {
        let runtime = tokio::runtime::Handle::current();
        let (requests, events) =
            engine::start(build_client().unwrap(), &runtime, Default::default());
        Self { requests, events }
    }

    fn send(&self, request: Request) {
        self.requests.send(request).ok().unwrap();
    }

    fn next(&self) -> (JobId, JobEvent) {
        match self.events.recv_timeout(Duration::from_secs(10)).unwrap() {
            Event::Job { id, event } => (id, event),
            _ => panic!("only job events are expected"),
        }
    }

    fn wait_for_start(&self, id: JobId) {
        while !matches!(self.next(), (job, JobEvent::FileStarted { .. }) if job == id) {}
    }

    fn wait_for_end(&self, id: JobId) -> JobEnd {
        loop {
            if let (job, JobEvent::Finished(end)) = self.next() {
                assert_eq!(job, id);
                return end;
            }
        }
    }
}

fn empty_folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&folder);
    folder
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_one_of_two_running_jobs_spares_the_other_and_can_be_resumed() {
    let site = Site::start().await;
    let folder = empty_folder("concurrent-jobs");
    let engine = Engine::start();
    let (first, second) = (JobId(1), JobId(2));
    for (id, series) in [(first, "first"), (second, "second")] {
        engine.send(Request::StartDownload {
            id,
            seasons: vec![site.season(series)],
            directory: folder.join(series),
        });
        engine.wait_for_start(id);
    }

    engine.send(Request::Cancel(first));
    assert_eq!(engine.wait_for_end(first), JobEnd::Cancelled);
    assert!(folder.join("first/01.mp4.part").exists());
    site.gate.send(true).unwrap();
    assert_eq!(engine.wait_for_end(second), JobEnd::Completed);
    engine.send(Request::RetryFailed(first));
    assert_eq!(engine.wait_for_end(first), JobEnd::Completed);

    for series in ["first", "second"] {
        let video = std::fs::read_to_string(folder.join(series).join("01.mp4")).unwrap();
        assert_eq!(video, VIDEO);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn jobs_in_one_directory_run_one_after_the_other() {
    let site = Site::start().await;
    let folder = empty_folder("shared-directory");
    let engine = Engine::start();
    let (first, second) = (JobId(1), JobId(2));
    let start = |id, directory: &str| {
        engine.send(Request::StartDownload {
            id,
            seasons: vec![site.season("series")],
            directory: folder.join(directory),
        });
    };
    start(first, "Series");
    engine.wait_for_start(first);

    start(second, "series");
    while !matches!(
        engine.next(),
        (JobId(2), JobEvent::Phase(Phase::WaitingForDirectory))
    ) {}
    site.gate.send(true).unwrap();
    loop {
        match engine.next() {
            (JobId(1), JobEvent::Finished(end)) => {
                assert_eq!(end, JobEnd::Completed);
                break;
            }
            (id, event) => assert!(
                id == first || matches!(event, JobEvent::Phase(Phase::Discovering)),
                "{event:?}"
            ),
        }
    }
    assert_eq!(engine.wait_for_end(second), JobEnd::Completed);
}
