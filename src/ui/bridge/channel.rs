//! Contiguous text from a single stream can share one queue entry. The
//! receiver takes the batch under its lock. A producer seeing an empty slot
//! must enqueue a fresh batch, even if the old Arc is still alive.
use super::*;
use std::sync::{Mutex, Weak};

pub(in crate::ui) struct Text {
    pub text: String,
    pub thinking: bool,
    pub received: Vec<(usize, Instant)>,
}

type Slot = Mutex<Option<Text>>;
type Tail = Option<(String, Weak<Slot>)>;

pub(in crate::ui) struct Batch(Arc<Slot>);
impl Batch {
    pub fn take(self) -> Text {
        self.0.lock().unwrap().take().expect("single consumer")
    }
}

#[derive(Clone)]
pub(in crate::ui) struct Channel {
    tx: mpsc::UnboundedSender<(String, Update)>,
    tail: Arc<Mutex<Tail>>,
}

pub(in crate::ui) fn channel() -> (Channel, mpsc::UnboundedReceiver<(String, Update)>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Channel {
            tx,
            tail: Default::default(),
        },
        rx,
    )
}

impl Channel {
    pub fn send(&self, (who, update): (String, Update)) -> Result<(), ()> {
        let mut tail = self.tail.lock().unwrap();
        let update = match update {
            Update::Text(text, thinking, at) => {
                let bytes = text.len();
                if let Some((agent, slot)) = tail.as_ref()
                    && agent == &who
                    && let Some(slot) = slot.upgrade()
                    && let Some(chunk) = slot.lock().unwrap().as_mut()
                    && thinking == chunk.thinking
                    && chunk.text.len() + bytes <= 8192
                    && chunk.received.len() < 2048
                {
                    chunk.text.push_str(&text);
                    chunk.received.push((bytes, at));
                    return Ok(());
                }
                let slot = Arc::new(Mutex::new(Some(Text {
                    text,
                    thinking,
                    received: vec![(bytes, at)],
                })));
                *tail = Some((who.clone(), Arc::downgrade(&slot)));
                Update::Batch(Batch(slot))
            }
            other => {
                *tail = None;
                other
            }
        };
        self.tx.send((who, update)).map_err(|_| ())
    }
    #[cfg(test)]
    pub async fn closed(&self) {
        self.tx.closed().await;
    }
    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}
