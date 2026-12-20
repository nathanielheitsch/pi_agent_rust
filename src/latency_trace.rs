//! Opt-in, numeric-only FTUI attribution. No terminal or provider scheduling changes.
//!
//! The process-local Instant epoch is NOT the parent's monotonic epoch. A scope
//! end means that instrumented scope completed, not a terminal flush or durable
//! turn. Independent tasks do not inherit the poll-scoped turn context.

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Instant;

const CAPACITY: usize = 32_768;
const SEALED: u64 = 1 << 63;
static COLLECTOR: OnceLock<Collector> = OnceLock::new();

type Record = [u64; 11];

#[derive(Clone, Copy, Debug)]
#[repr(u64)]
pub(crate) enum Event {
    /// Prompt entered SubmitSender, before send success; also startup/programmatic.
    SubmitAccepted = 1,
    SubmitSend = 2,
    DriverDequeue = 3,
    Turn = 4,
    SelectionSync = 5,
    MaybeCompact = 6,
    CheapBound = 7,
    ExactEstimate = 8,
    History = 9,
    InputSave = 10,
    ProviderOpen = 11,
    TokenAcquire = 12,
    TokenCount = 13,
    DeltaSend = 14,
    BridgeReceive = 15,
    BridgeSend = 16,
    UiHandle = 17,
    View = 18,
    UiUpdate = 19,
    RequestContext = 20,
    AdmissionCheck = 21,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Context {
    pub turn: u64,
    pub delivery: u64,
    pub role: u64,
}

thread_local! {
    static CONTEXT: Cell<Context> = const { Cell::new(Context { turn: 0, delivery: 0, role: 0 }) };
    static UI_WATERMARK: Cell<Context> = const { Cell::new(Context { turn: 0, delivery: 0, role: 1 }) };
    #[cfg(test)]
    static TEST_COLLECTOR: std::cell::RefCell<Option<Option<std::sync::Arc<Collector>>>> = const { std::cell::RefCell::new(None) };
}

// One intended receiver-consuming bridge per FTUI run. Pending exists from
// collector initialization, not descriptor creation or the first bridge mark.
const BRIDGE_PENDING: u8 = 0;
const BRIDGE_ACTIVE: u8 = 1;
const BRIDGE_COMPLETED: u8 = 2;
const BRIDGE_FAILED: u8 = 3;

struct BridgeLifetime(AtomicU8);

impl BridgeLifetime {
    const fn new() -> Self {
        Self(AtomicU8::new(BRIDGE_PENDING))
    }

    fn start(&self) -> BridgeProducer<'_> {
        if self
            .0
            .compare_exchange(
                BRIDGE_PENDING,
                BRIDGE_ACTIVE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            // A second actual producer is an invariant violation, not a
            // duplicate descriptor/no-op run. Failure must remain sticky.
            self.0.store(BRIDGE_FAILED, Ordering::Release);
        }
        BridgeProducer {
            lifetime: self,
            finished: false,
        }
    }

    fn is_complete(&self) -> bool {
        self.0.load(Ordering::Acquire) == BRIDGE_COMPLETED
    }
}

struct BridgeProducer<'a> {
    lifetime: &'a BridgeLifetime,
    finished: bool,
}

impl BridgeProducer<'_> {
    fn finish(mut self) {
        // Called only after the consuming drain returned and all of its spans
        // (including abandoned send spans) dropped. No further bridge marks.
        let _ = self.lifetime.0.compare_exchange(
            BRIDGE_ACTIVE,
            BRIDGE_COMPLETED,
            Ordering::Release,
            Ordering::Relaxed,
        );
        self.finished = true;
    }
}

impl Drop for BridgeProducer<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.lifetime.0.store(BRIDGE_FAILED, Ordering::Release);
        }
    }
}

struct Collector {
    origin: Instant,
    records: Vec<OnceLock<Record>>,
    capacity: usize,
    next: AtomicU64,
    reservations: AtomicU64,
    publication_failures: AtomicU64,
    observed_tables: [AtomicBool; 2],
    bridge: BridgeLifetime,
}

impl Collector {
    fn new(capacity: usize) -> Self {
        Self {
            origin: Instant::now(),
            records: (0..capacity).map(|_| OnceLock::new()).collect(),
            capacity,
            next: AtomicU64::new(1),
            reservations: AtomicU64::new(0),
            publication_failures: AtomicU64::new(0),
            observed_tables: [AtomicBool::new(false), AtomicBool::new(false)],
            bridge: BridgeLifetime::new(),
        }
    }

    fn id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn is_sealed(&self) -> bool {
        self.reservations.load(Ordering::Acquire) & SEALED != 0
    }

    fn reserve_slot(&self) -> Option<&OnceLock<Record>> {
        // One RMW chooses a unique slot or observes the export cutoff. No CAS
        // retry, shared append lock, or waiter. Overflow attempts remain in
        // the low-bit count so export accounts for every rejected record.
        let reservation = self.reservations.fetch_add(1, Ordering::Relaxed);
        if reservation & SEALED != 0 {
            return None;
        }
        usize::try_from(reservation)
            .ok()
            .and_then(|index| self.records.get(index))
    }

    fn record(&self, event: Event, phase: u64, context: Context, span: u64, data: [u64; 3]) {
        let Some(slot) = self.reserve_slot() else {
            return;
        };
        let ns = u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        // Each slot has exactly ONE writer. OnceLock publishes the fixed
        // record safely; no contending initializer or get_or_init/wait path.
        if slot
            .set([
                self.id(),
                ns,
                event as u64,
                phase,
                context.role,
                context.turn,
                context.delivery,
                span,
                data[0],
                data[1],
                data[2],
            ])
            .is_err()
        {
            self.publication_failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Seal once at export, including incomplete teardown. Export/test allocation only.
    /// A reserved slot still unpublished when inspected is loss, never zero
    /// duration or a reason to wait for a possibly abandoned writer.
    fn freeze(&self) -> (Vec<Record>, u64) {
        let reserved = self.reservations.fetch_or(SEALED, Ordering::AcqRel) & !SEALED;
        let capacity = u64::try_from(self.capacity).unwrap_or(u64::MAX);
        let retained = usize::try_from(reserved.min(capacity)).unwrap_or(self.capacity);
        let mut lost = reserved
            .saturating_sub(capacity)
            .saturating_add(self.publication_failures.load(Ordering::Relaxed));
        let mut records = Vec::with_capacity(retained);
        for slot in &self.records[..retained] {
            if let Some(record) = slot.get() {
                records.push(*record);
            } else {
                lost = lost.saturating_add(1);
            }
        }
        // Raw order is slot reservation order, NOT global timestamp/ID order.
        (records, lost)
    }

    fn export(&self, file: &mut File, complete: bool) -> io::Result<()> {
        // Observe before sealing: a negative observation is conservatively
        // incomplete even if the bridge finishes immediately afterwards.
        let bridge_complete = self.bridge.is_complete();
        let complete = complete && bridge_complete;
        let (records, lost) = self.freeze();
        #[derive(serde::Serialize)]
        struct Export<'a> {
            schema_version: u8,
            clock_basis: u8,
            capacity: usize,
            lost_events: u64,
            complete: u8,
            records: &'a [Record],
        }
        let export = Export {
            schema_version: 1,
            clock_basis: 1,
            capacity: self.capacity,
            lost_events: lost,
            complete: u8::from(complete),
            records: &records,
        };
        serde_json::to_writer(&mut *file, &export)
            .map_err(|_| fixed_error("latency trace serialization failed"))?;
        file.write_all(b"\n")
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all())
            .map_err(|_| fixed_error("latency trace export failed"))?;
        if lost != 0 {
            return Err(fixed_error(
                "latency trace lost events; attribution invalid",
            ));
        }
        if !bridge_complete {
            return Err(fixed_error(
                "latency trace bridge incomplete; attribution invalid",
            ));
        }
        Ok(())
    }
}

fn fixed_error(message: &'static str) -> io::Error {
    io::Error::other(message)
}

fn with_optional_collector<R>(f: impl FnOnce(Option<&Collector>) -> R) -> R {
    #[cfg(test)]
    {
        let override_value = TEST_COLLECTOR.with(|slot| slot.borrow().clone());
        if let Some(collector) = override_value {
            return f(collector.as_deref());
        }
    }
    f(COLLECTOR.get().filter(|c| !c.is_sealed()))
}

fn with_collector<R>(f: impl FnOnce(&Collector) -> R) -> Option<R> {
    with_optional_collector(|collector| collector.map(f))
}

/// Call only after taking the shared receiver, never for unused descriptors or
/// duplicate no-op runs. Completion observes the last possible bridge mark,
/// not OS-thread exit. There is no extra shutdown wait or disabled allocation.
pub(crate) fn observe_bridge_producer(drain: impl FnOnce()) {
    with_optional_collector(|collector| {
        let producer = collector.map(|c| c.bridge.start());
        drain();
        if let Some(producer) = producer {
            producer.finish();
        }
    });
}

pub(crate) fn new_id() -> u64 {
    with_collector(Collector::id).unwrap_or(0)
}

pub(crate) fn current() -> Context {
    CONTEXT.get()
}

pub(crate) fn point(event: Event, context: Context, data: [u64; 3]) {
    with_collector(|c| c.record(event, 0, context, 0, data));
}

pub(crate) fn first_observed_table(table: u64) -> bool {
    with_collector(|c| {
        let index = usize::from(table == 2);
        !c.observed_tables[index].swap(true, Ordering::Relaxed)
    })
    .unwrap_or(false)
}

struct Enter(Context);

impl Enter {
    fn new(context: Context) -> Self {
        Self(CONTEXT.replace(context))
    }
}

impl Drop for Enter {
    fn drop(&mut self) {
        CONTEXT.set(self.0);
    }
}

/// Install context only while polling, never across an executor suspension.
pub(crate) async fn scope<F: Future>(context: Context, future: F) -> F::Output {
    if context.turn == 0 {
        return future.await;
    }
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| {
        let _entered = Enter::new(context);
        future.as_mut().poll(cx)
    })
    .await
}

pub(crate) struct Span {
    event: Event,
    context: Context,
    id: u64,
}

impl Span {
    pub(crate) fn new(event: Event, data: [u64; 3]) -> Self {
        Self::at(event, current(), data)
    }

    pub(crate) fn at(event: Event, context: Context, data: [u64; 3]) -> Self {
        let id = with_collector(|c| {
            let id = c.id();
            c.record(event, 1, context, id, data);
            id
        })
        .unwrap_or(0);
        Self { event, context, id }
    }

    pub(crate) fn finish(mut self) {
        self.end(2);
    }

    fn end(&mut self, phase: u64) {
        if self.id != 0 {
            with_collector(|c| c.record(self.event, phase, self.context, self.id, [0; 3]));
            self.id = 0;
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        self.end(3);
    }
}

pub(crate) fn ui_handled(context: Context) {
    if context.delivery != 0 {
        UI_WATERMARK.set(context);
    }
}

pub(crate) fn view() -> Span {
    Span::at(Event::View, UI_WATERMARK.get(), [new_id(), 0, 0])
}

/// Owns only the trace file. Explicit finish follows app return and driver join;
/// complete additionally requires observed bridge-producer completion, since
/// the runtime may detach its thread. Early return/unwind exports incomplete
/// without touching provider admission or holding UI/driver locks.
pub(crate) struct Run<'a> {
    file: Option<File>,
    collector: Option<&'a Collector>,
}

impl Run<'_> {
    pub(crate) fn from_env() -> io::Result<Self> {
        Self::from_setting(std::env::var_os("PI_LATENCY_TRACE"))
    }

    fn from_setting(value: Option<std::ffi::OsString>) -> io::Result<Self> {
        let Some(value) = value else {
            return Ok(Self {
                file: None,
                collector: None,
            });
        };
        let value = value
            .into_string()
            .map_err(|_| fixed_error("invalid latency trace setting"))?;
        if COLLECTOR.get().is_some() {
            return Err(fixed_error("latency trace already initialized"));
        }
        let file = reserve(Path::new(&value))?;
        COLLECTOR
            .set(Collector::new(CAPACITY))
            .map_err(|_| fixed_error("latency trace already initialized"))?;
        Ok(Self {
            file: Some(file),
            collector: COLLECTOR.get(),
        })
    }

    pub(crate) fn finish(mut self, complete: bool) -> io::Result<()> {
        self.export(complete)
    }

    fn export(&mut self, complete: bool) -> io::Result<()> {
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        let Some(collector) = self.collector else {
            return Err(fixed_error("latency trace collector unavailable"));
        };
        collector.export(&mut file, complete)
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        if self.file.is_some() {
            if self.export(false).is_err() {
                eprintln!(
                    "latency trace incomplete; bridge unfinished, export failed or events lost"
                );
            } else {
                eprintln!("latency trace incomplete; early exit");
            }
        }
    }
}

fn reserve(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(fixed_error(
            "latency trace requires an absolute new output path",
        ));
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| {
            fixed_error("latency trace output unavailable; existing files are never replaced")
        })
}

/// Synchronous, thread-local injection only: never reads or mutates process env.
#[cfg(all(test, feature = "ftui"))]
pub(crate) fn testing<R>(enabled: bool, f: impl FnOnce() -> R) -> (R, Vec<Record>) {
    let collector = enabled.then(|| std::sync::Arc::new(Collector::new(256)));
    let result = tests::injected(collector.clone(), f);
    let rows = collector.map_or_else(Vec::new, |c| {
        let (rows, lost) = c.freeze();
        assert_eq!(lost, 0);
        rows
    });
    (result, rows)
}

#[cfg(all(test, feature = "ftui"))]
pub(crate) fn testing_bridge_complete() -> bool {
    with_collector(|c| c.bridge.is_complete()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    pub(super) fn injected<R>(collector: Option<Arc<Collector>>, f: impl FnOnce() -> R) -> R {
        struct Restore {
            collector: Option<Option<Arc<Collector>>>,
            context: Context,
            watermark: Context,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                TEST_COLLECTOR.with(|slot| *slot.borrow_mut() = self.collector.take());
                CONTEXT.set(self.context);
                UI_WATERMARK.set(self.watermark);
            }
        }
        let _restore = Restore {
            collector: TEST_COLLECTOR.with(|slot| slot.replace(Some(collector))),
            context: CONTEXT.replace(Context::default()),
            watermark: UI_WATERMARK.replace(Context {
                role: 1,
                ..Default::default()
            }),
        };
        f()
    }

    #[test]
    fn run_guard_exports_early_and_unwind_as_incomplete_without_environment() {
        for unwind in [false, true] {
            let collector = Collector::new(4);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("early.json");
            let result = std::panic::catch_unwind(|| {
                let _run = Run {
                    file: Some(reserve(&path).unwrap()),
                    collector: Some(&collector),
                };
                assert!(!unwind, "synthetic unwind");
            });
            assert_eq!(result.is_err(), unwind);
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(value["complete"], 0);
            assert!(collector.is_sealed());
        }
    }

    #[test]
    fn run_guard_explicit_finish_is_complete_and_does_not_reexport() {
        let collector = Collector::new(4);
        collector.bridge.start().finish();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("complete.json");
        Run {
            file: Some(reserve(&path).unwrap()),
            collector: Some(&collector),
        }
        .finish(true)
        .unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["complete"], 1);
    }

    #[test]
    fn pending_bridge_exports_incomplete_and_returns_fixed_failure_with_zero_loss() {
        let collector = Collector::new(4);
        assert_eq!(collector.bridge.0.load(Ordering::Acquire), BRIDGE_PENDING);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending.json");
        let error = Run {
            file: Some(reserve(&path).unwrap()),
            collector: Some(&collector),
        }
        .finish(true)
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "latency trace bridge incomplete; attribution invalid"
        );
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["complete"], 0);
        assert_eq!(value["lost_events"], 0);
        assert!(collector.is_sealed());
    }

    #[test]
    fn active_bridge_export_cannot_be_repaired_by_late_completion() {
        let collector = Collector::new(4);
        let producer = collector.bridge.start();
        assert_eq!(collector.bridge.0.load(Ordering::Acquire), BRIDGE_ACTIVE);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("active.json");
        let error = Run {
            file: Some(reserve(&path).unwrap()),
            collector: Some(&collector),
        }
        .finish(true)
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "latency trace bridge incomplete; attribution invalid"
        );
        let bytes = std::fs::read(&path).unwrap();
        producer.finish();
        assert!(collector.bridge.is_complete());
        collector.record(Event::BridgeReceive, 0, Context::default(), 0, [0; 3]);
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["complete"], 0);
        assert_eq!(value["lost_events"], 0);
        assert!(value["records"].as_array().unwrap().is_empty());
    }

    #[test]
    fn abandoned_and_unwound_bridge_producers_fail_export() {
        for unwind in [false, true] {
            let c = Arc::new(Collector::new(4));
            if unwind {
                injected(Some(Arc::clone(&c)), || {
                    let result = std::panic::catch_unwind(|| {
                        observe_bridge_producer(|| panic!("synthetic bridge unwind"));
                    });
                    assert!(result.is_err());
                });
            } else {
                // A guard dropped on an early return without explicit finish.
                drop(c.bridge.start());
            }
            assert_eq!(c.bridge.0.load(Ordering::Acquire), BRIDGE_FAILED);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("failed.json");
            let error = c.export(&mut reserve(&path).unwrap(), true).unwrap_err();
            assert_eq!(
                error.to_string(),
                "latency trace bridge incomplete; attribution invalid"
            );
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(value["complete"], 0);
            assert_eq!(value["lost_events"], 0);
        }
    }

    #[test]
    fn second_actual_bridge_producer_is_sticky_failure_not_completion() {
        let lifetime = BridgeLifetime::new();
        let first = lifetime.start();
        let second = lifetime.start();
        second.finish();
        first.finish();
        assert_eq!(lifetime.0.load(Ordering::Acquire), BRIDGE_FAILED);
        assert!(!lifetime.is_complete());
    }

    #[test]
    fn finite_buffer_overflow_and_unpublished_reservations_are_visible() {
        let c = Collector::new(2);
        let _unpublished = c.reserve_slot().unwrap();
        for _ in 0..3 {
            c.record(Event::Turn, 0, Context::default(), 0, [0; 3]);
        }
        let (rows, lost) = c.freeze();
        assert_eq!(rows.len(), 1);
        assert_eq!(lost, 3); // one unpublished plus two overflow reservations
        assert!(c.is_sealed());
        assert!(c.reserve_slot().is_none());
    }

    #[test]
    fn concurrent_unique_slots_publish_every_record_without_contention_loss() {
        let c = Collector::new(128);
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for role in 1..=4 {
                let collector = &c;
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    for ordinal in 0..32 {
                        collector.record(
                            Event::Turn,
                            0,
                            Context {
                                role,
                                ..Default::default()
                            },
                            0,
                            [role, ordinal, 0],
                        );
                    }
                });
            }
        });
        let (rows, lost) = c.freeze();
        assert_eq!(lost, 0);
        assert_eq!(rows.len(), 128);
        let ids: std::collections::BTreeSet<_> = rows.iter().map(|row| row[0]).collect();
        let pairs: std::collections::BTreeSet<_> =
            rows.iter().map(|row| (row[8], row[9])).collect();
        assert_eq!(ids.len(), 128);
        assert_eq!(pairs.len(), 128);
        for row in rows {
            assert_eq!(row[2], Event::Turn as u64);
            assert_eq!(row[4], row[8]);
        }
    }

    #[test]
    fn slot_order_is_not_timestamp_or_sequence_order() {
        let c = Collector::new(2);
        let first = c.reserve_slot().unwrap();
        let second = c.reserve_slot().unwrap();
        let later = [10, 300, 4, 0, 2, 7, 0, 0, 0, 0, 0];
        let earlier = [9, 200, 4, 0, 3, 7, 0, 0, 0, 0, 0];
        second.set(earlier).unwrap();
        first.set(later).unwrap();
        let (rows, lost) = c.freeze();
        assert_eq!(rows, [later, earlier]);
        assert_eq!(lost, 0);
    }

    #[test]
    fn unpublished_export_is_invalid_even_if_the_writer_publishes_late() {
        let c = Collector::new(1);
        c.bridge.start().finish();
        let pending = c.reserve_slot().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unpublished.json");
        assert!(c.export(&mut reserve(&path).unwrap(), true).is_err());
        pending.set([1, 1, 4, 0, 2, 7, 0, 0, 0, 0, 0]).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["lost_events"], 1);
        assert!(value["records"].as_array().unwrap().is_empty());
    }

    #[test]
    fn disabled_injection_does_not_touch_an_artifact_or_allocate_records() {
        let dir = tempfile::tempdir().unwrap();
        injected(None, || {
            Run::from_setting(None).unwrap().finish(true).unwrap();
            assert_eq!(new_id(), 0);
            Span::new(Event::Turn, [0; 3]).finish();
            assert!(!first_observed_table(1));
            let mut drained = false;
            observe_bridge_producer(|| drained = true);
            assert!(drained);
        });
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn numeric_schema_correlates_completed_and_abandoned_spans() {
        let c = Arc::new(Collector::new(16));
        let context = Context {
            turn: 7,
            delivery: 9,
            role: 2,
        };
        injected(Some(Arc::clone(&c)), || {
            let _entered = Enter::new(context);
            Span::new(Event::Turn, [1, 2, 3]).finish();
            drop(Span::new(Event::InputSave, [0; 3]));
            assert!(first_observed_table(1));
            assert!(!first_observed_table(1));
            assert!(first_observed_table(2));
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("numeric.json");
        c.bridge.start().finish();
        c.export(&mut reserve(&path).unwrap(), false).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["complete"], 0);
        assert_eq!(value["lost_events"], 0);
        let rows = value["records"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        for row in rows {
            assert_eq!(row.as_array().unwrap().len(), 11);
            assert!(
                row.as_array()
                    .unwrap()
                    .iter()
                    .all(serde_json::Value::is_u64)
            );
            assert_eq!(row[5], 7);
            assert_eq!(row[6], 9);
        }
        assert_eq!(rows[0][7], rows[1][7]);
        assert_eq!(rows[2][7], rows[3][7]);
        assert_eq!(rows[1][3], 2);
        assert_eq!(rows[3][3], 3);
    }

    #[test]
    fn create_only_collision_preserves_existing_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing");
        std::fs::write(&path, b"preserve").unwrap();
        assert!(reserve(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"preserve");
        assert!(reserve(Path::new("relative")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn existing_symlink_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("link");
        std::fs::write(&target, b"preserve").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(reserve(&link).is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"preserve");
    }

    #[test]
    fn loss_export_is_an_error_with_a_retained_numeric_artifact() {
        let c = Collector::new(0);
        c.bridge.start().finish();
        c.record(Event::Turn, 0, Context::default(), 0, [0; 3]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lost.json");
        assert!(c.export(&mut reserve(&path).unwrap(), true).is_err());
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["lost_events"], 1);
        assert_eq!(value["capacity"], 0);
    }

    #[test]
    fn poll_scope_restores_context_and_cancellation_abandons_span() {
        use std::task::{Context as TaskContext, Poll};
        let c = Arc::new(Collector::new(8));
        injected(Some(Arc::clone(&c)), || {
            let context = Context {
                turn: 42,
                delivery: 0,
                role: 2,
            };
            let mut future = Box::pin(scope(context, async {
                let _span = Span::new(Event::Turn, [0; 3]);
                assert_eq!(current(), context);
                std::future::pending::<()>().await;
            }));
            let waker = futures::task::noop_waker();
            assert!(matches!(
                future.as_mut().poll(&mut TaskContext::from_waker(&waker)),
                Poll::Pending
            ));
            assert_eq!(current(), Context::default());
            drop(future);
        });
        let (rows, lost) = c.freeze();
        assert_eq!(lost, 0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][7], rows[1][7]);
        assert_eq!(rows[1][3], 3);
        assert_eq!(rows[1][5], 42);
    }
}
