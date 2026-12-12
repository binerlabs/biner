use super::{Asset, checkpoint, local, source_error};
use crate::{
    archive_fs,
    operation::{self, Deadline, Outcome},
    process::Tools,
    release_asc,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

const LIMIT: u64 = 500_000_000;

// Apple App Store Connect Help, App preview specifications, accepted video
// resolutions. These are deliberately not the screenshot resolutions.
pub(super) fn display_size(device: &str, display: &str, w: u32, h: u32) -> bool {
    let wire = if device == "IPHONE_69" {
        "IPHONE_67"
    } else {
        device
    };
    if display.strip_prefix("APP_") != Some(wire) {
        return false;
    }
    let size = (w.min(h), w.max(h));
    match device {
        "IPHONE_DUO" | "IPHONE_69" | "IPHONE_67" | "IPHONE_65" | "IPHONE_61" | "IPHONE_58" => {
            size == (886, 1920)
        }
        "IPHONE_55" | "IPHONE_40" => size == (1080, 1920),
        "IPHONE_47" => size == (750, 1334),
        "IPAD_PRO_3GEN_129" | "IPAD_PRO_3GEN_11" | "IPAD_105" => size == (1200, 1600),
        "IPAD_PRO_129" => matches!(size, (900, 1200) | (1200, 1600)),
        "IPAD_97" => size == (900, 1200),
        _ => false,
    }
}

#[derive(Default)]
pub(super) enum Probe {
    #[default]
    Unresolved,
    Missing,
    Verified(PathBuf),
}

impl Probe {
    pub(super) fn inspect(
        &mut self,
        root: &Path,
        path: &Path,
        asset: &Asset,
        ext: &str,
        mut output: Option<File>,
        d: Deadline,
    ) -> Outcome<Result<u64, &'static str>> {
        let (mut file, before) = match local::open(root, path, false) {
            Ok(found) => found,
            Err(error) => return Ok(Err(source_error(error))),
        };
        if before.len() > LIMIT {
            return Ok(Err("oversized_file"));
        }
        if matches!(self, Self::Unresolved) {
            let mut tools = Tools::new(Some(root));
            *self = release_asc::trusted_tool(&mut tools, "ffprobe", "preview_probe_unavailable")
                .map(|path| Self::Verified(path.to_owned()))
                .unwrap_or(Self::Missing);
        }
        let Self::Verified(executable) = self else {
            return Ok(Err("preview_probe_unavailable"));
        };
        let _phase = crate::profile::phase("assets_preview_probe");
        let fd = file.as_raw_fd();
        let mut command = Command::new(executable.as_path());
        command.env_clear().env("LC_ALL", "C").current_dir("/")
            .args([
                "-v", "error", "-protocol_whitelist", "file", "-f", "mov",
                "-enable_drefs", "0", "-use_absolute_path", "0", "-max_streams", "5",
                "-count_frames", "-show_entries",
                "format=duration:format_tags=major_brand:stream=codec_type,codec_name,profile,level,width,height,field_order,pix_fmt,sample_aspect_ratio,avg_frame_rate,r_frame_rate,duration,nb_read_frames,channels,sample_rate:stream_tags=rotate:stream_side_data=rotation",
                "-of", "json", "-i",
            ]).arg(format!("file:/dev/fd/{fd}"));
        // Pass the securely opened file only to the child; MOV external data references
        // and all non-file protocols are disabled. The project path is not passed to ffprobe.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let probe = operation::capture_with_stderr(command, d, 32 * 1024, 2048)?;
        if !probe.status.success()
            && std::str::from_utf8(&probe.stderr).is_ok_and(|err| {
                err.contains("Unrecognized option") || err.contains("Option not found")
            })
        {
            return Ok(Err("preview_probe_unavailable"));
        }
        let evidence: Option<Media> =
            (probe.status.success() && probe.stderr.is_empty() && !probe.truncated)
                .then(|| serde_json::from_slice(&probe.stdout).ok())
                .flatten();
        let Some(evidence) = evidence else {
            return Ok(Err("invalid_preview_encoding"));
        };
        if !evidence.valid(ext, (asset.width, asset.height)) {
            return Ok(Err("preview_spec_mismatch"));
        }
        file.rewind()?;
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut len = 0;
        loop {
            checkpoint(d)?;
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            len += read as u64;
            if len > before.len() {
                return Ok(Err("source_changed"));
            }
            let chunk = &buffer[..read];
            digest.update(chunk);
            if let Some(output) = &mut output {
                output.write_all(chunk)?;
            }
        }
        if len != before.len() || local::stamp(&file.metadata()?) != local::stamp(&before) {
            return Ok(Err("source_changed"));
        }
        if archive_fs::hex(&digest.finalize()) != asset.sha256 {
            return Ok(Err("checksum_mismatch"));
        }
        if let Some(file) = output {
            file.sync_all()?;
        }
        Ok(Ok(len))
    }
}

#[derive(Deserialize)]
struct Media {
    streams: Vec<Stream>,
    format: Format,
}

#[derive(Deserialize)]
struct Format {
    duration: String,
    tags: Brand,
}

#[derive(Deserialize)]
struct Brand {
    major_brand: String,
}

#[derive(Deserialize)]
struct RotationTag {
    rotate: Option<String>,
}

#[derive(Deserialize)]
struct SideData {
    rotation: Option<i32>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Stream {
    codec_type: String,
    codec_name: String,
    profile: String,
    level: i32,
    width: u32,
    height: u32,
    field_order: String,
    pix_fmt: String,
    sample_aspect_ratio: Option<String>,
    avg_frame_rate: String,
    r_frame_rate: String,
    duration: Option<String>,
    nb_read_frames: String,
    tags: Option<RotationTag>,
    side_data_list: Vec<SideData>,
    channels: u8,
    sample_rate: String,
}

fn valid_duration(duration: &str) -> bool {
    duration
        .parse::<f64>()
        .is_ok_and(|seconds| (15.0..=30.0).contains(&seconds))
}

fn frame_rate(rate: &str) -> bool {
    let Some((frames, seconds)) = rate.split_once('/') else {
        return false;
    };
    frames
        .parse::<u32>()
        .ok()
        .zip(seconds.parse::<u32>().ok())
        .is_some_and(|(f, s)| f > 0 && s > 0 && u64::from(f) <= 30 * u64::from(s))
}

impl Media {
    fn valid(&self, ext: &str, size: (u32, u32)) -> bool {
        let brand = self.format.tags.major_brand.as_str();
        if !valid_duration(&self.format.duration)
            || !match ext {
                "mov" => brand == "qt  ",
                "mp4" | "m4v" => matches!(
                    brand,
                    "isom" | "iso2" | "iso4" | "iso5" | "iso6" | "mp41" | "mp42" | "avc1" | "M4V "
                ),
                _ => false,
            }
        {
            return false;
        }
        let mut videos = self.streams.iter().filter(|s| s.codec_type == "video");
        let Some(video) = videos.next() else {
            return false;
        };
        if videos.next().is_some()
            || (video.width, video.height) != size
            || video.field_order != "progressive"
            || video
                .sample_aspect_ratio
                .as_deref()
                .is_some_and(|sar| !matches!(sar, "1:1" | "0:1"))
            || !frame_rate(&video.avg_frame_rate)
            || !frame_rate(&video.r_frame_rate)
            || video
                .duration
                .as_deref()
                .is_some_and(|duration| !valid_duration(duration))
            || !video
                .nb_read_frames
                .parse::<u32>()
                .is_ok_and(|frames| (1..=900).contains(&frames))
            || video
                .tags
                .as_ref()
                .and_then(|t| t.rotate.as_deref())
                .is_some_and(|rotation| rotation != "0")
            || video
                .side_data_list
                .iter()
                .any(|data| data.rotation.is_some_and(|r| r != 0))
        {
            return false;
        }
        let prores = video.codec_name == "prores"
            && video.profile == "HQ"
            && video.pix_fmt == "yuv422p10le"
            && ext == "mov";
        let h264 = video.codec_name == "h264"
            && video.pix_fmt == "yuv420p"
            && (1..=40).contains(&video.level)
            && matches!(
                video.profile.as_str(),
                "Constrained Baseline" | "Baseline" | "Main" | "High"
            );
        if !prores && !h264 {
            return false;
        }
        // A silent preview is possible; supported audio is stereo or a pair of mono tracks.
        let mut channels = [0; 2];
        for (count, stream) in self
            .streams
            .iter()
            .filter(|s| s.codec_type != "video")
            .enumerate()
        {
            if stream.codec_type != "audio"
                || count == channels.len()
                || !matches!(stream.sample_rate.as_str(), "44100" | "48000")
                || !matches!(stream.channels, 1 | 2)
                || !(stream.codec_name == "aac"
                    || prores
                        && matches!(
                            stream.codec_name.as_str(),
                            "pcm_s16le"
                                | "pcm_s16be"
                                | "pcm_s24le"
                                | "pcm_s24be"
                                | "pcm_s32le"
                                | "pcm_s32be"
                        ))
            {
                return false;
            }
            channels[count] = stream.channels;
        }
        matches!(channels, [0, 0] | [2, 0] | [1, 1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn iphone_preview_uses_video_dimensions_and_rejects_invalid_probe_evidence() {
        assert!(display_size("IPHONE_69", "APP_IPHONE_67", 886, 1920));
        assert!(!display_size("IPHONE_69", "APP_IPHONE_67", 1320, 2868));
        let mut evidence = json!({
            "format":{"duration":"15.000", "tags":{"major_brand":"mp42"}},
            "streams":[{"codec_type":"video","codec_name":"h264","profile":"High","level":40,
                "width":886,"height":1920,"field_order":"progressive","pix_fmt":"yuv420p",
                "avg_frame_rate":"30/1","r_frame_rate":"30/1","duration":"15.000","nb_read_frames":"450"},
                {"codec_type":"audio","codec_name":"aac","channels":2,"sample_rate":"48000"}]
        });
        let valid = |e: &serde_json::Value, ext| {
            serde_json::from_value::<Media>(e.clone())
                .unwrap()
                .valid(ext, (886, 1920))
        };
        assert!(valid(&evidence, "mp4"));
        assert!(!valid(&evidence, "mov"));
        evidence["streams"][0]["side_data_list"] = json!([{"rotation":90}]);
        assert!(!valid(&evidence, "mp4"));
        evidence["streams"][0]["side_data_list"] = json!([]);
        evidence["streams"][0]["r_frame_rate"] = json!("60000/1001");
        assert!(!valid(&evidence, "mp4"));
    }
}
