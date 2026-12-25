//! The audio callback must not allocate, whatever arrives.

use remote_audio::codec::Pcm16Decoder;
use remote_audio::packet::{Codec, MAX_PACKET_BYTES, Packetizer};
use remote_audio::receiver::Receiver;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: passes every call on to the system allocator unchanged; the counter does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|count| count.set(count.get() + 1));
        // SAFETY: the caller keeps the rules of `GlobalAlloc::alloc`, which are the same here.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        ALLOCATIONS.with(|count| count.set(count.get() + 1));
        // SAFETY: `pointer` came from `System.alloc` above with the same layout.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn receiver_never_allocates_after_creation() {
    let mut receiver = Receiver::new(Pcm16Decoder::new());
    let mut packetizers = [1, 2].map(|stream| Packetizer::new(Codec::Pcm16, 120, 1, stream, 0).unwrap());
    let mut packet = [0; MAX_PACKET_BYTES];
    let mut out = [0.0; 960];
    let before = ALLOCATIONS.with(Cell::get);
    for block in 0..6000u64 {
        let now = block * 10_000_000;
        for n in 0..4 {
            // Lost packets, a break of one second, then another sender.
            let packetizer = &mut packetizers[usize::from(block >= 3000)];
            let length = packetizer.write(&[n; 480], 0, &mut packet).unwrap();
            if (block * 4 + u64::from(n)) % 37 > 1 && !(2900..3000).contains(&block) {
                receiver.on_packet(&packet[..length], now);
            }
        }
        receiver.on_packet(b"noise", now);
        receiver.pull(&mut out, now);
        receiver.link(now);
    }
    assert_eq!(ALLOCATIONS.with(Cell::get), before);
    let counters = receiver.counters();
    assert!(counters.missing > 0 && counters.interruptions == 1 && counters.refused == 6000, "{counters:?}");
}
