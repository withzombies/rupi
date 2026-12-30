use rupi::{http::*, *};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::Arc,
};
fn read_request(conn: &mut std::net::TcpStream) -> (String, Value) {
    let mut reader = BufReader::new(conn);
    let mut headers = String::new();
    let mut n = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        if let Some(s) = line.to_lowercase().strip_prefix("content-length:") {
            n = s.trim().parse().unwrap()
        }
        headers.push_str(&line);
    }
    let mut buf = vec![0; n];
    reader.read_exact(&mut buf).unwrap();
    (headers, serde_json::from_slice(&buf).unwrap_or(Value::Null))
}
fn server(responses: Vec<String>) -> (String, std::thread::JoinHandle<Vec<(String, Value)>>) {
    status_server(responses.into_iter().map(|r| (200, r)).collect())
}
fn status_server(
    responses: Vec<(u16, String)>,
) -> (String, std::thread::JoinHandle<Vec<(String, Value)>>) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", socket.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let mut requests = vec![];
        for (status, body) in responses {
            let (mut conn, _) = socket.accept().unwrap();
            requests.push(read_request(&mut conn));
            let mime = if body.starts_with("data:") {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(conn,"HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        requests
    });
    (base, thread)
}
fn sse(values: Vec<Value>) -> String {
    values.iter().map(|v| format!("data: {v}\n\n")).collect()
}

mod capacity;
mod catalog;
mod cli;
mod options;
mod reasoning;
mod recovery;
mod research;
mod sessions;
mod streaming;
mod validation;
