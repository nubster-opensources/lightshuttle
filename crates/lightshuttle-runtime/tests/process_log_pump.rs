//! Behaviour of the pump that copies a supervised process's output into its
//! log buffer: it must read bytes, never judge them, and never stop before
//! the stream ends.
//!
//! A pump that stopped on the first byte that is not valid UTF-8 would drop
//! its reader, close the pipe, and the process would take a broken pipe on
//! its next write while every later log line vanished. Programs write
//! non-UTF-8 all the time: a Windows console program speaks the OEM code
//! page, and plenty of tools emit Latin-1.
//!
//! Every test drives a real [`ProcessRuntime`] and reads the logs back through
//! it, polling until a deadline rather than betting on a fixed delay. The
//! process is always stopped before any assertion runs, so a failing
//! assertion cannot leave it behind.
//!
//! The probe programs are deliberately raw-byte writers. On Windows,
//! `cmd /C echo` would only emit non-UTF-8 when the console code page is not
//! 65001, which depends on the machine; `powershell`, shipped with every
//! supported Windows, writes exact bytes to its standard output stream.

use lightshuttle_runtime::InstanceScope;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use futures::StreamExt;

use lightshuttle_runtime::{ContainerStatus, ProcessRuntime, ResourceId};
use lightshuttle_spec::ProcessSpec;

/// The documented upper bound of one chunk, in bytes.
const MAX_LINE_BYTES: usize = 64 * 1024;

const DEADLINE: Duration = Duration::from_secs(15);

/// Wait between the offending output and the following line, long enough for
/// a pump that stops on it to have closed the pipe before the next write.
#[cfg(unix)]
const PAUSE: &str = "sleep 1";

/// Command writing the bytes `x 0xFF y`, a newline, a pause, then `after`.
#[cfg(unix)]
fn invalid_utf8_then_after() -> Vec<String> {
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        format!("printf 'x\\377y\\n'; {PAUSE}; echo after"),
    ]
}

#[cfg(windows)]
fn invalid_utf8_then_after() -> Vec<String> {
    let script = "$o=[Console]::OpenStandardOutput(); \
        $b=[byte[]](120,255,121,10); $o.Write($b,0,4); $o.Flush(); \
        Start-Sleep -Seconds 1; \
        $a=[byte[]](97,102,116,101,114,10); $o.Write($a,0,6); $o.Flush()";
    vec![
        "powershell".to_owned(),
        "-NoProfile".to_owned(),
        "-NonInteractive".to_owned(),
        "-Command".to_owned(),
        script.to_owned(),
    ]
}

/// Command writing 200000 `a` bytes without a newline, then `\nafter\n`.
#[cfg(unix)]
fn long_line_then_after() -> Vec<String> {
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        "head -c 200000 /dev/zero | tr '\\0' a; printf '\\nafter\\n'".to_owned(),
    ]
}

#[cfg(windows)]
fn long_line_then_after() -> Vec<String> {
    let script = "$o=[Console]::OpenStandardOutput(); \
        $b=[byte[]](,[byte]97*200000); $o.Write($b,0,200000); \
        $a=[byte[]](10,97,102,116,101,114,10); $o.Write($a,0,7); $o.Flush()";
    vec![
        "powershell".to_owned(),
        "-NoProfile".to_owned(),
        "-NonInteractive".to_owned(),
        "-Command".to_owned(),
        script.to_owned(),
    ]
}

/// What a probe left behind: every chunk it logged and how it ended.
struct Observation {
    chunks: Vec<Vec<u8>>,
    status: ContainerStatus,
}

fn contains_after(chunks: &[Vec<u8>]) -> bool {
    chunks.iter().any(|chunk| chunk == b"after")
}

/// Runs `command` to completion (or the deadline), then stops it, and
/// returns what was observed. Never asserts: the caller does, once the
/// process is cleaned up.
async fn run_probe(command: Vec<String>) -> Observation {
    let tmp = tempfile::tempdir().expect("temp dir is created");
    let runtime = ProcessRuntime::new(tmp.path());
    let spec = ProcessSpec::new(
        "proj_probe".to_owned(),
        InstanceScope::primary("proj"),
        "probe".to_owned(),
        command,
    );
    let id: ResourceId = runtime
        .start(&spec, IpAddr::V4(Ipv4Addr::LOCALHOST))
        .await
        .expect("process starts");

    let deadline = tokio::time::Instant::now() + DEADLINE;
    let observation = loop {
        let mut stream = runtime
            .logs(&id, false)
            .await
            .expect("logs are available for a process this runtime started");
        let mut chunks = Vec::new();
        while let Some(chunk) = stream.next().await {
            chunks.push(chunk.expect("a log chunk reads without error").bytes);
        }
        let status = runtime
            .inspect(&id)
            .await
            .expect("a started process can be inspected");
        let has_ended = matches!(status, ContainerStatus::Stopped { .. });
        if (has_ended && contains_after(&chunks)) || tokio::time::Instant::now() >= deadline {
            break Observation { chunks, status };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // Bounded: cleanup must never turn a failing assertion into a hang.
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        runtime.stop(&id, Duration::from_secs(2)),
    )
    .await;
    observation
}

#[tokio::test]
async fn a_line_that_is_not_utf8_does_not_stop_the_logs_that_follow() {
    let observation = run_probe(invalid_utf8_then_after()).await;

    assert!(
        observation.chunks.iter().any(|c| c == &[b'x', 0xFF, b'y']),
        "the offending line must be kept byte for byte, got {:?}",
        observation.chunks
    );
    assert!(
        contains_after(&observation.chunks),
        "the line after the non-UTF-8 one must still be logged, got {:?}",
        observation.chunks
    );
}

#[tokio::test]
async fn a_line_that_is_not_utf8_does_not_break_the_process_pipe() {
    let observation = run_probe(invalid_utf8_then_after()).await;

    assert_eq!(
        observation.status,
        ContainerStatus::Stopped { exit_code: Some(0) },
        "the process must end normally: a dropped reader would have handed it \
         a broken pipe on its next write"
    );
}

#[tokio::test]
async fn a_line_longer_than_the_bound_is_split_without_losing_a_byte() {
    let observation = run_probe(long_line_then_after()).await;

    let longest = observation.chunks.iter().map(Vec::len).max().unwrap_or(0);
    assert!(
        longest <= MAX_LINE_BYTES,
        "no chunk may exceed {MAX_LINE_BYTES} bytes, the longest was {longest}"
    );

    let line: Vec<u8> = observation
        .chunks
        .iter()
        .filter(|chunk| chunk.as_slice() != b"after")
        .flatten()
        .copied()
        .collect();
    assert_eq!(
        line.len(),
        200_000,
        "every byte of the long line must arrive"
    );
    assert!(line.iter().all(|byte| *byte == b'a'));
    assert!(
        contains_after(&observation.chunks),
        "the line after the long one must still be logged"
    );
}
