//! Local Step 04 evidence. A successful run is never a visual review or an approval.
use crate::{
    archive_fs,
    operation::{self, Common, Deadline, Failed, Outcome, Report},
    process,
};
use clap::Args;
use image::{ImageFormat, ImageReader, Rgb, RgbImage, imageops};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Cursor, Read, Write},
    net::{TcpListener, TcpStream},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

const PDF: &str = "PRODUCT_VISUAL_DESIGN_BRIEF.pdf";
const SHEET: &str = "contact-sheet.png";
const MANIFEST: &str = "manifest.json";
const MIB: u64 = 1024 * 1024;
const MAX_PDF: u64 = 256 * MIB;
const MAX_PAGES: usize = 300;
const EDGE: u32 = 1600;
const TILE: u32 = 180;
const COLUMNS: u32 = 6;

#[derive(Args)]
pub(crate) struct RenderArgs {
    /// Private directory containing static index.html, style.css and relative assets.
    #[arg(long, value_name = "DIR")]
    source: PathBuf,
    #[command(flatten)]
    options: Options,
}

#[derive(Args)]
pub(crate) struct ValidateArgs {
    /// Local, unencrypted PDF to inspect without modifying it.
    #[arg(long, value_name = "PDF")]
    pdf: PathBuf,
    #[command(flatten)]
    options: Options,
}

#[derive(Args)]
struct Options {
    /// New private directory for evidence; the parent must exist.
    #[arg(long, value_name = "NEW_DIR")]
    output: PathBuf,
    /// Compare page pixels and extracted text with this earlier PDF.
    #[arg(long, value_name = "PDF")]
    baseline: Option<PathBuf>,
    /// Write one schema-versioned JSON report.
    #[arg(long)]
    json: bool,
}

pub(crate) fn render(args: RenderArgs) -> u8 {
    run("brief render", args.options, Input::Source(args.source))
}

pub(crate) fn validate(args: ValidateArgs) -> u8 {
    run("brief validate", args.options, Input::Pdf(args.pdf))
}

enum Input {
    Source(PathBuf),
    Pdf(PathBuf),
}

#[derive(Serialize)]
struct Summary {
    pdf_sha256: String,
    page_count: usize,
    pages_without_text: Vec<usize>,
    uniform_pages: Vec<usize>,
    visual_review_required: bool,
    #[serde(flatten)]
    comparison: Option<Comparison>,
}

#[derive(Serialize)]
struct Comparison {
    baseline_sha256: String,
    baseline_page_count: usize,
    changed_pages: Vec<usize>,
    removed_pages: Vec<usize>,
}

#[derive(Serialize)]
struct Page {
    number: usize,
    image: String,
    text: String,
    text_characters: usize,
    uniform: bool,
    sha256: String,
}

fn run(command: &'static str, options: Options, input: Input) -> u8 {
    let common = Common {
        project: None,
        json: options.json,
        timeout: 900,
    };
    Report::<Option<Summary>>::perform(command, &common, |report, deadline| {
        let source = match &input {
            Input::Source(dir) => {
                if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    return Err(invalid_source());
                }
                Some(dir.canonicalize()?)
            }
            Input::Pdf(_) => None,
        };
        let output = destination(&options.output, source.as_deref())?;
        let work = tempfile::Builder::new()
            .rand_bytes(32)
            .tempdir_in(output.parent().unwrap())?;
        let root = work.path();
        let stage = root.join("evidence");
        fs::create_dir(&stage)?;
        let mut tools = process::Tools::new(source.as_deref());
        let poppler = Poppler::new(&mut tools, root, deadline)?;
        let baseline = options
            .baseline
            .map(|path| snapshot(&path, &root.join("baseline.pdf")))
            .transpose()?;
        let pdf = match input {
            Input::Source(_) => {
                report.stage = "render";
                print_source(source.as_deref().unwrap(), root, &mut tools, deadline)?;
                snapshot(&root.join("printed.pdf"), &stage.join(PDF))?
            }
            Input::Pdf(path) => snapshot(&path, &root.join("input.pdf"))?,
        };
        report.stage = "validate";
        let count = poppler.page_count(&pdf.path)?;
        let mut sheet = contact_sheet(count);
        let mut pages = Vec::with_capacity(count);
        let mut written = 0;
        for number in 1..=count {
            let page = poppler.page(&pdf.path, number)?;
            written += page.png.len() + page.text.len();
            if written > 1024 * MIB as usize {
                return Err(Failed::new(
                    "evidence_limit",
                    "Page evidence exceeds 1 GiB.",
                ));
            }
            let entry = page.entry(number);
            fs::write(stage.join(&entry.image), &page.png)?;
            fs::write(stage.join(&entry.text), &page.text)?;
            add_tile(&mut sheet, number, &page.pixels);
            pages.push(entry);
        }
        if pages.iter().all(|p| p.text_characters == 0) {
            return Err(Failed::new(
                "no_extractable_text",
                "No selectable brief text was found. Check the print source and fonts.",
            ));
        }
        sheet
            .save(stage.join(SHEET))
            .map_err(|_| Failed::new("sheet_failed", "Could not save the contact sheet."))?;
        let comparison = if let Some(old) = baseline {
            report.stage = "compare";
            let old_count = poppler.page_count(&old.path)?;
            let mut changed_pages = Vec::new();
            for page in &pages {
                if page.number > old_count
                    || poppler.page(&old.path, page.number)?.fingerprint() != page.sha256
                {
                    changed_pages.push(page.number);
                }
            }
            Some(Comparison {
                baseline_sha256: old.sha256,
                baseline_page_count: old_count,
                changed_pages,
                removed_pages: (count + 1..=old_count).collect(),
            })
        } else {
            None
        };
        let summary = Summary {
            pdf_sha256: pdf.sha256,
            page_count: count,
            pages_without_text: pages
                .iter()
                .filter(|p| p.text_characters == 0)
                .map(|p| p.number)
                .collect(),
            uniform_pages: pages
                .iter()
                .filter(|p| p.uniform)
                .map(|p| p.number)
                .collect(),
            visual_review_required: true,
            comparison,
        };
        report.stage = "publish_evidence";
        serde_json::to_writer_pretty(File::create_new(stage.join(MANIFEST))?, &serde_json::json!({ "schema_version": 1, "summary": summary, "pages": pages, "contact_sheet": SHEET, "columns": COLUMNS })).map_err(io::Error::other)?;
        deadline.left()?;
        publish(&stage, &output)?;
        if source.is_some() {
            report.artifact("candidate_pdf", &output.join(PDF));
        }
        report.artifact("contact_sheet", &output.join(SHEET));
        report.artifact("manifest", &output.join(MANIFEST));
        report.text.push(format!("{count} pages. Review the contact sheet and every page at readable zoom. No visual approval."));
        report.text.push(format!(
            "Without text: {:?}; uniform: {:?}.",
            summary.pages_without_text, summary.uniform_pages
        ));
        if let Some(diff) = &summary.comparison {
            report.text.push(format!(
                "Changed: {:?}; removed: {:?}.",
                diff.changed_pages, diff.removed_pages
            ));
        }
        report.result = Some(summary);
        report.stage = "review_required";
        Ok(())
    })
}

fn destination(path: &Path, source: Option<&Path>) -> Outcome<PathBuf> {
    let bad = || {
        Failed::blocked(
            "unsafe_output",
            "Choose a new output directory outside the source, with an existing parent.",
        )
    };
    let name = path.file_name().ok_or_else(bad)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|_| bad())?;
    let target = parent.join(name);
    if !parent.is_dir()
        || source.is_some_and(|dir| target.starts_with(dir))
        || !matches!(target.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
    {
        return Err(bad());
    }
    Ok(target)
}

// Reserve the name only after validation. Never rename over an existing directory,
// and never remove an output directory on error: it may contain someone else's work.
fn publish(stage: &Path, output: &Path) -> Outcome {
    fs::DirBuilder::new().mode(0o700).create(output)?;
    for file in fs::read_dir(stage)? {
        let file = file?;
        if file.file_name() != MANIFEST {
            fs::hard_link(file.path(), output.join(file.file_name()))?;
        }
    }
    fs::hard_link(stage.join(MANIFEST), output.join(MANIFEST))?;
    Ok(())
}

struct Snapshot {
    path: PathBuf,
    sha256: String,
}

fn snapshot(path: &Path, target: &Path) -> Outcome<Snapshot> {
    let invalid = || {
        Failed::new(
            "invalid_pdf",
            "Use a readable regular PDF (not a link) up to 256 MiB. For rendering, check Chrome print support.",
        )
    };
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| invalid())?;
    let meta = input.metadata()?;
    if !meta.is_file() || meta.len() > MAX_PDF {
        return Err(invalid());
    }
    let mut file = File::create_new(target)?;
    let mut hash = Sha256::new();
    let mut bytes = [0; 64 * 1024];
    let mut total = 0;
    loop {
        let n = input.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_PDF {
            return Err(invalid());
        }
        hash.update(&bytes[..n]);
        file.write_all(&bytes[..n])?;
    }
    if total == 0 {
        return Err(invalid());
    }
    Ok(Snapshot {
        path: target.to_owned(),
        sha256: archive_fs::hex(&hash.finalize()),
    })
}

fn isolated(exe: &Path, work: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.current_dir(work)
        .env_clear()
        .env("PATH", process::SYSTEM_PATH)
        .env("LC_ALL", "C")
        .env("HOME", work)
        .env("TMPDIR", work);
    cmd
}

struct Poppler<'a> {
    tools: [PathBuf; 3],
    work: &'a Path,
    deadline: Deadline,
}

impl<'a> Poppler<'a> {
    fn new(tools: &mut process::Tools, work: &'a Path, deadline: Deadline) -> Outcome<Self> {
        let mut find = |name| {
            tools.resolve(name).map(Path::to_owned).ok_or_else(|| Failed::blocked("missing_poppler", format!("{name} not found. Install Poppler (pdfinfo, pdftotext and pdftoppm) on PATH or inspect manually with equivalent tools.")))
        };
        Ok(Self {
            tools: [find("pdfinfo")?, find("pdftotext")?, find("pdftoppm")?],
            work,
            deadline,
        })
    }

    fn output(&self, tool: &Path, args: &[&str], pdf: &Path, limit: usize) -> Outcome<Vec<u8>> {
        let mut cmd = isolated(tool, self.work);
        cmd.args(args).arg(pdf);
        if tool == self.tools[1] {
            cmd.arg("-");
        }
        let out = operation::capture_with_stderr(
            cmd,
            self.deadline.capped(Duration::from_secs(45)),
            limit,
            4096,
        )?;
        if !out.status.success() || out.truncated || !out.stderr.is_empty() {
            return Err(Failed::new(
                "poppler_failed",
                format!(
                    "{} failed, reported a PDF problem or exceeded its output limit. Check for encryption, corruption and missing fonts.",
                    tool.file_name().unwrap().to_string_lossy()
                ),
            ));
        }
        Ok(out.stdout)
    }

    fn page_count(&self, path: &Path) -> Outcome<usize> {
        let bytes = self.output(&self.tools[0], &[], path, MIB as usize)?;
        parse_count(&String::from_utf8_lossy(&bytes))
    }

    fn page(&self, path: &Path, number: usize) -> Outcome<RenderedPage> {
        let n = number.to_string();
        let text = self.output(
            &self.tools[1],
            &["-layout", "-nopgbrk", "-enc", "UTF-8", "-f", &n, "-l", &n],
            path,
            MIB as usize,
        )?;
        let text = String::from_utf8(text)
            .map_err(|_| Failed::new("invalid_text", format!("Invalid UTF-8 on page {n}.")))?;
        // With no prefix pdftoppm writes the single PNG to stdout, not an inferred filename.
        let png = self.output(
            &self.tools[2],
            &[
                "-png",
                "-singlefile",
                "-scale-to",
                &EDGE.to_string(),
                "-f",
                &n,
                "-l",
                &n,
            ],
            path,
            16 * MIB as usize,
        )?;
        let mut reader = ImageReader::with_format(Cursor::new(&png), ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(EDGE + 1);
        limits.max_image_height = Some(EDGE + 1);
        reader.limits(limits);
        let pixels = reader
            .decode()
            .map_err(|_| Failed::new("invalid_page", format!("Could not decode page {n}.")))?
            .into_rgb8();
        Ok(RenderedPage { text, png, pixels })
    }
}

fn parse_count(info: &str) -> Outcome<usize> {
    let field = |label: &str| {
        let mut matches = info
            .lines()
            .filter_map(|line| line.strip_prefix(label))
            .map(str::trim);
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    };
    if field("Encrypted:") != Some("no") {
        return Err(Failed::blocked(
            "pdf_encryption",
            "Provide an unencrypted PDF with unambiguous metadata.",
        ));
    }
    field("Pages:")
        .and_then(|s| s.parse().ok())
        .filter(|n| (1..=MAX_PAGES).contains(n))
        .ok_or_else(|| {
            Failed::new(
                "page_count",
                "Expected an unambiguous count of 1–300 pages.",
            )
        })
}

struct RenderedPage {
    text: String,
    png: Vec<u8>,
    pixels: RgbImage,
}

impl RenderedPage {
    fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.pixels.width().to_le_bytes());
        hash.update(self.pixels.height().to_le_bytes());
        hash.update(self.pixels.as_raw());
        hash.update(self.text.as_bytes());
        archive_fs::hex(&hash.finalize())
    }

    fn entry(&self, number: usize) -> Page {
        Page {
            number,
            image: format!("page-{number:03}.png"),
            text: format!("page-{number:03}.txt"),
            text_characters: self.text.trim().chars().count(),
            uniform: self
                .pixels
                .pixels()
                .all(|p| p == self.pixels.get_pixel(0, 0)),
            sha256: self.fingerprint(),
        }
    }
}

fn contact_sheet(count: usize) -> RgbImage {
    RgbImage::from_pixel(
        COLUMNS.min(count as u32) * TILE,
        (count as u32).div_ceil(COLUMNS) * TILE,
        Rgb([215, 215, 215]),
    )
}

fn add_tile(sheet: &mut RgbImage, number: usize, page: &RgbImage) {
    let i = number as u32 - 1;
    let scale = (TILE - 8) as f64 / page.width().max(page.height()) as f64;
    let size = |n| ((n as f64 * scale).round() as u32).max(1);
    let tile = imageops::thumbnail(page, size(page.width()), size(page.height()));
    let x = i % COLUMNS * TILE + (TILE - tile.width()) / 2;
    let y = i / COLUMNS * TILE + (TILE - tile.height()) / 2;
    imageops::replace(sheet, &tile, x.into(), y.into());
}

fn invalid_source() -> Failed {
    Failed::blocked(
        "invalid_source",
        "Use a static source directory with index.html, linked style.css and only local relative image/font assets. Check missing files, links and size limits.",
    )
}

// The browser never receives a file: URL or access to an arbitrary local file
// server. Open each requested component relative to an already-open directory,
// with no symlink following even if the tree changes while printing.
fn asset(root: &File, path: &str) -> Outcome<(File, &'static str, u64)> {
    let mime = match path {
        "index.html" => "text/html; charset=utf-8",
        _ => match path
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .as_deref()
        {
            Some("css") => "text/css; charset=utf-8",
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("gif") => "image/gif",
            Some("svg") => "image/svg+xml",
            Some("avif") => "image/avif",
            Some("woff2") => "font/woff2",
            Some("woff") => "font/woff",
            Some("otf") => "font/otf",
            Some("ttf") => "font/ttf",
            _ => return Err(invalid_source()),
        },
    };
    let mut file = root.try_clone()?;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if part.is_empty()
            || part.starts_with('.')
            || part.contains('\\')
            || part.chars().any(char::is_control)
        {
            return Err(invalid_source());
        }
        let name = CString::new(part).map_err(|_| invalid_source())?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        if parts.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: file and name remain live for the call. No creation flags.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(invalid_source());
        }
        // SAFETY: successful openat returned a fresh, uniquely owned descriptor.
        file = unsafe { File::from_raw_fd(fd) };
    }
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || !(1..=32 * MIB).contains(&meta.len()) {
        return Err(invalid_source());
    }
    Ok((file, mime, meta.len()))
}

fn decode_path(path: &str) -> Outcome<String> {
    let mut bytes = path.bytes();
    let mut decoded = Vec::with_capacity(path.len());
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut hex = || {
                bytes
                    .next()
                    .and_then(|c| (c as char).to_digit(16))
                    .ok_or_else(invalid_source)
            };
            decoded.push((hex()? * 16 + hex()?) as u8);
        } else {
            decoded.push(b);
        }
    }
    String::from_utf8(decoded).map_err(|_| invalid_source())
}

const POLICY: &str = "sandbox allow-same-origin; default-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

struct Server {
    root: File,
    prefix: String,
    remaining: u64,
    html: bool,
    css: bool,
}

impl Server {
    fn serve(&mut self, mut stream: TcpStream, deadline: Deadline) -> Outcome {
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut request = BufReader::new((&stream).take(16 * 1024));
        let mut line = String::new();
        // Chrome can open speculative sockets and make browser-level proxy
        // requests. Never forward those requests or let a proxy fetch a file.
        match request.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Ok(());
            }
            result => {
                result?;
            }
        }
        if !line.starts_with("GET /") {
            let _ = stream.write_all(
                b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            );
            return Ok(());
        }
        let target = line
            .strip_prefix("GET ")
            .and_then(|s| s.split_once(' '))
            .map(|(path, _)| path)
            .ok_or_else(invalid_source)?;
        if target == "/favicon.ico" {
            stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")?;
            return Ok(());
        }
        let route = target
            .split('?')
            .next()
            .unwrap()
            .strip_prefix(&self.prefix)
            .ok_or_else(invalid_source)?;
        let path = decode_path(route)?;
        loop {
            deadline.left()?;
            line.clear();
            if request.read_line(&mut line)? == 0 {
                return Err(invalid_source());
            }
            if line == "\r\n" {
                break;
            }
        }
        let (file, mime, len) = asset(&self.root, &path)?;
        self.remaining = self.remaining.checked_sub(len).ok_or_else(invalid_source)?;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {len}\r\nX-Content-Type-Options: nosniff\r\nX-DNS-Prefetch-Control: off\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: {POLICY}\r\n\r\n"
        )?;
        if io::copy(&mut file.take(len), &mut stream)? != len {
            return Err(invalid_source());
        }
        self.html |= path == "index.html";
        self.css |= path == "style.css";
        Ok(())
    }
}

fn print_source(
    source: &Path,
    work: &Path,
    tools: &mut process::Tools,
    deadline: Deadline,
) -> Outcome {
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(source)?;
    asset(&root, "index.html")?;
    asset(&root, "style.css")?;
    let chrome = ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"]
        .into_iter().find_map(|name| tools.resolve(name).map(Path::to_owned))
        .or_else(|| {
            let path = Path::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome").canonicalize().ok()?;
            (!tools.excluded(&path) && process::executable(&path)).then_some(path)
        }).ok_or_else(|| Failed::blocked("missing_chrome", "Install Chrome or Chromium, or print with an equivalent isolated browser and use brief validate."))?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| {
        Failed::blocked(
            "loopback_unavailable",
            "Chrome printing needs an ephemeral loopback listener.",
        )
    })?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    let mut server = Server {
        root,
        prefix: format!("/{}/", work.file_name().unwrap().to_string_lossy()),
        remaining: 512 * MIB,
        html: false,
        css: false,
    };
    let profile = tempfile::tempdir()?;
    let mut cmd = isolated(&chrome, profile.path());
    let mut target = std::ffi::OsString::from("--print-to-pdf=");
    target.push(work.join("printed.pdf"));
    let mut user_data = std::ffi::OsString::from("--user-data-dir=");
    user_data.push(profile.path().join("profile"));
    cmd.args([
        "--headless",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--disable-background-networking",
        "--disable-sync",
        "--disable-component-update",
        "--disable-breakpad",
        "--no-pdf-header-footer",
        "--disable-javascript",
        "--disable-quic",
        "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    ])
    .arg(format!("--proxy-server=http://{address}"))
    .arg(format!("--proxy-bypass-list=<-loopback>;{address}"))
    .arg(user_data)
    .arg(target)
    .arg(format!("http://{address}{}index.html", server.prefix));
    // Keep Chrome's own sandbox enabled. CSP is an HTTP header, not markup
    // that a document can close or replace. Only this ephemeral origin is direct.
    let deadline = deadline.capped(Duration::from_secs(120));
    let result = thread::scope(|scope| -> Outcome<_> {
        // Close the listener before joining Chrome on a rejected request.
        let socket = listener;
        let browser = scope.spawn(move || operation::capture(cmd, deadline, 64 * 1024));
        while !browser.is_finished() {
            deadline.left()?;
            match socket.accept() {
                Ok((stream, _)) => server.serve(stream, deadline)?,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(e.into()),
            }
        }
        browser
            .join()
            .map_err(|_| Failed::new("chrome_failed", "Chrome execution interrupted."))?
    })?;
    if !result.status.success() || result.truncated {
        return Err(Failed::new(
            "chrome_failed",
            "Isolated printing failed. Check Chrome headless and sandbox support.",
        ));
    }
    if !server.html || !server.css {
        return Err(invalid_source());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn rejects_ambiguous_encrypted_and_oversized_documents() {
        let info = "Title: Draft\nPages:          3\nEncrypted:      no\n";
        assert_eq!(parse_count(info).unwrap(), 3);
        for bad in [
            format!("Pages: 1\n{info}"),
            info.replace("no", "yes (print:yes)"),
            info.replace('3', "301"),
            info.replace('3', "0"),
        ] {
            assert!(parse_count(&bad).is_err());
        }
    }

    #[test]
    fn comparison_uses_pixels_and_text_not_png_container_bytes() {
        let mut page = RenderedPage {
            text: "Title".into(),
            png: vec![1],
            pixels: RgbImage::new(2, 2),
        };
        let original = page.entry(1);
        assert!(original.uniform);
        page.png.push(2);
        assert_eq!(original.sha256, page.fingerprint());
        page.text.push('!');
        assert_ne!(original.sha256, page.fingerprint());
        page.text.pop();
        page.pixels.put_pixel(1, 1, Rgb([255, 255, 255]));
        assert_ne!(original.sha256, page.fingerprint());
        assert!(!page.entry(1).uniform);
    }

    #[test]
    fn sheet_preserves_order_and_aspect_across_rows() {
        let mut sheet = contact_sheet(7);
        for i in 1..=7 {
            add_tile(
                &mut sheet,
                i,
                &RgbImage::from_pixel(344, 172, Rgb([i as u8, 0, 0])),
            );
        }
        assert_eq!(sheet.get_pixel(TILE * 5 + 90, 90)[0], 6);
        assert_eq!(sheet.get_pixel(90, TILE + 90)[0], 7);
        assert_eq!(*sheet.get_pixel(90, TILE + 10), Rgb([215, 215, 215]));
    }

    #[test]
    fn source_cannot_serve_encoded_traversal_hidden_files_or_linked_assets() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        let outside = dir.path().join("private.png");
        fs::write(&outside, b"private").unwrap();
        fs::write(source.join(".hidden.png"), b"hidden").unwrap();
        fs::write(source.join("my image.png"), b"ok").unwrap();
        symlink(&outside, source.join("link.png")).unwrap();
        symlink(dir.path(), source.join("linked")).unwrap();
        fs::hard_link(&outside, source.join("hard.png")).unwrap();
        let root = File::open(&source).unwrap();
        for path in [
            "%2e%2e%2fprivate.png",
            "%2fprivate.png",
            "link.png",
            "linked/private.png",
            "hard.png",
            ".hidden.png",
        ] {
            assert!(asset(&root, &decode_path(path).unwrap()).is_err());
        }
        assert_eq!(
            asset(&root, &decode_path("my%20image.png").unwrap())
                .unwrap()
                .2,
            2
        );
    }

    #[test]
    fn late_output_collision_preserves_prior_pdf_and_source() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        // As in render, compare the canonical source even if TMPDIR uses /var.
        let source = stage.canonicalize().unwrap();
        assert!(destination(&stage.join("candidate"), Some(&source)).is_err());
        fs::write(stage.join(PDF), b"draft").unwrap();
        let target = destination(&dir.path().join("output"), None).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join(PDF), b"approved").unwrap();
        assert!(publish(&stage, &target).is_err());
        assert_eq!(fs::read(target.join(PDF)).unwrap(), b"approved");
        let link = dir.path().join("link");
        symlink(target.join(PDF), &link).unwrap();
        assert!(snapshot(&link, &stage.join("copy")).is_err());
        assert!(destination(&link, None).is_err());
    }
}
