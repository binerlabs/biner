//! Downscaled PNG copies of captures for cheap visual inspection; originals stay unchanged.

use crate::{
    build,
    metadata::media,
    operation::{Failed, Outcome},
};
use image::{ImageFormat, imageops::FilterType};
use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::{self, BufWriter, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(crate) const MAX_EDGE: u32 = 960;

#[derive(Debug, Serialize)]
pub(crate) struct Preview {
    pub path: String,
    pub width: u32,
    pub height: u32,
}

fn failed() -> Failed {
    Failed::new(
        "preview_failed",
        "Could not create a downscaled preview; view the full-size file instead.",
    )
}

/// Returns the file to view: `source` itself when its long edge is already ≤ MAX_EDGE,
/// otherwise a new private `<stem>.preview.png` beside it.
pub(crate) fn write(source: &Path) -> Outcome<Preview> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)
        .map_err(|_| failed())?;
    let meta = file.metadata().map_err(|_| failed())?;
    if !meta.is_file() || meta.len() > media::MAX_IMAGE_BYTES {
        return Err(failed());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(media::MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    let image = media::image_reader(&bytes, source, 16384)
        .ok_or_else(failed)?
        .decode()
        .map_err(|_| failed())?;
    drop(bytes);
    let (width, height) = (image.width(), image.height());
    if width.max(height) <= MAX_EDGE {
        return Ok(Preview {
            path: build::path_text(source),
            width,
            height,
        });
    }
    let small = image.resize(MAX_EDGE, MAX_EDGE, FilterType::Triangle);
    drop(image);
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(failed)?;
    let target = source.with_file_name(format!("{stem}.preview.png"));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&target)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Failed::new(
                    "output_exists",
                    "A preview file already exists beside this capture; choose a new capture path.",
                )
            } else {
                failed()
            }
        })?;
    let mut writer = BufWriter::new(file);
    if small.write_to(&mut writer, ImageFormat::Png).is_err() || writer.into_inner().is_err() {
        // Only our own create_new file is removed.
        let _ = fs::remove_file(&target);
        return Err(failed());
    }
    Ok(Preview {
        path: build::path_text(&target),
        width: small.width(),
        height: small.height(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbImage;
    use std::os::unix::fs::PermissionsExt;

    fn png(path: &Path, width: u32, height: u32) {
        RgbImage::from_fn(width, height, |x, y| image::Rgb([x as u8, y as u8, 7]))
            .save(path)
            .unwrap();
    }

    #[test]
    fn large_capture_gets_a_private_downscaled_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("capture.png");
        png(&source, 2000, 1000);
        let original = fs::read(&source).unwrap();
        let preview = write(&source).unwrap();
        let target = tmp.path().join("capture.preview.png");
        assert_eq!(preview.path, build::path_text(&target));
        assert_eq!((preview.width, preview.height), (960, 480));
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let decoded = image::open(&target).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (960, 480));
        assert_eq!(fs::read(&source).unwrap(), original);
    }

    #[test]
    fn small_capture_is_its_own_preview() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("capture.png");
        png(&source, 400, 300);
        let preview = write(&source).unwrap();
        assert_eq!(preview.path, build::path_text(&source));
        assert_eq!((preview.width, preview.height), (400, 300));
        assert!(!tmp.path().join("capture.preview.png").exists());
    }

    #[test]
    fn refuses_unsupported_files_and_existing_previews() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path().join("notes.txt");
        fs::write(&notes, "not an image").unwrap();
        assert_eq!(write(&notes).unwrap_err().code, "preview_failed");
        let source = tmp.path().join("capture.png");
        png(&source, 2000, 1000);
        let existing = tmp.path().join("capture.preview.png");
        fs::write(&existing, "keep").unwrap();
        assert_eq!(write(&source).unwrap_err().code, "output_exists");
        assert_eq!(fs::read(&existing).unwrap(), b"keep");
    }
}
