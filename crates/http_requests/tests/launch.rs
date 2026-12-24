//! What a run button sends, and when it stops.

use http_requests::{CancellationToken, ErrorKind, Globals, History, Launch, Progress, Source};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers each connection with `ok`, returning the request lines, until dropped.
async fn serve() -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = vec![0; 4096];
            let read = socket.read(&mut buffer).await.unwrap();
            let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
            sender
                .send(head.lines().next().unwrap_or_default().to_owned())
                .unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        }
    });
    (url, receiver)
}

async fn launch(
    folder: &Path,
    text: &str,
    index: Option<u32>,
    environment: Option<&str>,
    cancel: &CancellationToken,
    on_progress: impl FnMut(&Progress),
) -> (http_requests::Result<()>, Vec<Progress>) {
    launch_with(
        folder,
        text,
        index,
        environment,
        &Globals::default(),
        cancel,
        on_progress,
    )
    .await
}

async fn launch_with(
    folder: &Path,
    text: &str,
    index: Option<u32>,
    environment: Option<&str>,
    globals: &Globals,
    cancel: &CancellationToken,
    mut on_progress: impl FnMut(&Progress),
) -> (http_requests::Result<()>, Vec<Progress>) {
    let file = folder.join("requests.http");
    std::fs::write(&file, text).unwrap();
    let mut progress = Vec::new();
    let result = Launch {
        client: &http_requests::client::build(None, "test").unwrap(),
        source: Source {
            file: Some(file),
            root: Some(folder.to_path_buf()),
            text: text.to_owned(),
        },
        index,
        environment: environment.map(str::to_owned),
        history: Some(Arc::new(History::new(folder.join("history")))),
        globals: globals.clone(),
        cancel,
    }
    .run(|item| {
        on_progress(&item);
        progress.push(item);
    })
    .await;
    (result, progress)
}

#[tokio::test]
async fn all_requests_of_a_file_are_sent_in_order() {
    let folder = tempfile::tempdir().unwrap();
    let (url, mut seen) = serve().await;
    std::fs::write(
        folder.path().join("other.http"),
        format!("GET {url}/other/{{{{name}}}}\n"),
    )
    .unwrap();
    std::fs::write(
        folder.path().join("http-client.env.json"),
        r#"{"dev": {"name": "ada"}}"#,
    )
    .unwrap();
    let text = format!(
        "GET {url}/one\n###\nGET http://127.0.0.1:1/refused\n###\nrun ./other.http\n###\nGET {url}/last\n"
    );
    let cancel = CancellationToken::new();
    let (result, progress) = launch(folder.path(), &text, None, Some("dev"), &cancel, |_| {}).await;
    result.unwrap();
    for path in ["/one", "/other/ada", "/last"] {
        assert_eq!(seen.try_recv().unwrap(), format!("GET {path} HTTP/1.1"));
    }
    let finished: Vec<_> = progress
        .iter()
        .filter_map(|item| match item {
            Progress::Finished { exchange, saved } => {
                assert!(saved.as_ref().unwrap().is_ok());
                Some(exchange.entry.status)
            }
            Progress::Sending { .. } => None,
        })
        .collect();
    assert_eq!(finished, [Some(200), None, Some(200), Some(200)]);
    let history = History::new(folder.path().join("history"));
    assert_eq!(history.list().unwrap().len(), 4);
}

#[tokio::test]
async fn a_request_that_cannot_be_prepared_stops_the_ones_after_it() {
    let folder = tempfile::tempdir().unwrap();
    let (url, mut seen) = serve().await;
    let text = format!("GET {url}/one\n###\nGET {url}/{{{{missing}}}}\n###\nGET {url}/three\n");
    let cancel = CancellationToken::new();
    let (result, _) = launch(folder.path(), &text, None, Some("gone"), &cancel, |_| {}).await;
    let message = result.unwrap_err().message;
    assert!(message.contains("missing"), "{message}");
    assert_eq!(seen.recv().await.unwrap(), "GET /one HTTP/1.1");
    assert!(seen.try_recv().is_err());
}

#[tokio::test]
async fn only_the_chosen_request_is_sent() {
    let folder = tempfile::tempdir().unwrap();
    let (url, mut seen) = serve().await;
    let text = format!("GET {url}/one\n###\nGET {url}/two\n");
    let cancel = CancellationToken::new();
    let (result, _) = launch(folder.path(), &text, Some(1), None, &cancel, |_| {}).await;
    result.unwrap();
    assert_eq!(seen.recv().await.unwrap(), "GET /two HTTP/1.1");
    assert!(seen.try_recv().is_err());
    let (result, _) = launch(folder.path(), &text, Some(2), None, &cancel, |_| {}).await;
    assert_eq!(result.unwrap_err().kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn stopping_ends_the_request_and_sends_nothing_further() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let folder = tempfile::tempdir().unwrap();
    let text = format!("GET {url}/one\n###\nGET {url}/two\n");
    let cancel = CancellationToken::new();
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0; 4096];
        assert!(socket.read(&mut buffer).await.unwrap() > 0);
        cancel.cancel();
        // The client closes the connection of the request that was stopped.
        assert_eq!(socket.read(&mut buffer).await.unwrap(), 0);
        let next = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
        assert!(next.is_err(), "another request was sent");
    };
    let ((result, _), ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            launch(folder.path(), &text, None, None, &cancel, |_| {}),
            server
        )
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled);
    assert!(!folder.path().join("history").exists());
}

#[tokio::test]
async fn a_value_from_a_response_is_used_by_the_next_request_and_not_saved() {
    let folder = tempfile::tempdir().unwrap();
    let (url, mut seen) = serve().await;
    let text = format!(
        "< {{% client.log(\"sending\"); %}}\nGET {url}/login\n\n> {{%\nclient.global.set(\"token\", \"token-\" + response.body);\nclient.log(client.global.get(\"token\"));\n%}}\n###\nGET {url}/{{{{token}}}}\n"
    );
    let cancel = CancellationToken::new();
    let globals = Globals::default();
    let (result, progress) =
        launch_with(folder.path(), &text, None, None, &globals, &cancel, |_| {}).await;
    result.unwrap();
    assert_eq!(seen.recv().await.unwrap(), "GET /login HTTP/1.1");
    assert_eq!(seen.recv().await.unwrap(), "GET /token-ok HTTP/1.1");
    let Some(Progress::Finished { exchange, .. }) = progress.get(1) else {
        panic!("{progress:?}");
    };
    assert_eq!(exchange.script.as_ref().unwrap().logs, ["token-ok"]);
    for file in std::fs::read_dir(folder.path().join("history")).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains("token-ok"), "{text}");
    }

    let (result, _) = launch_with(
        folder.path(),
        &text,
        Some(1),
        None,
        &globals,
        &cancel,
        |_| {},
    )
    .await;
    result.unwrap();
    assert_eq!(seen.recv().await.unwrap(), "GET /token-ok HTTP/1.1");
}

#[tokio::test]
async fn a_failed_pre_request_script_leaves_no_history_and_no_globals() {
    let folder = tempfile::tempdir().unwrap();
    let (url, mut seen) = serve().await;
    let text = format!(
        "< {{% client.global.set(\"g\", \"1\"); throw new Error(\"no key\"); %}}\nGET {url}/\n###\nGET {url}/next\n"
    );
    let cancel = CancellationToken::new();
    let globals = Globals::default();
    let (result, _) =
        launch_with(folder.path(), &text, None, None, &globals, &cancel, |_| {}).await;
    let message = result.unwrap_err().message;
    assert!(message.contains("no key"), "{message}");
    assert!(globals.snapshot().is_empty());
    assert!(seen.try_recv().is_err());
    assert!(!folder.path().join("history").exists());
}
