use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{Arc, Mutex},
    thread,
};

type Job = Box<dyn FnOnce() + Send>;

/// Sends related requests in the order they were made. The worker exits when caught up.
#[derive(Default)]
pub(crate) struct Serial {
    jobs: Arc<Mutex<Option<VecDeque<Job>>>>,
    worker: RefCell<Option<thread::JoinHandle<()>>>,
}

impl Serial {
    pub fn send(&self, job: impl FnOnce() + Send + 'static) {
        let job: Job = Box::new(job);
        {
            let mut jobs = self.jobs.lock().unwrap();
            if let Some(jobs) = jobs.as_mut() {
                jobs.push_back(job);
                return;
            }
            *jobs = Some(VecDeque::from([job]));
        }
        let queue = self.jobs.clone();
        self.worker.replace(Some(thread::spawn(move || loop {
            let job = {
                let mut jobs = queue.lock().unwrap();
                match jobs.as_mut().and_then(VecDeque::pop_front) {
                    Some(job) => job,
                    None => {
                        *jobs = None;
                        break;
                    }
                }
            };
            job();
        })));
    }

    pub fn finish(&self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) mod drops {
    use std::sync::atomic::{AtomicBool, Ordering};
    use cloudwind_platform::{DropSink, IncomingDrag, Point};

    static WELCOME: AtomicBool = AtomicBool::new(false);

    pub fn set_welcome(welcome: bool) {
        WELCOME.store(welcome, Ordering::Relaxed);
    }

    pub struct Guarded(pub super::Arc<dyn DropSink>);

    impl DropSink for Guarded {
        fn accepts_drop_at(&self, point: Point) -> bool {
            !WELCOME.load(Ordering::Relaxed) && self.0.accepts_drop_at(point)
        }

        fn on_enter(&self, drag: IncomingDrag) {
            if !WELCOME.load(Ordering::Relaxed) {
                self.0.on_enter(drag);
            }
        }

        fn on_over(&self, point: Point) {
            if self.accepts_drop_at(point) {
                self.0.on_over(point);
            }
        }

        fn on_leave(&self) {
            self.0.on_leave();
        }

        fn on_drop(&self, drag: IncomingDrag, point: Point) {
            if self.accepts_drop_at(point) {
                self.0.on_drop(drag, point);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn requests_finish_in_order_even_when_closing() {
        let serial = Serial::default();
        let (start, wait) = mpsc::channel();
        let (send, recv) = mpsc::channel();
        let save = send.clone();
        serial.send(move || {
            wait.recv().unwrap();
            save.send("open").unwrap();
        });
        let close = send.clone();
        serial.send(move || close.send("close").unwrap());
        serial.send(move || send.send("reopen").unwrap());
        start.send(()).unwrap();
        serial.finish();
        assert_eq!(recv.into_iter().collect::<Vec<_>>(), ["open", "close", "reopen"]);
    }
}
