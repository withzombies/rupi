use rupi::{http::*, *};
use serde_json::{Value, json};
use std::sync::Arc;
mod fixture;
use fixture::{reply, server, status_server};

fn sse(values: Vec<Value>) -> String {
    values.iter().map(|v| format!("data: {v}\n\n")).collect()
}

mod capacity;
mod catalog;
mod cli;
mod options;
mod reasoning;
mod recovery;
mod reliability;
mod replay;
mod research;
mod sessions;
mod streaming;
mod terminal;
mod validation;
