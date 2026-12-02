use std::time::Duration;

use akari_forwarder::buffer::Buffer;
use divan::counter::BytesCount;

fn main() {
    divan::main();
}

#[divan::bench(args = [1, 16, 64])]
fn buffer_batch(bencher: divan::Bencher, count: usize) {
    let queue = Buffer::new(16384);
    let payload = vec![0u8; 1024];

    bencher
        .counter(BytesCount::new(count * payload.len()))
        .with_inputs(|| vec![payload.clone(); count])
        .bench_local_values(|payloads| {
            for p in payloads {
                assert!(queue.try_enqueue(p), "unexpected dropped payload");
            }
            let batch = queue.dequeue_batch(count, Duration::from_secs(3600));
            assert_eq!(batch.len(), count, "incomplete batch");
            batch
        });
}

#[divan::bench]
fn buffer_full(bencher: divan::Bencher) {
    let queue = Buffer::new(64);
    for _ in 0..64 {
        queue.try_enqueue(vec![0u8; 1024]);
    }

    bencher
        .with_inputs(|| vec![0u8; 1024])
        .bench_local_values(|payload| {
            assert!(
                !queue.try_enqueue(divan::black_box(payload)),
                "full queue accepted a payload"
            );
        });
}
