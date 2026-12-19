//! A small fixed pool of worker threads for blocking network calls.
//!
//! GPUI's background executor is shared with image decoding and text shaping;
//! parking it on slow HTTP requests would stall the UI on a 4-core Raspberry Pi.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use futures::channel::oneshot;

type Job = Box<dyn FnOnce() + Send + 'static>;

const WORKERS: usize = 4;

fn pool() -> &'static Sender<Job> {
    static POOL: OnceLock<Sender<Job>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..WORKERS {
            let rx = rx.clone();
            std::thread::Builder::new()
                .name(format!("jellyview-net-{i}"))
                .spawn(move || {
                    loop {
                        let job = match rx.lock() {
                            Ok(rx) => rx.recv(),
                            Err(_) => return,
                        };
                        match job {
                            Ok(job) => job(),
                            Err(_) => return,
                        }
                    }
                })
                .expect("failed to spawn network worker");
        }
        tx
    })
}

/// Runs `f` on the network pool; await the receiver from a GPUI task.
pub fn run<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (tx, rx) = oneshot::channel();
    let _ = pool().send(Box::new(move || {
        let _ = tx.send(f());
    }));
    rx
}
