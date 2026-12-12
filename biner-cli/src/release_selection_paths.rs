use super::*;

const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 48;
const MAX_PROJECTS: usize = 24;

pub(crate) fn check_bundle_inputs(
    root: &Path,
    explicit: Option<&Path>,
    app: &App,
    generated: Option<&str>,
) -> Result<(), &'static str> {
    if let Some(name) = generated {
        if !display_name(name) {
            return Err(INVALID_BUNDLE);
        }
        let file = root.join(format!("{name}.xcodeproj/project.pbxproj"));
        owned_path(root, &file, false).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                GENERATED_MISSING
            } else {
                INVALID_BUNDLE
            }
        })?;
    }
    if let Some(pin) = app
        .xcode_project_or_workspace
        .as_deref()
        .filter(|pin| !pin.trim().is_empty())
    {
        let tail = Path::new(pin);
        if !relative(tail) || owned_reference(root, root, tail, true).is_none() {
            return Err(INVALID_BUNDLE);
        }
    }
    if let Some(path) = explicit {
        owned_path(root, path, true).map_err(|_| INVALID_BUNDLE)?;
    } else if generated.is_none()
        && app
            .xcode_project_or_workspace
            .as_deref()
            .is_none_or(|pin| pin.trim().is_empty())
    {
        for (i, entry) in fs::read_dir(root).map_err(|_| INVALID_BUNDLE)?.enumerate() {
            if i >= MAX_ENTRIES {
                return Err(INVALID_BUNDLE);
            }
            let path = entry.map_err(|_| INVALID_BUNDLE)?.path();
            if bundle_type(&path).is_some() {
                owned_path(root, &path, true).map_err(|_| INVALID_BUNDLE)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn check_schemes<'a>(
    root: &Path,
    bases: impl Iterator<Item = &'a Path>,
    required: Option<&str>,
) -> Option<()> {
    let mut count = 0;
    for base in bases {
        let dir = base.join("xcshareddata/xcschemes");
        match owned_path(root, &dir, true) {
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
        for item in fs::read_dir(dir).ok()? {
            count += 1;
            if count > MAX_ENTRIES {
                return None;
            }
            let path = item.ok()?.path();
            if path.extension().is_some_and(|ext| ext == "xcscheme")
                && required.is_none_or(|name| path.file_stem().is_some_and(|stem| stem == name))
            {
                owned_path(root, &path, false).ok()?;
            }
        }
    }
    Some(())
}

pub(crate) fn check_workspace(root: &Path, ws: &Path) -> Option<Vec<PathBuf>> {
    let file = ws.join("contents.xcworkspacedata");
    owned_path(root, &file, false).ok()?;
    let parent = ws.parent()?;
    let mut groups = vec![parent.to_owned()];
    let mut count = 0;
    let mut members = BTreeSet::new();
    xml_events(&xml(&file)?, b"Workspace", |event| {
        match event {
            Event::Start(e) | Event::Empty(e)
                if matches!(e.name().as_ref(), b"Group" | b"FileRef") =>
            {
                count += 1;
                if count > MAX_ENTRIES || groups.len() > MAX_DEPTH {
                    return None;
                }
                let group = e.name().as_ref() == b"Group";
                let location = attr(e, b"location")?;
                let (kind, tail) = location.split_once(':')?;
                if kind == "self"
                    && tail.is_empty()
                    && !group
                    && ws
                        .file_name()
                        .is_some_and(|name| name == "project.xcworkspace")
                    && bundle_type(parent) == Some("xcodeproj")
                {
                    return (members.insert(parent.to_owned()) && members.len() <= MAX_PROJECTS)
                        .then_some(());
                }
                let base = match kind {
                    "group" => groups.last()?.as_path(),
                    "container" => parent,
                    _ => return None,
                };
                let tail = Path::new(tail);
                let directory = group || bundle_type(tail) == Some("xcodeproj");
                let path = owned_reference(root, base, tail, directory)?;
                if group && matches!(event, Event::Start(_)) {
                    groups.push(path);
                } else if !group
                    && directory
                    && (!members.insert(path) || members.len() > MAX_PROJECTS)
                {
                    return None;
                }
            }
            Event::End(e) if e.name().as_ref() == b"Group" => {
                groups.pop()?;
            }
            _ => (),
        }
        Some(())
    })?;
    (!members.is_empty()).then(|| members.into_iter().collect())
}

pub(crate) fn owned_reference(
    root: &Path,
    base: &Path,
    tail: &Path,
    directory: bool,
) -> Option<PathBuf> {
    let text = tail.to_str()?;
    if text.contains(['$', '~', '\\']) || text.chars().any(char::is_control) {
        return None;
    }
    let mut path = base.to_owned();
    if path != root {
        owned_path(root, &path, true).ok()?;
    }
    let mut parts = tail.components().peekable();
    let mut depth = 0;
    while let Some(part) = parts.next() {
        depth += 1;
        if depth > MAX_DEPTH {
            return None;
        }
        match part {
            Component::Normal(part) => {
                path.push(part);
                owned_path(root, &path, parts.peek().is_some() || directory).ok()?;
            }
            Component::ParentDir if path != root => {
                path.pop();
            }
            Component::CurDir => (),
            _ => return None,
        }
    }
    if path == root && directory {
        Some(path)
    } else {
        owned_path(root, &path, directory).ok()?;
        Some(path)
    }
}

pub(super) fn source_root(root: &Path, project: &Path, object: &Value) -> Option<PathBuf> {
    if object
        .get("projectRoot")
        .is_some_and(|p| p.as_str() != Some(""))
    {
        return None;
    }
    let base = project.parent()?;
    match object.get("projectDirPath") {
        None => Some(base.to_owned()),
        Some(value) => {
            let tail = value.as_str()?;
            if tail.is_empty() {
                return Some(base.to_owned());
            }
            relative(Path::new(tail)).then_some(())?;
            owned_reference(root, base, Path::new(tail), true)
        }
    }
}

fn safe_relative(path: &Path) -> bool {
    relative(path)
        && !path.components().any(|p| match p {
            Component::Normal(c) => c.to_str().is_some_and(|name| {
                [
                    ".git",
                    "biner.local.toml",
                    "node_modules",
                    "DerivedData",
                    "xcuserdata",
                ]
                .iter()
                .any(|excluded| name.eq_ignore_ascii_case(excluded))
            }),
            _ => false,
        })
}

pub(super) fn literal_file(root: &Path, base: &Path, value: &str) -> Option<PathBuf> {
    let path = Path::new(value);
    safe_relative(path).then_some(())?;
    owned_reference(root, base, path, false)
}

fn object<'a>(objects: &'a Map<String, Value>, id: &Value) -> Option<&'a Value> {
    objects.get(id.as_str()?)
}

fn referenced_path(objects: &Map<String, Value>, id: &Value, base: &Path) -> Option<PathBuf> {
    let file = object(objects, id)?;
    let path = Path::new(file["path"].as_str()?);
    if !relative(path) {
        return None;
    }
    match file["sourceTree"].as_str()? {
        "SOURCE_ROOT" => Some(base.join(path)),
        "<group>" => pbx_group(objects, id, path, base, 0),
        _ => None,
    }
}

pub(super) fn base_config(
    root: &Path,
    base: &Path,
    objects: &Map<String, Value>,
    id: &Value,
) -> Option<PathBuf> {
    (object(objects, id)?["isa"] == "PBXFileReference").then_some(())?;
    let path = referenced_path(objects, id, base)?;
    (path.extension()?.to_str()? == "xcconfig").then_some(())?;
    literal_file(root, root, path.strip_prefix(root).ok()?.to_str()?)
}

pub(super) fn membership(
    root: &Path,
    base: &Path,
    objects: &Map<String, Value>,
    target: &Value,
    phase_kind: &str,
) -> Option<Vec<PathBuf>> {
    if target
        .get("fileSystemSynchronizedGroups")
        .is_some_and(|groups| groups.as_array().is_none_or(|groups| !groups.is_empty()))
    {
        return None;
    }
    let phases = target["buildPhases"].as_array()?;
    let mut budget = MAX_ENTRIES;
    let mut files = BTreeSet::new();
    for id in phases {
        budget = budget.checked_sub(1)?;
        let phase = object(objects, id)?;
        if phase["isa"].as_str()? != phase_kind {
            continue;
        }
        for file in phase["files"].as_array()? {
            budget = budget.checked_sub(1)?;
            let build = object(objects, file)?;
            if build["isa"] != "PBXBuildFile"
                || build.get("platformFilter").is_some()
                || build.get("platformFilters").is_some_and(|filters| {
                    filters.as_array().is_none_or(|values| !values.is_empty())
                })
            {
                return None;
            }
            let id = &build["fileRef"];
            let file = object(objects, id)?;
            if matches!(file["isa"].as_str()?, "PBXVariantGroup" | "XCVersionGroup") {
                let group_tail = match file.get("path") {
                    Some(path) => Path::new(path.as_str()?),
                    None => Path::new("."),
                };
                if !relative(group_tail) {
                    return None;
                }
                let parent = match file["sourceTree"].as_str()? {
                    "<group>" => pbx_group(objects, id, group_tail, base, 0)?,
                    "SOURCE_ROOT" => base.join(group_tail),
                    _ => return None,
                };
                for child in file["children"].as_array()? {
                    budget = budget.checked_sub(1)?;
                    let reference = object(objects, child)?;
                    if reference["isa"] != "PBXFileReference" {
                        return None;
                    }
                    let tail = Path::new(reference["path"].as_str()?);
                    if !relative(tail) {
                        return None;
                    }
                    let local = match reference["sourceTree"].as_str()? {
                        "<group>" => parent.join(tail),
                        "SOURCE_ROOT" => base.join(tail),
                        _ => return None,
                    };
                    files.insert(member(root, &local)?);
                }
            } else {
                if file["isa"] != "PBXFileReference" {
                    return None;
                }
                files.insert(member(root, &referenced_path(objects, id, base)?)?);
            }
        }
    }
    Some(files.into_iter().collect())
}

fn member(root: &Path, path: &Path) -> Option<PathBuf> {
    let tail = path.strip_prefix(root).ok()?;
    safe_relative(tail).then_some(())?;
    owned_reference(root, root, tail, false)
        .or_else(|| owned_reference(root, root, tail, true).filter(|p| p != root))
}

fn optional_list<'a>(value: &'a Value, key: &str) -> Option<&'a [Value]> {
    match value.get(key) {
        None => Some(&[]),
        Some(array) => array
            .as_array()
            .filter(|list| list.len() <= MAX_ENTRIES)
            .map(Vec::as_slice),
    }
}

pub(super) fn packages(
    pbx: &BuildProject,
    project: &Value,
    target: &Value,
) -> Option<Vec<ReleasePackage>> {
    let declarations: BTreeSet<_> = optional_list(project, "packageReferences")?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let mut seen = BTreeSet::new();
    let mut packages = Vec::new();
    for dep in optional_list(target, "packageProductDependencies")? {
        let dependency = pbx.object(dep)?;
        if dependency["isa"] != "XCSwiftPackageProductDependency" {
            return None;
        }
        // An absent package reference can denote a local workspace package, but this
        // does not prove which declaration the target actually uses.
        let id = &dependency["package"];
        let key = id.as_str()?;
        if !declarations.contains(key) {
            return None;
        }
        if !seen.insert(key) {
            continue;
        }
        let package = pbx.object(id)?;
        match package["isa"].as_str()? {
            "XCLocalSwiftPackageReference" => continue,
            "XCRemoteSwiftPackageReference" => (),
            _ => return None,
        }
        let location = package["repositoryURL"].as_str()?;
        if location.is_empty() || location.len() > 2048 || location.chars().any(char::is_control) {
            return None;
        }
        let raw = package["requirement"].as_object()?;
        let value = |key| {
            raw.get(key)?
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
        };
        let requirement = match raw.get("kind")?.as_str()? {
            "exactVersion" => PackageRequirement::ExactVersion(value("version")?.to_owned()),
            "revision" => PackageRequirement::Revision(value("revision")?.to_owned()),
            _ => PackageRequirement::Unsupported,
        };
        packages.push(ReleasePackage {
            location: location.to_owned(),
            requirement,
        });
    }
    packages.sort_unstable_by(|a, b| a.location.cmp(&b.location));
    Some(packages)
}
