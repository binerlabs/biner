use crate::{
    build,
    operation::{self, Common, Failed, Outcome, Report, Role},
    runtime::{self, Runtime},
};
use serde::Serialize;
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

#[derive(Default, Serialize)]
pub(crate) struct ResultFields {
    simulator_role: Role,
    requested_bundle_id: Option<String>,
    foreground_verified: bool,
    path: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    captured_at_unix: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<crate::preview::Preview>,
}

pub(crate) fn run(common: Common, role: Role, output: Option<&Path>, preview: bool) -> u8 {
    Report::<ResultFields>::perform("screenshot", &common, |report, deadline| {
        report.result.simulator_role = role;
        let host = runtime::system_host()?;
        let rt = Runtime::resolve(
            &host,
            common.project.as_deref(),
            role,
            false,
            report,
            deadline,
        )?;
        let published = capture(&rt, output, !common.json, report, |_| Ok(true))?;
        if preview {
            let small = crate::preview::write(&published)?;
            if !common.json {
                report.text.push(format!(
                    "Preview {} × {}: {}",
                    small.width, small.height, small.path
                ));
            }
            report.result.preview = Some(small);
        }
        Ok(())
    })
}

pub(crate) fn capture(
    rt: &Runtime<'_>,
    output: Option<&Path>,
    text: bool,
    report: &mut Report<ResultFields>,
    mut accept: impl FnMut(&mut fs::File) -> Outcome<bool>,
) -> Outcome<PathBuf> {
    let host = rt.host;
    report.result.simulator_role = rt.role;
    report.result.requested_bundle_id = rt.selected.bundle_id.clone();
    rt.require_active()?;
    let explicit = output
        .map(|path| destination(&host.cwd, path))
        .transpose()?;
    let parent = match &explicit {
        Some(path) => path.parent().unwrap().to_owned(),
        None => build::private_cache(&host.home, &rt.root)?,
    };
    let staging = tempfile::Builder::new()
        .prefix("screen-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&parent)?;
    let path = staging.path().join("capture.png");
    report.stage = "capturing";
    let (file, (width, height)) = loop {
        rt.sim_success(
            &[
                OsStr::new("io"),
                rt.pin().as_ref(),
                OsStr::new("screenshot"),
                OsStr::new("--type=png"),
                path.as_os_str(),
            ],
            "capture_failed",
        )?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let meta = operation::owned_path(staging.path(), &path, false)?;
        let size = png_dimensions(&mut file, meta.len()).map_err(|_| {
            Failed::new(
                "invalid_screenshot",
                "simctl did not produce a complete supported PNG.",
            )
        })?;
        if accept(&mut file)? {
            break (file, size);
        }
        // Discard only our unpublished probe, never an existing capture.
        fs::remove_file(&path)?;
        rt.require_active()?;
    };
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    build::private_file(&file)?;
    file.sync_all()?;
    let captured = operation::now();
    rt.require_active()?;
    let published = if let Some(output) = explicit {
        destination(&host.cwd, &output)?;
        publish(&path, &output)?;
        output
    } else {
        staging.keep().join("capture.png")
    };
    report.stage = "device_captured";
    report.result.path = Some(build::path_text(&published));
    report.result.width = Some(width);
    report.result.height = Some(height);
    report.result.captured_at_unix = Some(captured);
    report.artifact("device_screenshot", &published);
    if text {
        report.text.push(format!(
            "{width} × {height} PNG; foreground app not verified"
        ));
    }
    Ok(published)
}

fn bad_output() -> Failed {
    Failed::new(
        "unsafe_output",
        "Choose an unused .png path in a canonical, owner-controlled directory without symbolic links or traversal.",
    )
}

fn destination(cwd: &Path, path: &Path) -> Outcome<PathBuf> {
    if path
        .extension()
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("png"))
        || path.components().any(|part| part == Component::ParentDir)
        || path
            .to_str()
            .is_none_or(|p| p.chars().any(char::is_control))
    {
        return Err(bad_output());
    }
    let full: PathBuf = cwd.join(path).components().collect();
    let parent = full.parent().ok_or_else(bad_output)?;
    match parent.canonicalize() {
        Ok(canonical) if canonical == parent => {}
        // macOS temporary and /var paths are links into /private; name the real directory.
        Ok(canonical) => {
            return Err(Failed::new(
                "unsafe_output",
                format!(
                    "The output directory resolves through a symbolic link. Use its canonical path instead: {} (for example $(realpath \"$TMPDIR\") on macOS).",
                    build::path_text(&canonical)
                ),
            ));
        }
        Err(_) => return Err(bad_output()),
    }
    let uid = unsafe { libc::geteuid() };
    for (i, ancestor) in parent.ancestors().enumerate() {
        let meta = ancestor.symlink_metadata().map_err(|_| bad_output())?;
        if !meta.is_dir()
            || if i == 0 {
                meta.uid() != uid || meta.mode() & 0o022 != 0
            } else {
                (meta.uid() != uid && meta.uid() != 0)
                    || (meta.mode() & 0o022 != 0 && (meta.uid() != 0 || meta.mode() & 0o1000 == 0))
            }
        {
            return Err(bad_output());
        }
    }
    match full.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(full),
        Ok(_) => Err(Failed::new(
            "output_exists",
            "The screenshot destination already exists; choose a new path.",
        )),
        Err(_) => Err(bad_output()),
    }
}

fn publish(source: &Path, target: &Path) -> Outcome {
    // A hard link in the same directory tree publishes the verified inode without replacing an existing name.
    fs::hard_link(source, target).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            Failed::new(
                "output_exists",
                "The screenshot destination was created by another process; choose a new path.",
            )
        } else {
            e.into()
        }
    })
}

fn png_dimensions(file: &mut (impl Read + Seek), size: u64) -> io::Result<(u32, u32)> {
    const LIMIT: u64 = 64 * 1024 * 1024;
    let invalid = || io::Error::other("invalid PNG structure");
    if !(57..=LIMIT).contains(&size) {
        return Err(invalid());
    }
    let mut header = [0; 33];
    file.read_exact(&mut header)?;
    if &header[..16] != b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR" {
        return Err(invalid());
    }
    let width = u32::from_be_bytes(header[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(header[20..24].try_into().unwrap());
    if !(1..=16384).contains(&width)
        || !(1..=16384).contains(&height)
        || header[26..28] != [0, 0]
        || header[28] > 1
    {
        return Err(invalid());
    }
    let mut offset = header.len() as u64;
    let mut has_data = false;
    let mut chunk = [0; 8];
    for _ in 0..4096 {
        if offset + 12 > size {
            return Err(invalid());
        }
        file.read_exact(&mut chunk)?;
        let len = u64::from(u32::from_be_bytes(chunk[..4].try_into().unwrap()));
        offset += len + 12;
        if offset > size {
            return Err(invalid());
        }
        match &chunk[4..] {
            b"IHDR" => return Err(invalid()),
            b"IEND" if has_data && len == 0 && offset == size => {
                let mut crc = [0; 4];
                file.read_exact(&mut crc)?;
                return if crc == [0xae, 0x42, 0x60, 0x82] {
                    Ok((width, height))
                } else {
                    Err(invalid())
                };
            }
            b"IEND" => return Err(invalid()),
            b"IDAT" => has_data |= len != 0,
            _ => (),
        }
        file.seek(SeekFrom::Start(offset))?;
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, os::unix::fs::symlink};

    #[test]
    fn rejects_truncated_or_zero_sized_device_captures() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x02\x00\x00\x00\x03\x08\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01IDAT\x01\x00\x00\x00\x00\x00\x00\x00\x00IEND\xae\x42\x60\x82";
        assert_eq!(
            png_dimensions(&mut Cursor::new(png), png.len() as u64).unwrap(),
            (2, 3)
        );
        assert!(
            png_dimensions(
                &mut Cursor::new(&png[..png.len() - 1]),
                png.len() as u64 - 1
            )
            .is_err()
        );
        let mut bad = *png;
        bad[19] = 0;
        assert!(png_dimensions(&mut Cursor::new(bad), bad.len() as u64).is_err());
    }

    #[test]
    fn explicit_path_cannot_escape_or_replace_an_existing_capture() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let src = base.join("source");
        fs::write(&src, "first capture").unwrap();
        let output = destination(&base, Path::new("screen.png")).unwrap();
        publish(&src, &output).unwrap();
        let second = base.join("second");
        fs::write(&second, "other capture").unwrap();
        assert!(publish(&second, &output).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"first capture");
        symlink("absent", base.join("symlink.png")).unwrap();
        symlink(&base, base.join("alias")).unwrap();
        for bad in [
            "../escape.png",
            "alias/path.png",
            "symlink.png",
            "screen.png",
        ] {
            assert!(destination(&base, Path::new(bad)).is_err());
        }
        // A linked directory is still refused, but the message names the real directory.
        let linked = destination(&base, Path::new("alias/next.png")).unwrap_err();
        assert_eq!(linked.code, "unsafe_output");
        assert!(
            linked.message.contains(&build::path_text(&base)),
            "{}",
            linked.message
        );
        assert!(destination(&base, Path::new("next.png")).is_ok());
    }
}
