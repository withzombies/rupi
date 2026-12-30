//! Aggregate output across agents, keeping at most one minute of one-second
//! buckets per in-flight request and one shared minute for finished requests.
use super::*;

const WINDOW: u64 = 60;

#[derive(Default)]
pub(in crate::ui) struct Minute<T>(BTreeMap<u64, T>);

impl<T: Default> Minute<T> {
    pub(super) fn bucket(&mut self, second: u64) -> &mut T {
        while self
            .0
            .first_key_value()
            .is_some_and(|(&s, _)| s + WINDOW <= second)
        {
            self.0.pop_first();
        }
        self.0.entry(second).or_default()
    }

    fn recent(&self, now: u64) -> impl Iterator<Item = (&u64, &T)> {
        self.0.range(now.saturating_sub(WINDOW - 1)..=now)
    }
}

pub(in crate::ui) struct Tokens {
    count: f64,
    // Once a request's first second expires, the window includes only an
    // estimated fraction of that request. Missing usage is always estimated.
    exact_until: u64,
}

impl Default for Tokens {
    fn default() -> Self {
        Self {
            count: 0.0,
            exact_until: u64::MAX,
        }
    }
}

impl Tokens {
    fn add(&mut self, count: f64, exact_until: u64) {
        self.count += count;
        self.exact_until = self.exact_until.min(exact_until);
    }
}

impl Meter {
    pub(super) fn second(&self, at: Instant) -> u64 {
        self.started
            .map_or(self.elapsed, |start| at.duration_since(start))
            .as_secs()
    }

    pub(super) fn record(
        &mut self,
        tokens: Option<u64>,
        bytes: usize,
        request: Option<&Inference>,
        at: Instant,
    ) -> u64 {
        let count = tokens.unwrap_or(bytes.div_ceil(4) as u64);
        self.estimated |= tokens.is_none();
        self.tokens += count;
        if count == 0 {
            return count;
        }
        let now = self.second(at);
        let first = request.and_then(|r| r.first).unwrap_or(at);
        let exact_until = if tokens.is_some() {
            self.second(first) + WINDOW
        } else {
            0
        };
        if let Some(r) = request.filter(|r| r.bytes > 0) {
            // Providers report a total at the end. Allocate it to the seconds
            // that produced the bytes, including expired bytes in the divisor.
            for (&second, &part) in r.streamed.recent(now) {
                let share = count as f64 * part as f64 / r.bytes as f64;
                self.minute.bucket(second).add(share, exact_until);
            }
        } else {
            self.minute.bucket(now).add(count as f64, exact_until);
        }
        count
    }
}

pub(in crate::ui) struct Rates {
    turn: f64,
    minute: f64,
    turn_mark: &'static str,
    minute_mark: &'static str,
}

impl Rates {
    pub(in crate::ui) fn full(&self) -> String {
        format!(
            "turn {}{:.1} · 1m {}{:.1} tok/s",
            self.turn_mark, self.turn, self.minute_mark, self.minute
        )
    }

    pub(in crate::ui) fn compact(&self) -> String {
        format!(
            "{}  1m {}{:.0}",
            self.turn_only(),
            self.minute_mark,
            self.minute
        )
    }

    pub(in crate::ui) fn turn_only(&self) -> String {
        format!("{}{:.0} t/s", self.turn_mark, self.turn)
    }
}

impl Ui {
    pub(in crate::ui) fn output_rates(&self) -> Option<Rates> {
        let elapsed = self.meter.time();
        let (total, turn_mark) = self.output_tokens();
        if total == 0 || elapsed.is_zero() {
            return None;
        }
        let turn = total as f64 / elapsed.as_secs_f64().max(0.1);
        let now = elapsed.as_secs();
        let (minute, minute_mark) = if now < WINDOW {
            (turn, turn_mark)
        } else {
            let mut tokens = Tokens::default();
            for (_, bucket) in self.meter.minute.recent(now) {
                tokens.add(bucket.count, bucket.exact_until);
            }
            let pending: usize = self
                .members
                .values()
                .filter_map(|m| m.request.as_ref())
                .flat_map(|r| r.streamed.recent(now))
                .map(|(_, &bytes)| bytes)
                .sum();
            let mark = if now >= tokens.exact_until || pending > 0 {
                "~"
            } else {
                ""
            };
            (
                (tokens.count + pending.div_ceil(4) as f64) / WINDOW as f64,
                mark,
            )
        };
        Some(Rates {
            turn,
            minute,
            turn_mark,
            minute_mark,
        })
    }
}
