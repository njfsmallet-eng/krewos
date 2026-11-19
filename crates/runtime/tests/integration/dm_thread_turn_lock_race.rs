//! Barrier stress tests for the per-thread DM turn lock (`test-seams`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use krewos_runtime::{
    RuntimeApiState, RuntimeEventBus,
    test_seams::{
        dm_thread_turn_lock_force_release_held_slot, dm_thread_turn_lock_map_len,
        dm_thread_turn_lock_try_acquire,
    },
};

const WORKERS: usize = 8;
const ROUNDS: usize = 20;

#[test]
fn dm_thread_turn_lock_never_has_two_holders_under_barrier_stress() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());

    for round in 0..ROUNDS {
        let thread_id = format!("dm-thread-barrier-{round}");
        let barrier = Arc::new(Barrier::new(WORKERS + 1));
        let holders = Arc::new(AtomicUsize::new(0));
        let violations = Arc::new(AtomicUsize::new(0));
        let winners = Arc::new(AtomicUsize::new(0));

        let tried = Arc::new(AtomicUsize::new(0));
        let handles = (0..WORKERS)
            .map(|_| {
                let state = state.clone();
                let barrier = Arc::clone(&barrier);
                let holders = Arc::clone(&holders);
                let violations = Arc::clone(&violations);
                let winners = Arc::clone(&winners);
                let tried = Arc::clone(&tried);
                let thread_id = thread_id.clone();
                thread::spawn(move || {
                    barrier.wait();
                    let guard = dm_thread_turn_lock_try_acquire(&state, &thread_id);
                    if guard.is_some() {
                        winners.fetch_add(1, Ordering::SeqCst);
                        let prev = holders.fetch_add(1, Ordering::SeqCst);
                        if prev != 0 {
                            violations.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    tried.fetch_add(1, Ordering::SeqCst);
                    while tried.load(Ordering::SeqCst) < WORKERS {
                        thread::yield_now();
                    }
                    if guard.is_some() {
                        holders.fetch_sub(1, Ordering::SeqCst);
                    }
                    drop(guard);
                })
            })
            .collect::<Vec<_>>();

        barrier.wait();
        for handle in handles {
            handle.join().expect("worker join");
        }

        assert_eq!(
            violations.load(Ordering::SeqCst),
            0,
            "round {round}: two threads must never hold the same thread lock"
        );
        assert_eq!(
            winners.load(Ordering::SeqCst),
            1,
            "round {round}: exactly one worker must acquire the lock"
        );
        assert_eq!(
            dm_thread_turn_lock_map_len(&state),
            0,
            "round {round}: map must be empty after all guards drop"
        );
    }
}

#[test]
fn dm_thread_turn_guard_drop_only_removes_own_map_entry() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let thread_id = "dm-thread-stale-token";

    let g1 = dm_thread_turn_lock_try_acquire(&state, thread_id).expect("g1 acquire");
    dm_thread_turn_lock_force_release_held_slot(&g1);

    let g2 = dm_thread_turn_lock_try_acquire(&state, thread_id)
        .expect("g2 acquire after g1 slot cleared");
    assert_eq!(
        dm_thread_turn_lock_map_len(&state),
        1,
        "newer holder must own the thread slot"
    );

    drop(g1);
    assert_eq!(
        dm_thread_turn_lock_map_len(&state),
        1,
        "stale g1 drop must not clear g2's slot"
    );
    assert!(
        dm_thread_turn_lock_try_acquire(&state, thread_id).is_none(),
        "thread must stay busy while g2 holds it"
    );

    drop(g2);
    assert_eq!(dm_thread_turn_lock_map_len(&state), 0);
    assert!(
        dm_thread_turn_lock_try_acquire(&state, thread_id).is_some(),
        "thread must be acquirable after the current holder drops"
    );
}

#[test]
fn dm_thread_turn_lock_map_empty_after_guard_panics() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let thread_id = "dm-thread-panic-release";

    let result = catch_unwind(AssertUnwindSafe(|| {
        let _guard =
            dm_thread_turn_lock_try_acquire(&state, thread_id).expect("first acquire must succeed");
        panic!("simulated turn failure");
    }));
    assert!(result.is_err(), "panic must propagate");
    assert_eq!(
        dm_thread_turn_lock_map_len(&state),
        0,
        "map entry must be removed when the guard unwinds from a panic"
    );
    assert!(
        dm_thread_turn_lock_try_acquire(&state, thread_id).is_some(),
        "thread must be acquirable again after panic cleanup"
    );
}
