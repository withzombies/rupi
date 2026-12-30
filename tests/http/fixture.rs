//! A loopback provider with a finite script. CLI tests run a synchronous
//! child, so the server must make progress independently of the test runtime.
use serde_json::Value;
use std::thread;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

type Request = (String, Value);
type Received = Result<Vec<Request>, String>;

pub(super) struct Server {
    done: oneshot::Sender<()>,
    worker: thread::JoinHandle<Received>,
}

impl Server {
    pub fn join(self) -> Received {
        drop(self.done);
        self.worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

pub(super) async fn read_request(conn: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(conn);
    let mut headers = String::new();
    let mut n = 0;
    loop {
        let mut line = String::new();
        assert_ne!(
            reader.read_line(&mut line).await.unwrap(),
            0,
            "incomplete HTTP request"
        );
        if line.trim().is_empty() {
            break;
        }
        if let Some(s) = line.to_lowercase().strip_prefix("content-length:") {
            n = s.trim().parse().unwrap()
        }
        headers.push_str(&line);
    }
    let mut buf = vec![0; n];
    reader.read_exact(&mut buf).await.unwrap();
    let body = if buf.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&buf).expect("expected a JSON request body")
    };
    (headers, body)
}

pub(super) async fn send_headers(conn: &mut TcpStream, status: u16, body: &str) {
    let mime = if body.starts_with("data:") {
        "text/event-stream"
    } else {
        "application/json"
    };
    let headers = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(headers.as_bytes()).await.unwrap();
}

pub(super) fn reply(message: Value) -> String {
    serde_json::json!({"choices":[{"message":message}]}).to_string()
}

pub(super) fn server(responses: Vec<String>) -> (String, Server) {
    status_server(responses.into_iter().map(|r| (200, r)).collect())
}

pub(super) fn status_server(responses: Vec<(u16, String)>) -> (String, Server) {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let (done, mut stop) = oneshot::channel();
    let worker = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let socket = TcpListener::from_std(socket).unwrap();
            let expected = responses.len();
            let mut requests = vec![];
            for (status, body) in responses {
                // Dropping the fixture (including on panic) interrupts both
                // an outstanding accept and a client that sent only headers.
                tokio::select! {
                    biased;
                    request = async {
                        let (mut conn, _) = socket.accept().await.unwrap();
                        let request = read_request(&mut conn).await;
                        send_headers(&mut conn, status, &body).await;
                        conn.write_all(body.as_bytes()).await.unwrap();
                        request
                    } => requests.push(request),
                    _ = &mut stop => return Err(format!("HTTP requests expected {expected}, received {}", requests.len())),
                }
            }
            Ok(requests)
        })
    });
    (base, Server { done, worker })
}

#[test]
fn server_reports_missing_requests_instead_of_waiting_on_accept() {
    let (_url, server) = server(vec!["{}".into()]);
    assert_missing(server);
}

#[test]
fn server_stops_when_a_client_holds_an_incomplete_request_open() {
    use std::io::Write;
    let (url, server) = server(vec!["{}".into()]);
    let mut stream =
        std::net::TcpStream::connect(url.trim_start_matches("http://").trim_end_matches("/v1"))
            .unwrap();
    stream
        .write_all(b"POST /v1 HTTP/1.1\r\nContent-Length: 50\r\n\r\n{")
        .unwrap();
    assert_missing(server);
    drop(stream);
}

fn assert_missing(server: Server) {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = server.join();
        let _ = send.send(result.unwrap_err());
    });
    let missing = recv
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("blocked waiting for a request that cannot arrive");
    assert_eq!(missing, "HTTP requests expected 1, received 0");
}
