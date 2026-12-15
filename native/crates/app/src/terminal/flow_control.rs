//! Backpressure from the terminal parser to the PTY reader, after VS Code's `FlowControlConstants` and the flow
//! control in `terminalProcess.ts`. The reader counts the bytes it sends and waits at the high watermark; the
//! foreground side acknowledges the bytes it parsed, or dropped, and the reader resumes at the low watermark. The
//! port counts bytes, while upstream counts UTF-16 characters, which have the same size for ASCII.

use std::sync::{Arc, Condvar, Mutex};

/// Upstream `FlowControlConstants.HighWatermarkChars = 100000` (`src/vs/platform/terminal/common/terminal.ts`).
pub const HIGH_WATERMARK: usize = 100_000;
/// Upstream `FlowControlConstants.LowWatermarkChars = 5000` (`src/vs/platform/terminal/common/terminal.ts`).
pub const LOW_WATERMARK: usize = 5_000;

#[derive(Default)]
struct State {
    /// Bytes sent to the foreground side and not acknowledged yet.
    unacked: usize,
    /// The reader is waiting for the count to fall to `LOW_WATERMARK`.
    paused: bool,
    /// The terminal went away: waiters return at once and the reader exits.
    closed: bool,
}

pub struct FlowControl {
    state: Mutex<State>,
    resumed: Condvar,
}

impl FlowControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(State::default()), resumed: Condvar::new() })
    }

    /// The reader calls this before sending `bytes`, so the foreground side can never acknowledge bytes before they
    /// are counted (upstream `terminalProcess.ts` counts in `onData` before firing `onProcessData`).
    pub fn record_sent(&self, bytes: usize) {
        let mut state = self.state.lock().unwrap();
        state.unacked = state.unacked.saturating_add(bytes);
    }

    /// The reader calls this after sending a chunk. It blocks while the unacknowledged count is at or above the high
    /// watermark; returns `false` when the terminal closed, so the reader exits instead of waiting forever.
    pub fn wait_if_paused(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        while !state.closed && state.unacked >= HIGH_WATERMARK {
            state.paused = true;
            state = self.resumed.wait(state).unwrap();
        }
        state.paused = false;
        !state.closed
    }

    /// The foreground side calls this with the bytes of a turn, parsed, skipped or dropped. Acknowledging more than
    /// was sent cancels to zero, as upstream's `Math.max(this._unacknowledgedCharCount - charCount, 0)`. The reader
    /// wakes only once the count reaches the low watermark, so it does not resume just below the high one.
    pub fn ack(&self, bytes: usize) {
        let mut state = self.state.lock().unwrap();
        state.unacked = state.unacked.saturating_sub(bytes);
        if state.paused && state.unacked <= LOW_WATERMARK {
            state.paused = false;
            self.resumed.notify_all();
        }
    }

    /// Terminal teardown: wakes a paused reader and makes `wait_if_paused` return `false`.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.resumed.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn unacked(&self) -> usize {
        self.state.lock().unwrap().unacked
    }

    #[cfg(test)]
    pub(crate) fn is_paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, RecvTimeoutError, channel};
    use std::thread;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_millis(50);
    const TIMEOUT: Duration = Duration::from_secs(2);

    fn spawn_waiter(flow: &Arc<FlowControl>) -> (mpsc::Receiver<()>, mpsc::Receiver<bool>, thread::JoinHandle<()>) {
        let (ready_tx, ready_rx) = channel();
        let (result_tx, result_rx) = channel();
        let flow = flow.clone();
        let handle = thread::spawn(move || {
            let _ = ready_tx.send(());
            let _ = result_tx.send(flow.wait_if_paused());
        });
        (ready_rx, result_rx, handle)
    }

    fn wait_until_paused(flow: &FlowControl) {
        let deadline = Instant::now() + TIMEOUT;
        while !flow.is_paused() {
            assert!(Instant::now() < deadline, "the waiter never paused");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn below_the_high_watermark_waiting_returns_at_once() {
        let flow = FlowControl::new();
        flow.record_sent(HIGH_WATERMARK - 1);
        assert!(flow.wait_if_paused());
        assert_eq!(flow.unacked(), HIGH_WATERMARK - 1);
    }

    #[test]
    fn the_reader_blocks_at_the_high_watermark_until_acknowledged_to_the_low_watermark() {
        let flow = FlowControl::new();
        flow.record_sent(HIGH_WATERMARK);
        let (ready, result, handle) = spawn_waiter(&flow);
        ready.recv_timeout(TIMEOUT).expect("the waiter started");
        wait_until_paused(&flow);
        assert_eq!(result.recv_timeout(WAIT), Err(RecvTimeoutError::Timeout));
        flow.ack(1);
        assert_eq!(result.recv_timeout(WAIT), Err(RecvTimeoutError::Timeout));
        flow.ack(HIGH_WATERMARK - LOW_WATERMARK - 2);
        assert_eq!(result.recv_timeout(WAIT), Err(RecvTimeoutError::Timeout));
        flow.ack(1);
        assert_eq!(result.recv_timeout(TIMEOUT), Ok(true));
        handle.join().expect("the waiter thread exited");
    }

    #[test]
    fn close_wakes_a_paused_reader_and_returns_false() {
        let flow = FlowControl::new();
        flow.record_sent(HIGH_WATERMARK);
        let (ready, result, handle) = spawn_waiter(&flow);
        ready.recv_timeout(TIMEOUT).expect("the waiter started");
        wait_until_paused(&flow);
        assert_eq!(result.recv_timeout(WAIT), Err(RecvTimeoutError::Timeout));
        flow.close();
        assert_eq!(result.recv_timeout(TIMEOUT), Ok(false));
        handle.join().expect("the waiter thread exited");
    }

    #[test]
    fn acknowledging_more_than_was_sent_does_not_underflow() {
        let flow = FlowControl::new();
        flow.record_sent(5);
        flow.ack(usize::MAX);
        assert_eq!(flow.unacked(), 0);
        assert!(flow.wait_if_paused());
    }

    #[test]
    fn a_never_stopping_producer_keeps_the_backlog_below_the_high_watermark_plus_one_chunk() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        const CHUNK: usize = 1024;
        const CHUNKS: usize = 200;
        const MAX_PRODUCED: usize = 20_000;

        let flow = FlowControl::new();
        let (sender, mut receiver) = futures::channel::mpsc::unbounded::<Vec<u8>>();
        let max_unacked = Arc::new(AtomicUsize::new(0));
        let producer_max = max_unacked.clone();
        let producer_flow = flow.clone();
        let (produced_tx, produced_rx) = channel();
        let producer = thread::spawn(move || {
            for _ in 0..MAX_PRODUCED {
                // What the real reader does: count before sending, then wait when the high watermark is reached.
                producer_flow.record_sent(CHUNK);
                if sender.unbounded_send(vec![0; CHUNK]).is_err() {
                    break;
                }
                producer_max.fetch_max(producer_flow.unacked(), Ordering::Relaxed);
                if !producer_flow.wait_if_paused() {
                    break;
                }
            }
            let _ = produced_tx.send(());
        });

        let mut consumed = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while consumed < CHUNKS && Instant::now() < deadline {
            match receiver.try_recv() {
                Ok(data) => {
                    assert_eq!(data.len(), CHUNK);
                    // A slow consumer: parse time per chunk while the reader would otherwise run ahead.
                    thread::sleep(Duration::from_micros(500));
                    flow.ack(data.len());
                    consumed += 1;
                    assert!(flow.unacked() < HIGH_WATERMARK + CHUNK);
                }
                Err(_) => thread::sleep(Duration::from_micros(100)),
            }
        }
        flow.close();
        drop(receiver);
        produced_rx.recv_timeout(TIMEOUT).expect("the producer stopped after close");
        producer.join().expect("the producer thread exited");
        assert_eq!(consumed, CHUNKS);
        assert!(
            max_unacked.load(Ordering::Relaxed) < HIGH_WATERMARK + CHUNK,
            "backlog peaked at {}",
            max_unacked.load(Ordering::Relaxed)
        );
    }

    #[test]
    fn dropping_a_paused_reader_thread_with_close_ends_it() {
        let flow = FlowControl::new();
        flow.record_sent(HIGH_WATERMARK);
        let (ready, result, handle) = spawn_waiter(&flow);
        ready.recv_timeout(TIMEOUT).expect("the waiter started");
        wait_until_paused(&flow);
        assert_eq!(result.recv_timeout(WAIT), Err(RecvTimeoutError::Timeout));
        flow.close();
        assert_eq!(result.recv_timeout(TIMEOUT), Ok(false));
        handle.join().expect("the paused reader thread exited");
    }
}
