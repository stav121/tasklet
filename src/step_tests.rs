//! Tests for typed steps, pipelines, resources and the `Scheduler` front end.
//!
//! Steps are written by hand (implementing [`Step`]) in the tests that must run without
//! the `macros` feature, and with `#[tasklet::step]` in the `macros` module.

use crate::step::{Step, StepConfig, StepSignature};
use crate::task::{StepFuture, TaskStepStatusErr, TaskStepStatusOk};
use crate::{
    Pipeline, RetryPolicy, RunOutcome, RunReport, Scheduler, SchedulerEvent, StepStatus, Task,
    TaskBuilder, TaskContext, TaskError, TaskScheduler,
};
use chrono::Utc;
use std::borrow::Cow;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A schedule that never comes due during a test; runs are started with a trigger.
const NEVER: &str = "0 0 0 1 1 * 2099";

/// Build, initialize and run a task once, outside a scheduler.
async fn run_once(builder: TaskBuilder<Utc>) -> Task<Utc> {
    let mut task = builder.every(NEVER).build().unwrap();
    task.init();
    // `init` schedules the task; `run_task` only runs a scheduled task.
    task.run_task(0).await.unwrap();
    task
}

/// A hand-written step with a signature, built from a closure.
struct ManualStep<F> {
    name: &'static str,
    signature: StepSignature,
    config: StepConfig,
    body: F,
}

impl<F> Step for ManualStep<F>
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
        Some(self.signature.clone())
    }

    fn config(&self) -> StepConfig {
        self.config.clone()
    }
}

fn manual<F>(name: &'static str, signature: StepSignature, body: F) -> ManualStep<F>
where
    F: FnMut(TaskContext) -> StepFuture + Send + 'static,
{
    ManualStep {
        name,
        signature,
        config: StepConfig::new(),
        body,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Number(u32);

fn produce(value: u32) -> impl Step {
    manual(
        "produce",
        StepSignature::new().writes::<Number>(),
        move |ctx| {
            Box::pin(async move {
                ctx.set_value(Number(value));
                Ok(TaskStepStatusOk::Success)
            })
        },
    )
}

fn consume(seen: Arc<AtomicU32>) -> impl Step {
    manual(
        "consume",
        StepSignature::new().reads::<Number>(),
        move |ctx| {
            let seen = seen.clone();
            Box::pin(async move {
                let value = ctx.value::<Number>().map(|n| n.0).unwrap_or(0);
                seen.store(value, Ordering::SeqCst);
                Ok(TaskStepStatusOk::Success)
            })
        },
    )
}

fn failing(name: &'static str, fatal: bool) -> impl Step {
    manual(name, StepSignature::new(), move |_ctx| {
        Box::pin(async move {
            if fatal {
                Err(TaskStepStatusErr::error_delete("fatal"))
            } else {
                Err(TaskStepStatusErr::error("broken"))
            }
        })
    })
}

#[tokio::test]
async fn test_typed_value_flows_between_steps() {
    let seen = Arc::new(AtomicU32::new(0));
    let task = run_once(
        TaskBuilder::new(Utc)
            .step(produce(42))
            .step(consume(seen.clone())),
    )
    .await;
    assert_eq!(seen.load(Ordering::SeqCst), 42);
    assert_eq!(task.step_states[0].description.as_deref(), Some("produce"));
    assert_eq!(
        task.last_run.as_ref().unwrap().outcome,
        Some(RunOutcome::Success)
    );
}

#[tokio::test]
async fn test_values_do_not_leak_into_the_next_run() {
    let seen = Arc::new(AtomicU32::new(7));
    let flag = Arc::new(AtomicU32::new(0));
    let first_run = flag.clone();
    let mut task = TaskBuilder::new(Utc)
        .every(NEVER)
        .add_step("produce on the first run only", move |ctx| {
            let first_run = first_run.clone();
            async move {
                if first_run.fetch_add(1, Ordering::SeqCst) == 0 {
                    ctx.set_value(Number(1));
                }
                Ok(TaskStepStatusOk::Success)
            }
        })
        .step(consume(seen.clone()))
        .build()
        .unwrap();
    task.init();
    task.run_task(0).await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    task.status = crate::Status::Scheduled;
    task.run_task(1).await.unwrap();
    // The second run starts with an empty value store.
    assert_eq!(seen.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_step_if_skips_and_continues() {
    let seen = Arc::new(AtomicU32::new(0));
    let task = run_once(
        TaskBuilder::new(Utc)
            .step(produce(5))
            .step_if(
                |ctx| ctx.with_value(|n: &Number| n.0 > 10).unwrap_or(false),
                failing("only for big numbers", false),
            )
            .step(consume(seen.clone())),
    )
    .await;
    assert_eq!(task.step_states[1].status, StepStatus::Skipped);
    assert_eq!(task.step_states[1].attempts, 1);
    assert_eq!(task.step_states[2].status, StepStatus::Succeeded);
    assert_eq!(seen.load(Ordering::SeqCst), 5);
    assert_eq!(
        task.last_run.as_ref().unwrap().outcome,
        Some(RunOutcome::Success)
    );
}

#[tokio::test]
async fn test_step_if_runs_when_condition_holds() {
    let task = run_once(TaskBuilder::new(Utc).step(produce(50)).step_if(
        |ctx| ctx.with_value(|n: &Number| n.0 > 10).unwrap_or(false),
        failing("only for big numbers", false),
    ))
    .await;
    assert_eq!(task.step_states[1].status, StepStatus::Failed);
    assert_eq!(
        task.last_run.as_ref().unwrap().outcome,
        Some(RunOutcome::Failed)
    );
}

#[tokio::test]
async fn test_optional_failure_continues_with_had_errors() {
    let seen = Arc::new(AtomicU32::new(0));
    let task = run_once(
        TaskBuilder::new(Utc)
            .retry(RetryPolicy::fixed(2, Duration::ZERO))
            .step(produce(9))
            .optional(failing("notify", false))
            .step(consume(seen.clone())),
    )
    .await;
    // The optional step is retried like any other before it is given up.
    assert_eq!(task.step_states[1].attempts, 3);
    assert_eq!(task.step_states[1].status, StepStatus::HadErrors);
    assert_eq!(task.step_states[1].error.as_deref(), Some("broken"));
    assert_eq!(task.step_states[2].status, StepStatus::Succeeded);
    assert_eq!(seen.load(Ordering::SeqCst), 9);
    let record = task.last_run.as_ref().unwrap();
    assert_eq!(record.outcome, Some(RunOutcome::HadErrors));
    assert_eq!(record.failed_step, None);
}

#[tokio::test]
async fn test_optional_fatal_error_still_removes_the_task() {
    let task = run_once(TaskBuilder::new(Utc).optional(failing("fatal", true))).await;
    assert_eq!(task.step_states[0].status, StepStatus::Failed);
    assert_eq!(
        task.last_run.as_ref().unwrap().outcome,
        Some(RunOutcome::ForceRemoved)
    );
}

#[tokio::test]
async fn test_step_retry_overrides_task_retry() {
    let attempts = Arc::new(AtomicU32::new(0));
    let counter = attempts.clone();
    let mut step = manual("flaky", StepSignature::new(), move |_ctx| {
        let counter = counter.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(TaskStepStatusErr::error("no"))
        })
    });
    step.config = StepConfig::new().retry(RetryPolicy::fixed(4, Duration::ZERO));
    let task = run_once(
        TaskBuilder::new(Utc)
            .retry(RetryPolicy::fixed(1, Duration::ZERO))
            .step(step),
    )
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 5);
    assert_eq!(task.step_states[0].attempts, 5);
}

#[tokio::test]
async fn test_step_timeout_overrides_task_timeout() {
    let mut step = manual("slow", StepSignature::new(), |_ctx| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(TaskStepStatusOk::Success)
        })
    });
    step.config = StepConfig::new().timeout(Duration::from_millis(20));
    let task = run_once(
        TaskBuilder::new(Utc)
            .timeout(Duration::from_secs(10))
            .step(step),
    )
    .await;
    assert_eq!(task.step_states[0].status, StepStatus::Failed);
    assert!(task.step_states[0]
        .error
        .as_deref()
        .unwrap()
        .starts_with("timed out"));
}

#[tokio::test]
async fn test_add_task_rejects_missing_input() {
    let mut scheduler = TaskScheduler::default(Utc);
    let result = scheduler.add_task(
        TaskBuilder::new(Utc)
            .every(NEVER)
            .name("orphan")
            .step(consume(Arc::default()))
            .build(),
    );
    match result {
        Err(TaskError::MissingStepInput { task, step, input }) => {
            assert_eq!(task, "orphan");
            assert_eq!(step, "consume");
            assert!(input.ends_with("Number"));
        }
        Err(other) => panic!("expected MissingStepInput, got {other:?}"),
        Ok(_) => panic!("expected MissingStepInput, got Ok"),
    }
}

#[tokio::test]
async fn test_closure_step_disables_the_input_check() {
    // A closure may write anything, so a later typed input is not reported.
    let mut scheduler = TaskScheduler::default(Utc);
    let result = scheduler.add_task(
        TaskBuilder::new(Utc)
            .every(NEVER)
            .add_step("writes a Number", |ctx| async move {
                ctx.set_value(Number(1));
                Ok(TaskStepStatusOk::Success)
            })
            .step(consume(Arc::default()))
            .build(),
    );
    assert!(result.is_ok());
    scheduler.run_until(async {}).await;
}

#[tokio::test]
async fn test_missing_input_at_runtime_fails_the_step() {
    let task = run_once(
        TaskBuilder::new(Utc)
            .step_if(|_ctx| false, produce(1))
            .add_step("reads Number", |ctx| async move {
                crate::__private::input::<Number>(&ctx)?;
                Ok(TaskStepStatusOk::Success)
            }),
    )
    .await;
    let error = task.step_states[1].error.clone().unwrap();
    assert!(error.starts_with("missing input"), "{error}");
}

#[test]
fn test_task_error_converts_to_io_error() {
    let error: std::io::Error = TaskError::DuplicateTaskName("a".into()).into();
    assert_eq!(error.kind(), std::io::ErrorKind::Other);
    assert!(error.to_string().contains("'a'"));
}

/// Start `scheduler`, trigger the task `name` once and return the run's report.
async fn trigger_once(scheduler: Scheduler<Utc>, name: &str) -> RunReport {
    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());
    loop {
        match events.recv().await.unwrap() {
            SchedulerEvent::SchedulerStarted => break,
            _ => continue,
        }
    }
    assert!(handle.trigger_name(name));
    let report = loop {
        if let SchedulerEvent::RunFinished { report } = events.recv().await.unwrap() {
            break report;
        }
    };
    handle.shutdown();
    runner.await.unwrap().unwrap();
    report
}

struct Greeting(&'static str);

fn uses_greeting(seen: Arc<std::sync::Mutex<String>>) -> impl Step {
    manual(
        "greet",
        StepSignature::new().uses::<Greeting>(),
        move |ctx| {
            let seen = seen.clone();
            Box::pin(async move {
                let greeting = crate::__private::resource::<Greeting>(&ctx)?;
                *seen.lock().unwrap() = greeting.0.to_string();
                Ok(TaskStepStatusOk::Success)
            })
        },
    )
}

#[tokio::test]
async fn test_scheduler_hands_resources_to_steps() {
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let scheduler = Scheduler::with_timezone(Utc)
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("greeter")
                .step(uses_greeting(seen.clone()))
                .build(),
        )
        // Registered after the task was added: resources are checked when `run` starts.
        .resource(Greeting("hello"));
    let report = trigger_once(scheduler, "greeter").await;
    assert_eq!(report.record.outcome, Some(RunOutcome::Success));
    assert_eq!(*seen.lock().unwrap(), "hello");
}

#[tokio::test]
async fn test_scheduler_rejects_missing_resource() {
    let result = Scheduler::with_timezone(Utc)
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("greeter")
                .step(uses_greeting(Arc::default()))
                .build(),
        )
        .run()
        .await;
    match result {
        Err(TaskError::MissingResource { task, resource, .. }) => {
            assert_eq!(task, "greeter");
            assert!(resource.ends_with("Greeting"));
        }
        other => panic!("expected MissingResource, got {other:?}"),
    }
}

#[tokio::test]
async fn test_scheduler_reports_build_and_registration_errors() {
    let invalid = Scheduler::with_timezone(Utc)
        .add_task(TaskBuilder::new(Utc).every("not cron").build())
        .run()
        .await;
    assert!(matches!(invalid, Err(TaskError::InvalidCronExpression(_))));

    let task = || {
        TaskBuilder::new(Utc)
            .every(NEVER)
            .name("twin")
            .add_step("noop", |_ctx| async { Ok(TaskStepStatusOk::Success) })
            .build()
    };
    let scheduler = Scheduler::with_timezone(Utc)
        .add_task(task())
        .add_task(task());
    let handle = scheduler.handle();
    let duplicate = scheduler.run().await;
    assert!(matches!(duplicate, Err(TaskError::DuplicateTaskName(_))));
    // The first task was registered before the error and is stopped again.
    assert_eq!(handle.task_count(), 0);

    let unknown_pool = Scheduler::with_timezone(Utc)
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .pool("db")
                .add_step("noop", |_ctx| async { Ok(TaskStepStatusOk::Success) })
                .build(),
        )
        .run()
        .await;
    assert!(matches!(unknown_pool, Err(TaskError::UnknownPool(_))));
}

#[tokio::test]
async fn test_scheduler_settings_apply() {
    let scheduler = Scheduler::with_timezone(Utc)
        .pool("db", 1)
        .max_concurrent_runs(2)
        .grace_period(Duration::from_millis(10))
        .add_task(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("pooled")
                .pool("db")
                .add_step("noop", |_ctx| async { Ok(TaskStepStatusOk::Success) })
                .build(),
        );
    let _spawner = scheduler.spawner();
    let report = trigger_once(scheduler, "pooled").await;
    assert_eq!(report.record.outcome, Some(RunOutcome::Success));
}

#[tokio::test]
async fn test_pipeline_settings_override_builder() {
    let task = TaskBuilder::new(Utc)
        .every(NEVER)
        .description("builder")
        .repeat(10)
        .pipeline(
            Pipeline::new()
                .description("pipeline")
                .repeat(2)
                .timeout(Duration::from_secs(3))
                .retry(RetryPolicy::fixed(1, Duration::ZERO))
                .overlap(crate::OverlapPolicy::Queue)
                .missed_runs(crate::MissedRunPolicy::Skip {
                    grace: Duration::from_secs(5),
                })
                .history_limit(3)
                .blackboard(crate::Blackboard::new())
                .on_success(|_report| async {})
                .on_failure(|_report| async {})
                .on_finish(|_report| async {})
                .step(produce(1))
                .optional(failing("x", false))
                .step_if(|_ctx| true, consume(Arc::default())),
        )
        .build()
        .unwrap();
    assert_eq!(task.description, "pipeline");
    assert_eq!(task.repeats, Some(2));
    assert_eq!(task.timeout, Some(Duration::from_secs(3)));
    assert!(task.retry_policy.is_some());
    assert_eq!(task.overlap, crate::OverlapPolicy::Queue);
    assert_eq!(task.history_limit, 3);
    assert!(task.on_success.is_some() && task.on_failure.is_some() && task.on_finish.is_some());
    assert_eq!(task.steps.len(), 3);
    assert!(task.steps[1].optional);
}

#[tokio::test]
async fn test_pipeline_leaves_unset_settings_alone() {
    let task = TaskBuilder::new(Utc)
        .every(NEVER)
        .description("builder")
        .repeat(10)
        .pool("p")
        .pipeline(Pipeline::new().add_step("s", |_ctx| async { Ok(TaskStepStatusOk::Success) }))
        .build()
        .unwrap();
    assert_eq!(task.description, "builder");
    assert_eq!(task.repeats, Some(10));
    assert_eq!(task.pool.as_deref(), Some("p"));
}

/// A hand-written step that does not declare a signature.
struct Undeclared;

impl Step for Undeclared {
    fn name(&self) -> Cow<'static, str> {
        "undeclared".into()
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        Box::pin(async move {
            ctx.set_value(Number(3));
            Ok(TaskStepStatusOk::Success)
        })
    }
}

#[tokio::test]
async fn test_step_without_signature_is_not_checked() {
    // Like a closure, a step without a signature may write anything, so the typed step
    // after it is accepted.
    let mut scheduler = TaskScheduler::default(Utc);
    let seen = Arc::new(AtomicU32::new(0));
    let result = scheduler.add_task(
        TaskBuilder::new(Utc)
            .every(NEVER)
            .step(Undeclared)
            .step(consume(seen.clone()))
            .build(),
    );
    assert!(result.is_ok());
    scheduler.run_until(async {}).await;

    let task = run_once(
        TaskBuilder::new(Utc)
            .step(Undeclared)
            .step(consume(seen.clone())),
    )
    .await;
    assert_eq!(task.step_states[1].status, StepStatus::Succeeded);
    assert_eq!(seen.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn test_scheduler_error_starts_nothing() {
    let task = || {
        TaskBuilder::new(Utc)
            .every(NEVER)
            .name("twin")
            .add_step("noop", |_ctx| async { Ok(TaskStepStatusOk::Success) })
            .build()
    };
    let scheduler = Scheduler::with_timezone(Utc)
        .add_task(task())
        .add_task(task());
    let mut events = scheduler.handle().subscribe();
    let result = scheduler.run().await;
    assert!(matches!(result, Err(TaskError::DuplicateTaskName(_))));
    // No task was registered and the scheduler never started.
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            | Err(tokio::sync::broadcast::error::TryRecvError::Closed)
    ));
}

#[tokio::test]
async fn test_spawned_task_is_checked_against_resources() {
    let scheduler = Scheduler::with_timezone(Utc);
    let handle = scheduler.handle();
    let spawner = scheduler.spawner();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());
    loop {
        if let SchedulerEvent::SchedulerStarted = events.recv().await.unwrap() {
            break;
        }
    }
    let result = spawner
        .spawn_get_id(
            TaskBuilder::new(Utc)
                .every(NEVER)
                .name("late")
                .step(uses_greeting(Arc::default()))
                .build(),
        )
        .await;
    assert!(matches!(result, Err(TaskError::MissingResource { .. })));
    handle.shutdown();
    runner.await.unwrap().unwrap();
}

#[cfg(feature = "macros")]
mod macros {
    use super::{run_once, trigger_once, NEVER};
    use crate::prelude::*;
    use crate::{RunOutcome, StepStatus};
    use chrono::Utc;

    #[derive(Debug)]
    struct Conn {
        queries: u32,
    }

    #[derive(Debug, Clone, PartialEq)]
    struct Rows(Vec<u32>);

    struct Pool {
        label: &'static str,
    }

    #[crate::step]
    async fn open(pool: Shared<Pool>) -> StepResult<Conn> {
        assert_eq!(pool.label, "main");
        Ok(Conn { queries: 0 })
    }

    #[crate::step]
    async fn open_local() -> StepResult<Conn> {
        Ok(Conn { queries: 0 })
    }

    /// Reads rows; counts the query on the connection.
    #[crate::step(name = "fetch rows", timeout = "2s")]
    async fn fetch(conn: &mut Conn) -> StepResult<Rows> {
        conn.queries += 1;
        Ok(Rows(vec![1, 2, 3]))
    }

    #[crate::step]
    async fn check(conn: &Conn, rows: Rows, ctx: &Ctx) -> StepResult<u32> {
        assert_eq!(conn.queries, 1);
        assert_eq!(ctx.step_index(), 2);
        Ok(rows.0.iter().sum())
    }

    #[crate::step]
    async fn parse_number(ctx: TaskContext) -> Result<u32, TaskStepStatusErr> {
        let _ = ctx.run_id();
        Ok(7)
    }

    #[crate::step]
    async fn bad_parse() -> StepResult<u32> {
        let value: u32 = "not a number".parse()?;
        Ok(value)
    }

    #[crate::step]
    async fn give_up() -> StepResult {
        Err(StepError::fatal("config gone"))
    }

    #[crate::step]
    async fn nothing() {}

    #[crate::step(retry = RetryPolicy::fixed(3, Duration::ZERO))]
    async fn flaky(ctx: &Ctx) -> StepResult {
        if ctx.attempt() < 3 {
            return Err(StepError::msg("not yet"));
        }
        Ok(())
    }

    #[crate::step(timeout = Duration::from_millis(30))]
    async fn hold_conn_too_long(conn: &mut Conn, ctx: &Ctx) -> StepResult {
        conn.queries += 10;
        if ctx.attempt() == 1 {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        Ok(())
    }

    #[test]
    fn test_step_metadata() {
        assert_eq!(fetch.name(), "fetch rows");
        assert_eq!(open.name(), "open");
        assert_eq!(fetch.config().timeout_value(), Some(Duration::from_secs(2)));
        assert_eq!(
            hold_conn_too_long.config().timeout_value(),
            Some(Duration::from_millis(30))
        );
        assert!(flaky.config().retry_value().is_some());
        let signature = check.signature().unwrap();
        assert_eq!(signature.inputs().len(), 2);
        assert!(signature.output().unwrap().name().ends_with("u32"));
        assert_eq!(open.signature().unwrap().resources().len(), 1);
        assert_eq!(nothing.signature().unwrap().output(), None);
        assert_eq!(give_up.signature().unwrap().output(), None);
    }

    #[test]
    fn test_bindings_may_share_a_step_name() {
        // `rows` and `fetch` are steps in this module; local bindings with the same names
        // shadow them like any function. (`check` above also takes `rows: Rows`.)
        let rows = Rows(vec![1]);
        let fetch = rows.0.len();
        assert_eq!(fetch, 1);
        // The step itself is still usable by name where it is not shadowed.
        assert_eq!(self::fetch.name(), "fetch rows");
    }

    #[tokio::test]
    async fn test_macro_steps_borrow_and_clone_values() {
        let task = run_once(
            TaskBuilder::new(Utc)
                .step(open_local)
                .step(fetch)
                .step(check)
                .step(parse_number)
                .step(nothing),
        )
        .await;
        assert!(task
            .step_states
            .iter()
            .all(|s| s.status == StepStatus::Succeeded));
        assert_eq!(
            task.step_states[1].description.as_deref(),
            Some("fetch rows")
        );
    }

    #[tokio::test]
    async fn test_question_mark_and_fatal_errors() {
        let task = run_once(TaskBuilder::new(Utc).step(bad_parse)).await;
        assert!(task.step_states[0]
            .error
            .as_deref()
            .unwrap()
            .contains("invalid digit"));
        assert_eq!(
            task.last_run.as_ref().unwrap().outcome,
            Some(RunOutcome::Failed)
        );

        let task = run_once(TaskBuilder::new(Utc).step(give_up)).await;
        assert_eq!(
            task.last_run.as_ref().unwrap().outcome,
            Some(RunOutcome::ForceRemoved)
        );
    }

    #[tokio::test]
    async fn test_step_retry_attribute() {
        let task = run_once(TaskBuilder::new(Utc).step(flaky)).await;
        assert_eq!(task.step_states[0].status, StepStatus::Succeeded);
        assert_eq!(task.step_states[0].attempts, 3);
    }

    #[tokio::test]
    async fn test_borrowed_value_survives_a_timeout() {
        // The first attempt times out while holding `&mut Conn`; the retry must find the
        // connection again, with the change the first attempt made before it stalled.
        let task = run_once(
            TaskBuilder::new(Utc)
                .retry(RetryPolicy::fixed(1, Duration::ZERO))
                .step(open_local)
                .step(hold_conn_too_long)
                .add_step("inspect", |ctx| async move {
                    let queries = ctx.with_value(|c: &Conn| c.queries).unwrap();
                    assert_eq!(queries, 20);
                    Ok(TaskStepStatusOk::Success)
                }),
        )
        .await;
        assert_eq!(task.step_states[1].attempts, 2);
        assert_eq!(task.step_states[2].status, StepStatus::Succeeded);
    }

    /// Exports rows.
    #[crate::task("0 0 0 1 1 * 2099")]
    fn export() -> Pipeline {
        Pipeline::new().step(open).step(fetch).step(check)
    }

    #[crate::task(daily_at = "02:30", name = "nightly", description = "Nightly run")]
    fn nightly_job() -> Pipeline {
        Pipeline::new().step(nothing)
    }

    #[crate::task(every_minutes = 5)]
    fn five() -> Pipeline {
        Pipeline::new()
            .step(nothing)
            .description("from the pipeline")
    }

    #[crate::task(cron = "0 0 0 1 1 * 2099")]
    fn broken_chain() -> Pipeline {
        Pipeline::new().step(check)
    }

    #[test]
    fn test_task_attribute_builds_tasks() {
        let task = export.into_task(Utc).unwrap();
        assert_eq!(task.name.as_deref(), Some("export"));
        assert_eq!(task.description, "export");
        assert_eq!(task.steps.len(), 3);

        let task = nightly_job.into_task(Utc).unwrap();
        assert_eq!(task.name.as_deref(), Some("nightly"));
        assert_eq!(task.description, "Nightly run");
        let next = task.schedule.upcoming(Utc).next().unwrap();
        assert_eq!(next.format("%H:%M:%S").to_string(), "02:30:00");

        let task = five.into_task(Utc).unwrap();
        assert_eq!(task.description, "from the pipeline");
    }

    #[tokio::test]
    async fn test_scheduler_runs_macro_tasks() {
        let scheduler = Scheduler::with_timezone(Utc)
            .add(export)
            .resource(Pool { label: "main" });
        let report = trigger_once(scheduler, "export").await;
        assert_eq!(report.record.outcome, Some(RunOutcome::Success));
        assert_eq!(report.steps.len(), 3);
    }

    #[tokio::test]
    async fn test_scheduler_rejects_broken_chain() {
        let result = Scheduler::with_timezone(Utc).add(broken_chain).run().await;
        assert!(matches!(result, Err(TaskError::MissingStepInput { .. })));
    }

    type RowsAlias = Rows;

    /// Takes the same type twice under two spellings, which the macro cannot see.
    #[crate::step]
    async fn borrow_twice(first: &Rows, second: &mut RowsAlias) {
        let _ = (first, second);
    }

    #[crate::step]
    async fn rows() -> StepResult<Rows> {
        Ok(Rows(vec![1]))
    }

    #[tokio::test]
    async fn test_borrowing_a_value_twice_fails_instead_of_hanging() {
        let task = run_once(TaskBuilder::new(Utc).step(rows).step(borrow_twice)).await;
        assert_eq!(task.step_states[1].status, StepStatus::Failed);
        let error = task.step_states[1].error.clone().unwrap();
        assert!(error.contains("borrowed twice"), "{error}");
    }

    macro_rules! resource_step {
        ($name:ident, $ty:ty) => {
            #[crate::step]
            async fn $name(pool: Shared<$ty>) -> StepResult<u32> {
                Ok(pool.label.len() as u32)
            }
        };
    }

    resource_step!(label_length, Pool);

    #[test]
    fn test_macro_rules_types_are_classified() {
        // `Shared<$ty>` arrives wrapped in an invisible group and must still be a resource.
        let signature = label_length.signature().unwrap();
        assert_eq!(signature.resources().len(), 1);
        assert!(signature.inputs().is_empty());
    }

    #[crate::step]
    async fn local_impl() -> StepResult<u32> {
        struct Local(u32);
        impl Local {
            fn new() -> Self {
                Local(5)
            }
        }
        Ok(Local::new().0)
    }

    #[tokio::test]
    async fn test_self_inside_a_local_impl_is_allowed() {
        let task = run_once(TaskBuilder::new(Utc).step(local_impl)).await;
        assert_eq!(task.step_states[0].status, StepStatus::Succeeded);
    }

    #[tokio::test]
    async fn test_run_until_ctrl_c_stops_on_handle_shutdown() {
        let scheduler = Scheduler::with_timezone(Utc).add(five);
        let handle = scheduler.handle();
        let runner = tokio::spawn(scheduler.run_until_ctrl_c());
        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.shutdown();
        runner.await.unwrap().unwrap();
        // `NEVER` is only used by the shared helpers in this module.
        let _ = NEVER;
    }
}
