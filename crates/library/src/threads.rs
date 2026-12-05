//! What the threads that follow the database share: a turn that failed is no reason to end one.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::Result;

/// The first wait after a turn that failed.
const FIRST: Duration = Duration::from_millis(100);
/// The longest wait after turns that failed, one after another.
const MOST: Duration = Duration::from_secs(5);
/// How often, at most, the same failure is said again in the log while it goes on.
const SUMMARY_EVERY: Duration = Duration::from_secs(10 * 60);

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

/// What a thread says of turns that fail, and of the turn that works again: the first failure and any new one at
/// once, the same one again at most every [`SUMMARY_EVERY`], and one line when it works.
#[derive(Default)]
struct Trouble {
    /// The failure going on, if any.
    now: Option<Failing>,
}

/// A failure that goes on: its message, how many turns have failed with it, and when it was last said.
struct Failing {
    message: String,
    times: u64,
    said_at: Instant,
}

/// What [`Trouble`] would have the log say of a turn that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    /// The failure now, first or a new message: said with the wait after it.
    Failed,
    /// Still the same failure, after `times` failed turns.
    Still(u64),
}

impl Trouble {
    /// A turn failed with `message` at `at`: what to say of it, if anything.
    fn failed(&mut self, message: &str, at: Instant) -> Option<Told> {
        match &mut self.now {
            Some(now) if now.message == message => {
                now.times += 1;
                (at.saturating_duration_since(now.said_at) >= SUMMARY_EVERY).then(|| {
                    now.said_at = at;
                    Told::Still(now.times)
                })
            }
            _ => {
                self.now = Some(Failing { message: message.to_string(), times: 1, said_at: at });
                Some(Told::Failed)
            }
        }
    }

    /// A turn worked: the failure that has been going on, if any, and how many turns failed with it.
    fn worked(&mut self) -> Option<(u64, String)> {
        self.now.take().map(|now| (now.times, now.message))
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
    let mut trouble = Trouble::default();
    loop {
        let ask = match asked.recv_timeout(wait) {
            Ok(ask) => Some(ask),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match turn(asked, ask) {
            Ok(Some(next)) => {
                if let Some((times, message)) = trouble.worked() {
                    eprintln!("{what}: working again after {times} failed turns: {message}");
                }
                backoff.reset();
                wait = next;
            }
            Ok(None) => return Ok(()),
            Err(e) => {
                let delay = backoff.wait();
                let message = format!("{e:#}");
                match trouble.failed(&message, Instant::now()) {
                    Some(Told::Failed) => {
                        eprintln!("{what}: {message}; trying again in {} ms", delay.as_millis())
                    }
                    Some(Told::Still(times)) => eprintln!("{what}: still failing: {message} ({times} times)"),
                    None => {}
                }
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

    #[test]
    fn the_first_failure_a_new_one_and_the_same_one_at_most_every_ten_minutes_are_said() {
        let start = Instant::now();
        let mut trouble = Trouble::default();
        assert_eq!(trouble.failed("no such table", start), Some(Told::Failed));
        // The same failure again, short of ten minutes, says nothing.
        assert_eq!(trouble.failed("no such table", start + Duration::from_secs(5)), None);
        assert_eq!(trouble.failed("no such table", start + Duration::from_secs(9 * 60)), None);
        assert_eq!(trouble.failed("no such table", start + Duration::from_secs(10 * 60)), Some(Told::Still(4)));
        // Then ten more minutes without a word, and another summary.
        assert_eq!(trouble.failed("no such table", start + Duration::from_secs(11 * 60)), None);
        assert_eq!(trouble.failed("no such table", start + Duration::from_secs(20 * 60)), Some(Told::Still(6)));
    }

    #[test]
    fn a_new_failure_is_said_at_once_and_working_again_ends_the_run() {
        let start = Instant::now();
        let mut trouble = Trouble::default();
        assert_eq!(trouble.failed("first", start), Some(Told::Failed));
        assert_eq!(trouble.failed("second", start + Duration::from_secs(1)), Some(Told::Failed));
        assert_eq!(trouble.worked(), Some((1, "second".to_string())));
        assert_eq!(trouble.worked(), None);
        // A failure after a recovery is the first again.
        assert_eq!(trouble.failed("first", start + Duration::from_secs(2)), Some(Told::Failed));
    }
}
