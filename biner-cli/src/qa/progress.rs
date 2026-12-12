use std::{
    fmt,
    io::{self, Write},
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Progress(Option<Sender<String>>);

impl Progress {
    pub(super) fn stage(&self, label: fmt::Arguments<'_>) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(label.to_string());
        }
    }

    pub(super) fn batch(&self, phase: &str, ids: &[&str]) {
        if self.0.is_none() {
            return;
        }
        if let [id] = ids
            && let Some(method) = crate::testing::case_id(id).rsplit('/').next()
            && method.starts_with("test")
            && super::token(method)
        {
            self.stage(format_args!("{phase}: {method} (1 test)"));
        } else {
            self.stage(format_args!("{phase}: running batch of {}", ids.len()));
        }
    }
}

// Observe the existing operation. Never stream child output, change its deadline,
// or turn a broken progress pipe into a failed QA run.
pub(super) fn run(enabled: bool, execute: impl FnOnce(Progress) -> u8) -> u8 {
    if !enabled {
        return execute(Progress::default());
    }
    let start = Instant::now();
    let code = thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new().spawn_scoped(scope, move || {
            let _ = watch(
                || rx.recv_timeout(Duration::from_secs(30)),
                start,
                io::stderr(),
            );
        });
        if worker.is_err() {
            let _ = writeln!(
                io::stderr(),
                "QA progress unavailable; continuing without it."
            );
            return execute(Progress::default());
        }
        execute(Progress(Some(tx)))
    });
    let result = match code {
        0 => "finished",
        3 => "blocked",
        _ => "failed",
    };
    let _ = line(
        io::stderr(),
        start.elapsed(),
        format_args!("{result} (exit {code})"),
    );
    code
}

fn line(mut out: impl Write, elapsed: Duration, message: fmt::Arguments<'_>) -> io::Result<()> {
    let seconds = elapsed.as_secs();
    writeln!(
        out,
        "[{:02}:{:02}] QA {message}",
        seconds / 60,
        seconds % 60
    )
}

fn watch(
    mut receive: impl FnMut() -> Result<String, RecvTimeoutError>,
    start: Instant,
    mut out: impl Write,
) -> io::Result<()> {
    let mut stage = String::new();
    let mut since = start;
    loop {
        match receive() {
            Ok(next) => {
                stage = next;
                since = Instant::now();
                line(&mut out, start.elapsed(), format_args!("{stage}"))?;
            }
            Err(RecvTimeoutError::Timeout) => {
                let seconds = since.elapsed().as_secs();
                line(
                    &mut out,
                    start.elapsed(),
                    format_args!("{stage} · {seconds}s elapsed"),
                )?;
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heartbeat_reports_the_current_stage_without_advancing_or_claiming_success() {
        let mut events = [
            Ok("Primary".into()),
            Ok("CloudKit peer".into()),
            Err(RecvTimeoutError::Timeout),
            Err(RecvTimeoutError::Disconnected),
        ]
        .into_iter();
        let mut output = Vec::new();
        watch(|| events.next().unwrap(), Instant::now(), &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[2].contains("QA CloudKit peer · "));
        assert!(lines[2].ends_with("s elapsed"));
        assert!(!text.contains("passed"));
    }

    #[test]
    fn reports_only_known_batch_scope_and_safe_method_names() {
        let (tx, rx) = mpsc::channel();
        let progress = Progress(Some(tx));
        progress.batch("Primary", &["App/A/testOne", "App/A/testTwo"]);
        progress.batch("CloudKit peer", &["App/Sync/testImport()"]);
        progress.batch("Optional", &["App/Debug/testPrivate\u{202e}Name"]);
        drop(progress);
        let mut output = Vec::new();
        watch(
            || rx.recv_timeout(Duration::ZERO),
            Instant::now(),
            &mut output,
        )
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("Primary: running batch of 2"));
        assert!(text.contains("CloudKit peer: testImport (1 test)"));
        assert!(text.contains("Optional: running batch of 1"));
        assert!(!text.contains("Private") && !text.contains("testOne") && !text.contains("passed"));
    }
}
