use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[test]
fn watched_file_matches_its_path_and_sibling_temporaries() {
    let watched = Path::new(r"C:\Users\me\config.json");
    assert!(matches_watched(watched, watched));
    assert!(matches_watched(
        Path::new(r"C:\Users\me\config.json.tmp"),
        watched
    ));
    assert!(!matches_watched(
        Path::new(r"C:\Users\me\other.json"),
        watched
    ));
    assert!(!matches_watched(
        Path::new(r"C:\Other\config.json"),
        watched
    ));
    assert!(matches_watched(
        Path::new(r"c:\users\ME\CONFIG.JSON"),
        watched
    ));
}

#[test]
fn debounce_coalesces_a_burst_and_can_close() {
    let pulse = Arc::new(Pulse::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = {
        let pulse = Arc::clone(&pulse);
        let calls = Arc::clone(&calls);
        std::thread::spawn(move || {
            debounce_loop(pulse, Duration::from_millis(80), move || {
                calls.fetch_add(1, Ordering::SeqCst);
                let _ = tx.send(());
            })
        })
    };

    for _ in 0..10 {
        pulse.notify();
    }
    rx.recv_timeout(Duration::from_secs(2))
        .expect("burst triggers one callback");
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "the burst must only trigger one callback"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    pulse.notify();
    rx.recv_timeout(Duration::from_secs(2))
        .expect("second change triggers another callback");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // A closed pulse wakes and stops the debounce thread promptly
    let pulse = Arc::clone(&pulse);
    pulse.close();
    worker.join().expect("debounce thread exits cleanly");
}

#[test]
fn closing_an_idle_pulse_exits_without_waiting() {
    let pulse = Arc::new(Pulse::default());
    let worker = {
        let pulse = Arc::clone(&pulse);
        std::thread::spawn(move || {
            debounce_loop(pulse, Duration::from_secs(60), || {});
        })
    };
    pulse.close();
    worker.join().expect("closed debounce thread exits");
}
