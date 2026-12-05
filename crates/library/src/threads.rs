//! What the threads that follow the database share: a turn that failed is no reason to end one.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use anyhow::Result;

/// The first wait after a turn that failed.
const FIRST: Duration = Duration::from_millis(100);
/// The longest wait after turns that failed, one after another.
const MOST: Duration = Duration::from_secs(5);

/// How long a thread waits after its turns failed, one after another: [`FIRST`], doubling, up to [`MOST`].
pub(crate) struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self { next: FIRST }
    }
}

impl Backoff {
    /// The wait for this failure, and the longer one for the next.
    fn wait(&mut self) -> Duration {
        let wait = self.next;
        self.next = (wait * 2).min(MOST);
        wait
    }

    /// A turn that worked: the next failure waits [`FIRST`] again.
    fn reset(&mut self) {
        self.next = FIRST;
    }
}

/// Follows `asked` until it is disconnected: `turn` does one turn and gives how long to wait before the next one,
/// and is given the ask that woke it, if one did. A turn that fails is said in the log, backed off, and followed by
/// another; `turn` giving `None` stops the thread too, as when what it sends to is no longer there. Only those end
/// it: an error never does.
pub(crate) fn follow<M, T>(what: &str, asked: &Receiver<M>, mut turn: T) -> Result<()>
where
    T: FnMut(&Receiver<M>, Option<M>) -> Result<Option<Duration>>,
{
    let mut backoff = Backoff::default();
    let mut wait = Duration::ZERO;
    loop {
        let ask = match asked.recv_timeout(wait) {
            Ok(ask) => Some(ask),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match turn(asked, ask) {
            Ok(Some(next)) => {
                backoff.reset();
                wait = next;
            }
            Ok(None) => return Ok(()),
            Err(e) => {
                let delay = backoff.wait();
                eprintln!("{what}: {e:#}; trying again in {} ms", delay.as_millis());
                wait = delay;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn the_wait_after_a_failure_doubles_from_a_hundred_milliseconds_to_five_seconds() {
        let mut backoff = Backoff::default();
        assert_eq!(backoff.wait(), Duration::from_millis(100));
        assert_eq!(backoff.wait(), Duration::from_millis(200));
        assert_eq!(backoff.wait(), Duration::from_millis(400));
        assert_eq!(backoff.wait(), Duration::from_millis(800));
        assert_eq!(backoff.wait(), Duration::from_millis(1600));
        assert_eq!(backoff.wait(), Duration::from_millis(3200));
        assert_eq!(backoff.wait(), MOST);
        assert_eq!(backoff.wait(), MOST);
        // A turn that worked starts it over.
        backoff.reset();
        assert_eq!(backoff.wait(), Duration::from_millis(100));
    }

    #[test]
    fn a_turn_that_fails_does_not_end_the_thread() {
        let (asks, asked) = mpsc::channel::<()>();
        let (done, turns) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut count = 0;
            let result = follow("test", &asked, |_, _| {
                count += 1;
                if count < 3 {
                    Err(anyhow::anyhow!("a turn that failed"))
                } else {
                    let _ = done.send(count);
                    Ok(Some(Duration::from_millis(1)))
                }
            });
            (result, count)
        });
        let count = turns.recv_timeout(Duration::from_secs(2)).expect("the thread went on after its failures");
        assert_eq!(count, 3);
        drop(asks);
        let (result, count) = thread.join().unwrap();
        assert!(result.is_ok());
        assert!(count >= 3);
    }

    #[test]
    fn a_disconnected_channel_ends_the_thread_without_a_turn() {
        let (asks, asked) = mpsc::channel::<()>();
        drop(asks);
        let started = Instant::now();
        let mut turned = false;
        let result = follow("test", &asked, |_, _| {
            turned = true;
            Ok(Some(Duration::ZERO))
        });
        assert!(result.is_ok());
        assert!(!turned, "no turn once the channel is gone");
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
