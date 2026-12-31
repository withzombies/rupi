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
    pub metrics: RequestMetrics,
}

#[derive(Default)]
pub struct RequestMetrics {
    /// Time waiting on the local endpoint semaphore, charged once per call.
    pub queue: Duration,
    /// Since dispatch, excluding queue time. Buffered JSON has no token timing.
    pub first_output: Option<Duration>,
    /// An unreported cache count is distinct from zero hits.
    pub cached_tokens: Option<u64>,
}

pub(super) struct Attempt {
    pub(super) started: Instant,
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
    // Raw body recording and parsed events advance independently. Keep both
    // on the attempt so cancellation still saves the partial observation.
    pub fn recorder(&mut self) -> (impl FnMut(&[u8]) + '_, &mut RequestMetrics) {
        let enabled = self.done.is_some();
        let Exchange {
            bytes,
            truncated,
            metrics,
            ..
        } = &mut self.exchange;
        let record = move |data: &[u8]| {
            if enabled {
                let size = (MAX_CAPTURE_BYTES - bytes.len()).min(data.len());
                bytes.extend_from_slice(&data[..size]);
                *truncated |= size < data.len();
            }
        };
        (record, metrics)
    }
    pub fn chunk(&mut self, data: &[u8]) {
        self.recorder().0(data)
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
