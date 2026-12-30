//! Binary image diagnostics over the same symbolic bodies the linker admits.
//! A report asks for positions absent from both the last observed generation
//! and the current source publications. Only those bodies cross the lease.

use super::owner_scans::OwnerSession;
use super::protocol::{DaemonRequest, schema_generated as wire};
use molt_backend::module_registry::ApplicationRegistryPacker;
use molt_ir::addressed_program::{AddressedProgram, FunctionDigest};
use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::tir::op_kinds_generated::binary_image_facts;
use molt_ir::{FunctionIR, OpIR, OpKind};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::{Arc, Mutex};

type Rows = HashMap<FunctionDigest, Arc<Body>>;

/// One completed input per compiler. Readers copy only the in-order matches
/// into their connection's single outstanding request. Replacing or closing
/// that request drops the pins, even when another client publishes first.
#[derive(Default)]
pub(super) struct Observations(Mutex<Arc<Rows>>);

pub(super) struct Pending {
    order: Vec<FunctionDigest>,
    rows: Rows,
    reused: usize,
}

impl Observations {
    pub(super) fn observe(
        &self,
        owners: &mut OwnerSession,
        request: &DaemonRequest,
    ) -> Result<wire::ImageResponse, String> {
        let pending = owners.image_request.take();
        if request.jobs.is_some()
            || request.syntax_facts.is_some()
            || request.import_inventory.is_some()
            || request.program_revision.is_some()
            || request.link_prepare.is_some()
            || request.link_release.is_some()
        {
            return Err("image observation requires a separate request".into());
        }
        let request = request.image.as_ref().ok_or("missing image request")?;
        let order = FunctionDigest::parse_concatenated_hex(&request.digests)?;
        let (rows, reused) = if let Some(path) = request.ir_path.as_deref() {
            let mut prior = pending
                .filter(|p| p.order == order)
                .ok_or("image input changed during admission")?;
            let mut file = super::input::open_ir_file(path).map_err(|e| e.to_string())?;
            let lease = AddressedProgram::from_msgpack_reader_with_registry::<
                ApplicationRegistryPacker,
            >(&mut file, false)?;
            if lease.digests() != order {
                return Err("image lease does not match the requested order".into());
            }
            for digest in &order {
                if prior.rows.contains_key(digest) {
                    if lease.ships(digest) {
                        return Err("unexpected body in image lease".into());
                    }
                    continue;
                }
                let function = lease
                    .symbolic_body(digest)
                    .ok_or("missing body in image lease")?;
                prior
                    .rows
                    .insert(*digest, Arc::new(Body::observe(function)));
            }
            (prior.rows, prior.reused)
        } else {
            let previous = Arc::clone(
                &self
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            let mut rows = Rows::default();
            let mut reused = 0;
            let mut missing_functions = Vec::new();
            let mut seen = HashSet::default();
            for (position, digest) in order.iter().enumerate() {
                if !seen.insert(*digest) {
                    return Err("repeated body in image order".into());
                }
                if let Some(row) = previous.get(digest) {
                    rows.insert(*digest, Arc::clone(row));
                    reused += 1;
                } else if let Some(function) = owners.symbolic_body(digest) {
                    rows.insert(*digest, Arc::new(Body::observe(function)));
                } else {
                    missing_functions
                        .push(u32::try_from(position).map_err(|_| "image position overflow")?);
                }
            }
            if !missing_functions.is_empty() {
                owners.image_request = Some(Pending {
                    order,
                    rows,
                    reused,
                });
                return Ok(wire::ImageResponse {
                    observation: None,
                    missing_functions,
                });
            }
            (rows, reused)
        };
        let observation = report(&order, &rows, reused);
        let previous = std::mem::replace(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Arc::new(rows),
        );
        drop(previous);
        Ok(wire::ImageResponse {
            observation: Some(observation),
            missing_functions: Vec::new(),
        })
    }
}

// This order is observable in the allocation digest. A possible exposure
// is conservative and is not the escape analysis used by optimization.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Ord, PartialOrd)]
enum Event {
    Heap,
    Owned,
    Stack,
    Retain,
    Release,
    Exposure,
    Finalizer,
}

impl Event {
    const ALL: [Self; 7] = [
        Self::Heap,
        Self::Owned,
        Self::Stack,
        Self::Retain,
        Self::Release,
        Self::Exposure,
        Self::Finalizer,
    ];
    fn label(self) -> &'static str {
        match self {
            Self::Heap => "heap_alloc_root",
            Self::Owned => "owned_value_root",
            Self::Stack => "stack_alloc_root",
            Self::Retain => "ref_retain",
            Self::Release => "ref_release",
            Self::Exposure => "heap_exposure",
            Self::Finalizer => "finalizer_sensitive",
        }
    }
}

#[derive(Clone, Copy)]
struct Events(u8);

impl Events {
    fn of(op: &OpIR) -> (OpKind, Self) {
        let facts = binary_image_facts(op.kind);
        let mut mask = 0;
        for event in Event::ALL {
            if match event {
                Event::Heap => facts.heap_alloc_root,
                Event::Owned => facts.owned_value_root,
                Event::Stack => facts.stack_alloc_root,
                Event::Retain => facts.ref_retain,
                Event::Release => facts.ref_release,
                Event::Exposure => {
                    !facts.local_only_operand && op.args.as_ref().is_some_and(|a| !a.is_empty())
                }
                Event::Finalizer => op.defines_del == Some(true),
            } {
                mask |= 1 << event as u8;
            }
        }
        (facts.canonical, Self(mask))
    }
    fn iter(self) -> impl Iterator<Item = Event> {
        Event::ALL
            .into_iter()
            .filter(move |e| self.0 & (1 << *e as u8) != 0)
    }
}

struct Site {
    line: u64,
    col: i64,
    end_col: i64,
    index: usize,
    kind: OpKind,
    canonical: OpKind,
    events: Events,
}

struct Body {
    name: String,
    file: String,
    kinds: HashMap<OpKind, u64>,
    allocations: HashMap<(Event, OpKind), u64>,
    markers: u64,
    sites: Vec<Site>,
    ops: u64,
}

impl Body {
    fn observe(function: &FunctionIR) -> Self {
        let mut body = Self {
            name: function.name.clone(),
            file: function
                .source_file
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("<unknown>")
                .to_owned(),
            kinds: HashMap::default(),
            allocations: HashMap::default(),
            markers: 0,
            sites: Vec::new(),
            ops: function.ops.len() as u64,
        };
        for (index, op) in function.ops.iter().enumerate() {
            *body.kinds.entry(op.kind).or_default() += 1;
            let (canonical, events) = Events::of(op);
            for event in events.iter() {
                *body.allocations.entry((event, canonical)).or_default() += 1;
            }
            let line = if let Some(line) = op.source_line.filter(|n| *n > 0) {
                line
            } else if op.kind == OpKind::Line
                && let Some(line) = op.value.filter(|n| *n > 0)
            {
                body.markers += 1;
                line
            } else {
                continue;
            };
            body.sites.push(Site {
                index,
                kind: op.kind,
                canonical,
                events,
                line: line as u64,
                col: op.col_offset.unwrap_or(-1),
                end_col: op.end_col_offset.unwrap_or(-1),
            });
        }
        body
    }
}

// The published digests use compact, sorted, ASCII JSON arrays. Prefixing a
// digest of each function would change those values. Stream the ordered
// projection from the rows above without reconstructing an op or a dict.
fn quoted(value: &str) -> String {
    let quoted = serde_json::to_string(value).expect("string serialization");
    if quoted.bytes().all(|c| c < 127) {
        return quoted;
    }
    let mut ascii = String::new();
    for code in quoted.encode_utf16() {
        if code < 127 {
            ascii.push(code as u8 as char);
        } else {
            write!(ascii, "\\u{code:04x}").unwrap();
        }
    }
    ascii
}

struct ArrayHash {
    hash: Sha256,
    count: u64,
}

impl ArrayHash {
    fn start() -> Self {
        Self {
            hash: Sha256::new_with_prefix(b"["),
            count: 0,
        }
    }
    fn push(&mut self, row: &str) {
        if self.count > 0 {
            self.hash.update(b",");
        }
        self.hash.update(row.as_bytes());
        self.count += 1;
    }
    fn finish(mut self) -> String {
        self.hash.update(b"]");
        molt_ir::content_digest::bytes_to_lower_hex(&self.hash.finalize())
    }
}

fn column(buf: &mut String, n: i64) {
    if n < 0 {
        buf.push_str("null");
    } else {
        write!(buf, "{n}").unwrap();
    }
}

impl Site {
    fn encode(&self, buf: &mut String, name: &str, file: &str, event: Option<Event>) {
        buf.clear();
        buf.push('{');
        let kind = if let Some(event) = event {
            write!(buf, "\"category\":\"{}\",", event.label()).unwrap();
            self.canonical
        } else {
            self.kind
        };
        buf.push_str("\"col\":");
        column(buf, self.col);
        buf.push_str(",\"end_col\":");
        column(buf, self.end_col);
        write!(buf,",\"function\":{name},\"kind\":\"{}\",\"line\":{},\"op_index\":{},\"source_file\":{file}}}",kind.as_str(), self.line,self.index).unwrap();
    }
}

fn top<K: Ord>(counts: HashMap<K, u64>) -> impl Iterator<Item = (K, u64)> {
    let mut rows: Vec<_> = counts.into_iter().collect();
    rows.sort_unstable_by(|(a, n), (b, m)| m.cmp(n).then_with(|| a.cmp(b)));
    rows.into_iter().take(20)
}

fn report(order: &[FunctionDigest], rows: &Rows, reused: usize) -> wire::ImageObservation {
    let mut names = ArrayHash::start();
    let mut locations = ArrayHash::start();
    let mut allocations = ArrayHash::start();
    let mut functions = Vec::with_capacity(order.len());
    let mut attributed = HashSet::default();
    let mut kinds = HashMap::default();
    let mut lines = HashMap::default();
    let mut categories = std::collections::BTreeMap::new();
    let mut category_kinds = HashMap::default();
    let mut category_lines = HashMap::default();
    let mut markers = 0;
    let mut ops = 0;
    let mut events = 0;
    let mut buffer = String::new();
    for key in order {
        let body = &rows[key];
        let name = quoted(&body.name);
        let file = quoted(&body.file);
        names.push(&name);
        markers += body.markers;
        ops += body.ops;
        functions.push(wire::ImageFunctionCount {
            function: body.name.clone(),
            ops: body.ops,
            source_site_ops: body.sites.len() as u64,
        });
        if !body.sites.is_empty() {
            attributed.insert(&body.name);
        }
        for (&kind, &count) in &body.kinds {
            *kinds.entry(kind).or_insert(0u64) += count;
        }
        for (&(event, kind), &count) in &body.allocations {
            events += count;
            *categories.entry(event.label()).or_insert(0u64) += count;
            *category_kinds.entry((event, kind)).or_insert(0u64) += count;
        }
        for site in &body.sites {
            let line = site.line;
            *lines.entry((&body.file, line)).or_insert(0u64) += 1;
            site.encode(&mut buffer, &name, &file, None);
            locations.push(&buffer);
            for event in site.events.iter() {
                *category_lines
                    .entry((&body.file, line, event.label()))
                    .or_insert(0u64) += 1;
                site.encode(&mut buffer, &name, &file, Some(event));
                allocations.push(&buffer);
            }
        }
    }
    functions.sort_by(|a, b| b.ops.cmp(&a.ops).then_with(|| a.function.cmp(&b.function)));
    functions.truncate(10);
    let backend_ir = wire::ImageOperationCounts {
        function_count: order.len() as u64,
        op_count: ops,
        call_op_count: kinds.get(&OpKind::Call).copied().unwrap_or(0),
        op_kind_count: kinds.len() as u64,
        op_kind_top: top(kinds
            .into_iter()
            .map(|(kind, n)| (kind.as_str(), n))
            .collect())
        .map(|(kind, count)| wire::ImageKindCount {
            kind: kind.into(),
            count,
        })
        .collect(),
        top_functions_by_ops: functions,
        function_order_hash: names.finish(),
    };
    let source_sites = wire::ImageSites {
        attributed_op_count: locations.count,
        unattributed_op_count: ops - locations.count,
        function_count_with_source: attributed.len() as u64,
        line_count: lines.len() as u64,
        explicit_source_line_count: locations.count - markers,
        line_marker_fallback_count: markers,
        source_site_digest: locations.finish(),
        top_source_lines_by_ops: top(lines)
            .map(|((file, line), ops)| wire::ImageLineCount {
                source_file: file.clone(),
                line,
                ops,
            })
            .collect(),
    };
    let allocation_ownership = wire::ImageOwnership {
        event_count: events,
        source_attributed_event_count: allocations.count,
        unattributed_event_count: events - allocations.count,
        events_by_category: categories
            .into_iter()
            .map(|(category, events)| wire::ImageCategoryCount {
                category: category.into(),
                events,
            })
            .collect(),
        top_category_kinds: top(category_kinds
            .into_iter()
            .map(|((event, kind), n)| (format!("{}:{}", event.label(), kind.as_str()), n))
            .collect())
        .map(|(category_kind, events)| wire::ImageCategoryKind {
            category_kind,
            events,
        })
        .collect(),
        top_source_lines_by_events: top(category_lines)
            .map(|((file, line, category), events)| wire::ImageCategoryLine {
                source_file: file.clone(),
                line,
                category: category.into(),
                events,
            })
            .collect(),
        allocation_ownership_digest: allocations.finish(),
    };
    wire::ImageObservation {
        backend_ir,
        source_sites,
        allocation_ownership,
        observed_bodies: (order.len() - reused) as u64,
        reused_bodies: reused as u64,
    }
}
