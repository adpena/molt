//! The path-entry finder of a directory that holds compiled modules
//! (`docs/design/foundation/import_native_default_finders.md`, 15.5).
//!
//! The registry says which modules a directory holds, and the disk says which
//! files the build did not see. The finder keeps its `path` and, as `FileFinder`
//! does, what the directory held at its last change.

use super::path_finder::{
    ImportRootFlavor, attribute, checked, disk_finder, external_global, import_probe,
    import_root_is_absolute, is_none, namespace_spec, none_bits, set_attribute, truth,
};
use super::*;
use crate::BuiltinExc;
use crate::builtins::exceptions::ExceptionValue;
use crate::builtins::module_table::{ModuleRegistry, PlacementKind, module_registry};
use crate::builtins::types::{compiled_module_spec_at, program_sees};

fn child_path(directory: &str, name: &str) -> String {
    let separator = if directory.starts_with('/') {
        '/'
    } else {
        bootstrap_path_sep()
    };
    if directory.ends_with(separator) {
        format!("{directory}{name}")
    } else {
        format!("{directory}{separator}{name}")
    }
}

fn is_separator(unit: char, flavor: ImportRootFlavor) -> bool {
    unit == '/' || flavor == ImportRootFlavor::Windows && unit == '\\'
}

/// `path` without the separators at its end, as the pinned `_path_join` takes
/// a directory.
fn without_end(path: &str, flavor: ImportRootFlavor) -> &str {
    path.trim_end_matches(|unit| is_separator(unit, flavor))
}

/// `path` without trailing separators, doubled ones and `.` parts. They name
/// the same directory. A `..` part stays: a link can change its meaning.
fn plain_spelling(path: &str, flavor: ImportRootFlavor) -> String {
    let separator = if flavor == ImportRootFlavor::Windows && !path.starts_with('/') {
        '\\'
    } else {
        '/'
    };
    let rest = path.trim_start_matches(|unit| is_separator(unit, flavor));
    // Two leading separators can name another root, on each system.
    let leading = match path.len() - rest.len() {
        0 => 0,
        2 => 2,
        _ => 1,
    };
    let mut plain = String::from(separator).repeat(leading);
    for part in rest
        .split(|unit| is_separator(unit, flavor))
        .filter(|part| !part.is_empty() && *part != ".")
    {
        if plain.len() > leading {
            plain.push(separator);
        }
        plain.push_str(part);
    }
    plain
}

/// The spelling that the build can have for the file `path`.
pub(crate) fn plain_path(path: &str) -> String {
    plain_spelling(path, ImportRootFlavor::for_target())
}

/// The spelling of the build for `directory`. The exact question comes first:
/// `/__molt__/stdlib` is not absolute on Windows, and an absolute form of it
/// names no module.
fn spelling_of_rows(
    registry: &ModuleRegistry,
    directory: &str,
    flavor: ImportRootFlavor,
) -> Option<String> {
    let holds = |directory: &str| registry.in_directory(directory).next().is_some();
    if holds(directory) {
        return Some(directory.to_owned());
    }
    let plain = plain_spelling(directory, flavor);
    holds(&plain).then_some(plain)
}

/// The path of the finder for `path`, when `path` names a directory of the
/// image. It is the path that `FileFinder` keeps. No question asks the disk.
pub(crate) fn image_directory(
    py: &PyToken<'_>,
    registry: &ModuleRegistry,
    path: &str,
    flavor: ImportRootFlavor,
) -> Result<Option<String>, u64> {
    if spelling_of_rows(registry, path, flavor).is_some() {
        return Ok(Some(path.to_owned()));
    }
    let relative = path.is_empty() || {
        let key = ExceptionValue::adopt(py, alloc_str_bits(py, path)?);
        !import_root_is_absolute(py, key.bits(), flavor)?
    };
    if !relative {
        return Ok(None);
    }
    // The pinned hook asks whether the path is a directory and takes each
    // OSError for a no, on every version.
    let current = checked(py, crate::molt_os_getcwd_attached_body(py.core_token()));
    let Some(current) = import_probe(py, current, &[BuiltinExc::OSError])? else {
        return Ok(None);
    };
    let Some(current) = string_obj_to_owned(obj_from_bits(current.bits())) else {
        return Ok(None);
    };
    // The pinned `_path_abspath` drops one `./` at the start.
    let below = path
        .strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(|unit| is_separator(unit, flavor)))
        .unwrap_or(path);
    let absolute = if path == "." || without_end(below, flavor).is_empty() {
        current
    } else {
        child_path(&current, without_end(below, flavor))
    };
    Ok(spelling_of_rows(registry, &absolute, flavor).map(|_| absolute))
}

/// The finder of `path`, when the image has that directory (owned).
pub(super) fn image_path_hook(py: &PyToken<'_>, path: u64) -> Result<Option<u64>, u64> {
    let (Some(registry), Some(text)) =
        (module_registry(), string_obj_to_owned(obj_from_bits(path)))
    else {
        return Ok(None);
    };
    let Some(directory) = image_directory(py, registry, &text, ImportRootFlavor::for_target())?
    else {
        return Ok(None);
    };
    image_finder_of(py, &directory).map(Some)
}

/// A finder of `directory` (owned).
pub(crate) fn image_finder_of(py: &PyToken<'_>, directory: &str) -> Result<u64, u64> {
    let class = crate::builtins::types::image_finder_class(py);
    if class == 0 {
        return Err(none_bits());
    }
    let finder = checked(py, unsafe { call_callable0(py, class) })?;
    let directory = ExceptionValue::adopt(py, alloc_str_bits(py, directory)?);
    set_attribute(py, finder.bits(), crate::NameId::Path, directory.bits())?;
    remember(py, finder.bits(), UNREAD, &[])?;
    Ok(finder.into_bits())
}

/// The change time of a directory that is not read yet, or cannot be.
const UNREAD: f64 = -1.0;

/// Keep what `finder` knows of its directory: the time of the last change, and
/// each file name up to its first dot. An import asks for `tail` and `tail.*`.
fn remember(py: &PyToken<'_>, finder: u64, changed: f64, files: &[String]) -> Result<(), u64> {
    let mut stems = Vec::with_capacity(files.len());
    for file in files {
        let stem = file.split('.').next().unwrap_or(file);
        stems.push(ExceptionValue::adopt(py, alloc_str_bits(py, stem)?));
    }
    let entries: Vec<u64> = stems.iter().map(ExceptionValue::bits).collect();
    let stems = crate::object::builders::alloc_set_with_entries(py, &entries);
    if stems.is_null() {
        return Err(none_bits());
    }
    let stems = ExceptionValue::adopt(py, MoltObject::from_ptr(stems).bits());
    set_attribute(py, finder, crate::NameId::PrivatePathCache, stems.bits())?;
    let changed = MoltObject::from_float(changed).bits();
    set_attribute(py, finder, crate::NameId::PrivatePathMtime, changed)
}

/// Whether the directory has a file or a directory `tail`, or `tail.<suffix>`.
/// It is listed again only after a change, by the rule of `FileFinder`.
pub(crate) fn on_disk(
    py: &PyToken<'_>,
    finder: u64,
    directory: &str,
    tail: &str,
) -> Result<bool, u64> {
    let metadata = crate::builtins::io::path_metadata(
        py,
        std::path::Path::new(directory),
        true,
        crate::OperationId::ImportlibReadFile,
    );
    let changed = match import_probe(py, metadata, &[BuiltinExc::OSError])? {
        Some(Ok(metadata)) => metadata.times[1].as_float(),
        _ => UNREAD,
    };
    let known = attribute(py, finder, crate::NameId::PrivatePathMtime)?;
    if obj_from_bits(known.bits()).as_float() != Some(changed) {
        remember(py, finder, changed, &listing(py, directory)?)?;
    }
    let stems = attribute(py, finder, crate::NameId::PrivatePathCache)?;
    let tail = ExceptionValue::adopt(py, alloc_str_bits(py, tail)?);
    let held = checked(
        py,
        crate::molt_contains_attached_body(py, stems.bits(), tail.bits()),
    )?;
    truth(py, held.bits())
}

/// The directory of a finder in its two spellings.
pub(crate) struct Directory {
    /// The `path` of the finder. A spec that it gives starts with this.
    pub(crate) path: String,
    /// The spelling of the build, which the rows have.
    pub(crate) rows: String,
}

impl Directory {
    fn of(py: &PyToken<'_>, finder: u64) -> Result<Self, u64> {
        let path = attribute(py, finder, crate::NameId::Path)?;
        let path = string_arg_from_bits(py, path.bits(), "path")?;
        let rows = module_registry()
            .and_then(|registry| spelling_of_rows(registry, &path, ImportRootFlavor::for_target()))
            .unwrap_or_else(|| path.clone());
        Ok(Self { path, rows })
    }

    /// `below`, a path that starts with the spelling of the build, as the
    /// pinned `FileFinder` makes it from its own `path`.
    pub(crate) fn respell(&self, below: &str) -> String {
        let flavor = ImportRootFlavor::for_target();
        match below.strip_prefix(self.rows.as_str()) {
            Some(rest) if self.path != self.rows => child_path(
                without_end(&self.path, flavor),
                rest.trim_start_matches(|unit| is_separator(unit, flavor)),
            ),
            _ => below.to_owned(),
        }
    }
}

/// Whether the program has the class that reads files. Without it the disk
/// holds nothing that an import can find.
fn has_disk_finder(registry: &ModuleRegistry) -> bool {
    registry
        .root_row(molt_runtime_core::RuntimeRoot::PrivateFrozenImportlibExternal)
        .is_some()
}

/// The file names in `directory`. A directory that is absent, or that the
/// program may not read, has none, as `FileFinder` treats it.
fn listing(py: &PyToken<'_>, directory: &str) -> Result<Vec<String>, u64> {
    let path = ExceptionValue::adopt(py, alloc_str_bits(py, directory)?);
    let names = checked(
        py,
        crate::molt_os_listdir_attached_body(py.core_token(), path.bits()),
    );
    let Some(names) = import_probe(py, names, &[BuiltinExc::OSError])? else {
        return Ok(Vec::new());
    };
    let mut iterator =
        crate::object::iterable::OwnedIterator::new(py, names.bits()).ok_or_else(none_bits)?;
    let mut listed = Vec::new();
    while let Some(name) = iterator.next().map_err(|_| none_bits())? {
        let name = ExceptionValue::adopt(py, name);
        listed.extend(string_obj_to_owned(obj_from_bits(name.bits())));
    }
    Ok(listed)
}

pub(crate) fn find_in_image(
    py: &PyToken<'_>,
    registry: &ModuleRegistry,
    finder: u64,
    place: &Directory,
    fullname: u64,
    target: u64,
) -> Result<u64, u64> {
    let directory = place.rows.as_str();
    let name = string_arg_from_bits(py, fullname, "module name")?;
    let tail = name.rsplit('.').next().unwrap_or(&name);
    let file = if tail == crate::NameId::DunderInit.as_str() {
        // The file of the package itself, found as a module of its directory.
        registry.package_at(directory).map(|mut row| {
            row.is_package = false;
            row
        })
    } else {
        registry
            .at_place(directory, tail)
            .find(|(placement, row)| {
                placement.kind != PlacementKind::Portion && program_sees(py, row)
            })
            .map(|(_, row)| row)
    };
    if let Some(row) = file.filter(|row| program_sees(py, row)) {
        let origin = place.respell(row.origin);
        let spec = checked(
            py,
            compiled_module_spec_at(py, fullname, &name, row, &origin),
        )?;
        return Ok(spec.into_bits());
    }
    if has_disk_finder(registry) && !registry.is_logical(directory) {
        // FileFinder decides what the file is.
        if on_disk(py, finder, directory, tail)? {
            let path = ExceptionValue::adopt(py, alloc_str_bits(py, &place.path)?);
            let finder = disk_finder(py, path.bits())?;
            let find_spec = attribute(py, finder.bits(), crate::NameId::FindSpec)?;
            let spec = checked(py, unsafe {
                call_callable2(py, find_spec.bits(), fullname, target)
            })?;
            if !is_none(spec.bits()) {
                return Ok(spec.into_bits());
            }
        }
    }
    let base = child_path(directory, tail);
    let holds_rows = registry
        .at_place(directory, tail)
        .any(|(placement, row)| placement.kind == PlacementKind::Portion && program_sees(py, &row))
        || registry
            .in_directory(&base)
            .any(|(_, row)| program_sees(py, &row));
    if !holds_rows {
        return Ok(none_bits());
    }
    let base = ExceptionValue::adopt(py, alloc_str_bits(py, &place.respell(&base))?);
    namespace_spec(py, fullname, &[base.bits()])
}

/// A name that an import from the directory can use.
struct Child {
    /// CPython lists by file name, so a package comes before a module.
    file: String,
    name: String,
    kind: PlacementKind,
}

/// The suffixes of the files that the pinned `FileFinder` loads, the longest
/// first, as `inspect.getmodulename` reads them.
fn file_suffixes(py: &PyToken<'_>) -> Result<Vec<String>, u64> {
    let supported = external_global(py, crate::NameId::PrivateGetSupportedFileLoaders)?;
    let details = checked(py, unsafe { call_callable0(py, supported.bits()) })?;
    let mut suffixes = Vec::new();
    let mut loaders =
        crate::object::iterable::OwnedIterator::new(py, details.bits()).ok_or_else(none_bits)?;
    while let Some(entry) = loaders.next().map_err(|_| none_bits())? {
        let entry = ExceptionValue::adopt(py, entry);
        let listed = checked(
            py,
            crate::molt_index_attached_body(py, entry.bits(), MoltObject::from_int(1).bits()),
        )?;
        let mut values =
            crate::object::iterable::OwnedIterator::new(py, listed.bits()).ok_or_else(none_bits)?;
        while let Some(value) = values.next().map_err(|_| none_bits())? {
            let value = ExceptionValue::adopt(py, value);
            suffixes.extend(string_obj_to_owned(obj_from_bits(value.bits())));
        }
    }
    suffixes.sort_by_key(|suffix| std::cmp::Reverse(suffix.len()));
    Ok(suffixes)
}

/// The modules and directories of `directory`: the rows, and the files that
/// the build did not see. A row hides a file with the same name.
fn children(py: &PyToken<'_>, directory: &str) -> Result<Vec<Child>, u64> {
    let init = crate::NameId::DunderInit.as_str();
    let Some(registry) = module_registry() else {
        return Ok(Vec::new());
    };
    let mut children: Vec<Child> = registry
        .in_directory(directory)
        .filter(|(_, row)| program_sees(py, row))
        .map(|(placement, _)| Child {
            file: match placement.kind {
                PlacementKind::Module => format!("{}.py", placement.name),
                PlacementKind::Package | PlacementKind::Portion => placement.name.to_owned(),
            },
            name: placement.name.to_owned(),
            kind: placement.kind,
        })
        .collect();
    if registry
        .package_at(directory)
        .is_some_and(|row| program_sees(py, &row))
    {
        children.push(Child {
            file: format!("{init}.py"),
            name: init.to_owned(),
            kind: PlacementKind::Module,
        });
    }
    let files = if has_disk_finder(registry) && !registry.is_logical(directory) {
        listing(py, directory)?
    } else {
        Vec::new()
    };
    if !files.is_empty() {
        let suffixes = file_suffixes(py)?;
        let module_name = |file: &str| {
            suffixes
                .iter()
                .find_map(|suffix| file.strip_suffix(suffix.as_str()))
                .map(str::to_owned)
        };
        for file in files {
            if let Some(name) = module_name(&file) {
                if !name.contains('.') {
                    children.push(Child {
                        file,
                        name,
                        kind: PlacementKind::Module,
                    });
                }
                continue;
            }
            if file.contains('.') || file == "__pycache__" {
                continue;
            }
            let path = child_path(directory, &file);
            let is_directory = crate::builtins::io::path_metadata(
                py,
                std::path::Path::new(&path),
                true,
                crate::OperationId::ImportlibReadFile,
            )?
            .is_ok_and(|metadata| metadata.is_dir());
            if !is_directory {
                continue;
            }
            let is_package = listing(py, &path)?
                .iter()
                .any(|file| module_name(file).as_deref() == Some(init));
            children.push(Child {
                name: file.clone(),
                file,
                kind: if is_package {
                    PlacementKind::Package
                } else {
                    PlacementKind::Portion
                },
            });
        }
    }
    // The sort is stable, so a row stays before the file of the same name.
    children.sort_by(|left, right| left.file.cmp(&right.file));
    Ok(children)
}

fn owned_list(py: &PyToken<'_>, values: &[ExceptionValue<'_, '_>]) -> Result<u64, u64> {
    let bits: Vec<u64> = values.iter().map(ExceptionValue::bits).collect();
    let list = alloc_list(py, &bits);
    if list.is_null() {
        return Err(none_bits());
    }
    Ok(MoltObject::from_ptr(list).bits())
}

/// `pkgutil` lists a directory through this method. A plain directory is not a
/// module, and neither is the file of the package itself.
fn iter_modules(py: &PyToken<'_>, finder: u64, prefix: u64) -> Result<u64, u64> {
    let directory = Directory::of(py, finder)?.rows;
    let prefix = if is_none(prefix) {
        String::new()
    } else {
        string_arg_from_bits(py, prefix, "prefix")?
    };
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for child in children(py, &directory)? {
        if child.kind == PlacementKind::Portion
            || child.name == crate::NameId::DunderInit.as_str()
            || !seen.insert(child.name.clone())
        {
            continue;
        }
        let name =
            ExceptionValue::adopt(py, alloc_str_bits(py, &format!("{prefix}{}", child.name))?);
        let is_package = MoltObject::from_bool(child.kind == PlacementKind::Package).bits();
        let pair = alloc_tuple(py, &[name.bits(), is_package]);
        if pair.is_null() {
            return Err(none_bits());
        }
        found.push(ExceptionValue::adopt(py, MoltObject::from_ptr(pair).bits()));
    }
    owned_list(py, &found)
}

/// `FileFinder.discover(parent)`: the generator of the pinned class. It reads
/// `_find_children` and `find_spec` of this finder.
fn discover(py: &PyToken<'_>, finder: u64, parent: u64) -> Result<u64, u64> {
    let class = external_global(py, crate::NameId::FileFinder)?;
    let function = attribute(py, class.bits(), crate::NameId::Discover)?;
    Ok(checked(py, unsafe {
        call_callable2(py, function.bits(), finder, parent)
    })?
    .into_bits())
}

/// Each name that the directory of `finder` holds, once.
fn find_children(py: &PyToken<'_>, finder: u64) -> Result<u64, u64> {
    let directory = Directory::of(py, finder)?.rows;
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for child in children(py, &directory)? {
        if seen.insert(child.name.clone()) {
            names.push(ExceptionValue::adopt(py, alloc_str_bits(py, &child.name)?));
        }
    }
    owned_list(py, &names)
}

pub(super) fn find_spec(
    py: &PyToken<'_>,
    finder: u64,
    fullname: u64,
    target: u64,
) -> Result<u64, u64> {
    let directory = Directory::of(py, finder)?;
    match module_registry() {
        Some(registry) => find_in_image(py, registry, finder, &directory, fullname, target),
        None => Ok(none_bits()),
    }
}

/// Whether `finder.find_spec` is the native body above.
pub(super) fn runs_native_find(py: &PyToken<'_>, finder: u64) -> Result<bool, u64> {
    Ok(crate::builtins::types::is_image_finder(py, finder)
        && crate::builtins::types::instance_runs(
            py,
            finder,
            crate::builtins::types::image_finder_class(py),
            crate::NameId::FindSpec,
            fn_key!(molt_importlib_image_finder_find_spec),
        )?)
}

pub fn molt_importlib_image_finder_find_spec_attached_body(
    _py: &crate::PyToken<'_>,
    finder: u64,
    fullname: u64,
    target: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        find_spec(py, finder, fullname, target).unwrap_or_else(|error| error)
    })
}

pub fn molt_importlib_image_finder_iter_modules_attached_body(
    _py: &crate::PyToken<'_>,
    finder: u64,
    prefix: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        iter_modules(py, finder, prefix).unwrap_or_else(|error| error)
    })
}

pub fn molt_importlib_image_finder_discover_attached_body(
    _py: &crate::PyToken<'_>,
    finder: u64,
    parent: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        discover(py, finder, parent).unwrap_or_else(|error| error)
    })
}

pub fn molt_importlib_image_finder_find_children_attached_body(
    _py: &crate::PyToken<'_>,
    finder: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        find_children(py, finder).unwrap_or_else(|error| error)
    })
}

/// The next miss lists the directory. The rows do not change.
pub fn molt_importlib_image_finder_invalidate_caches_attached_body(
    _py: &crate::PyToken<'_>,
    finder: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let unread = MoltObject::from_float(UNREAD).bits();
        set_attribute(py, finder, crate::NameId::PrivatePathMtime, unread)
            .map_or_else(|error| error, |()| none_bits())
    })
}

include!("../../attached_exports_generated/builtins/platform_importlib_ffi/image_finder.rs");
