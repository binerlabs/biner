use super::*;
use access::{Entries, directory_at, private_read, private_stamp};
use evidence::ReleaseIndex;

const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 48;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Class {
    Archives,
    Aso,
    AutomationOther,
    BuildLogs,
    BuildState,
    DerivedData,
    Ipas,
    Qa,
    ReleaseState,
    Runs,
    Screenshots,
    TestResults,
    Unattributed,
}
use Class::*;

const ALL: [Class; 13] = [
    Archives,
    Aso,
    AutomationOther,
    BuildLogs,
    BuildState,
    DerivedData,
    Ipas,
    Qa,
    ReleaseState,
    Runs,
    Screenshots,
    TestResults,
    Unattributed,
];
const BUILD: &[Class] = &[
    BuildLogs,
    BuildState,
    DerivedData,
    TestResults,
    Unattributed,
];
const ATTEMPT: &[Class] = &[BuildLogs, TestResults, Unattributed];
const RELEASE: &[Class] = &[Archives, DerivedData, Ipas, ReleaseState, Unattributed];
const AUTOMATION: &[Class] = &[Aso, AutomationOther, Qa, Runs];

#[derive(Clone, Copy)]
enum Reason {
    Limit,
    Changed,
    Unsafe,
    Unscoped,
    Unrecognized,
    Unverified,
}
impl Reason {
    const ALL: [(Self, &'static str); 6] = [
        (Self::Changed, "entry_changed"),
        (Self::Limit, "inventory_limit"),
        (Self::Unsafe, "unsafe_or_unreadable"),
        (Self::Unrecognized, "unrecognized_namespace"),
        (Self::Unscoped, "unscoped"),
        (Self::Unverified, "unverified_attribution"),
    ];
    fn bit(self) -> u8 {
        1 << self as u8
    }
}

#[derive(Default, Serialize)]
pub(super) struct ResultFields {
    scope: &'static str,
    classes: Vec<ClassRow>,
    partial: bool,
}

#[derive(Serialize)]
struct ClassRow {
    class: Class,
    files: u64,
    known_bytes: u64,
    complete: bool,
    excluded: Vec<&'static str>,
}

#[derive(Clone, Copy, Default)]
struct Tally {
    files: u64,
    bytes: u64,
    excluded: u8,
}

pub(super) fn run(args: &Args) -> u8 {
    Report::<ResultFields>::perform("clean", &args.common, |report, deadline| {
        let host = plan::host()?;
        let root = args.root(&host)?;
        report.project_path = Some(build::path_text(&root));
        report.stage = "inventory";
        report.result = sizes(&args.scope(&host, &root), deadline, MAX_ENTRIES)?;
        if !args.common.json {
            report.text.extend(report.result.classes.iter().map(|row| {
                format!(
                    "{}: {} files, {} known logical bytes{}",
                    row.class.name(),
                    row.files,
                    row.known_bytes,
                    if row.complete { "" } else { " (incomplete)" }
                )
            }));
            report
                .text
                .push("Read-only inventory; no estimate of reclaimable disk space.".into());
        }
        Ok(())
    })
}

impl Class {
    fn name(self) -> &'static str {
        [
            "archives",
            "aso",
            "automation_other",
            "build_logs",
            "build_state",
            "derived_data",
            "ipas",
            "qa",
            "release_state",
            "runs",
            "screenshots",
            "test_results",
            "unattributed",
        ][self as usize]
    }
}

pub(super) fn sizes(
    scope: &Scope<'_>,
    deadline: Deadline,
    max_entries: usize,
) -> Outcome<ResultFields> {
    let mut totals = [Tally::default(); ALL.len()];
    if let Some(path) = build::existing_cache(&scope.host.home, scope.root)? {
        if scope.root.starts_with(&path) {
            return Err(unsafe_cache().into());
        }
        let cache = access::cache(&scope.host.home)?;
        let mut walk = Walk {
            device: cache.metadata()?.dev(),
            counts: totals,
            left: max_entries,
            limited: false,
            deadline,
        };
        let mut selected = BTreeSet::new();
        if scope.studio {
            walk.studio_apps(scope, &mut selected);
        } else {
            selected.insert(scope.root.to_owned());
        }
        let mut slots = BTreeSet::new();
        if walk
            .view(&cache, c"build-v1", BUILD, 0o077, true, |walk, base| {
                walk.list(base, |walk, entry| {
                    if !hex(entry.to_bytes(), 16) {
                        walk.exclude(BUILD, Reason::Unverified);
                        return Ok(());
                    }
                    if let Some(Some(root)) =
                        walk.view(base, entry, BUILD, 0o077, false, |walk, slot| {
                            let (stamp, identity) =
                                access::private_read(slot, c"identity", walk.device)?;
                            let Some(root) =
                                scope.slot_root(OsStr::from_bytes(entry.to_bytes()), &identity)?
                            else {
                                return Ok(None);
                            };
                            access::private_stamp(slot, c"lock", walk.device)?;
                            walk.contents(slot, Layout::Slot, 2)?;
                            stamp
                                .unchanged(slot, c"identity", true)
                                .map_err(|_| unsafe_cache())?;
                            Ok(Some(root))
                        })
                    {
                        slots.insert(root);
                    }
                    Ok(())
                })
            })
            .is_some()
        {
            selected.append(&mut slots);
        }
        walk.view(&cache, c"release-v1", RELEASE, 0o077, true, |walk, base| {
            walk.release(base, scope)
        });
        walk.view(
            &cache,
            c"automation-v1",
            AUTOMATION,
            0o077,
            true,
            |walk, base| walk.automation(base, &selected),
        );
        if walk
            .list(&cache, |walk, entry| {
                let name = entry.to_bytes();
                if name.starts_with(b"screen-") {
                    walk.exclude(&[Screenshots], Reason::Unscoped);
                } else if !matches!(name, b"build-v1" | b"release-v1" | b"automation-v1") {
                    walk.exclude(&[Unattributed], Reason::Unrecognized);
                }
                Ok(())
            })
            .is_err()
        {
            walk.exclude(&ALL, Reason::Unsafe);
        }
        if walk.limited {
            walk.exclude(&ALL, Reason::Limit);
        }
        totals = walk.counts;
    }
    let classes: Vec<_> = ALL
        .into_iter()
        .zip(totals)
        .map(|(class, tally)| ClassRow {
            class,
            files: tally.files,
            known_bytes: tally.bytes,
            complete: tally.excluded == 0,
            excluded: Reason::ALL
                .into_iter()
                .filter_map(|(reason, label)| (tally.excluded & reason.bit() != 0).then_some(label))
                .collect(),
        })
        .collect();
    Ok(ResultFields {
        scope: if scope.studio { "studio" } else { "project" },
        partial: classes.iter().any(|row| !row.complete),
        classes,
    })
}

struct Walk {
    counts: [Tally; ALL.len()],
    device: u64,
    left: usize,
    limited: bool,
    deadline: Deadline,
}

impl Walk {
    fn exclude(&mut self, classes: &[Class], reason: Reason) {
        for class in classes {
            self.counts[*class as usize].excluded |= reason.bit();
        }
    }

    fn list(
        &mut self,
        dir: &File,
        mut visit: impl FnMut(&mut Self, &CStr) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.limited {
            return Ok(());
        }
        let mut entries = Entries::open(dir)?;
        while let Some(entry) = entries.next()? {
            if self.left == 0 || self.deadline.left().is_err() {
                self.limited = true;
                break;
            }
            self.left -= 1;
            visit(self, entry)?;
            if self.limited {
                break;
            }
        }
        Ok(())
    }

    fn view<T>(
        &mut self,
        parent: &File,
        name: &CStr,
        classes: &[Class],
        mask: u32,
        optional: bool,
        visit: impl FnOnce(&mut Self, &File) -> io::Result<T>,
    ) -> Option<T> {
        if self.limited {
            return None;
        }
        let dir = match directory_at(parent, name, self.device, mask) {
            Ok(dir) => dir,
            Err(e) if optional && e.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => {
                self.exclude(classes, Reason::Unsafe);
                return None;
            }
        };
        let Ok(metadata) = dir.metadata() else {
            self.exclude(classes, Reason::Unsafe);
            return None;
        };
        let stamp = Stamp::of(&metadata);
        let before = self.counts;
        let observed = visit(self, &dir);
        if stamp.unchanged(parent, name, true).is_err() {
            self.counts = before;
            self.exclude(classes, Reason::Changed);
            return None;
        }
        match observed {
            Ok(value) => Some(value),
            Err(_) => {
                self.counts = before;
                self.exclude(classes, Reason::Unsafe);
                None
            }
        }
    }

    fn studio_apps(&mut self, scope: &Scope<'_>, roots: &mut BTreeSet<PathBuf>) {
        let discovered = (|| {
            let root = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(scope.root)?;
            let m = root.metadata()?;
            if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
                return Err(unsafe_cache());
            }
            let stamp = Stamp::of(&m);
            let mut direct = BTreeSet::new();
            self.list(&root, |walk, entry| {
                let st = match stat_at(&root, entry) {
                    Ok(st) => st,
                    Err(_) => {
                        walk.exclude(AUTOMATION, Reason::Changed);
                        return Ok(());
                    }
                };
                if st.st_mode & libc::S_IFMT != libc::S_IFDIR {
                    if st.st_mode & libc::S_IFMT == libc::S_IFLNK {
                        walk.exclude(AUTOMATION, Reason::Unverified);
                    }
                    return Ok(());
                }
                let child = match directory_at(&root, entry, m.dev(), 0o022) {
                    Ok(child) => child,
                    Err(_) => {
                        walk.exclude(AUTOMATION, Reason::Unsafe);
                        return Ok(());
                    }
                };
                let manifest = match stat_at(&child, c"biner.toml") {
                    Ok(st) => st,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(_) => {
                        walk.exclude(AUTOMATION, Reason::Unsafe);
                        return Ok(());
                    }
                };
                if manifest.st_mode & (libc::S_IFMT | 0o022) != libc::S_IFREG
                    || manifest.st_uid != m.uid()
                    || manifest.st_dev as u64 != m.dev()
                    || manifest.st_nlink != 1
                {
                    walk.exclude(AUTOMATION, Reason::Unsafe);
                    return Ok(());
                }
                let path = scope.root.join(OsStr::from_bytes(entry.to_bytes()));
                let child_stamp = Stamp::of(&child.metadata()?);
                let role = config::app_manifest_role(&path);
                if child_stamp.unchanged(&root, entry, true).is_err() {
                    walk.exclude(AUTOMATION, Reason::Changed);
                    return Ok(());
                }
                match role {
                    Some(Some(_))
                        if config::studio_for(&path, &scope.host.home).as_deref()
                            == Some(scope.root) =>
                    {
                        direct.insert(path);
                    }
                    Some(None) => (),
                    _ => walk.exclude(AUTOMATION, Reason::Unverified),
                }
                Ok(())
            })?;
            if !stamp.matches(&stat_at(&root, c".")?, true) {
                return Err(unsafe_cache());
            }
            Ok(direct)
        })();
        match discovered {
            Ok(mut direct) => roots.append(&mut direct),
            Err(_) => self.exclude(AUTOMATION, Reason::Unverified),
        }
    }

    fn release(&mut self, base: &File, scope: &Scope<'_>) -> io::Result<()> {
        let mut index = ReleaseIndex::default();
        self.list(base, |walk, name| {
            if name == c"reconcile" {
                return Ok(());
            }
            if !name.to_str().is_ok_and(attempt) {
                walk.exclude(RELEASE, Reason::Unrecognized);
                return Ok(());
            }
            if let Some(Some(receipt)) =
                walk.view(base, name, RELEASE, 0o077, false, |walk, dir| {
                    let Ok((stamp, receipt, _)) = evidence::archive_receipt(dir, walk.device)
                    else {
                        walk.exclude(RELEASE, Reason::Unverified);
                        return Ok(None);
                    };
                    match scope.project_selected(&receipt.binding.project) {
                        Ok(true) => walk.contents(dir, Layout::Release, 2)?,
                        Ok(false) => (),
                        Err(_) => walk.exclude(RELEASE, Reason::Unverified),
                    }
                    stamp
                        .unchanged(dir, evidence::ARCHIVE_RECEIPT, true)
                        .map_err(|_| unsafe_cache())?;
                    Ok(Some(receipt))
                })
            {
                index.add(receipt);
            }
            Ok(())
        })?;
        self.view(
            base,
            c"reconcile",
            &[ReleaseState, Unattributed],
            0o077,
            true,
            |walk, dir| {
                walk.list(dir, |walk, name| {
                    let entry = name.to_str().ok().and_then(|key| {
                        if key.ends_with(".lock") {
                            let stamp =
                                Stamp::of_stat(&private_stamp(dir, name, walk.device).ok()?);
                            Some((index.lock(key)?, stamp))
                        } else {
                            evidence::index_stem(key, ".json")?;
                            let (stamp, contents) = private_read(dir, name, walk.device).ok()?;
                            let (root, _) = index.journal(key, &contents, walk.deadline).ok()?;
                            Some((root, stamp))
                        }
                    });
                    match entry.map(|(root, stamp)| (scope.project_selected(root), stamp)) {
                        Some((Ok(true), stamp)) => {
                            walk.tally_file(dir, name, ReleaseState, stamp);
                        }
                        Some((Ok(false), _)) => (),
                        _ => walk.exclude(&[ReleaseState, Unattributed], Reason::Unverified),
                    }
                    Ok(())
                })
            },
        );
        Ok(())
    }

    fn automation(&mut self, base: &File, roots: &BTreeSet<PathBuf>) -> io::Result<()> {
        self.list(base, |walk, name| {
            if name == c"locks" {
                walk.exclude(&[AutomationOther, Unattributed], Reason::Unscoped);
            } else if !hex(name.to_bytes(), 64) {
                walk.exclude(&[Unattributed], Reason::Unrecognized);
            }
            Ok(())
        })?;
        for root in roots {
            if self.limited {
                break;
            }
            let hash =
                CString::new(plan::hash(root.as_os_str().as_bytes())).map_err(io::Error::other)?;
            self.view(base, &hash, AUTOMATION, 0o077, true, |walk, dir| {
                walk.contents(dir, Layout::Automation, 2)
            });
        }
        Ok(())
    }

    fn contents(&mut self, dir: &File, layout: Layout, depth: usize) -> io::Result<()> {
        self.list(dir, |walk, name| {
            if let Some((child, kind)) = layout.child(name) {
                walk.measure(dir, name, child, depth + 1, kind);
            } else {
                walk.exclude(&[Unattributed], Reason::Unrecognized);
            }
            Ok(())
        })
    }

    fn measure(&mut self, dir: &File, name: &CStr, layout: Layout, depth: usize, kind: Kind) {
        let classes = layout.classes();
        if depth > MAX_DEPTH {
            self.exclude(classes, Reason::Limit);
            return;
        }
        let Ok(st) = stat_at(dir, name) else {
            self.exclude(classes, Reason::Unsafe);
            return;
        };
        if st.st_dev as u64 != self.device
            || st.st_uid != unsafe { libc::geteuid() }
            || st.st_mode & 0o022 != 0
        {
            self.exclude(classes, Reason::Unsafe);
            return;
        }
        match st.st_mode & libc::S_IFMT {
            libc::S_IFDIR if kind != Kind::File => {
                let mask = if kind == Kind::PrivateDir {
                    0o077
                } else {
                    0o022
                };
                self.view(dir, name, classes, mask, false, |walk, child| {
                    walk.contents(child, layout, depth)
                });
            }
            libc::S_IFREG
                if matches!(kind, Kind::Any | Kind::File)
                    && st.st_nlink == 1
                    && st.st_size >= 0 =>
            {
                let Layout::Class(class) = layout else {
                    unreachable!("file layouts use one class")
                };
                self.tally_file(dir, name, class, Stamp::of_stat(&st));
            }
            _ => self.exclude(classes, Reason::Unsafe),
        }
    }

    fn tally_file(&mut self, dir: &File, name: &CStr, class: Class, stamp: Stamp) {
        if stamp.unchanged(dir, name, true).is_err() {
            self.exclude(&[class], Reason::Changed);
            return;
        }
        let tally = &mut self.counts[class as usize];
        match (add(tally.files, 1), add(tally.bytes, stamp.size)) {
            (Ok(files), Ok(bytes)) => {
                tally.files = files;
                tally.bytes = bytes;
            }
            _ => self.exclude(&[class], Reason::Limit),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Any,
    File,
    Dir,
    PrivateDir,
}

#[derive(Clone, Copy)]
enum Layout {
    Class(Class),
    Slot,
    Attempt,
    Release,
    Export,
    ExportOutput,
    Automation,
}

impl Layout {
    fn classes(&self) -> &[Class] {
        match self {
            Self::Class(class) => std::slice::from_ref(class),
            Self::Slot => BUILD,
            Self::Attempt => ATTEMPT,
            Self::Release => RELEASE,
            Self::Export | Self::ExportOutput => &[Ipas, ReleaseState],
            Self::Automation => AUTOMATION,
        }
    }

    fn child(self, name: &CStr) -> Option<(Self, Kind)> {
        let file = |class| Some((Self::Class(class), Kind::File));
        let dir = |class| Some((Self::Class(class), Kind::Dir));
        let named = name.to_bytes();
        match self {
            Self::Class(_) => Some((self, Kind::Any)),
            Self::Slot => match named {
                b"identity" | b"lock" | b"run-product.json" | b"test-product.json" => {
                    file(BuildState)
                }
                b"DerivedData" => dir(DerivedData),
                _ if name.to_str().is_ok_and(attempt) => Some((Self::Attempt, Kind::PrivateDir)),
                _ => None,
            },
            Self::Attempt => match named {
                b"xcodebuild.log" => file(BuildLogs),
                b"tests.xcresult" => dir(TestResults),
                _ => None,
            },
            Self::Release => match named {
                b"App.xcarchive" => dir(Archives),
                b"DerivedData" => dir(DerivedData),
                b"archive.log" | b"archive-receipt.json" => file(ReleaseState),
                _ if name.to_str().is_ok_and(|s| generated_name(s, "export-", 6)) => {
                    Some((Self::Export, Kind::PrivateDir))
                }
                _ => None,
            },
            Self::Export => match named {
                b"output" => Some((Self::ExportOutput, Kind::Dir)),
                _ => Some((Self::Class(ReleaseState), Kind::Any)),
            },
            Self::ExportOutput if named.ends_with(b".ipa") => file(Ipas),
            Self::ExportOutput => Some((Self::Class(ReleaseState), Kind::Any)),
            Self::Automation => Some((
                Self::Class(match named {
                    b"aso" => Aso,
                    b"qa" => Qa,
                    b"runs" => Runs,
                    b"bindings" | b"deploy" | b"intents" | b"locks" | b"plans" | b"version" => {
                        AutomationOther
                    }
                    _ => return None,
                }),
                Kind::PrivateDir,
            )),
        }
    }
}
