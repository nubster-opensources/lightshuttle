//! Concurrency behaviour of `ProcessRegistry`.
//!
//! `up` starts the resources of a project in parallel, so several records are
//! written to the same file at once, while a `ps` or a `down` from another
//! terminal may read it. Neither a record lost to a concurrent write nor a
//! read of a half-written file is acceptable: the first lets a process escape
//! `down`, the second makes `down` fail.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};

use lightshuttle_runtime::{ProcessRecord, ProcessRegistry};

const WRITER_COUNT: usize = 16;
const RECORDS_PER_WRITER: usize = 25;

fn record_of(writer: usize, index: usize) -> ProcessRecord {
    ProcessRecord {
        resource: format!("resource-{writer}-{index}"),
        pid: u32::try_from(writer * 1000 + index).unwrap_or(u32::MAX),
        started_at_epoch_seconds: 1_700_000_000,
    }
}

#[test]
fn concurrent_records_of_distinct_resources_are_all_kept() {
    let root = tempfile::tempdir().expect("temp root is created");
    let barrier = Arc::new(Barrier::new(WRITER_COUNT));

    let handles: Vec<_> = (0..WRITER_COUNT)
        .map(|writer| {
            let root = root.path().to_path_buf();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let registry = ProcessRegistry::for_project(&root, "demo");
                barrier.wait();
                let mut failures = Vec::new();
                for index in 0..RECORDS_PER_WRITER {
                    if let Err(error) = registry.record(record_of(writer, index)) {
                        failures.push(format!("{error:?}"));
                    }
                }
                failures
            })
        })
        .collect();

    let failures: Vec<String> = handles
        .into_iter()
        .flat_map(|handle| handle.join().expect("writer thread does not panic"))
        .collect();
    assert!(failures.is_empty(), "record failed: {failures:?}");

    let registry = ProcessRegistry::for_project(root.path(), "demo");
    let records = registry.records().expect("registry is readable");
    assert_eq!(records.len(), WRITER_COUNT * RECORDS_PER_WRITER);
}

#[test]
fn readers_never_observe_a_partial_file_while_records_are_written() {
    let root = tempfile::tempdir().expect("temp root is created");
    let is_writing = Arc::new(AtomicBool::new(true));

    let readers: Vec<_> = (0..4)
        .map(|_| {
            let root = root.path().to_path_buf();
            let is_writing = Arc::clone(&is_writing);
            std::thread::spawn(move || {
                let registry = ProcessRegistry::for_project(&root, "demo");
                let mut failures = Vec::new();
                while is_writing.load(Ordering::Acquire) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    if let Err(error) = registry.records() {
                        failures.push(format!("{error:?}"));
                    }
                }
                failures
            })
        })
        .collect();

    let writers: Vec<_> = (0..4)
        .map(|writer| {
            let root = root.path().to_path_buf();
            std::thread::spawn(move || {
                let registry = ProcessRegistry::for_project(&root, "demo");
                let mut failures = Vec::new();
                for index in 0..RECORDS_PER_WRITER * 2 {
                    if let Err(error) = registry.record(record_of(writer, index)) {
                        failures.push(format!("{error:?}"));
                    }
                }
                failures
            })
        })
        .collect();

    let write_failures: Vec<String> = writers
        .into_iter()
        .flat_map(|handle| handle.join().expect("writer thread does not panic"))
        .collect();
    is_writing.store(false, Ordering::Release);
    let read_failures: Vec<String> = readers
        .into_iter()
        .flat_map(|handle| handle.join().expect("reader thread does not panic"))
        .collect();

    assert!(
        write_failures.is_empty(),
        "record failed: {write_failures:?}"
    );
    assert!(read_failures.is_empty(), "read failed: {read_failures:?}");
}
