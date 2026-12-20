//! Reproducibility and the executor behaviour the conformance suite does not pin down.

use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;

use openraft_rt::AsyncRuntime;
use openraft_rt::Instant;
use openraft_rt::Mpsc;
use openraft_rt::MpscReceiver;
use openraft_rt::MpscSender;
use openraft_rt::testing::Suite;
use openraft_rt_sim::Schedule;
use openraft_rt_sim::SimInstant;
use openraft_rt_sim::SimRuntime;
use rand::RngExt;

fn suite_trace(seed: u64, schedule: Schedule) -> Vec<String> {
    let mut rt = SimRuntime::with_seed(seed);
    rt.set_schedule(schedule);
    rt.record_trace(true);
    Suite::<SimRuntime>::test_all_on(&mut rt);
    rt.take_trace()
}

#[test]
fn same_seed_same_trace() {
    let first = suite_trace(7, Schedule::Fifo);
    let second = suite_trace(7, Schedule::Fifo);

    for kind in ["spawn ", "poll ", "wake ", "timer+ ", "fire ", "advance ", "rng "] {
        assert!(
            first.iter().any(|event| event.starts_with(kind)),
            "trace has no {kind:?} event"
        );
    }
    if let Some(at) = first.iter().zip(&second).position(|(a, b)| a != b) {
        panic!("traces diverge at event {at}: {:?} vs {:?}", first[at], second[at]);
    }
    assert_eq!(first.len(), second.len());
}

#[test]
fn random_schedule_replays_its_seed() {
    let first = suite_trace(7, Schedule::Random);
    let second = suite_trace(7, Schedule::Random);

    if let Some(at) = first.iter().zip(&second).position(|(a, b)| a != b) {
        panic!("traces diverge at event {at}: {:?} vs {:?}", first[at], second[at]);
    }
    assert_eq!(first.len(), second.len());
    assert_ne!(first, suite_trace(7, Schedule::Fifo), "the random schedule ran as FIFO");
    assert_ne!(first, suite_trace(8, Schedule::Random), "two seeds drew one schedule");
}

/// The order in which four tasks, spawned together, are first polled.
fn first_poll_order(seed: u64, schedule: Schedule) -> Vec<u32> {
    let mut rt = SimRuntime::with_seed(seed);
    rt.set_schedule(schedule);
    rt.block_on(async {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut handles = Vec::new();
        for id in 0..4 {
            let order = order.clone();
            handles.push(SimRuntime::spawn(async move { order.lock().unwrap().push(id) }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        order.lock().unwrap().clone()
    })
}

#[test]
fn random_schedule_draws_the_poll_order() {
    for seed in 0..8 {
        assert_eq!(first_poll_order(seed, Schedule::Fifo), [0, 1, 2, 3]);
    }

    let orders: BTreeSet<_> = (0..32).map(|seed| first_poll_order(seed, Schedule::Random)).collect();
    assert!(orders.len() > 1, "32 seeds drew one poll order: {orders:?}");
    for order in &orders {
        let mut ids = order.clone();
        ids.sort();
        assert_eq!(ids, [0, 1, 2, 3]);
    }
}

/// Lets the other ready tasks run before this one continues.
async fn yield_now() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await
}

/// Two tasks add one to a counter without a lock held across their yield; returns the final count.
/// FIFO always runs the read and the write of the first task before the read of the second.
fn racy_count(seed: u64, schedule: Schedule) -> u32 {
    let mut rt = SimRuntime::with_seed(seed);
    rt.set_schedule(schedule);
    rt.block_on(async {
        let counter = Arc::new(Mutex::new(0));
        let first = counter.clone();
        let first = SimRuntime::spawn(async move {
            let read = *first.lock().unwrap();
            yield_now().await;
            *first.lock().unwrap() = read + 1;
        });
        let second = counter.clone();
        let second = SimRuntime::spawn(async move {
            yield_now().await;
            let read = *second.lock().unwrap();
            *second.lock().unwrap() = read + 1;
        });
        first.await.unwrap();
        second.await.unwrap();
        *counter.lock().unwrap()
    })
}

#[test]
fn random_schedule_runs_an_interleaving_that_fifo_does_not() {
    for seed in 0..8 {
        assert_eq!(racy_count(seed, Schedule::Fifo), 2);
    }
    let lost = (0..32).filter(|&seed| racy_count(seed, Schedule::Random) == 1).count();
    assert!(lost > 0, "none of 32 seeds lost an update");
}

/// The trace events of four timers that share a deadline, in the order they fire.
fn equal_deadline_fires(seed: u64, schedule: Schedule) -> Vec<String> {
    let mut rt = SimRuntime::with_seed(seed);
    rt.set_schedule(schedule);
    rt.record_trace(true);
    rt.block_on(async {
        let deadline = SimInstant::now() + Duration::from_millis(5);
        let handles: Vec<_> = (0..4).map(|_| SimRuntime::spawn(SimRuntime::sleep_until(deadline))).collect();
        for handle in handles {
            handle.await.unwrap();
        }
    });
    rt.take_trace().into_iter().filter(|event| event.starts_with("fire ")).collect()
}

#[test]
fn random_schedule_draws_the_order_of_equal_deadlines() {
    let created = equal_deadline_fires(0, Schedule::Fifo);
    assert_eq!(created.len(), 4);
    assert!(created.is_sorted(), "FIFO fired out of creation order: {created:?}");

    let orders: BTreeSet<_> = (0..32).map(|seed| equal_deadline_fires(seed, Schedule::Random)).collect();
    assert!(orders.len() > 1, "32 seeds drew one fire order: {orders:?}");
    for order in &orders {
        let mut fires = order.clone();
        fires.sort();
        assert_eq!(fires, created);
    }
}

#[test]
fn schedule_parses_its_names() {
    assert_eq!("fifo".parse(), Ok(Schedule::Fifo));
    assert_eq!("random".parse(), Ok(Schedule::Random));
    assert!("lifo".parse::<Schedule>().is_err());
}

#[test]
fn virtual_time_does_not_wait() {
    SimRuntime::new(1).block_on(async {
        let wall = std::time::Instant::now();
        let start = SimInstant::now();

        SimRuntime::sleep(Duration::from_secs(3600)).await;

        assert_eq!(SimInstant::now() - start, Duration::from_secs(3600));
        assert!(wall.elapsed() < Duration::from_secs(1));
    });
}

#[test]
fn equal_deadlines_fire_in_creation_order() {
    SimRuntime::new(1).block_on(async {
        let (tx, mut rx) = <SimRuntime as AsyncRuntime>::Mpsc::channel::<u32>(8);
        let deadline = SimInstant::now() + Duration::from_millis(5);
        let mut sleeps = Vec::new();
        for id in 0..4 {
            let sleep = SimRuntime::sleep_until(deadline);
            sleeps.push((id, sleep));
        }
        // Spawning in reverse polls the sleeps for the first time in reverse creation order.
        for (id, sleep) in sleeps.into_iter().rev() {
            let tx = tx.clone();
            let _detached = SimRuntime::spawn(async move {
                sleep.await;
                tx.send(id).await.unwrap();
            });
        }
        drop(tx);

        let mut order = Vec::new();
        while let Some(id) = rx.recv().await {
            order.push(id);
        }
        assert_eq!(order, vec![0, 1, 2, 3]);
    });
}

#[test]
fn task_panic_is_reported_through_join_handle() {
    SimRuntime::new(1).block_on(async {
        let handle = SimRuntime::spawn(async { panic!("boom") });
        let err = handle.await.unwrap_err();
        assert!(SimRuntime::is_panic(&err));
        assert_eq!(err.to_string(), "task panicked: boom");
    });
}

#[test]
fn spawn_blocking_is_unsupported() {
    SimRuntime::new(1).block_on(async {
        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_closure = ran.clone();

        let res = SimRuntime::spawn_blocking(move || ran_in_closure.store(true, Ordering::Relaxed)).await;

        let err = res.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        assert!(!ran.load(Ordering::Relaxed));
    });
}

#[test]
#[should_panic(expected = "rt-sim: deadlock")]
fn deadlock_panics_instead_of_hanging() {
    SimRuntime::new(1).block_on(std::future::pending::<()>());
}

#[test]
fn thread_rng_follows_the_seed() {
    let draws = |seed: u64| -> Vec<u64> {
        SimRuntime::with_seed(seed).block_on(async { (0..4).map(|_| SimRuntime::thread_rng().random()).collect() })
    };
    let first = draws(1);
    assert_eq!(first, draws(1));
    assert_ne!(first, draws(2));
    assert!(
        first.windows(2).any(|pair| pair[0] != pair[1]),
        "successive thread_rng() calls all returned the same first draw"
    );
}
