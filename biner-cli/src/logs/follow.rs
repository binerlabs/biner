use super::*;
use crate::{
    build_process,
    build_report::{FailureCode, Stream},
    operation::Deadline,
};
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Lines {
    line: Vec<u8>,
    total: usize,
    emitted: u32,
    malformed: usize,
    clipped: bool,
}
impl Lines {
    fn feed(
        &mut self,
        bytes: &[u8],
        limit: u32,
        mut event: impl FnMut(&RawEvent<'_>, &mut bool) -> io::Result<bool>,
    ) -> io::Result<bool> {
        self.total += bytes.len();
        if self.total > LOG_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if self.line.len() + part.len() > 64 * 1024 {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            self.line.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            match serde_json::from_slice::<RawEvent<'_>>(&self.line) {
                Ok(row) => {
                    if event(&row, &mut self.clipped)? {
                        self.emitted += 1;
                    }
                }
                Err(_) => self.malformed += 1,
            }
            self.line.clear();
            if self.emitted == limit {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
fn stream(
    common: &Common,
    role: Role,
    limit: u32,
    writer: &mut impl Write,
    lines: &mut Lines,
) -> Outcome<&'static str> {
    let deadline = Deadline(Instant::now() + Duration::from_secs(common.timeout));
    let host = runtime::system_host()?;
    let mut report = Report::<ResultFields>::new("logs");
    let rt = Runtime::resolve(
        &host,
        common.project.as_deref(),
        role,
        false,
        &mut report,
        deadline,
    )?;
    rt.require_active()?;
    let bundle = rt.bundle_id()?;
    let app = installed(&rt, bundle)?;
    let predicate = app.predicate(bundle).ok_or_else(installed_error)?;
    let mut cmd = rt.tool("simctl");
    cmd.args([
        "spawn",
        rt.pin(),
        "log",
        "stream",
        "--style",
        "ndjson",
        "--predicate",
        &predicate,
        "--info",
    ]);
    let mut failed = false;
    let run = build_process::observe_until(
        cmd,
        deadline.left()?,
        io::sink(),
        &mut false,
        |channel, bytes| {
            let (Stream::Stdout, Some(bytes)) = (channel, bytes) else {
                return false;
            };
            let feed = lines.feed(bytes, limit, |event, clipped| {
                if !app.attributed(event, bundle) {
                    return Ok(false);
                }
                let entry = Entry {
                    timestamp: rt.clean(event.timestamp, clipped),
                    severity: event.message_type.as_deref().map(|s| rt.clean(s, clipped)),
                    category: event.category.as_deref().map(|s| rt.clean(s, clipped)),
                    message: rt.clean(&event.event_message, clipped),
                    source: "unified_log",
                };
                serde_json::to_writer(
                    &mut *writer,
                    &serde_json::json!({"schema_version":1,"type":"event","entry":entry}),
                )?;
                writeln!(writer)?;
                writer.flush()?;
                Ok(true)
            });
            failed = feed.is_err();
            feed.unwrap_or(true)
        },
    );
    if failed {
        return Err(Failed::new(
            "stream_limit_or_io",
            "Stream input exceeded its bound or output failed.",
        ));
    }
    match run.failure {
        Some(FailureCode::Timeout) => Ok("duration_limit"),
        Some(code) => Err((code, "Log stream interrupted.".into()).into()),
        None if lines.emitted == limit => Ok("entry_limit"),
        None => Err(Failed::blocked(
            "stream_ended",
            "App log stream ended before its limit; verify the active simulator and log support.",
        )),
    }
}
pub(crate) fn follow(common: Common, role: Role, limit: u32) -> u8 {
    let mut writer = io::stdout().lock();
    let mut lines = Lines::default();
    let outcome = stream(&common, role, limit, &mut writer, &mut lines);
    let (code, reason) = match outcome {
        Ok(s) => (0, s),
        Err(e) => (if e.blocked { 3 } else { 1 }, e.code),
    };
    crate::profile::outcome(
        if code == 0 {
            "COMPLETED"
        } else if code == 3 {
            "BLOCKED"
        } else {
            "FAIL"
        },
        (code != 0).then_some(reason),
    );
    let end = serde_json::json!({"schema_version":1,"type":"end","reason":reason,"exit_code":code,"events":lines.emitted,"malformed":lines.malformed,"truncated":lines.clipped||!lines.line.is_empty()});
    if writeln!(writer, "{end}")
        .and_then(|_| writer.flush())
        .is_err()
    {
        return 1;
    }
    code
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_stream_filters_before_emission_and_caps_bytes() {
        let mut l = Lines::default();
        let mut messages = Vec::new();
        let mut event = |e: &RawEvent<'_>, clipped: &mut bool| {
            if e.subsystem.as_deref() != Some("example") {
                return Ok(false);
            }
            messages.push(crate::build_report::field(&e.event_message, clipped));
            Ok(true)
        };
        assert!(
            !l.feed(
                b"invalid\n{\"timestamp\":\"1\",\"eventMessage\":\"other\"}\n{\"time",
                1,
                &mut event
            )
            .unwrap()
        );
        assert!(l.feed(b"stamp\":\"2\",\"subsystem\":\"example\",\"eventMessage\":\"token=private\"}\nextra\n",1,&mut event).unwrap());
        assert_eq!(l.malformed, 1);
        assert_eq!(messages.len(), 1);
        assert!(!messages[0].contains("private"));
        assert!(l.feed(&vec![b'x'; 65537], 2, |_, _| Ok(true)).is_err());
    }
}
