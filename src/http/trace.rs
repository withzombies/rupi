//! Optional observation of model exchanges after formatting and before
//! dispatch. Discovery, authorization headers and API keys never enter here.
use super::*;
use std::time::Instant;

/// Maximum retained response body for one HTTP exchange.
pub const MAX_CAPTURE_BYTES: usize = 16 * 1024 * 1024;

pub trait Trace: Send + Sync {
    /// Return the recorded sequence number and a callback for the outcome.
    fn begin(&self, agent: &str, origin: &str, path: &str, body: &Value) -> Result<(u64, Finish)>;
}

pub type Finish = Box<dyn FnOnce(Exchange) + Send>;

#[derive(Default)]
pub struct Exchange {
    pub status: Option<u16>,
    pub stream: bool,
    pub state: &'static str,
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub elapsed: Duration,
}

pub(super) struct Attempt {
    started: Instant,
    done: Option<(u64, Finish)>,
    pub exchange: Exchange,
}

impl Attempt {
    pub fn new(ep: &Endpoint, agent: &str, path: &str, body: &Value) -> Self {
        let done = ep.trace.as_ref().and_then(|trace| {
            trace
                .begin(agent, &ep.origin(), path, body)
                .inspect_err(|error| eprintln!("Session capture failed: {error:#}"))
                .ok()
        });
        Self {
            started: Instant::now(),
            done,
            exchange: Exchange {
                state: "incomplete",
                ..Default::default()
            },
        }
    }
    pub fn seq(&self) -> Option<u64> {
        self.done.as_ref().map(|(seq, _)| *seq)
    }
    pub fn chunk(&mut self, data: &[u8]) {
        if self.done.is_none() {
            return;
        }
        let size = (MAX_CAPTURE_BYTES - self.exchange.bytes.len()).min(data.len());
        self.exchange.bytes.extend_from_slice(&data[..size]);
        self.exchange.truncated |= size < data.len();
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some((_, finish)) = self.done.take() {
            self.exchange.elapsed = self.started.elapsed();
            finish(std::mem::take(&mut self.exchange));
        }
    }
}
