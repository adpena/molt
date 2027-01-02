//! Compare sealed discovery images against observed imports and against
//! the opposite work order. Run with the filesystem feature:
//! value_flow MEMBERS ROOT[:ROOT...] image|image-orders [--upstream-lib PATH] MODULE_OR_FILE...
//! PATH selects an existing root for frozen aliases. This probe does not validate release pins.
//! MEMBERS has tab-separated owner, name, m|g and definer columns.
//! VALUE_FLOW_ORACLE supplies CPython startup, provider and trace evidence.

#![allow(clippy::disallowed_methods)] // A probe of a developer. No build runs it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::filesystem::{
    FilesystemProvider, FilesystemResolver, LookupError, PlannedSearch, RootOwner, SearchPlan,
};
use molt_discovery::flow::solve::image::{Image, ImageRefusal, ModuleId};
use molt_discovery::flow::solve::{
    Load, Loaded, NativeMember, NativeRead, Report, SolveOptions, Solver, SourceId, Sources, Use,
    WorkOrder,
};

/// The system allocator with the live and the peak byte count.
struct Counted;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` with the layout of the caller.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(live, Relaxed);
        // SAFETY: the caller holds the contract of `alloc`.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: `at` came from `alloc` with this layout.
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counted = Counted;

/// One immutable capture per provider in this program. The second work
/// order borrows the first tree. Both must still match the input at seal.
#[derive(Default)]
struct Parsed(RefCell<BTreeMap<PathBuf, Capture>>);
struct Capture {
    bytes: Vec<u8>,
    tree: Option<Arc<ProgramSource>>,
}

impl Parsed {
    fn capture(&self, path: &Path) -> Result<Option<Arc<ProgramSource>>, Box<str>> {
        let mut entries = self.0.borrow_mut();
        if let Some(capture) = entries.get(path) {
            return Ok(capture.tree.clone());
        }
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let tree = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| ProgramSource::parse(text, TargetMinor::Py315).ok())
            .map(Arc::new);
        entries.insert(
            path.into(),
            Capture {
                bytes,
                tree: tree.clone(),
            },
        );
        Ok(tree)
    }

    fn validate(&self) -> Result<(), ImageRefusal> {
        let mut buf = Vec::new();
        for (path, capture) in self.0.borrow().iter() {
            use std::io::Read;
            buf.clear();
            let read = std::fs::File::open(path).and_then(|mut f| f.read_to_end(&mut buf));
            let reason = match read {
                Ok(_) if buf == capture.bytes => continue,
                Ok(_) => "provider changed after capture".into(),
                Err(error) => error.to_string().into(),
            };
            return Err(ImageRefusal::SourceFailure {
                module: path.display().to_string().into(),
                reason,
            });
        }
        Ok(())
    }
}

struct Directories<'a> {
    parsed: &'a Parsed,
    search: PlannedSearch<'a>,
    sdk: &'a Path,
    entry: Option<PathBuf>,
    expected: Vec<String>,
    literals: OnceCell<BTreeSet<String>>,
    refused: Vec<String>,
    /// The module of each source, by its id.
    given: Vec<String>,
}

impl Sources for Directories<'_> {
    fn access(&self, _: Use) -> molt_discovery::flow::solve::Access {
        molt_discovery::flow::solve::Access::Independent
    }

    fn load(&mut self, name: &str, usage: Use) -> Load {
        if std::env::var_os("VALUE_FLOW_MODULES").is_some() {
            match usage {
                Use::Import(SourceId(id)) => {
                    println!("  ASKED {name:?} by {:?}", self.given[id as usize]);
                }
                _ => println!("  ASKED {name:?} by {usage:?}"),
            }
        }
        match self.resolve(name) {
            Ok(FilesystemProvider::Source {
                file, is_package, ..
            }) => self.parse(name, file, is_package),
            Ok(FilesystemProvider::Namespace(_)) => Load::Namespace,
            Ok(FilesystemProvider::Extension(_)) => Load::Invalid,
            Ok(FilesystemProvider::Absent) => Load::Absent,
            Err(error) => Load::Failed(error.to_string().into()),
        }
    }
}

impl Directories<'_> {
    fn resolve(&self, name: &str) -> Result<FilesystemProvider, LookupError> {
        if name == "__main__" {
            return Ok(self
                .entry
                .as_ref()
                .map_or(FilesystemProvider::Absent, |file| {
                    FilesystemProvider::Source {
                        file: file.clone(),
                        is_package: false,
                        owner: RootOwner::Program,
                    }
                }));
        }
        self.search.resolve(name)
    }

    fn witness(&self, name: &str) -> FilesystemProvider {
        self.resolve(name)
            .unwrap_or_else(|error| panic!("could not qualify {name}: {error}"))
    }

    fn parse(&mut self, name: &str, path: PathBuf, is_package: bool) -> Load {
        let source = self.parsed.capture(&path);
        match source {
            Err(reason) => Load::Failed(reason),
            Ok(Some(source)) => {
                // This search admits each source for each use. A name keeps its
                // id: modules that complete each other ask for one twice.
                let known = self.given.iter().position(|given| given == name);
                let id = SourceId(known.unwrap_or(self.given.len()) as u32);
                if known.is_none() {
                    self.given.push(name.to_owned());
                }
                Load::Source(Loaded {
                    runtime_imports: &[],
                    source,
                    is_package,
                    id,
                })
            }
            Ok(None) => {
                self.refused.push(name.to_owned());
                Load::Invalid
            }
        }
    }
}

struct Roots {
    paths: Vec<PathBuf>,
    upstream: Option<PathBuf>,
}

fn bind(
    parsed: &Parsed,
    roots: &Roots,
    members: &[NativeMember<'_>],
    name: &str,
    options: SolveOptions,
) -> (Result<Image, ImageRefusal>, Duration, Vec<String>, Coverage) {
    let file = Path::new(name);
    let entry = name.ends_with(".py").then(|| file.to_path_buf());
    let root = if entry.is_some() { "__main__" } else { name };
    let cwd = std::env::current_dir().expect("current directory");
    let sdk = cwd.join(&roots.paths[0]);
    let mut plan = SearchPlan::of_program(
        entry
            .as_deref()
            .and_then(Path::parent)
            .into_iter()
            .chain(roots.paths.iter().map(PathBuf::as_path))
            .map(|root| cwd.join(root)),
    );
    if let Some(lib) = &roots.upstream {
        plan.install_frozen_sources(TargetMinor::Py315, &cwd.join(lib))
            .expect("generated bootstrap aliases");
    }
    let mut resolver = FilesystemResolver::new(&cwd, TargetMinor::Py315).expect("search revision");
    let (extra, expected) = match entry.as_deref() {
        Some(path) => {
            if let Err(reason) = parsed.capture(path) {
                return (
                    Err(ImageRefusal::SourceFailure {
                        module: root.into(),
                        reason,
                    }),
                    Duration::ZERO,
                    Vec::new(),
                    Coverage::Refused,
                );
            }
            let captures = parsed.0.borrow();
            let text = std::str::from_utf8(&captures[path].bytes).unwrap_or_default();
            (included(text), expected(text))
        }
        None => (Vec::new(), Vec::new()),
    };
    let mut sources = Directories {
        literals: OnceCell::new(),
        expected,
        parsed,
        search: resolver.search_plan(&plan),
        sdk: &sdk,
        entry,
        refused: Vec::new(),
        given: Vec::new(),
    };
    let start = std::time::Instant::now();
    let mut solver = Solver::new(&mut sources, members, options);
    let oracle = std::env::var_os("VALUE_FLOW_ORACLE");
    if oracle.is_some() {
        solver.observe_natives();
    }
    // The build names its target here. Without one each platform test stays open.
    if let Ok(platform) = std::env::var("VALUE_FLOW_PLATFORM") {
        solver.target_platform(&platform);
    }
    let mut starts = vec![root.to_owned()];
    starts.extend(extra);
    solver.solve(&starts);
    let solved = start.elapsed();
    if let Some(first) = solver.first_exposure() {
        eprintln!(
            "FIRST_EXPOSURE case={name:?} order={:?} unfinished={} cause={:?} destination={:?} charged={}",
            options.order,
            solver.report().unfinished,
            first.cause,
            first.destination,
            first.charged
        );
    }
    let mut bottom = BTreeMap::new();
    for site in &solver.report().bottom {
        *bottom.entry(site.kind).or_insert(0usize) += 1;
    }
    println!(
        "STRICT {name} {bottom:?} raising {}",
        solver.report().raising
    );
    for site in solver.report().bottom.iter().take(10) {
        println!("  BOTTOM {}", solver.bottom_site(site));
    }
    let report = oracle.filter(|_| !solver.report().unfinished).map(|_| {
        let hash = solver.fingerprint();
        println!(
            "FINGERPRINT {name} {:016x} unkeyed {}",
            hash.hash(),
            hash.unkeyed
        );
        println!("  PARTS {name} {:x?}", hash.parts);
        if std::env::var_os("VALUE_FLOW_PARTS").is_some() {
            for (module, part) in &hash.modules {
                println!("  PART {name} {module} {part:016x}");
            }
        }
        let report = solver.finish();
        let edges: usize = report.edges.iter().map(|row| row.1).sum();
        println!(
            "EVENTS {name} modules {} steps {} edges {edges} values {} objects {} words {} \
                 cost {}",
            report.modules.len(),
            report.steps,
            report.values,
            report.objects,
            report.words,
            report.cost
        );
        report
    });
    let survey = solver.seal().and_then(|image| {
        parsed.validate()?;
        Ok(image)
    });
    let covered = match (&survey, report) {
        (Ok(image), Some(report)) => judged(name, image, &report, &sources),
        (Ok(_), None) => Coverage::Unmeasured,
        (Err(_), _) => Coverage::Refused,
    };
    (survey, solved, sources.refused, covered)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coverage {
    Unmeasured,
    Covered,
    ProviderMissing,
    Missed,
    Refused,
}

// For packaged Lib drift (HF-1341), compare reachability only. A
// line number cannot identify a declaration across different sources.
fn relocated(body: &str, origin: &str, sources: &Directories<'_>) -> Option<(String, bool)> {
    use molt_discovery::tree::{Node, Tree};
    let (prefix, line) = body.rsplit_once(':')?;
    let (module, member) = prefix.split_once(':')?;
    let (file, _) = origin.rsplit_once(':')?.0.rsplit_once(':')?;
    let path = Path::new(file);
    let FilesystemProvider::Source { file: pinned, .. } = sources.witness(module) else {
        return None;
    };
    if !path.is_absolute() || path.file_name()? != pinned.file_name()? || pinned == path {
        return None;
    }
    let observed = std::fs::read_to_string(path).ok()?;
    let compiled = std::fs::read_to_string(pinned).ok()?;
    let declarations = |text: &str| {
        let source = ProgramSource::parse(text, TargetMinor::Py315).ok()?;
        let tree = source.tree();
        let mut rows = Vec::new();
        let mut lambdas = BTreeMap::new();
        for id in tree.walk(Tree::ROOT) {
            if let Node::Lambda { body, .. } = tree.node(id)
                && member.starts_with("<lambda>")
            {
                let mut owners = Vec::new();
                let mut at = tree.parent(id);
                while let Some(node) = at {
                    owners.extend(tree.definition_name(node).map(|name| (0, name.to_owned())));
                    at = tree.parent(node);
                }
                // A lambda has no name: its place among those of its owner.
                let place = lambdas.entry(owners.clone()).or_insert(0usize);
                *place += 1;
                let key = tree.source_key(*body);
                rows.push(Declared {
                    key: (owners, place.to_string()),
                    label: format!("<lambda>@{}", key.col),
                    first: key.line,
                    last: tree.source_key(id).end_line,
                });
                continue;
            }
            if tree.definition_name(id) != Some(member) {
                continue;
            }
            let (Node::FunctionDef { decorator_list, .. } | Node::ClassDef { decorator_list, .. }) =
                tree.node(id)
            else {
                continue;
            };
            let first = tree.line(decorator_list.first().copied().unwrap_or(id));
            let mut key = Vec::new();
            let mut at = Some(id);
            while let Some(node) = at {
                if let Some(name) = tree.definition_name(node) {
                    key.push((tree.node(node).kind() as u32, name.to_owned()));
                }
                at = tree.parent(node);
            }
            // Decorators are part of a declaration. Distinct accessors
            // of the same property share a qualified name.
            let decorators = text
                .lines()
                .take(tree.line(id) as usize - 1)
                .skip(first as usize - 1)
                .collect::<Vec<_>>()
                .join("\n");
            rows.push(Declared {
                key: (key, decorators),
                label: member.to_owned(),
                first,
                last: tree.source_key(id).end_line,
            });
        }
        Some(rows)
    };
    let first = line.parse::<u32>().ok()?;
    let rows = declarations(&observed)?;
    let own = (rows.iter()).find(|row| row.first == first && row.label == member)?;
    if rows.iter().filter(|row| row.key == own.key).count() != 1 {
        return None;
    }
    let pinned_rows = declarations(&compiled)?;
    let mut matches = pinned_rows.iter().filter(|row| row.key == own.key);
    let there = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let text = |text: &str, row: &Declared| -> Vec<String> {
        (text
            .lines()
            .take(row.last as usize)
            .skip(row.first as usize - 1))
        .map(str::to_owned)
        .collect()
    };
    let same = text(&observed, own) == text(&compiled, there);
    Some((format!("{module}:{}:{}", there.label, there.first), !same))
}

/// One declaration of a source: a key that survives a move of its lines.
struct Declared {
    key: (Vec<(u32, String)>, String),
    label: String,
    first: u32,
    last: u32,
}

/// The modules that a fixture says CPython enters.
fn expected(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("# discovery-enters: "))
        .flat_map(|row| row.split_whitespace().map(str::to_owned))
        .collect()
}

/// The modules that the program tells the build to include. The build starts
/// from them too, so they are roots and not imports to find.
fn included(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("# MOLT_META: "))
        .flat_map(str::split_whitespace)
        .filter_map(|row| row.strip_prefix("include_modules="))
        .flat_map(|row| row.split(',').map(str::to_owned))
        .collect()
}

/// The verdict of the oracle. A fixture that names its modules is also the
/// control: without any one of them, the oracle must report a miss.
fn judged(name: &str, image: &Image, report: &Report, sources: &Directories<'_>) -> Coverage {
    let mut rows = Vec::new();
    let mut verdict = coverage(name, image, report, sources, None, &mut rows);
    for row in rows {
        println!("{row}");
    }
    for module in &sources.expected {
        let lost = coverage(name, image, report, sources, Some(module), &mut Vec::new());
        let refused = matches!(lost, Coverage::Missed);
        println!("CONTROL\t{name}\t{module}\t{refused}");
        if !refused {
            verdict = Coverage::Missed;
        }
    }
    verdict
}

/// Does a source of the image spell the module name? Then the name is
/// knowable, and no import site of an unknown name excuses its absence.
fn spelled(image: &Image, module: &str, sources: &Directories<'_>) -> bool {
    use molt_discovery::tree::{Constant, Node, Tree};
    let texts = sources.literals.get_or_init(|| {
        let mut rows = BTreeSet::new();
        for source in image.modules().filter_map(|id| image.source(id)) {
            let tree = source.tree();
            for id in tree.walk(Tree::ROOT) {
                if let Node::Constant {
                    value: Constant::Str(text),
                } = tree.node(id)
                    && let Some(text) = text.as_utf8()
                {
                    rows.insert(text.to_owned());
                }
            }
        }
        rows
    });
    let known = |text: &str| texts.contains(text);
    known(module)
        || module.match_indices('.').any(|(at, _)| {
            let package = &module[..at];
            let anchor = known(package) || image.modules().any(|id| image.name(id) == package);
            anchor && (known(&module[at..]) || known(&module[at + 1..]))
        })
}

/// The module that only the host interpreter brought in, whose code did this,
/// and the site.
fn brought(site: &str) -> Option<(&str, &str)> {
    site.strip_prefix("D@")?.split_once('@')
}

/// The module whose code asked at the site.
fn owner(site: &str) -> Option<&str> {
    if let Some((module, _)) = brought(site) {
        return Some(module);
    }
    let place = (site.strip_prefix("N@"))
        .and_then(|row| row.split_once('@'))
        .map_or(site, |(_, place)| place);
    place.split_once(':').map(|(module, _)| module)
}

fn coverage(
    name: &str,
    image: &Image,
    report: &Report,
    sources: &Directories<'_>,
    lose: Option<&str>,
    out: &mut Vec<String>,
) -> Coverage {
    macro_rules! say {
        ($($part:tt)*) => { out.push(format!($($part)*)) };
    }
    let mut known: BTreeSet<_> = (report.bodies.iter().chain(&report.classes))
        .filter(|row| lose != row.split(':').next())
        .cloned()
        .collect();
    let mut modules = BTreeSet::new();
    for id in image.modules() {
        let module = image.name(id);
        if lose == Some(module) {
            continue;
        }
        modules.insert(module);
        if image.source(id).is_some() {
            known.insert(format!("{module}:<module>:1"));
        }
    }
    let directory = std::env::var_os("VALUE_FLOW_ORACLE").unwrap();
    let file = Path::new(name).file_name().expect("program file");
    let path = Path::new(&directory).join(file).with_extension("trace");
    let text = std::fs::read_to_string(&path).expect("CPython discovery trace");
    let startup = std::fs::read_to_string(Path::new(&directory).join("startup"))
        .expect("measured CPython baseline");
    let providers =
        std::fs::read_to_string(Path::new(&directory).join("aliases")).expect("registry aliases");
    // The product has its own source of the module, and the guest never runs
    // the source that CPython ran.
    let replaced = |module: &str| match sources.witness(module) {
        FilesystemProvider::Source { file, .. } => file.starts_with(sources.sdk),
        _ => false,
    };
    let mut aliases: BTreeSet<_> = providers
        .lines()
        .filter_map(|row| row.split_once('\t'))
        .collect();
    aliases.extend(
        report
            .aliases
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    );
    let before: BTreeSet<_> = startup
        .strip_suffix("END\n")
        .expect("complete baseline")
        .lines()
        .collect();
    let preloaded: BTreeSet<_> = (before.iter())
        .filter_map(|row| row.strip_prefix("M\t")?.split('\t').next())
        .collect();
    // Only a module entered at an actual unlistable import can be
    // outside the image. A separate call on the same line is no evidence.
    // The host interpreter can import its own implementation of a
    // runtime operation. A guest request still counts on a registry hit.
    let mut demanded = BTreeSet::new();
    let mut statements = BTreeSet::new();
    let mut codecs = BTreeMap::new();
    let mut first = BTreeMap::new();
    for line in text.lines() {
        if let Some((module, encoding)) = line
            .strip_prefix("K\t")
            .and_then(|row| row.split_once('\t'))
            && molt_python_codec::codec_registry::normalize_encoding(encoding).is_some()
        {
            codecs.insert(module, encoding);
        }
        if let Some((target, caller)) = line
            .strip_prefix("R\t")
            .or_else(|| line.strip_prefix("I\t"))
            .and_then(|row| row.split_once('\t'))
            && modules.contains(caller)
        {
            if line.starts_with("I\t") {
                statements.insert(target);
            }
            demanded.insert(target);
        }
        if let Some((module, site)) = line
            .strip_prefix("M\t")
            .or_else(|| line.strip_prefix("F\t"))
            .and_then(|row| row.split_once('\t'))
        {
            first.insert(module, site);
        } else if let Some((alias, row)) = line
            .strip_prefix("A\t")
            .and_then(|row| row.split_once('\t'))
        {
            first.insert(alias, row.split_once('\t').expect("registry target").1);
        }
    }
    // The request log alone cannot witness a missing request. Independently
    // join observed native identities to the ABI declarations.
    use molt_codegen_abi::{RuntimeCallable, RuntimeRoot, runtime_callable_key};
    let mut expected = BTreeSet::new();
    for root in RuntimeRoot::ALL {
        for symbol in root.declared_by() {
            let mut require = |native: &str| {
                if let Ok(index) = report
                    .natives
                    .binary_search_by(|id| id.as_str().cmp(native))
                {
                    expected.insert((report.natives[index].as_str(), root.name()));
                }
            };
            require(symbol);
            for &(member, callable) in RuntimeCallable::ROOTED_OBJECT_METHODS {
                if callable.key() == runtime_callable_key(symbol) {
                    require(&format!("object.{}", member.as_str()));
                }
            }
        }
    }
    // Resolving a dotted name can also request a namespace parent. Its
    // presence depends on whether the provider answer was already cached.
    let roots = RuntimeRoot::ALL.map(RuntimeRoot::name);
    let requested: BTreeSet<_> = image
        .native_imports()
        .filter(|(_, target)| roots.contains(target))
        .collect();
    assert_eq!(requested, expected, "runtime requests in {name}");
    let mut missing_roots = BTreeSet::new();
    for (native, target) in expected {
        say!(
            "RUNTIME_ROOT\t{name}\t{native}\t{target}\t{}",
            modules.contains(target)
        );
        if !modules.contains(target) && missing_roots.insert(target) {
            say!("MISS\t{name}\tM\t{target}\t{native}");
        }
        demanded.insert(target);
    }
    // CPython has these modules before the program starts. A guest has one
    // only if its own code asks for it, so a request makes the row count.
    let asked = |key: &str| {
        let mut fields = key.split('\t');
        matches!(fields.next(), Some("M" | "A" | "F"))
            && fields.any(|module| demanded.contains(module))
    };
    let mut runtime = BTreeMap::new();
    for &module in first.keys() {
        let mut chain = Vec::new();
        let mut here = module;
        while !modules.contains(here) && !demanded.contains(here) && !chain.contains(&here) {
            let Some(&source) = first.get(here) else {
                break;
            };
            chain.push(here);
            if let Some(boundary) = source.strip_prefix("C@") {
                runtime.insert(module, chain.len() > 1);
                say!("CP_RUNTIME\t{name}\t{boundary}\t{}", chain.join(" <- "));
                break;
            }
            here = owner(source).unwrap_or(source);
        }
    }
    let mut runtime_counts = [[0usize; 2]; 2];
    let mut providers_missing = BTreeSet::new();
    let mut natives_missing = BTreeSet::new();
    let mut candidates = Vec::new();
    let mut callers = BTreeSet::new();
    for row in text.lines() {
        if let Some((key, site)) = row.rsplit_once('\t')
            && (!before.contains(row) || asked(key))
            && let Some(module) = key.strip_prefix("M\t").or_else(|| key.strip_prefix("F\t"))
            && !modules.contains(module)
            && !runtime.contains_key(module)
        {
            // A C ancestor whose module is also statically reached is
            // ordinary program code. Compare the actual requester site.
            let site = brought(site).map_or(site, |(_, location)| location);
            if let Some((native, location)) =
                site.strip_prefix("N@").and_then(|row| row.split_once('@'))
            {
                // No source gives this name to an import. The native asks for
                // it, and no row of the native says so. The image has it only
                // if other code asks (owner, 2026-12-18; HF-1445).
                if !demanded.contains(module) && !codecs.contains_key(module) {
                    natives_missing.insert(module);
                    say!("NATIVE_IMPORT\t{name}\t{native}\t{module}\t{location}");
                }
                continue;
            }
            if site.strip_prefix("P@").is_some_and(|parent| {
                modules.contains(parent) || providers_missing.contains(parent)
            }) || image
                .absent()
                .binary_search_by(|row| row.name.as_ref().cmp(module))
                .is_ok()
            {
                providers_missing.insert(module);
                say!("PROVIDER_MISSING\t{name}\t{module}\t{site}");
            } else if let Some((caller, _)) = site.split_once(':') {
                callers.insert(caller);
                candidates.push((module, site));
            }
        }
    }
    // A native module of CPython can publish others. The image has them only
    // if its own provider publishes them.
    let published: BTreeSet<_> = (text.lines())
        .filter_map(|line| {
            line.strip_prefix("P\t")
                .or_else(|| line.strip_prefix("M\t"))
        })
        .filter_map(|row| row.split_once("\tP@"))
        .map(|(module, _)| module)
        .collect();
    for line in text.lines() {
        if let Some(row) = line.strip_prefix("A\t")
            && let Some((alias, rest)) = row.split_once('\t')
            && let Some((target, _)) = rest.split_once('\t')
            && (providers_missing.contains(target)
                || published.contains(target) && !modules.contains(target))
        {
            providers_missing.insert(alias);
            say!("PROVIDER_MISSING\t{name}\t{alias}\t{target}");
        }
    }
    let mut sites = BTreeSet::new();
    for issue in image.unlistable() {
        if callers.is_empty() {
            break;
        }
        let Some(site) = issue.site else {
            continue;
        };
        if !callers.contains(image.name(site.module)) {
            continue;
        }
        let source = image.source(site.module).expect("site source");
        let tree = source.tree();
        let node = image.site_node(site);
        let key = tree.source_key(node);
        if key.line == 0 {
            continue;
        }
        use molt_discovery::flow::solve::image::ImportCause;
        use molt_discovery::tree::Node;
        let possible = match tree.node(node) {
            Node::Import { .. } => false,
            Node::ImportFrom { .. } => issue.cause == ImportCause::Anchor,
            _ => matches!(
                issue.cause,
                ImportCause::Open | ImportCause::Native | ImportCause::Target
            ),
        };
        if possible {
            sites.insert(format!(
                "{}:{}:{}:{}:{}",
                image.name(site.module),
                key.line,
                key.col,
                key.end_line,
                key.end_col
            ));
        }
    }
    let mut outside = BTreeSet::new();
    for (module, site) in candidates {
        if sites.contains(site) && !statements.contains(module) {
            if spelled(image, module, sources) {
                // The search path of the build has no source for some of them:
                // the program writes the file when it runs. No image can have
                // such a module, so the program is never covered.
                let source = !matches!(sources.witness(module), FilesystemProvider::Absent);
                say!("SPELLED\t{name}\t{module}\t{site}\t{source}");
                if !source {
                    providers_missing.insert(module);
                }
                continue;
            }
            outside.insert(module);
            say!("OUTSIDE\t{name}\t{module}\t{site}");
        }
    }
    // Descendants of an unlistable target cannot run unless the
    // target itself is available. An independent demand wins.
    for (&module, &source) in &first {
        if modules.contains(module)
            || outside.contains(module)
            || natives_missing.contains(module)
            || runtime.contains_key(module)
        {
            continue;
        }
        let mut here = module;
        let mut visited = BTreeSet::new();
        while !modules.contains(here) && !demanded.contains(here) && visited.insert(here) {
            let Some(&site) = first.get(here) else { break };
            let Some(owner) = owner(site) else { break };
            if natives_missing.contains(owner) {
                natives_missing.insert(module);
                say!("NATIVE_IMPORT\t{name}\t{owner}\t{module}\t{source}");
                break;
            }
            if outside.contains(owner) {
                outside.insert(module);
                say!("OUTSIDE\t{name}\t{module}\t{source}");
                break;
            }
            here = owner;
        }
    }
    for module in &sources.expected {
        // A fixture that CPython no longer runs as it says proves nothing.
        let entered = first.contains_key(module.as_str());
        if !entered || !modules.contains(module.as_str()) {
            missing_roots.insert("expected module");
            say!("MISS\t{name}\tE\t{module}\tentered by CPython {entered}");
        }
    }
    let mut codec_counts = [0usize; 2];
    let mut absent_counts = [0usize; 2];
    let mut outside_counts = [0usize; 2];
    let mut native_counts = [0usize; 2];
    let (mut missing, mut seen) = ([missing_roots.len(), 0], [0; 2]);
    let (mut registry, mut drift) = (0, 0);
    let (mut baseline, mut provided) = (0, 0);
    for line in text.strip_suffix("END\n").expect("complete trace").lines() {
        let (key, site) = line.rsplit_once('\t').expect("first arrival");
        if key.starts_with("I\t")
            || key.starts_with("R\t")
            || key.starts_with("F\t")
            || key.starts_with("K\t")
        {
            continue;
        }
        if before.contains(line) && !asked(key) {
            baseline += 1;
            continue;
        }
        let (kind, fields) = key.split_once('\t').expect("kind");
        let (category, found) = match kind {
            "T" => {
                provided += 1;
                (1, true)
            }
            "P" => {
                registry += 1;
                say!("REGISTRY\t{name}\t{fields}\t{site}");
                continue;
            }
            "M" => (0, modules.contains(fields)),
            "A" => {
                let (alias, target) = fields.split_once('\t').expect("registry alias");
                // The open value is each module that unseen code holds, and
                // it holds each module of the image. Unseen code that holds
                // the registry can write an entry that the solver has no row
                // for. An absent target is still a miss.
                let named = aliases.contains(&(alias, target));
                let known = (report.aliases.iter()).any(|entry| entry.0 == alias);
                let open = (report.open_entries)
                    .binary_search_by(|entry| entry.as_str().cmp(alias))
                    .is_ok()
                    || report.open_registry && !known;
                if open && !named && modules.contains(target) {
                    say!("OPEN_ENTRY\t{name}\t{alias}\t{target}");
                }
                (0, (named || open) && modules.contains(target))
            }
            "B" => {
                let (body, origin) = fields.split_once('\t').expect("origin");
                let (module, _) = body.split_once(':').expect("body");
                let other = modules.contains(module) && replaced(module);
                let moved = |body: &str| relocated(body, origin, sources);
                let covered = if other {
                    // Only a declaration that both sources have can compare.
                    let live = moved(body).map(|row| known.contains(&row.0));
                    provided += 1;
                    say!("REPLACED\t{name}\t{body}\t{live:?}");
                    live != Some(false)
                } else {
                    known.contains(body)
                        || moved(body).is_some_and(|(mapped, changed)| {
                            if changed {
                                drift += 1;
                                say!("DRIFT\t{name}\t{body}\t{mapped}\t{origin}");
                            }
                            known.contains(&mapped)
                        })
                };
                (1, covered)
            }
            _ => panic!("unknown CPython observation"),
        };
        seen[category] += 1;
        if !found {
            let module = fields.split([':', '\t']).next().expect("module");
            if !demanded.contains(module)
                && let Some(encoding) = codecs.get(module)
            {
                codec_counts[category] += 1;
                say!("CODEC\t{name}\t{encoding}\t{fields}\t{site}");
                continue;
            }
            // The runtime has its own text codecs. A native of the host runs
            // the class of a handler, and that can inherit the body.
            if category == 1
                && let Some((handler, _)) = brought(site)
                && !demanded.contains(handler)
                && let Some(encoding) = codecs.get(handler)
            {
                codec_counts[category] += 1;
                say!("CODEC\t{name}\t{encoding}\t{fields}\t{site}");
                continue;
            }
            if let Some(&derived) = runtime.get(module) {
                runtime_counts[usize::from(derived)][category] += 1;
                continue;
            }
            if category == 1
                && !modules.contains(module)
                && site.starts_with("C@")
                && preloaded.contains(module)
                && !demanded.contains(module)
            {
                runtime_counts[0][category] += 1;
                say!("CP_RUNTIME_BODY\t{name}\t{fields}\t{site}");
                continue;
            }
            if category == 1
                && let Some((parent, _)) = brought(site)
                && runtime.contains_key(parent)
            {
                runtime_counts[1][category] += 1;
                say!("CP_RUNTIME_BODY\t{name}\t{fields}\t{site}");
                continue;
            }
            if providers_missing.contains(module) {
                absent_counts[category] += 1;
                continue;
            }
            if outside.contains(module) {
                outside_counts[category] += 1;
                continue;
            }
            if natives_missing.contains(module) {
                native_counts[category] += 1;
                continue;
            }
            missing[category] += 1;
            say!("MISS\t{name}\t{kind}\t{fields}\t{site}");
        }
    }
    say!(
        "COVERAGE {name} {seen:?} {missing:?} baseline {baseline} native {provided} outside {outside_counts:?} provider_missing {absent_counts:?} cp_runtime {runtime_counts:?} native_import {native_counts:?} codec {codec_counts:?} registry {registry} drift {drift}"
    );
    if missing != [0, 0] {
        Coverage::Missed
    } else if !providers_missing.is_empty() || !natives_missing.is_empty() {
        Coverage::ProviderMissing
    } else {
        Coverage::Covered
    }
}

/// Compare the same held providers and the observations available to
/// consumers. Source and interned name IDs are local to a single solve.
fn compare_images(name: &str, a: &Image, b: &Image) -> bool {
    let modules = a
        .modules()
        .map(|m| a.name(m))
        .eq(b.modules().map(|m| b.name(m)));
    let providers = modules
        && a.modules().all(|m| match (a.source(m), b.source(m)) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        });
    let asked = modules && a.modules().all(|m| a.asked(m) == b.asked(m));
    let bodies = modules
        && a.modules().all(|m| {
            let live = |image: &Image| {
                image
                    .bodies(m)
                    .map(move |id| (id, image.node(id), image.reach(id)))
                    .collect::<Vec<_>>()
            };
            live(a) == live(b)
        });
    fn same_stores(a: &Image, b: &Image, module: ModuleId) -> bool {
        let cells = |image: &Image| {
            let mut cells = image.stored_cells(module).collect::<Vec<_>>();
            cells.sort_unstable_by_key(|cell| image.text(cell.name));
            cells
        };
        let (left, right) = (cells(a), cells(b));
        left.len() == right.len()
            && left
                .into_iter()
                .zip(right)
                .all(|(x, y)| a.text(x.name) == b.text(y.name) && a.writers(x).eq(b.writers(y)))
    }
    let writers = modules
        && a.modules().all(|m| {
            a.closed(m) == b.closed(m)
                && a.unseen_writer(m) == b.unseen_writer(m)
                && a.any_name_stored(m) == b.any_name_stored(m)
                && a.wide_stores(m).eq(b.wide_stores(m))
                && same_stores(a, b, m)
        });
    let reads = modules
        && a.modules().all(|m| {
            if !a.sites(m).eq(b.sites(m)) {
                return false;
            }
            a.sites(m).all(|(site, _)| {
                let same_global = match (a.global(site), b.global(site)) {
                    (Some(x), Some(y)) => x.module == y.module && a.text(x.name) == b.text(y.name),
                    (None, None) => true,
                    _ => false,
                };
                same_global
                    && a.body(site) == b.body(site)
                    && a.site_node(site) == b.site_node(site)
                    && a.read(site) == b.read(site)
            })
        });
    let causes = a.unlistable() == b.unlistable();
    let absent = a.absent() == b.absent();
    let invalid = a.invalid() == b.invalid();
    let excluded = a.excluded() == b.excluded();
    let natives = a.open_natives() == b.open_natives();
    let roots = a.native_imports().eq(b.native_imports());
    let totals = a.row() == b.row();
    println!(
        "ORDERS {name} modules={modules} providers={providers} asked={asked} bodies={bodies} causes={causes} absent={absent} invalid={invalid} excluded={excluded} reads={reads} writers={writers} natives={natives} roots={roots} totals={totals}"
    );
    if !natives {
        for (this, other) in [(a, b), (b, a)] {
            let only = this
                .open_natives()
                .iter()
                .filter(|m| other.open_natives().binary_search(m).is_err())
                .collect::<Vec<_>>();
            println!("MISMATCH {name} native={only:?}");
        }
    }
    modules
        && providers
        && asked
        && bodies
        && causes
        && absent
        && invalid
        && excluded
        && reads
        && writers
        && natives
        && roots
        && totals
}

/// Equal observations cannot qualify a pair that missed the same import.
/// With no CPython trace this command measures stability only.
fn image_orders(
    parsed: &Parsed,
    roots: &Roots,
    members: &[NativeMember<'_>],
    name: &str,
    limit: Option<Duration>,
) -> bool {
    let mut images = Vec::new();
    for order in [WorkOrder::Oldest, WorkOrder::Newest] {
        let options = SolveOptions { order, limit };
        let (answer, elapsed, refused, coverage) = bind(parsed, roots, members, name, options);
        let image = match answer {
            Ok(image) if refused.is_empty() => image,
            Err(reason) => {
                println!("REFUSED {name} {order:?} {reason:?}");
                return false;
            }
            Ok(_) => {
                println!("REFUSED {name} {order:?} sources {refused:?}");
                return false;
            }
        };
        println!(
            "ORDER {name} {order:?} {coverage:?} {} modules {} bodies {} reasons {:.2} ms",
            image.modules().count(),
            image
                .modules()
                .flat_map(|m| image.bodies(m))
                .filter(|&id| image.reach(id))
                .count(),
            image.unlistable().len(),
            elapsed.as_secs_f64() * 1000.
        );
        images.push((image, coverage));
    }
    let [(a, x), (b, y)] = &images[..] else {
        unreachable!()
    };
    compare_images(name, a, b) && x == y && matches!(x, Coverage::Covered | Coverage::Unmeasured)
}

/// Solve one arm and print the observations of the resulting image.
fn image(
    parsed: &Parsed,
    roots: &Roots,
    members: &[NativeMember<'_>],
    name: &str,
    options: SolveOptions,
) -> bool {
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let start = std::time::Instant::now();
    let (survey, solved, refused, covered) = bind(parsed, roots, members, name, options);
    let total = start.elapsed();
    let peak = PEAK.load(Relaxed) - before;
    let image = match survey {
        Ok(image) => image,
        Err(refusal) => {
            println!("IMAGE {name}: refused {refusal:?}");
            println!("VERDICT {name} REFUSED");
            return false;
        }
    };
    let kept = LIVE.load(Relaxed) - before;
    let row = image.row();
    println!(
        "IMAGE {name}: modules {} absent {} invalid {} excluded {} native_imports {} open_natives {} bodies {} live_bodies {} held_namespaces {} global_stores {} foreign_stores {} wide_stores {} every_stores {} open_stores {} stored_globals {} rebound_globals {} bound_by_name {} solve_ms {:.2} seal_ms {:.2} peak_bytes {peak} image_and_trees_bytes {kept}",
        row.modules,
        row.absent,
        row.invalid,
        row.excluded,
        row.native_imports,
        row.open_natives,
        row.bodies,
        row.live_bodies,
        row.held_namespaces,
        row.global_stores,
        row.foreign_stores,
        row.wide_stores,
        row.every_stores,
        row.open_stores,
        row.stored_globals,
        row.rebound_globals,
        row.bound_by_name,
        solved.as_secs_f64() * 1e3,
        (total - solved).as_secs_f64() * 1e3,
    );
    println!("  IMPORTS unlistable {}", image.unlistable().len());
    let mut causes = BTreeMap::new();
    for issue in image.unlistable() {
        *causes.entry(issue.cause).or_insert(0usize) += 1;
        if std::env::var_os("VALUE_FLOW_SITES").is_some() {
            if let Some(site) = issue.site {
                let module = image.name(site.module);
                let source = image.source(site.module).expect("source operation");
                let line = source.tree().line(image.site_node(site));
                println!(
                    "UNLISTABLE {module}:{line} op {} {:?}",
                    site.op, issue.cause
                );
            } else {
                println!("UNLISTABLE environment {:?}", issue.cause);
            }
        }
    }
    println!("CAUSES {name} {causes:?}");
    println!(
        "  CLOSED namespaces {} of {} stored_globals {} of {} global reads (nothing one many value open) {:?}",
        row.closed_namespaces,
        row.modules,
        row.closed_stored_globals,
        row.stored_globals,
        row.closed_globals,
    );
    if std::env::var_os("VALUE_FLOW_MODULES").is_some() {
        for &module in image.loaded() {
            println!("  MODULE {:?}", image.name(module));
        }
        for name in image.absent_names() {
            println!("  ABSENT {name:?}");
        }
    }

    let verdict = if refused.is_empty() {
        covered
    } else {
        Coverage::Refused
    };
    println!(
        "VERDICT {name} {}",
        match verdict {
            Coverage::Unmeasured => "SEALED",
            Coverage::Covered => "COVERED",
            Coverage::Missed => "MISSED",
            Coverage::ProviderMissing => "PROVIDER_MISSING",
            Coverage::Refused => "REFUSED",
        }
    );
    matches!(verdict, Coverage::Covered | Coverage::Unmeasured)
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [members, roots, mode, names @ ..] = arguments.as_slice() else {
        panic!("usage: value_flow MEMBERS ROOTS MODE [--upstream-lib PATH] NAME...");
    };
    let text = std::fs::read_to_string(members).expect("member table");
    let members: Vec<_> = text
        .lines()
        .enumerate()
        .map(|(at, line)| {
            use molt_discovery::catalog_generated::BUILTINS_MODULE_NAME;
            let mut fields = line.split('\t');
            let (Some(owner), Some(name), Some(tag), Some(definer), None) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                panic!("malformed member row {}", at + 1)
            };
            assert!(
                !owner.is_empty() && !name.is_empty() && !definer.is_empty(),
                "empty member row {}",
                at + 1
            );
            match (owner, tag) {
                (BUILTINS_MODULE_NAME, "m") => NativeMember::callable(name),
                (BUILTINS_MODULE_NAME, "g") => NativeMember::value(name),
                (_, "m") => NativeMember::attribute(owner, name, NativeRead::Method(definer)),
                (_, "g") => NativeMember::attribute(owner, name, NativeRead::Descriptor(definer)),
                _ => panic!("invalid member mode at row {}", at + 1),
            }
        })
        .collect();
    let paths: Vec<PathBuf> = std::env::split_paths(roots).collect();
    let (upstream, names) = match names {
        [flag, path, rest @ ..] if flag == "--upstream-lib" => {
            let lib = PathBuf::from(path);
            assert!(
                paths.contains(&lib) && lib.is_dir(),
                "--upstream-lib must name a directory in ROOTS"
            );
            (Some(lib), rest)
        }
        _ => (None, names),
    };
    assert!(
        !names.iter().any(|arg| arg == "--upstream-lib"),
        "expected one --upstream-lib PATH before entries"
    );
    let roots = Roots { paths, upstream };
    let limit = std::env::var("VALUE_FLOW_LIMIT_MS")
        .ok()
        .and_then(|text| text.parse().ok())
        .map(std::time::Duration::from_millis);
    assert!(
        !names.is_empty() && !roots.paths.is_empty(),
        "expected roots and at least one entry"
    );
    let order = if std::env::var_os("VALUE_FLOW_NEWEST").is_some() {
        WorkOrder::Newest
    } else {
        WorkOrder::Oldest
    };
    let mut failed = false;
    for name in names {
        let parsed = Parsed::default();
        let passed = match mode.as_str() {
            "image-orders" => image_orders(&parsed, &roots, &members, name, limit),
            "image" => image(
                &parsed,
                &roots,
                &members,
                name,
                SolveOptions { order, limit },
            ),
            _ => panic!("expected image or image-orders"),
        };
        failed |= !passed;
    }
    if failed {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_path_replacement_invalidates_the_shared_capture() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("entry.py");
        std::fs::write(&file, "import left\n").unwrap();
        std::fs::write(home.path().join("left.py"), "pass\n").unwrap();
        let parsed = Parsed::default();
        let roots = Roots {
            paths: vec![home.path().to_owned()],
            upstream: None,
        };
        let run = || {
            bind(
                &parsed,
                &roots,
                &[],
                file.to_str().unwrap(),
                SolveOptions::default(),
            )
            .0
        };
        assert!(run().is_ok());
        std::fs::write(&file, "import rite\n").unwrap();
        assert!(matches!(run(), Err(ImageRefusal::SourceFailure { .. })));
    }
}
