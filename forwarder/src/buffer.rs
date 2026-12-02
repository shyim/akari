use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, select};

/// A bounded channel-based payload buffer for incoming UDP datagrams.
#[derive(Clone)]
pub struct Buffer {
    tx: Sender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
}

impl Buffer {
    /// Creates a new Buffer with the given maximum capacity.
    pub fn new(max_size: usize) -> Self {
        let (tx, rx) = bounded(max_size);
        Self { tx, rx }
    }

    /// Attempts a non-blocking send of `payload` into the buffer.
    /// Returns `false` if the buffer is full (the payload is dropped).
    #[inline]
    pub fn try_enqueue(&self, payload: Vec<u8>) -> bool {
        self.tx.try_send(payload).is_ok()
    }

    /// Waits for the first item (or until `timeout` expires), then drains up to
    /// `max_batch` items from the buffer in a non-blocking fashion.
    pub fn dequeue_batch(&self, max_batch: usize, timeout: Duration) -> Vec<Vec<u8>> {
        if max_batch == 0 {
            return Vec::new();
        }

        let mut batch = Vec::with_capacity(max_batch);
        match self.rx.recv_timeout(timeout) {
            Ok(item) => batch.push(item),
            Err(_) => return batch,
        }

        while batch.len() < max_batch {
            match self.rx.try_recv() {
                Ok(item) => batch.push(item),
                Err(_) => break,
            }
        }

        batch
    }

    /// Like [`dequeue_batch`](Self::dequeue_batch), but also wakes immediately if
    /// `shutdown` receives or disconnects.
    pub fn dequeue_batch_until(
        &self,
        max_batch: usize,
        timeout: Duration,
        shutdown: &Receiver<()>,
    ) -> Vec<Vec<u8>> {
        if max_batch == 0 {
            return Vec::new();
        }

        let mut batch = Vec::with_capacity(max_batch);
        select! {
            recv(self.rx) -> msg => match msg {
                Ok(item) => batch.push(item),
                Err(_) => return batch,
            },
            recv(shutdown) -> _ => return batch,
            default(timeout) => return batch,
        }

        while batch.len() < max_batch {
            match self.rx.try_recv() {
                Ok(item) => batch.push(item),
                Err(_) => break,
            }
        }

        batch
    }

    /// Returns all remaining items from the buffer without blocking.
    pub fn drain(&self) -> Vec<Vec<u8>> {
        let mut items = Vec::new();
        while let Ok(item) = self.rx.try_recv() {
            items.push(item);
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enqueue_and_dequeue_batch() {
        let buf = Buffer::new(4);
        assert!(buf.try_enqueue(vec![1]));
        assert!(buf.try_enqueue(vec![2]));
        assert!(buf.try_enqueue(vec![3]));

        let batch = buf.dequeue_batch(2, Duration::from_secs(1));
        assert_eq!(batch, vec![vec![1], vec![2]]);

        let rest = buf.drain();
        assert_eq!(rest, vec![vec![3]]);
        assert!(buf.drain().is_empty());
    }

    #[test]
    fn full_buffer_drops() {
        let buf = Buffer::new(2);
        assert!(buf.try_enqueue(vec![1]));
        assert!(buf.try_enqueue(vec![2]));
        assert!(!buf.try_enqueue(vec![3]));
    }

    #[test]
    fn dequeue_times_out_when_empty() {
        let buf = Buffer::new(2);
        let batch = buf.dequeue_batch(4, Duration::from_millis(5));
        assert!(batch.is_empty());
    }
}
