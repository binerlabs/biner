use crate::{
    build_process,
    operation::{Deadline, Failed, Outcome, Report},
    runtime::Runtime,
    screenshot,
};
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, Limits};
use std::{
    io::{BufReader, Seek},
    path::PathBuf,
    time::Duration,
};

const PROBES: usize = 8;
const GRID: usize = 64;
type Sample = [[u8; 4]; GRID * GRID];

// Ignore the status bar and home indicator for timing only. Neither the published
// PNG nor the later visual comparison is cropped, rescaled or masked.
fn sample(image: &DynamicImage) -> Option<Sample> {
    let (w, h) = image.dimensions();
    let pixels: Sample = std::array::from_fn(|i| {
        let x = (i % GRID) as u32 * w / GRID as u32;
        let y = h / 8 + (i / GRID) as u32 * (h - 2 * (h / 8)) / GRID as u32;
        image.get_pixel(x, y).0
    });
    pixels.iter().any(|p| *p != pixels[0]).then_some(pixels)
}

fn settled(previous: &Sample, current: &Sample) -> bool {
    // A blinking caret or small looping illustration need not stop collection.
    let tolerance = current.len() / 50;
    previous
        .iter()
        .zip(current)
        .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 16))
        .nth(tolerance)
        .is_none()
}

fn pause(d: Deadline, seconds: u64) -> Outcome {
    for _ in 0..seconds {
        if build_process::cancelled() {
            return Err(Failed::new("cancelled", "QA capture was cancelled."));
        }
        std::thread::sleep(d.left()?.min(Duration::from_secs(1)));
    }
    d.left().map(|_| ())
}

pub(crate) fn capture(rt: &Runtime<'_>, d: Deadline) -> Outcome<PathBuf> {
    let mut previous = None;
    let mut remaining = PROBES;
    pause(d, 1)?;
    screenshot::capture(rt, None, false, &mut Report::new("screenshot"), |file| {
        remaining -= 1;
        file.rewind()?;
        let mut reader = ImageReader::with_format(BufReader::new(file), ImageFormat::Png);
        let mut limits = Limits::default();
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        let current = sample(
            &reader
                .decode()
                .map_err(|_| Failed::new("invalid_screenshot", "Cannot decode the QA capture."))?,
        );
        if let Some(pixels) = &current {
            if remaining == 0 || previous.as_ref().is_some_and(|p| settled(p, pixels)) {
                return Ok(true);
            }
        } else if remaining == 0 {
            return Err(Failed::new(
                "capture_failed",
                "No screen content appeared beyond system chrome. Check the app launch and fixture.",
            ));
        }
        previous = current;
        pause(d, if previous.is_some() { 3 } else { 1 })?;
        Ok(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImage, Rgba};

    #[test]
    fn ignores_system_chrome_but_detects_a_change_from_loading_to_content() {
        let mut frame = DynamicImage::new_rgb8(128, 256);
        for y in [10, 250] {
            frame.put_pixel(64, y, Rgba([255; 4]));
        }
        assert!(sample(&frame).is_none());
        frame.put_pixel(64, 128, Rgba([255; 4]));
        let loading = sample(&frame).unwrap();
        for y in 120..200 {
            for x in 8..120 {
                frame.put_pixel(x, y, Rgba([255; 4]));
            }
        }
        let content = sample(&frame).unwrap();
        assert!(!settled(&loading, &content));
        frame.put_pixel(64, 128, Rgba([0; 4]));
        assert!(settled(&content, &sample(&frame).unwrap()));
    }
}
