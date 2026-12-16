//! Bounded private H.264 recording of the active pinned simulator through `simctl io recordVideo`.
use crate::{
    build, build_process,
    operation::{self, Failed, Outcome},
    runtime::Runtime,
};
use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Stdio},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(50);
const LOG_LIMIT: u64 = 64 * 1024;

#[derive(Serialize)]
pub(crate) struct Video {
    pub path: String,
    pub duration_ms: u64,
    pub bytes: u64,
}

/// One `simctl io recordVideo` process group writing into a private 0700 staging directory.
/// Dropping an unfinished recorder kills the group and discards the partial video.
pub(crate) struct Recorder {
    child: Child,
    dir: PathBuf,
    path: PathBuf,
    log: PathBuf,
    started: Instant,
    finished: bool,
}

fn recording_failed() -> Failed {
    Failed::new(
        "recording_failed",
        "simctl could not record the active pinned simulator. Check that the pin is booted and retry.",
    )
}

impl Recorder {
    pub(crate) fn start(rt: &Runtime<'_>) -> Outcome<Self> {
        rt.require_active()?;
        let base = build::private_cache(&rt.host.home, &rt.root)?;
        let dir = tempfile::Builder::new()
            .prefix("video-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(base)?
            .keep();
        let path = dir.join("recording.mp4");
        let log = dir.join("recordVideo.log");
        let log_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&log)
        {
            Ok(file) => file,
            Err(e) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(e.into());
            }
        };
        let mut command = rt.tool("simctl");
        command
            .args(["io", rt.pin(), "recordVideo", "--codec=h264"])
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log_file)
            .process_group(0);
        let child = match command.spawn() {
            Ok(child) => child,
            Err(_) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(recording_failed());
            }
        };
        // Dropping the recorder on any failure below stops the group and removes the staging directory.
        let mut recorder = Self {
            child,
            dir,
            path,
            log,
            started: Instant::now(),
            finished: false,
        };
        let ready = rt.deadline.capped(Duration::from_secs(10));
        loop {
            if build_process::cancelled() {
                return Err(Failed::new("cancelled", "Recording was cancelled."));
            }
            if recorder.child.try_wait()?.is_some() {
                return Err(recording_failed());
            }
            if recorder.started_logged() {
                recorder.started = Instant::now();
                return Ok(recorder);
            }
            rt.deadline.left()?;
            let left = ready.left().map_err(|_| recording_failed())?;
            thread::sleep(left.min(POLL));
        }
    }

    /// simctl prints `Recording started` to stderr once the first frame is captured.
    fn started_logged(&self) -> bool {
        let mut text = Vec::new();
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.log)
            .and_then(|file| file.take(LOG_LIMIT).read_to_end(&mut text))
            .is_ok()
            && text
                .windows(b"Recording started".len())
                .any(|w| w == b"Recording started")
    }

    fn group(&self) -> libc::pid_t {
        -(self.child.id() as libc::pid_t)
    }

    /// Stops with SIGINT so simctl finalizes the file, then validates the private MP4.
    pub(crate) fn finish(mut self, rt: &Runtime<'_>) -> Outcome<(PathBuf, Video)> {
        let left = rt.deadline.left()?;
        let group = self.group();
        unsafe { libc::kill(group, libc::SIGINT) };
        let duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let until = Instant::now() + left.min(Duration::from_secs(20));
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= until {
                break None;
            }
            thread::sleep(POLL);
        };
        // xcrun may have forked simctl; the file is final only once the whole group exits.
        let drained = status.is_some()
            && loop {
                if unsafe { libc::kill(group, 0) } != 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    break true;
                }
                if Instant::now() >= until {
                    break false;
                }
                thread::sleep(POLL);
            };
        if !drained {
            unsafe { libc::kill(group, libc::SIGKILL) };
            let _ = self.child.wait();
            return Err(Failed::new(
                "recording_unfinalized",
                "simctl did not finalize the recording in time; the partial video was discarded.",
            ));
        }
        if !status.is_some_and(|s| s.success()) {
            return Err(recording_failed());
        }
        let bytes = self.validate().map_err(|_| recording_failed())?;
        self.finished = true;
        let video = Video {
            path: build::path_text(&self.path),
            duration_ms,
            bytes,
        };
        Ok((self.path.clone(), video))
    }

    fn validate(&self) -> std::io::Result<u64> {
        operation::owned_path(&self.dir, &self.path, false)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)?;
        let mut head = [0; 12];
        file.read_exact(&mut head)?;
        if &head[4..8] != b"ftyp" {
            return Err(std::io::Error::other("not an MP4 file"));
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        build::private_file(&file)?;
        file.sync_all()?;
        Ok(file.metadata()?.len())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            unsafe { libc::kill(self.group(), libc::SIGKILL) };
            let _ = self.child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}
