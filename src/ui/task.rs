//! A UI-owned task ends with its owner, including on error or terminal exit.
//! Tokio otherwise detaches a dropped JoinHandle.
use std::future::Future;
use tokio::task::{JoinError, JoinHandle};

pub(super) struct Task<T>(JoinHandle<T>);

impl<T: Send + 'static> Task<T> {
    pub fn spawn(future: impl Future<Output = T> + Send + 'static) -> Self {
        Self(tokio::spawn(future))
    }

    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }

    /// Check once per frame. Remove the task when this returns Some.
    pub async fn try_join(&mut self) -> Option<Result<T, JoinError>> {
        if self.is_finished() {
            Some((&mut self.0).await)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub fn id(&self) -> tokio::task::Id {
        self.0.id()
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}
