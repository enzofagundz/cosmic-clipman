use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

pub const QUEUE_CAPACITY: usize = 2;
type Work = Box<dyn FnOnce() + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionError {
    Full,
    Closed,
}

#[derive(Debug, Clone, Copy)]
pub struct Stats {
    pub active: usize,
    pub queued: usize,
    pub peak_active: usize,
    pub completed: usize,
    pub captures: usize,
}

#[derive(Default)]
struct Counters {
    active: AtomicUsize,
    peak: AtomicUsize,
    completed: AtomicUsize,
}

#[derive(Clone)]
pub struct Executor {
    sender: mpsc::Sender<Work>,
    counters: Arc<Counters>,
    capture: Arc<Semaphore>,
}

impl Executor {
    pub fn shared() -> Self {
        static EXECUTOR: OnceLock<Executor> = OnceLock::new();
        EXECUTOR
            .get_or_init(|| {
                let (sender, mut receiver) = mpsc::channel::<Work>(QUEUE_CAPACITY);
                let counters = Arc::new(Counters::default());
                let running = counters.clone();
                std::thread::Builder::new()
                    .name("image-worker".into())
                    .spawn(move || {
                        while let Some(work) = receiver.blocking_recv() {
                            let active = running.active.fetch_add(1, Ordering::SeqCst) + 1;
                            running.peak.fetch_max(active, Ordering::SeqCst);
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
                            running.active.fetch_sub(1, Ordering::SeqCst);
                            running.completed.fetch_add(1, Ordering::SeqCst);
                        }
                    })
                    .expect("start image worker");
                Self {
                    sender,
                    counters,
                    capture: Arc::new(Semaphore::new(1)),
                }
            })
            .clone()
    }

    pub fn try_execute<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<oneshot::Receiver<T>, AdmissionError> {
        let permit = self.sender.try_reserve().map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => AdmissionError::Full,
            mpsc::error::TrySendError::Closed(_) => AdmissionError::Closed,
        })?;
        let (reply, result) = oneshot::channel();
        permit.send(Box::new(move || {
            let _ = reply.send(work());
        }));
        Ok(result)
    }

    pub async fn execute<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<oneshot::Receiver<T>, AdmissionError> {
        let permit = self
            .sender
            .reserve()
            .await
            .map_err(|_| AdmissionError::Closed)?;
        let (reply, result) = oneshot::channel();
        permit.send(Box::new(move || {
            let _ = reply.send(work());
        }));
        Ok(result)
    }

    pub fn stats(&self) -> Stats {
        Stats {
            active: self.counters.active.load(Ordering::SeqCst),
            queued: QUEUE_CAPACITY - self.sender.capacity(),
            peak_active: self.counters.peak.load(Ordering::SeqCst),
            completed: self.counters.completed.load(Ordering::SeqCst),
            captures: 1 - self.capture.available_permits(),
        }
    }

    pub async fn run<T: Send + 'static, E: std::fmt::Display + Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, E> + Send + 'static,
    ) -> Result<T, String> {
        self.execute(work)
            .await
            .map_err(|_| "image worker unavailable".to_string())?
            .await
            .map_err(|_| "image job failed".to_string())?
            .map_err(|err| err.to_string())
    }

    pub async fn admit_capture(&self) -> Result<OwnedSemaphorePermit, AcquireError> {
        self.capture.clone().acquire_owned().await
    }
}
