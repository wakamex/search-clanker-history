//! Work on many things at once.

use rayon::iter::{ParallelBridge, ParallelIterator};
use std::sync::mpsc;
use std::thread;

/// Runs `work` on the items, in their order and with a state for each thread, and gives `done` each
/// result as soon as it is there.
pub fn in_parallel<T: Send, S, R: Send>(
    items: impl Iterator<Item = T> + Send,
    state: impl Fn() -> S + Send + Sync,
    work: impl Fn(&mut S, T) -> R + Send + Sync,
    done: impl FnMut(R),
) {
    // It has a limit so that few results wait in memory.
    let (send, receive) = mpsc::sync_channel(rayon::current_num_threads());
    thread::scope(|scope| {
        scope.spawn(move || {
            items.par_bridge().for_each_init(state, |state, item| {
                let _ = send.send(work(state, item));
            });
        });
        receive.into_iter().for_each(done);
    });
}
