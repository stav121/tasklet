//! Tests for the 0.8 engine features: parallel steps, one-shot timing, run
//! cancellation, permanent failures, step and run timing, `tasklet::testing`, and the
//! `tracing` and `metrics` features.

use crate::step::{RunValue, Step, StepConfig, StepError, StepSignature, TypeRef};
use crate::task::{step_dependencies, StepFuture, TaskStepStatusErr, TaskStepStatusOk};
use crate::testing::TestRun;
use crate::{
    FinishReason, MissedRunPolicy, Pipeline, RetryPolicy, RunOutcome, RunReport, RunTrigger,
    Scheduler, SchedulerEvent, SchedulerHandle, StepStatus, TaskBuilder, TaskContext, TaskError,
    TaskScheduler,
};
use chrono::Utc;
use std::borrow::Cow;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;

/// A schedule that never comes due during a test; runs are started with a trigger.
const NEVER: &str = "0 0 0 1 1 * 2099";

#[derive(Debug, Clone, PartialEq)]
struct Rows(Vec<u32>);

#[derive(Debug, Clone, PartialEq)]
struct Total(u32);

/// A hand-written step: a name, a signature (or none) and a body.
struct Probe<F> {
    name: &'static str,
    signature: Option<StepSignature>,
    config: StepConfig,
    body: F,
}

impl<F> Step for Probe<F>
where
    F: FnMut(TaskContext) -> StepFuture + Send + 'static,
{
    fn name(&self) -> Cow<'static, str> {
        self.name.into()
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        (self.body)(ctx)
    }

    fn signature(&self) -> Option<StepSignature> {
        self.signature.clone()
    }

    fn config(&self) -> StepConfig {
        self.config.clone()
    }
}

fn probe<F>(name: &'static str, signature: Option<StepSignature>, body: F) -> Probe<F>
where
    F: FnMut(TaskContext) -> StepFuture + Send + 'static,
{
    Probe {
        name,
        signature,
        config: StepConfig::new(),
        body,
    }
}

/// Tracks how many steps run at the same time and the most seen at once.
#[derive(Clone, Default)]
struct Concurrency {
    now: Arc<AtomicUsize>,
    max: Arc<AtomicUsize>,
}

impl Concurrency {
    async fn hold(&self, duration: Duration) {
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.max.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(duration).await;
        self.now.fetch_sub(1, Ordering::SeqCst);
    }

    fn max(&self) -> usize {
        self.max.load(Ordering::SeqCst)
    }
}

/// A step that writes `Rows`.
fn load_rows() -> impl Step {
    probe("load", Some(StepSignature::new().writes::<Rows>()), |ctx| {
        Box::pin(async move {
            ctx.set_value(Rows(vec![1, 2, 3]));
            Ok(TaskStepStatusOk::Success)
        })
    })
}

/// A step that reads `Rows` for `hold` and records the concurrency.
fn read_rows(name: &'static str, concurrency: Concurrency, hold: Duration) -> impl Step {
    probe(
        name,
        Some(StepSignature::new().reads::<Rows>()),
        move |ctx| {
            let concurrency = concurrency.clone();
            Box::pin(async move {
                assert!(ctx.with_value(|rows: &Rows| rows.0.len()).is_some());
                concurrency.hold(hold).await;
                Ok(TaskStepStatusOk::Success)
            })
        },
    )
}

/// Build, initialize and run a task once, outside a scheduler.
async fn run_direct(builder: TaskBuilder<Utc>) -> crate::Task<Utc> {
    let mut task = builder.every(NEVER).build().unwrap();
    task.init();
    task.run_task(0).await.unwrap();
    task
}

/// Wait for the first event matching `pick`, failing the test after 5 seconds.
async fn wait_for<T>(
    events: &mut broadcast::Receiver<SchedulerEvent>,
    mut pick: impl FnMut(SchedulerEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if let Some(found) = pick(event) {
                        return found;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(error) => panic!("event stream closed: {error}"),
            }
        }
    })
    .await
    .expect("the expected event did not arrive")
}

fn run_finished(event: SchedulerEvent) -> Option<RunReport> {
    match event {
        SchedulerEvent::RunFinished { report } => Some(report),
        _ => None,
    }
}

/// Start `scheduler` and wait until its loop runs. Returns the handle, an event
/// receiver subscribed before the start, and the running scheduler.
async fn start(
    scheduler: Scheduler<Utc>,
) -> (
    SchedulerHandle,
    broadcast::Receiver<SchedulerEvent>,
    tokio::task::JoinHandle<Result<(), TaskError>>,
) {
    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());
    wait_for(&mut events, |e| {
        matches!(e, SchedulerEvent::SchedulerStarted).then_some(())
    })
    .await;
    (handle, events, runner)
}

async fn stop(handle: SchedulerHandle, runner: tokio::task::JoinHandle<Result<(), TaskError>>) {
    handle.shutdown();
    runner.await.unwrap().unwrap();
}

// ---------------------------------------------------------------------------------------
// Dependencies and parallel steps
// ---------------------------------------------------------------------------------------

#[test]
fn test_dependencies_are_a_chain_without_parallel() {
    let task = TaskBuilder::new(Utc)
        .step(load_rows())
        .step(read_rows("a", Concurrency::default(), Duration::ZERO))
        .step(read_rows("b", Concurrency::default(), Duration::ZERO))
        .build()
        .unwrap();
    assert_eq!(
        step_dependencies(&task.steps, false),
        vec![vec![], vec![0], vec![1]]
    );
}

#[test]
fn test_dependencies_follow_signatures_in_parallel() {
    let noop =
        |_ctx: TaskContext| -> StepFuture { Box::pin(async { Ok(TaskStepStatusOk::Success) }) };
    let task = TaskBuilder::new(Utc)
        .step(load_rows()) // 0: writes Rows
        .step(read_rows("a", Concurrency::default(), Duration::ZERO)) // 1: reads Rows
        .step(read_rows("b", Concurrency::default(), Duration::ZERO)) // 2: reads Rows
        .step(probe(
            "change",
            Some(StepSignature::new().modifies::<Rows>()),
            noop,
        )) // 3
        .step(probe(
            "total",
            Some(StepSignature::new().writes::<Total>()),
            noop,
        )) // 4
        .step(probe("opaque", None, noop)) // 5
        .step(probe("after", Some(StepSignature::new()), noop)) // 6
        .build()
        .unwrap();
    assert_eq!(
        step_dependencies(&task.steps, true),
        vec![
            vec![],
            vec![0],
            vec![0],
            // Changing `Rows` waits for its writer and both readers.
            vec![0, 1, 2],
            // `Total` shares nothing with the earlier steps.
            vec![],
            // A step without a signature waits for everything before it...
            vec![0, 1, 2, 3, 4],
            // ...and everything after it waits for it.
            vec![5],
        ]
    );
}

#[test]
fn test_signature_depends_on_rules() {
    let reads = StepSignature::new().reads::<Rows>();
    let writes = StepSignature::new().writes::<Rows>();
    let modifies = StepSignature::new().modifies::<Rows>();
    let other = StepSignature::new().writes::<Total>();
    let uses = StepSignature::new().uses::<Rows>();
    assert!(!reads.depends_on(&reads));
    assert!(reads.depends_on(&writes));
    assert!(writes.depends_on(&reads));
    assert!(writes.depends_on(&writes));
    assert!(modifies.depends_on(&reads));
    assert!(reads.depends_on(&modifies));
    assert!(!other.depends_on(&writes));
    // Resources are shared by design.
    assert!(!uses.depends_on(&uses));
    assert_eq!(modifies.modified().len(), 1);
    assert_eq!(modifies.inputs().len(), 1);
}

#[tokio::test]
async fn test_readers_run_at_the_same_time_in_parallel() {
    let concurrency = Concurrency::default();
    let task = run_direct(
        TaskBuilder::new(Utc)
            .parallel()
            .step(load_rows())
            .step(read_rows(
                "a",
                concurrency.clone(),
                Duration::from_millis(150),
            ))
            .step(read_rows(
                "b",
                concurrency.clone(),
                Duration::from_millis(150),
            ))
            .step(read_rows(
                "c",
                concurrency.clone(),
                Duration::from_millis(150),
            )),
    )
    .await;
    assert_eq!(concurrency.max(), 3);
    assert!(task
        .step_states
        .iter()
        .all(|s| s.status == StepStatus::Succeeded));
    assert_eq!(task.last_run.unwrap().outcome, Some(RunOutcome::Success));
}

#[tokio::test]
async fn test_readers_run_one_after_the_other_by_default() {
    let concurrency = Concurrency::default();
    run_direct(
        TaskBuilder::new(Utc)
            .step(load_rows())
            .step(read_rows(
                "a",
                concurrency.clone(),
                Duration::from_millis(30),
            ))
            .step(read_rows(
                "b",
                concurrency.clone(),
                Duration::from_millis(30),
            )),
    )
    .await;
    assert_eq!(concurrency.max(), 1);
}

#[tokio::test]
async fn test_step_that_changes_a_value_waits_for_its_readers() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let order = order.clone();
        probe(
            "reader",
            Some(StepSignature::new().reads::<Rows>()),
            move |_ctx| {
                let order = order.clone();
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    order.lock().unwrap().push("reader");
                    Ok(TaskStepStatusOk::Success)
                })
            },
        )
    };
    let changer = {
        let order = order.clone();
        probe(
            "changer",
            Some(StepSignature::new().modifies::<Rows>()),
            move |_ctx| {
                let order = order.clone();
                Box::pin(async move {
                    order.lock().unwrap().push("changer");
                    Ok(TaskStepStatusOk::Success)
                })
            },
        )
    };
    run_direct(
        TaskBuilder::new(Utc)
            .parallel()
            .step(load_rows())
            .step(reader)
            .step(changer),
    )
    .await;
    assert_eq!(*order.lock().unwrap(), vec!["reader", "changer"]);
}

#[tokio::test]
async fn test_step_without_signature_is_a_barrier() {
    let concurrency = Concurrency::default();
    let opaque = {
        let concurrency = concurrency.clone();
        probe("opaque", None, move |_ctx| {
            let concurrency = concurrency.clone();
            Box::pin(async move {
                concurrency.hold(Duration::from_millis(60)).await;
                Ok(TaskStepStatusOk::Success)
            })
        })
    };
    run_direct(
        TaskBuilder::new(Utc)
            .parallel()
            .step(load_rows())
            .step(read_rows(
                "a",
                concurrency.clone(),
                Duration::from_millis(60),
            ))
            .step(opaque)
            .step(read_rows(
                "b",
                concurrency.clone(),
                Duration::from_millis(60),
            )),
    )
    .await;
    assert_eq!(concurrency.max(), 1);
}

#[tokio::test]
async fn test_parallel_failure_lets_running_steps_finish_and_starts_nothing_new() {
    let slow_done = Arc::new(AtomicU32::new(0));
    let slow = {
        let slow_done = slow_done.clone();
        probe(
            "slow",
            Some(StepSignature::new().reads::<Rows>()),
            move |_ctx| {
                let slow_done = slow_done.clone();
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    slow_done.fetch_add(1, Ordering::SeqCst);
                    Ok(TaskStepStatusOk::Success)
                })
            },
        )
    };
    let fails = probe(
        "fails",
        Some(StepSignature::new().reads::<Rows>()),
        |_ctx| Box::pin(async { Err(TaskStepStatusErr::error("boom")) }),
    );
    let later = probe(
        "later",
        Some(StepSignature::new().modifies::<Rows>()),
        |_ctx| Box::pin(async { Ok(TaskStepStatusOk::Success) }),
    );
    let task = run_direct(
        TaskBuilder::new(Utc)
            .parallel()
            .step(load_rows())
            .step(slow)
            .step(fails)
            .step(later),
    )
    .await;
    assert_eq!(slow_done.load(Ordering::SeqCst), 1);
    let statuses: Vec<_> = task.step_states.iter().map(|s| s.status.clone()).collect();
    assert_eq!(
        statuses,
        vec![
            StepStatus::Succeeded,
            StepStatus::Succeeded,
            StepStatus::Failed,
            StepStatus::Skipped
        ]
    );
    let record = task.last_run.unwrap();
    assert_eq!(record.outcome, Some(RunOutcome::Failed));
    assert_eq!(record.failed_step, Some(2));
    assert_eq!(record.error.as_deref(), Some("boom"));
}

/// A `step_if` condition may read any value, so in a parallel task the step waits for
/// every earlier step. (Review finding.)
#[tokio::test]
async fn test_step_if_waits_for_earlier_steps_in_parallel() {
    #[derive(Clone)]
    struct Flag(bool);
    let set_flag = probe(
        "set flag",
        Some(StepSignature::new().writes::<Flag>()),
        |ctx| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                ctx.set_value(Flag(true));
                Ok(TaskStepStatusOk::Success)
            })
        },
    );
    let guarded = probe("guarded", Some(StepSignature::new()), |_ctx| {
        Box::pin(async { Ok(TaskStepStatusOk::Success) })
    });
    let report = TestRun::new()
        .run_pipeline(Pipeline::new().parallel().step(set_flag).step_if(
            |ctx| ctx.with_value(|f: &Flag| f.0).unwrap_or(false),
            guarded,
        ))
        .await
        .unwrap();
    assert_eq!(
        report.step("guarded").unwrap().status,
        StepStatus::Succeeded
    );

    // A later step still depends on the conditional one only through signatures.
    let task = TaskBuilder::new(Utc)
        .parallel()
        .step(load_rows())
        .step_if(
            |_ctx| true,
            read_rows("cond", Concurrency::default(), Duration::ZERO),
        )
        .step(read_rows("after", Concurrency::default(), Duration::ZERO))
        .build()
        .unwrap();
    assert_eq!(
        step_dependencies(&task.steps, true),
        vec![vec![], vec![0], vec![0]]
    );
}

#[tokio::test]
async fn test_parallel_from_pipeline() {
    let concurrency = Concurrency::default();
    let pipeline = Pipeline::new()
        .parallel()
        .step(load_rows())
        .step(read_rows(
            "a",
            concurrency.clone(),
            Duration::from_millis(80),
        ))
        .step(read_rows(
            "b",
            concurrency.clone(),
            Duration::from_millis(80),
        ));
    let report = TestRun::new().run_pipeline(pipeline).await.unwrap();
    assert!(report.is_success());
    assert_eq!(concurrency.max(), 2);
}

// ---------------------------------------------------------------------------------------
// once() and at()
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn test_once_runs_immediately_and_leaves() {
    let runs = Arc::new(AtomicU32::new(0));
    let counter = runs.clone();
    let scheduler = Scheduler::with_timezone(Utc).add_task(
        TaskBuilder::new(Utc)
            .once()
            .name("startup")
            .repeat(5) // `once` wins
            .add_step("count", move |_ctx| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(TaskStepStatusOk::Success)
                }
            })
            .build(),
    );
    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());
    let report = wait_for(&mut events, run_finished).await;
    assert_eq!(report.record.trigger, RunTrigger::Scheduled);
    let reason = wait_for(&mut events, |e| match e {
        SchedulerEvent::TaskRemoved { reason, .. } => Some(reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, FinishReason::Completed);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(handle.id_of_name("startup").is_none());
    stop(handle, runner).await;
}

#[tokio::test]
async fn test_at_runs_at_the_given_time() {
    let when = Utc::now() + chrono::Duration::milliseconds(400);
    let scheduler = Scheduler::with_timezone(Utc).add_task(
        TaskBuilder::new(Utc)
            .at(when.with_timezone(&chrono::FixedOffset::east_opt(3600).unwrap()))
            .name("later")
            .add_step("noop", |_ctx| async { Ok(TaskStepStatusOk::Success) })
            .build(),
    );
    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());
    let report = wait_for(&mut events, run_finished).await;
    // The run starts at its slot, not before (cron has one-second resolution, `at` does
    // not, so allow a small scheduling margin).
    assert!(report.record.started_at >= when - chrono::Duration::milliseconds(50));
    assert_eq!(
        report.record.scheduled_for.map(|s| s.timestamp_millis()),
        Some(when.timestamp_millis())
    );
    assert!(report.record.delay().is_some());
    stop(handle, runner).await;
}

#[tokio::test]
async fn test_at_in_the_past_is_skipped_by_the_missed_run_policy() {
    let runs = Arc::new(AtomicU32::new(0));
    let counter = runs.clone();
    let scheduler = Scheduler::with_timezone(Utc).add_task(
        TaskBuilder::new(Utc)
            .at(Utc::now() - chrono::Duration::hours(1))
            .missed_runs(MissedRunPolicy::Skip {
                grace: Duration::from_secs(5),
            })
            .name("stale")
            .add_step("count", move |_ctx| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(TaskStepStatusOk::Success)
                }
            })
            .build(),
    );
    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());
    wait_for(&mut events, |e| {
        matches!(e, SchedulerEvent::RunSkipped { .. }).then_some(())
    })
    .await;
    let reason = wait_for(&mut events, |e| match e {
        SchedulerEvent::TaskRemoved { reason, .. } => Some(reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, FinishReason::Completed);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    stop(handle, runner).await;
}

#[test]
fn test_every_after_once_restores_the_cron_schedule() {
    let task = TaskBuilder::new(Utc)
        .once()
        .every_minutes(5)
        .repeat(3)
        .build()
        .unwrap();
    assert!(matches!(task.timing, crate::task::Timing::Cron(_)));
    assert_eq!(task.repeats, Some(3));

    let task = TaskBuilder::new(Utc).every("bad").once().build().unwrap();
    assert!(matches!(task.timing, crate::task::Timing::Once));
    assert_eq!(task.repeats, Some(1));
}

// ---------------------------------------------------------------------------------------
// SchedulerHandle::cancel
// ---------------------------------------------------------------------------------------

/// A step that waits until its run is cancelled, then gives up.
fn wait_for_cancel(started: Arc<tokio::sync::Notify>) -> impl Step {
    probe("wait", None, move |ctx| {
        let started = started.clone();
        Box::pin(async move {
            started.notify_one();
            ctx.cancelled().await;
            Err(TaskStepStatusErr::error("stopped"))
        })
    })
}

#[tokio::test]
async fn test_cancel_stops_the_run_and_keeps_the_task() {
    let started = Arc::new(tokio::sync::Notify::new());
    let failures = Arc::new(AtomicU32::new(0));
    let failure_count = failures.clone();
    let scheduler = Scheduler::with_timezone(Utc).add_task(
        TaskBuilder::new(Utc)
            .every(NEVER)
            .name("job")
            .step(wait_for_cancel(started.clone()))
            .add_step("never", |_ctx| async { Ok(TaskStepStatusOk::Success) })
            .on_failure(move |_report| {
                let failure_count = failure_count.clone();
                async move {
                    failure_count.fetch_add(1, Ordering::SeqCst);
                }
            })
            .build(),
    );
    let (handle, mut events, runner) = start(scheduler).await;
    assert!(!handle.cancel_name("job"), "nothing is running yet");
    assert!(!handle.cancel(999));

    assert!(handle.trigger_name("job"));
    started.notified().await;
    assert!(handle.cancel_name("job"));
    let report = wait_for(&mut events, run_finished).await;
    assert_eq!(report.record.outcome, Some(RunOutcome::Cancelled));
    assert_eq!(report.record.trigger, RunTrigger::Triggered);
    assert_eq!(report.steps[0].status, StepStatus::Cancelled);
    assert_eq!(report.steps[1].status, StepStatus::Cancelled);

    // The task is still there and runs again.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let id = handle.id_of_name("job").expect("the task stays scheduled");
    assert!(handle.trigger(id));
    started.notified().await;
    assert!(handle.cancel(id));
    wait_for(&mut events, run_finished).await;
    assert_eq!(
        failures.load(Ordering::SeqCst),
        0,
        "a cancelled run is not a failure"
    );
    stop(handle, runner).await;
}

#[tokio::test]
async fn test_cancel_aborts_a_step_that_ignores_it_after_the_grace_period() {
    let started = Arc::new(tokio::sync::Notify::new());
    let flag = started.clone();
    let scheduler = Scheduler::with_timezone(Utc)
        .grace_period(Duration::from_millis(100))
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("stubborn")
                .add_step("ignore", move |_ctx| {
                    let flag = flag.clone();
                    async move {
                        flag.notify_one();
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        Ok(TaskStepStatusOk::Success)
                    }
                })
                .build(),
        );
    let (handle, mut events, runner) = start(scheduler).await;
    handle.trigger_name("stubborn");
    started.notified().await;
    let cancelled_at = std::time::Instant::now();
    assert!(handle.cancel_name("stubborn"));
    let report = wait_for(&mut events, run_finished).await;
    assert!(cancelled_at.elapsed() < Duration::from_secs(5));
    assert_eq!(report.record.outcome, Some(RunOutcome::Cancelled));
    assert_eq!(report.steps[0].status, StepStatus::Cancelled);
    assert!(handle.id_of_name("stubborn").is_some());
    stop(handle, runner).await;
}

#[tokio::test]
async fn test_cancel_while_waiting_for_a_permit() {
    let started = Arc::new(tokio::sync::Notify::new());
    let flag = started.clone();
    let ran = Arc::new(AtomicU32::new(0));
    let counter = ran.clone();
    let scheduler = Scheduler::with_timezone(Utc)
        .max_concurrent_runs(1)
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("holder")
                .add_step("hold", move |ctx| {
                    let flag = flag.clone();
                    async move {
                        flag.notify_one();
                        ctx.cancelled().await;
                        Ok(TaskStepStatusOk::Success)
                    }
                })
                .build(),
        )
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("waiter")
                .add_step("count", move |_ctx| {
                    let counter = counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Ok(TaskStepStatusOk::Success)
                    }
                })
                .build(),
        );
    let (handle, _events, runner) = start(scheduler).await;
    handle.trigger_name("holder");
    started.notified().await;
    handle.trigger_name("waiter");
    // Wait until the waiter is blocked on the permit.
    let waiter = handle.id_of_name("waiter").unwrap();
    for _ in 0..100 {
        if handle.state_of(waiter).is_some_and(|s| s.waiting) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(handle.cancel(waiter));
    assert!(handle.cancel_name("holder"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "the cancelled run never started"
    );
    assert!(handle.history(waiter).is_empty());
    stop(handle, runner).await;
}

/// A scheduled one-shot run cancelled while it waits for a permit gives up its slot: it
/// never runs and the task leaves, instead of being dispatched again. (Review finding.)
#[tokio::test]
async fn test_cancel_waiting_scheduled_run_gives_up_its_slot() {
    let started = Arc::new(tokio::sync::Notify::new());
    let flag = started.clone();
    let ran = Arc::new(AtomicU32::new(0));
    let counter = ran.clone();
    let scheduler = Scheduler::with_timezone(Utc)
        .max_concurrent_runs(1)
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("holder")
                .add_step("hold", move |ctx| {
                    let flag = flag.clone();
                    async move {
                        flag.notify_one();
                        ctx.cancelled().await;
                        Ok(TaskStepStatusOk::Success)
                    }
                })
                .build(),
        )
        .add_task(
            TaskBuilder::new(Utc)
                .at(Utc::now() + chrono::Duration::milliseconds(300))
                .name("waiter")
                .add_step("count", move |_ctx| {
                    let counter = counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Ok(TaskStepStatusOk::Success)
                    }
                })
                .build(),
        );
    let (handle, mut events, runner) = start(scheduler).await;
    handle.trigger_name("holder");
    started.notified().await;
    let waiter = handle.id_of_name("waiter").unwrap();
    let mut waiting = false;
    for _ in 0..200 {
        if handle.state_of(waiter).is_some_and(|s| s.waiting) {
            waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        waiting,
        "the scheduled run should be waiting for the permit"
    );
    assert!(handle.cancel(waiter));
    let reason = wait_for(&mut events, |e| match e {
        SchedulerEvent::TaskRemoved {
            task_name, reason, ..
        } if task_name.as_deref() == Some("waiter") => Some(reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, FinishReason::Completed);
    handle.cancel_name("holder");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    stop(handle, runner).await;
}

/// In a parallel task, a failure that happened before a cancel request is reported as
/// the run's outcome. (Review finding.)
#[tokio::test]
async fn test_parallel_failure_then_cancel_reports_the_failure() {
    let fails = probe("fails", Some(StepSignature::new()), |_ctx| {
        Box::pin(async { Err(TaskStepStatusErr::error("broken")) })
    });
    let waits = probe("waits", Some(StepSignature::new()), |ctx| {
        Box::pin(async move {
            ctx.cancelled().await;
            Err(TaskStepStatusErr::error("stopped"))
        })
    });
    let mut task = TaskBuilder::new(Utc)
        .every(NEVER)
        .parallel()
        .step(waits)
        .step(fails)
        .build()
        .unwrap();
    task.init();
    let token = task.cancel.child();
    task.next_run_cancel = Some(token.clone());
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        token.cancel();
    });
    task.run_task(0).await.unwrap();
    canceller.await.unwrap();
    let record = task.last_run.clone().unwrap();
    assert_eq!(record.outcome, Some(RunOutcome::Failed));
    assert_eq!(record.error.as_deref(), Some("broken"));
    assert_eq!(task.step_states[0].status, StepStatus::Cancelled);
}

#[tokio::test]
async fn test_cancelled_run_does_not_count_towards_repeat() {
    let started = Arc::new(tokio::sync::Notify::new());
    let mut task = TaskBuilder::new(Utc)
        .every(NEVER)
        .repeat(1)
        .step(wait_for_cancel(started.clone()))
        .build()
        .unwrap();
    task.init();
    let token = task.cancel.child();
    task.next_run_cancel = Some(token.clone());
    let canceller = tokio::spawn(async move {
        started.notified().await;
        token.cancel();
    });
    task.run_task(0).await.unwrap();
    canceller.await.unwrap();
    assert_eq!(task.run_outcome(), RunOutcome::Cancelled);
    assert_eq!(task.repeats, Some(1));
    task.reschedule_and_notify().await;
    assert_eq!(task.status, crate::Status::Scheduled);
}

// ---------------------------------------------------------------------------------------
// Permanent failures and step_if retries
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn test_permanent_failure_is_not_retried() {
    let attempts = Arc::new(AtomicU32::new(0));
    let counter = attempts.clone();
    let task = run_direct(
        TaskBuilder::new(Utc)
            .retry(RetryPolicy::fixed(3, Duration::ZERO))
            .add_step("bad input", move |_ctx| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Err(TaskStepStatusErr::permanent("bad input"))
                }
            }),
    )
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(task.step_states[0].status, StepStatus::Failed);
    assert_eq!(task.status, crate::Status::Failed);
    assert_eq!(task.last_run.unwrap().outcome, Some(RunOutcome::Failed));
}

#[tokio::test]
async fn test_permanent_failure_of_an_optional_step_continues() {
    let report = TestRun::new()
        .run_pipeline(
            Pipeline::new()
                .optional(probe("bad", Some(StepSignature::new()), |_ctx| {
                    Box::pin(async { Err(TaskStepStatusErr::permanent("nope")) })
                }))
                .add_step("next", |_ctx| async { Ok(TaskStepStatusOk::Success) }),
        )
        .await
        .unwrap();
    assert_eq!(report.outcome(), RunOutcome::HadErrors);
    assert_eq!(report.step("bad").unwrap().status, StepStatus::HadErrors);
    assert_eq!(report.step("next").unwrap().status, StepStatus::Succeeded);
}

#[test]
fn test_step_error_kinds() {
    let permanent = StepError::permanent("invalid");
    assert!(!permanent.is_retryable());
    assert!(!permanent.is_fatal());
    assert!(StepError::msg("x").is_retryable());
    assert!(!StepError::fatal("x").is_retryable());
    let converted: TaskStepStatusErr = permanent.into();
    assert_eq!(converted, TaskStepStatusErr::Permanent("invalid".into()));
    assert_eq!(converted.to_string(), "invalid");
}

#[tokio::test]
async fn test_step_if_condition_is_decided_on_the_first_attempt() {
    let checks = Arc::new(AtomicU32::new(0));
    let attempts = Arc::new(AtomicU32::new(0));
    let check_counter = checks.clone();
    let attempt_counter = attempts.clone();
    let flaky = probe("flaky", Some(StepSignature::new()), move |_ctx| {
        let attempt_counter = attempt_counter.clone();
        Box::pin(async move {
            if attempt_counter.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(TaskStepStatusErr::error("first attempt fails"))
            } else {
                Ok(TaskStepStatusOk::Success)
            }
        })
    });
    let task = run_direct(
        TaskBuilder::new(Utc)
            .retry(RetryPolicy::fixed(2, Duration::ZERO))
            // True only on the first check.
            .step_if(
                move |_ctx| check_counter.fetch_add(1, Ordering::SeqCst) == 0,
                flaky,
            ),
    )
    .await;
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert_eq!(task.step_states[0].status, StepStatus::Succeeded);
    assert_eq!(task.step_states[0].attempts, 2);
}

// ---------------------------------------------------------------------------------------
// Step and run timing
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn test_step_states_record_timing() {
    let task = run_direct(
        TaskBuilder::new(Utc)
            .add_step("slow", |_ctx| async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(TaskStepStatusOk::Success)
            })
            .add_step("fails", |_ctx| async { Err(TaskStepStatusErr::error("x")) })
            .add_step("skipped", |_ctx| async { Ok(TaskStepStatusOk::Success) }),
    )
    .await;
    let slow = &task.step_states[0];
    assert!(slow.duration().unwrap() >= Duration::from_millis(50));
    assert!(slow.started_at.unwrap() <= slow.finished_at.unwrap());
    assert!(task.step_states[1].duration().is_some());
    let skipped = &task.step_states[2];
    assert_eq!(skipped.status, StepStatus::Skipped);
    assert!(skipped.started_at.is_none() && skipped.duration().is_none());
    let record = task.last_run.unwrap();
    assert!(record.duration().unwrap() >= Duration::from_millis(50));
}

#[tokio::test]
async fn test_scheduled_run_records_slot_and_trigger_in_events() {
    let scheduler = Scheduler::with_timezone(Utc).add_task(
        TaskBuilder::new(Utc)
            .every_seconds(1)
            .name("tick")
            .add_step("noop", |_ctx| async { Ok(TaskStepStatusOk::Success) })
            .build(),
    );
    let (handle, mut events, runner) = start(scheduler).await;
    let (trigger, slot) = wait_for(&mut events, |e| match e {
        SchedulerEvent::RunStarted {
            trigger,
            scheduled_for,
            ..
        } => Some((trigger, scheduled_for)),
        _ => None,
    })
    .await;
    assert_eq!(trigger, RunTrigger::Scheduled);
    assert!(slot.is_some());
    let report = wait_for(&mut events, run_finished).await;
    assert_eq!(report.record.scheduled_for, slot);
    assert!(report.record.delay().unwrap() < Duration::from_secs(1));
    stop(handle, runner).await;
}

// ---------------------------------------------------------------------------------------
// Type-erased run values
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn test_erased_values_move_between_runs_and_share_the_value() {
    // Run one: produce `Rows` and take it out type-erased.
    let first = TestRun::new().run_step(load_rows()).await.unwrap();
    let rows = first.erased_value(&TypeRef::of::<Rows>()).unwrap();
    assert_eq!(rows.type_ref().name(), std::any::type_name::<Rows>());
    assert!(format!("{rows:?}").contains("Rows"));
    assert!(first.erased_value(&TypeRef::of::<Total>()).is_none());

    // Run two: seed it without naming the type; a typed step reads it, the start-up
    // check counts it as provided, and a change made in run two is visible through the
    // handle from run one.
    let changer = probe(
        "change",
        Some(StepSignature::new().modifies::<Rows>()),
        |ctx| {
            Box::pin(async move {
                let rows = ctx.erased_value(&TypeRef::of::<Rows>()).unwrap();
                ctx.set_erased_value(rows.clone());
                Ok(TaskStepStatusOk::Success)
            })
        },
    );
    let second = TestRun::new()
        .erased_value(rows.clone())
        .run_pipeline(
            Pipeline::new()
                .step(changer)
                .add_step("double", |ctx| async move {
                    let slot = ctx.values().slot::<Rows>().unwrap();
                    slot.write().await.0.iter_mut().for_each(|v| *v *= 2);
                    Ok(TaskStepStatusOk::Success)
                }),
        )
        .await
        .unwrap();
    assert!(second.is_success());
    assert_eq!(rows.with(|r: &Rows| r.0.clone()), Some(vec![2, 4, 6]));
}

#[test]
fn test_run_value_with_wrong_type_or_while_changed() {
    let value = RunValue::new(Total(3));
    assert_eq!(value.with(|t: &Total| t.0), Some(3));
    assert_eq!(value.with(|r: &Rows| r.0.len()), None);
    let values = crate::step::RunValues::default();
    values.insert_erased(value.clone());
    let slot = values.slot::<Total>().unwrap();
    let _guard = slot.try_write().unwrap();
    assert_eq!(
        value.with(|t: &Total| t.0),
        None,
        "a value being changed is not readable"
    );
}

#[test]
fn test_zero_idle_wait_is_clamped() {
    let scheduler = TaskScheduler::new(0, Utc);
    assert_eq!(scheduler.sleep, 1);
}

// ---------------------------------------------------------------------------------------
// tasklet::testing
// ---------------------------------------------------------------------------------------

struct Rate(u32);

fn price() -> impl Step {
    probe(
        "price",
        Some(
            StepSignature::new()
                .reads::<Rows>()
                .uses::<Rate>()
                .writes::<Total>(),
        ),
        |ctx| {
            Box::pin(async move {
                let rate = ctx.resource::<Rate>().unwrap();
                let sum: u32 = ctx.with_value(|rows: &Rows| rows.0.iter().sum()).unwrap();
                ctx.set_value(Total(sum * rate.0));
                Ok(TaskStepStatusOk::Success)
            })
        },
    )
}

#[tokio::test]
async fn test_testing_runs_a_step_with_values_and_resources() {
    let report = TestRun::new()
        .resource(Rate(10))
        .value(Rows(vec![1, 2]))
        .run_step(price())
        .await
        .unwrap();
    assert!(report.is_success());
    assert_eq!(report.value::<Total>(), Some(Total(30)));
    assert_eq!(report.with_value(|rows: &Rows| rows.0.len()), Some(2));
    assert_eq!(report.steps().len(), 1);
    assert!(report.error().is_none());
    assert!(format!("{report:?}").contains("TestReport"));
}

#[tokio::test]
async fn test_testing_checks_inputs_and_resources() {
    let missing_input = TestRun::new().resource(Rate(1)).run_step(price()).await;
    assert!(matches!(
        missing_input,
        Err(TaskError::MissingStepInput { .. })
    ));
    let missing_resource = TestRun::new().value(Rows(vec![])).run_step(price()).await;
    assert!(matches!(
        missing_resource,
        Err(TaskError::MissingResource { .. })
    ));
}

#[tokio::test]
async fn test_testing_reports_failures() {
    let report = TestRun::new()
        .run_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .add_step("fails", |_ctx| async {
                    Err(TaskStepStatusErr::error("broken"))
                })
                .build()
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(report.outcome(), RunOutcome::Failed);
    assert!(!report.is_success());
    assert_eq!(report.error(), Some("broken"));
    assert_eq!(report.report().record.failed_step, Some(0));
    assert!(report.step("missing").is_none());
}

#[tokio::test(start_paused = true)]
async fn test_testing_on_a_paused_clock() {
    let attempts = Arc::new(AtomicU32::new(0));
    let counter = attempts.clone();
    let report = TestRun::new()
        .run_pipeline(
            Pipeline::new()
                .retry(RetryPolicy::fixed(2, Duration::from_secs(3600)))
                .add_step("flaky", move |_ctx| {
                    let counter = counter.clone();
                    async move {
                        if counter.fetch_add(1, Ordering::SeqCst) < 2 {
                            Err(TaskStepStatusErr::error("not yet"))
                        } else {
                            Ok(TaskStepStatusOk::Success)
                        }
                    }
                }),
        )
        .await
        .unwrap();
    assert!(report.is_success());
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

// ---------------------------------------------------------------------------------------
// The attribute macros
// ---------------------------------------------------------------------------------------

#[cfg(feature = "macros")]
mod macros {
    use super::*;
    use crate::StepResult;

    #[crate::step]
    async fn produce() -> StepResult<Rows> {
        Ok(Rows(vec![4, 5, 6]))
    }

    #[crate::step]
    async fn sum(rows: &Rows) -> StepResult<Total> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(Total(rows.0.iter().sum()))
    }

    #[crate::step]
    async fn count(rows: &Rows) -> StepResult<usize> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(rows.0.len())
    }

    #[crate::step]
    async fn double(rows: &mut Rows) {
        for value in rows.0.iter_mut() {
            *value *= 2;
        }
    }

    #[crate::step]
    async fn reject() -> StepResult {
        Err(StepError::permanent("rejected"))
    }

    /// tasklet reached through another path, as a crate re-exporting it would.
    pub mod vendored {
        pub use crate as tasklet;
    }

    #[crate::step(crate = "crate::engine_tests::macros::vendored::tasklet")]
    async fn through_reexport(rows: &Rows) -> StepResult<Total> {
        Ok(Total(rows.0.len() as u32))
    }

    #[crate::task(
        every_minutes = 5,
        crate = "crate::engine_tests::macros::vendored::tasklet"
    )]
    fn reexported_task() -> Pipeline {
        Pipeline::new().step(produce).step(through_reexport)
    }

    #[tokio::test]
    async fn test_crate_path_argument() {
        let report = TestRun::new().run(reexported_task).await.unwrap();
        assert_eq!(report.value::<Total>(), Some(Total(3)));
    }

    #[crate::task(once, parallel, name = "report")]
    fn report_task() -> Pipeline {
        Pipeline::new().step(produce).step(sum).step(count)
    }

    #[test]
    fn test_mut_argument_declares_modifies() {
        let signature = double.signature().unwrap();
        assert_eq!(signature.modified().len(), 1);
        assert_eq!(signature.inputs().len(), 1);
        assert!(sum.signature().unwrap().modified().is_empty());
    }

    #[tokio::test]
    async fn test_two_steps_borrow_the_same_value_at_once() {
        let started = std::time::Instant::now();
        let report = TestRun::new().run(report_task).await.unwrap();
        assert!(report.is_success(), "{:?}", report.error());
        assert_eq!(report.value::<Total>(), Some(Total(15)));
        assert_eq!(report.value::<usize>(), Some(3));
        // Both 100 ms steps ran at the same time.
        assert!(started.elapsed() < Duration::from_millis(190));
    }

    #[tokio::test]
    async fn test_task_attribute_once_and_parallel() {
        let task = crate::IntoTask::into_task(report_task, Utc).unwrap();
        assert!(matches!(task.timing, crate::task::Timing::Once));
        assert!(task.parallel);
        assert_eq!(task.name.as_deref(), Some("report"));
    }

    #[tokio::test]
    async fn test_mut_step_changes_the_value() {
        let report = TestRun::new()
            .run_pipeline(
                Pipeline::new()
                    .parallel()
                    .step(produce)
                    .step(double)
                    .step(sum),
            )
            .await
            .unwrap();
        assert_eq!(report.value::<Total>(), Some(Total(30)));
    }

    #[tokio::test]
    async fn test_missing_input_is_permanent() {
        let task = TaskBuilder::new(Utc)
            .every(NEVER)
            .retry(RetryPolicy::fixed(3, Duration::ZERO))
            .step(sum)
            .build()
            .unwrap();
        // Skip the start-up check to reach the run-time failure.
        let mut task = task;
        task.init();
        task.run_task(0).await.unwrap();
        assert_eq!(task.step_states[0].attempts, 1);
        assert!(task.step_states[0]
            .error
            .as_deref()
            .unwrap()
            .contains("missing input"));
    }

    #[tokio::test]
    async fn test_step_error_permanent_from_a_step() {
        let report = TestRun::new()
            .run_pipeline(
                Pipeline::new()
                    .retry(RetryPolicy::fixed(3, Duration::ZERO))
                    .step(reject),
            )
            .await
            .unwrap();
        assert_eq!(report.steps()[0].attempts, 1);
        assert_eq!(report.error(), Some("rejected"));
    }
}

// ---------------------------------------------------------------------------------------
// tracing
// ---------------------------------------------------------------------------------------

#[cfg(feature = "tracing")]
mod tracing_spans {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    /// Records the names of the spans created and the messages of the events.
    #[derive(Clone, Default)]
    struct Capture {
        spans: Arc<Mutex<Vec<String>>>,
        events: Arc<Mutex<Vec<String>>>,
        next: Arc<AtomicU64>,
    }

    struct Message(String);

    impl tracing::field::Visit for Message {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
    }

    impl Subscriber for Capture {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, span: &Attributes<'_>) -> Id {
            self.spans
                .lock()
                .unwrap()
                .push(span.metadata().name().to_string());
            Id::from_u64(self.next.fetch_add(1, Ordering::SeqCst) + 1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut message = Message(String::new());
            event.record(&mut message);
            self.events.lock().unwrap().push(message.0);
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_runs_and_steps_get_spans() {
        let capture = Capture::default();
        let _guard = tracing::subscriber::set_default(capture.clone());
        run_direct(
            TaskBuilder::new(Utc)
                .add_step("a", |_ctx| async { Ok(TaskStepStatusOk::Success) })
                .add_step("b", |_ctx| async { Ok(TaskStepStatusOk::Success) }),
        )
        .await;
        let spans = capture.spans.lock().unwrap().clone();
        assert_eq!(spans, vec!["tasklet.run", "tasklet.step", "tasklet.step"]);
        let events = capture.events.lock().unwrap().clone();
        assert_eq!(
            events.iter().filter(|e| *e == "step finished").count(),
            2,
            "{events:?}"
        );
        assert!(events.iter().any(|e| e == "run finished"));
    }
}

// ---------------------------------------------------------------------------------------
// metrics
// ---------------------------------------------------------------------------------------

#[cfg(feature = "metrics")]
mod metric_values {
    use super::*;
    use metrics::{
        Counter, CounterFn, Gauge, GaugeFn, Histogram, HistogramFn, Key, KeyName, Metadata,
        Recorder, SharedString, Unit,
    };

    /// Records every metric update as "name{labels} value".
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<String>>>);

    struct Handle {
        key: String,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Handle {
        fn push(&self, value: impl std::fmt::Display) {
            self.log
                .lock()
                .unwrap()
                .push(format!("{} {}", self.key, value));
        }
    }

    impl CounterFn for Handle {
        fn increment(&self, value: u64) {
            self.push(value)
        }
        fn absolute(&self, value: u64) {
            self.push(value)
        }
    }

    impl GaugeFn for Handle {
        fn increment(&self, value: f64) {
            self.push(value)
        }
        fn decrement(&self, value: f64) {
            self.push(-value)
        }
        fn set(&self, value: f64) {
            self.push(value)
        }
    }

    impl HistogramFn for Handle {
        fn record(&self, value: f64) {
            self.push(if value >= 0.0 { "observed" } else { "negative" })
        }
    }

    impl Capture {
        fn handle(&self, key: &Key) -> Arc<Handle> {
            let labels: Vec<String> = key
                .labels()
                .map(|l| format!("{}={}", l.key(), l.value()))
                .collect();
            Arc::new(Handle {
                key: format!("{}{{{}}}", key.name(), labels.join(",")),
                log: self.0.clone(),
            })
        }
    }

    impl Recorder for Capture {
        fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
            Counter::from_arc(self.handle(key))
        }
        fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
            Gauge::from_arc(self.handle(key))
        }
        fn register_histogram(&self, key: &Key, _: &Metadata<'_>) -> Histogram {
            Histogram::from_arc(self.handle(key))
        }
    }

    /// A run dropped before it finished (its driver aborted) leaves the in-progress
    /// gauge. (Review finding.)
    #[test]
    fn test_aborted_run_leaves_the_in_progress_gauge() {
        let capture = Capture::default();
        metrics::with_local_recorder(&capture, || {
            let telemetry =
                crate::telemetry::RunTelemetry::start(7, None, 0, &crate::task::RunInfo::default());
            drop(telemetry);
        });
        let log = capture.0.lock().unwrap().clone();
        assert_eq!(
            log,
            vec![
                "tasklet_runs_in_progress{task=7} 1".to_string(),
                "tasklet_runs_in_progress{task=7} -1".to_string(),
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_runs_and_steps_are_measured() {
        let capture = Capture::default();
        let _guard = metrics::set_default_local_recorder(&capture);
        run_direct(
            TaskBuilder::new(Utc)
                .name("measured")
                .add_step("ok", |_ctx| async { Ok(TaskStepStatusOk::Success) })
                .add_step("bad", |_ctx| async {
                    Err(TaskStepStatusErr::permanent("x"))
                }),
        )
        .await;
        let log = capture.0.lock().unwrap().clone();
        let expected = [
            "tasklet_runs_in_progress{task=measured} 1",
            "tasklet_step_attempts_total{task=measured,step=ok} 1",
            "tasklet_steps_total{task=measured,step=ok,status=Succeeded} 1",
            "tasklet_step_duration_seconds{task=measured,step=ok,status=Succeeded} observed",
            "tasklet_steps_total{task=measured,step=bad,status=Failed} 1",
            "tasklet_runs_in_progress{task=measured} -1",
            "tasklet_runs_total{task=measured,outcome=Failed} 1",
            "tasklet_run_duration_seconds{task=measured,outcome=Failed} observed",
        ];
        for line in expected {
            assert!(
                log.iter().any(|l| l == line),
                "missing `{line}` in {log:#?}"
            );
        }
    }
}
