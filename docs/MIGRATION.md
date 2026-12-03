# Migration guide

This guide lists the code changes needed when upgrading `tasklet` across a breaking
release, newest first. Releases that are not listed here (0.3.x to 0.4.x, 0.4.0 to
0.4.1, 0.3.0 to 0.3.2) only added API and need no code changes.

| Upgrade | Code changes needed | Section |
|---|---|---|
| 0.7.x to 0.8.0 | `Sync` run values, matches on `TaskStepStatusErr` and `RunStarted`, permanent missing inputs | [0.7.x to 0.8.0](#07x-to-080) |
| 0.6.x to 0.7.0 | Exhaustive matches on `TaskStepStatusOk` and `TaskError` | [0.6.x to 0.7.0](#06x-to-070) |
| 0.5.x to 0.6.0 | Step errors, callbacks, exhaustive matches, generator closures | [0.5.x to 0.6.0](#05x-to-060) |
| 0.4.x to 0.5.0 | Step closures take a `TaskContext` | [0.4.x to 0.5.0](#04x-to-050) |
| 0.3.x to 0.4.x | None | |
| 0.2.x to 0.3.0 | Steps are async, `TaskGenerator::new` returns a `Result` | [0.2.x to 0.3.0](#02x-to-030) |

## 0.7.x to 0.8.0

0.8.0 adds parallel steps, one-shot tasks (`once`, `at`), cancelling a single run
(`SchedulerHandle::cancel`), step and run timing, the `tracing` and `metrics` features,
`tasklet::testing`, type-erased run values and a `crate` argument for the macros. Most
code compiles unchanged; these changes can need edits.

### Checklist

1. Make typed run values `Sync`: values stored with `set_value` or returned from a
   `#[tasklet::step]` function, and the types steps read.
2. Add a wildcard arm where you `match` exhaustively on `TaskStepStatusErr`.
3. Add `..` where you destructure `SchedulerEvent::RunStarted` field by field.
4. Check retry expectations for missing inputs and resources: they now fail without a
   retry.
5. If a `step_if` condition can change between attempts, note that it is now decided on
   the first attempt only.

### Run values must be `Sync`

Steps of a parallel task can read the same value at the same time, so values are kept
behind a read-write lock and must be `Send + Sync + 'static` (before: `Send + 'static`).
The compiler reports the type that is not `Sync`. Wrap it, for example
`std::sync::Mutex<T>` instead of `std::cell::RefCell<T>`, or keep it in the step that
uses it.

```rust
use std::sync::Mutex;
use tasklet::task::TaskStepStatusOk::Success;

// A `RefCell` is not `Sync`; a `Mutex` is.
struct Seen(Mutex<Vec<u32>>);

let _task = tasklet::TaskBuilder::new(chrono::Utc)
    .every_minutes(1)
    .add_step("record", |ctx| async move {
        ctx.set_value(Seen(Mutex::new(vec![1])));
        Ok(Success)
    })
    .build();
```

### `TaskStepStatusErr` has a new variant and is `#[non_exhaustive]`

`TaskStepStatusErr::Permanent(reason)` fails a step without retrying it; the task stays
scheduled. Build it with `TaskStepStatusErr::permanent(reason)` or
`StepError::permanent(reason)`. Matches on the enum need a wildcard arm:

```rust
use tasklet::task::TaskStepStatusErr;

fn kind(error: &TaskStepStatusErr) -> &'static str {
    match error {
        TaskStepStatusErr::Error(_) => "retryable",
        TaskStepStatusErr::ErrorDelete(_) => "fatal",
        // New in 0.8.0, and room for later variants.
        _ => "permanent",
    }
}
# assert_eq!(kind(&TaskStepStatusErr::permanent("x")), "permanent");
```

`err.is_retryable()` tells the kinds apart without a `match`.

### `SchedulerEvent::RunStarted` has two new fields

`RunStarted` now carries `trigger` (what started the run) and `scheduled_for` (its
schedule slot). Patterns that list every field need `..`:

```rust
use tasklet::SchedulerEvent;

fn started(event: &SchedulerEvent) -> Option<usize> {
    match event {
        SchedulerEvent::RunStarted { run_id, .. } => Some(*run_id),
        _ => None,
    }
}
# let _ = started;
```

`RunRecord` gains the same two fields, plus `duration()` and `delay()`; `StepState`
gains `started_at`, `finished_at` and `duration()`. Both structs were already
`#[non_exhaustive]`, so reading them needs no change.

### Missing inputs and resources are not retried

A `#[tasklet::step]` that finds no value for an argument, or no registered resource,
used to fail with a retryable error and use up its retries. It now fails with
`Permanent`: the step fails at once and the run fails (or continues, for an optional
step). The same applies to a value borrowed twice by one step. The reasons ("missing
input ...", "missing resource ...") are unchanged except for the double borrow, which
now reads "the value ... is already borrowed".

### `step_if` decides on the first attempt

A `step_if` condition used to be checked on every attempt, so a step that failed and was
retried could turn into `Skipped`. The condition is now checked once, on the first
attempt; retries run the step.

### Smaller changes

- Steps run on their own Tokio task. A step that relies on a `tokio::task_local!` value
  set around the scheduler no longer sees it; pass the value as a resource instead.
- `TaskScheduler::new(0, tz)` treats an idle wait of 0 ms as 1 ms, so the loop no longer
  spins while nothing is due.
- `TaskContext::is_cancelled` and `cancelled` also report a run cancelled with
  `SchedulerHandle::cancel`.

## 0.6.x to 0.7.0

0.7.0 adds reusable typed steps, conditional and optional steps, scheduler resources, the
`Scheduler` front end and the attribute macros (feature `macros`); the
[macro guide](macros.md) describes them. Code written for 0.6 keeps working unless it
matches exhaustively on one of two enums.

### Checklist

1. Add an arm for `TaskStepStatusOk::Skipped` where you `match` on `TaskStepStatusOk`.
2. Add a wildcard arm where you `match` exhaustively on `TaskError`. The enum is now
   `#[non_exhaustive]` and has two new variants, `MissingStepInput` and
   `MissingResource`.

### `TaskStepStatusOk::Skipped`

A step can now report that it did not run. The scheduler records it as
`StepStatus::Skipped` and continues with the next step; the run's outcome is not
affected. `step_if` uses it for a condition that does not hold.

```rust
use tasklet::task::TaskStepStatusOk;

fn label(status: &TaskStepStatusOk) -> &'static str {
    match status {
        TaskStepStatusOk::Success => "ok",
        TaskStepStatusOk::HadErrors => "ok with errors",
        // New in 0.7.0.
        TaskStepStatusOk::Skipped => "skipped",
    }
}
# assert_eq!(label(&TaskStepStatusOk::Skipped), "skipped");
```

`StepStatus::Skipped` used to mean only "an earlier step failed". It now also covers a
step that skipped itself, so code that reads `Skipped` as a sign of an earlier failure
should check `RunRecord::failed_step` instead.

### `TaskError` is `#[non_exhaustive]`

```rust
use tasklet::TaskError;

fn describe(error: &TaskError) -> String {
    match error {
        TaskError::InvalidCronExpression(expression) => format!("bad schedule: {expression}"),
        TaskError::DuplicateTaskName(name) => format!("name taken: {name}"),
        // Required from 0.7.0 on; also covers MissingStepInput and MissingResource.
        other => other.to_string(),
    }
}
# assert!(describe(&TaskError::DuplicateTaskName("a".into())).contains("taken"));
```

### Behaviour changes that still compile

- `TaskScheduler::add_task` now also rejects a task whose typed steps cannot be
  satisfied (`TaskError::MissingStepInput`). Tasks built only from closures, as all 0.6
  tasks are, are not affected.
- `TaskError` converts into `std::io::Error` through `From`, so `?` works in a function
  returning `std::io::Result`.

### Adopting the new API

Nothing forces a move to the macros. A good first step is to turn a step that several
tasks repeat into a `#[tasklet::step]` function or a `Step` type and add it with
`TaskBuilder::step`; closures and typed steps can be mixed in one task. Values a closure
wrote to `run_store()` under a string key can move to typed values
(`ctx.set_value(v)`, `ctx.value::<T>()`) one step at a time.

## 0.5.x to 0.6.0

0.6.0 changes how step failures and lifecycle callbacks report what happened, and changes
how removal and shutdown stop a task. Most projects need the first three items of the
checklist; the rest apply only if your code uses the affected types.

### Checklist

1. Give every `Err(Error)` and `Err(ErrorDelete)` returned by a step a reason, for
   example `Err(TaskStepStatusErr::error("upstream returned 503"))`. See
   [Step failures carry a reason](#step-failures-carry-a-reason).
2. Add an argument to every `on_success`, `on_failure` and `on_finish` closure:
   `|| async { .. }` becomes `|_report| async { .. }`. See
   [Callbacks receive a report](#callbacks-receive-a-report).
3. Check what your `on_finish` callback does: it now also runs when a task is removed
   through the handle or the scheduler shuts down. Read `report.reason` if the
   difference matters. See [`on_finish` runs on removal and shutdown](#on_finish-runs-on-removal-and-shutdown).
4. Add a wildcard arm to `match` expressions over `RunOutcome` and `StepStatus`, and stop
   building `StepState` or `RunRecord` values with struct literals. See
   [Observable types are `#[non_exhaustive]`](#observable-types-are-non_exhaustive).
5. Replace `TaskError::MissingComponent` in exhaustive matches; add
   `TaskError::UnknownPool`. See [`TaskError` changes](#taskerror-changes).
6. Make `TaskGenerator` closures `Send` (for example `Arc<Mutex<_>>` instead of
   `Rc<RefCell<_>>`). See [`TaskGenerator` closures must be `Send`](#taskgenerator-closures-must-be-send).
7. Write `CallbackFn<RunReport>` or `CallbackFn<FinishReport>` where you named the
   `CallbackFn` type. See [`CallbackFn` is generic](#callbackfn-is-generic).
8. Review the [behaviour changes](#behaviour-changes-that-still-compile): shutdown and
   removal now wait for the run in progress, the `sleep` argument of
   `TaskScheduler::new` has a new meaning, and `OverlapPolicy::Queue` no longer queues
   extra runs.

### Step failures carry a reason

`TaskStepStatusErr::Error` and `TaskStepStatusErr::ErrorDelete` now hold a `String`. The
reason is stored in the step's `StepState::error`, in the run's `RunRecord::error`, and
reaches the `on_failure` callback through its `RunReport`.

Before (0.5):

```rust,ignore
// tasklet 0.5
use tasklet::task::TaskStepStatusErr::{Error, ErrorDelete};
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .add_step("fetch", |_ctx| async { Err(Error) })
    .add_step("check config", |_ctx| async { Err(ErrorDelete) })
    .build();
```

After (0.6), using the constructor helpers:

```rust
use tasklet::task::TaskStepStatusErr;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .add_step("fetch", |_ctx| async {
        Err(TaskStepStatusErr::error("upstream returned 503"))
    })
    .add_step("check config", |_ctx| async {
        Err(TaskStepStatusErr::error_delete("configuration file removed"))
    })
    .build();
```

If you import the variants directly, pass the reason as a `String`:

```rust
use tasklet::task::TaskStepStatusErr::Error;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .add_step("fetch", |_ctx| async { Err(Error("upstream returned 503".into())) })
    .build();
```

Code that matches on the error must bind or ignore the reason. The type also has
`reason()`, `is_fatal()` (true for `ErrorDelete`) and a `Display` implementation that
prints the reason:

```rust
use tasklet::task::TaskStepStatusErr;

fn describe(err: &TaskStepStatusErr) -> String {
    match err {
        TaskStepStatusErr::Error(reason) => format!("retryable: {reason}"),
        TaskStepStatusErr::ErrorDelete(reason) => format!("fatal: {reason}"),
    }
}

let err = TaskStepStatusErr::error_delete("configuration file removed");
assert!(err.is_fatal());
assert_eq!(err.reason(), "configuration file removed");
assert_eq!(err.to_string(), "configuration file removed");
assert_eq!(describe(&err), "fatal: configuration file removed");
```

A step that times out now fails with a reason of the form `timed out after 5s`.

### Callbacks receive a report

`on_success` and `on_failure` closures take a `RunReport`; `on_finish` closures take a
`FinishReport`. A closure that ignores the argument needs a parameter all the same.

Before (0.5):

```rust,ignore
// tasklet 0.5
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .on_success(|| async { println!("run succeeded") })
    .on_failure(|| async { eprintln!("run failed") })
    .on_finish(|| async { println!("task finished") })
    .build();
```

After (0.6):

```rust
use tasklet::{FinishReason, TaskBuilder};

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .on_success(|report| async move {
        println!("run {} succeeded", report.record.run_id);
    })
    .on_failure(|report| async move {
        eprintln!(
            "run {} failed at step {:?}: {:?}",
            report.record.run_id, report.record.failed_step, report.record.error
        );
    })
    .on_finish(|report| async move {
        match report.reason {
            FinishReason::Completed => println!("task {} completed", report.task_id),
            other => println!("task {} stopped: {other:?}", report.task_id),
        }
    })
    .build();
```

`RunReport` has `task_id`, `task_name`, `record` (the finished `RunRecord`) and `steps`
(every step's final `StepState`). `FinishReport` has `task_id`, `task_name`, `reason`
(a `FinishReason`) and `last_run` (the most recent `RunRecord`, if the task ran).

When a callback captured values and cloned them per call, keep the clone and add the
parameter:

```rust
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tasklet::TaskBuilder;

let failures = Arc::new(AtomicUsize::new(0));
let counter = failures.clone();
let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .on_failure(move |_report| {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    })
    .build();
```

### `on_finish` runs on removal and shutdown

In 0.5, `on_finish` fired only when a task ended on its own (repeat count reached, no
further schedule slot, or `ErrorDelete`). In 0.6 it fires once whenever a task leaves the
scheduler, and `FinishReport::reason` says why:

| `FinishReason` | Cause |
|---|---|
| `Completed` | The repeat count is used up, or the schedule has no further slot |
| `ForceRemoved` | A step returned `ErrorDelete` |
| `Removed` | `SchedulerHandle::remove` or `remove_name` |
| `Shutdown` | The scheduler shut down |
| `Panicked` | The task's driver stopped unexpectedly (an internal bug; step and callback panics are caught). Reported only in `SchedulerEvent::TaskRemoved`; `on_finish` does not run |

`FinishReason` is `#[non_exhaustive]`, so a `match` on it needs a wildcard arm. A run
cancelled by removal or shutdown does not use up a repeat: removing a task during its
last repeat reports `Removed`, not `Completed`.

On removal and shutdown the callback runs inside the scheduler's grace period. If the
task's run is still going when the grace period ends, the task is aborted and its
`on_finish` does not run. A callback that should only react to normal completion must
check the reason:

```rust
use tasklet::{FinishReason, TaskBuilder};

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .repeat(10)
    .on_finish(|report| async move {
        if report.reason == FinishReason::Completed {
            println!("all 10 runs done");
        }
    })
    .build();
```

A run interrupted by removal or shutdown fires neither `on_success` nor `on_failure`; its
record has the outcome `RunOutcome::Cancelled`.

### Observable types are `#[non_exhaustive]`

`StepState`, `RunRecord`, `RunOutcome` and `StepStatus` are now `#[non_exhaustive]`, so
later releases can add fields and variants without breaking your build. The new types
`RunReport`, `FinishReport`, `FinishReason`, `MissedRunPolicy` and `SchedulerEvent` are
`#[non_exhaustive]` too. `TaskState` already was.

New in 0.6:

| Type | Addition |
|---|---|
| `StepState` | `attempts` (attempts made in the run), `error` (reason of the last failed attempt) |
| `RunRecord` | `error` (reason of the failure that ended the run), `failed_step` (its index) |
| `RunOutcome` | `Cancelled` |
| `StepStatus` | `Running`, `Cancelled` |
| `TaskState` | `waiting` (the run waits for a concurrency permit) |

A `match` over `RunOutcome` or `StepStatus` needs a wildcard arm.

Before (0.5):

```rust,ignore
// tasklet 0.5
use tasklet::RunOutcome;

fn label(outcome: &RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Success => "ok",
        RunOutcome::HadErrors => "ok with errors",
        RunOutcome::Failed => "failed",
        RunOutcome::ForceRemoved => "removed",
    }
}
```

After (0.6):

```rust
use tasklet::RunOutcome;

fn label(outcome: &RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Success => "ok",
        RunOutcome::HadErrors => "ok with errors",
        RunOutcome::Failed => "failed",
        RunOutcome::ForceRemoved => "removed",
        RunOutcome::Cancelled => "cancelled",
        _ => "unknown",
    }
}
```

Outside the crate you can no longer build these structs with a struct literal or
destructure them without `..`. Tests that compared a whole `StepState` against a literal
should compare fields instead.

Before (0.5):

```rust,ignore
// tasklet 0.5
use tasklet::{StepState, StepStatus};

fn is_first_success(state: &StepState) -> bool {
    *state
        == StepState {
            index: 0,
            description: Some("fetch".to_string()),
            status: StepStatus::Succeeded,
        }
}
```

After (0.6):

```rust
use tasklet::{StepState, StepStatus};

fn is_first_success(state: &StepState) -> bool {
    state.index == 0
        && state.description.as_deref() == Some("fetch")
        && state.status == StepStatus::Succeeded
}
```

### `TaskError` changes

`TaskError::MissingComponent` was removed; nothing in 0.5 returned it.
`TaskError::UnknownPool(String)` was added: `add_task`, `add_task_get_id` and
`TaskSpawner::spawn_get_id` return it for a task whose `pool(..)` names a pool that was
not created with `TaskScheduler::add_pool`. `TaskError` is not `#[non_exhaustive]`, so
an exhaustive `match` has to change.

Before (0.5):

```rust,ignore
// tasklet 0.5
use tasklet::TaskError;

fn is_config_error(err: &TaskError) -> bool {
    match err {
        TaskError::InvalidCronExpression(_)
        | TaskError::DuplicateTaskName(_)
        | TaskError::MissingComponent(_) => true,
        TaskError::NotInitialized
        | TaskError::AlreadyExecuted
        | TaskError::Failed
        | TaskError::Finished
        | TaskError::ForceRemoved
        | TaskError::ExecutionError(_) => false,
    }
}
```

After (0.6):

```rust
use tasklet::TaskError;

fn is_config_error(err: &TaskError) -> bool {
    match err {
        TaskError::InvalidCronExpression(_)
        | TaskError::DuplicateTaskName(_)
        | TaskError::UnknownPool(_) => true,
        TaskError::NotInitialized
        | TaskError::AlreadyExecuted
        | TaskError::Failed
        | TaskError::Finished
        | TaskError::ForceRemoved
        | TaskError::ExecutionError(_) => false,
    }
}
```

### `TaskGenerator` closures must be `Send`

The discovery closure passed to `TaskGenerator::new` must now be `Send`. This is what
makes `TaskScheduler` itself `Send`, so a scheduler can be moved into `tokio::spawn`.
Replace `Rc` and `RefCell` captures with `Arc` and a `Mutex` or an atomic.

Before (0.5):

```rust,ignore
// tasklet 0.5
use std::cell::RefCell;
use std::rc::Rc;
use tasklet::{TaskBuilder, TaskGenerator, TaskScheduler};

let generated = Rc::new(RefCell::new(0u32));
let counter = generated.clone();
let generator = TaskGenerator::new("0 * * * * * *", chrono::Utc, move || {
    *counter.borrow_mut() += 1;
    Some(TaskBuilder::new(chrono::Utc).every_seconds(10).repeat(1).build())
})
.unwrap();
let mut scheduler = TaskScheduler::default(chrono::Utc);
scheduler.set_task_gen(generator);
```

After (0.6):

```rust
use std::sync::{Arc, Mutex};
use tasklet::{TaskBuilder, TaskGenerator, TaskScheduler};

let generated = Arc::new(Mutex::new(0u32));
let counter = generated.clone();
let generator = TaskGenerator::new("0 * * * * * *", chrono::Utc, move || {
    *counter.lock().unwrap() += 1;
    Some(TaskBuilder::new(chrono::Utc).every_seconds(10).repeat(1).build())
})
.unwrap();
let mut scheduler = TaskScheduler::default(chrono::Utc);
scheduler.set_task_gen(generator);
```

### `CallbackFn` is generic

The boxed callback type `tasklet::task::CallbackFn` now takes the callback's argument
type. This only matters if you named the type yourself.

Before (0.5):

```rust,ignore
// tasklet 0.5
use tasklet::task::CallbackFn;

type Callback = Box<CallbackFn>;
```

After (0.6):

```rust
use tasklet::task::CallbackFn;
use tasklet::{FinishReport, RunReport};

type RunCallback = Box<CallbackFn<RunReport>>;
type FinishCallback = Box<CallbackFn<FinishReport>>;
```

### Behaviour changes that still compile

These changes need no code edits, but they change what a running program does.

**Shutdown waits for runs in progress.** In 0.5, `SchedulerHandle::shutdown` (and the
future passed to `run_until`) aborted every task at once. In 0.6 the scheduler stops
dispatching, asks every task to stop, waits up to its grace period (5 seconds by
default) for runs in progress to finish, aborts what is still running, and then returns
from `run()`. Steps see the request through `TaskContext::is_cancelled()` and
`ctx.cancelled().await`. A run that was aborted is recorded with
`RunOutcome::Cancelled`. Expect `run()` to return up to one grace period later than
before. To keep the 0.5 behaviour, set a zero grace period; tasks are then aborted at
once and their `on_finish` callbacks may not run:

```rust
use std::time::Duration;
use tasklet::TaskScheduler;

let mut scheduler = TaskScheduler::default(chrono::Utc);
scheduler.grace_period(Duration::ZERO);
```

**Removal lets the current run finish.** In 0.5, `SchedulerHandle::remove` aborted a run
in progress on the next scheduler round. In 0.6 the run is asked to stop in the same way
as on shutdown and gets the grace period before it is aborted; `on_finish` fires with
`FinishReason::Removed`.

A long step should check for the stop request so that shutdown and removal do not have
to wait for the whole grace period:

```rust
use std::time::Duration;
use tasklet::task::TaskStepStatusErr;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .add_step("long poll", |ctx| async move {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => Ok(Success),
            _ = ctx.cancelled() => Err(TaskStepStatusErr::error("stopped")),
        }
    })
    .build();
```

A step that returns `Err(Error(..))` after the stop request is recorded as
`StepStatus::Cancelled`, is not retried and does not fire `on_failure`.

**The `sleep` argument of `TaskScheduler::new` is a maximum idle wait.** In 0.5 the
scheduler polled every `sleep` milliseconds, so a run could start up to one period after
its slot. In 0.6 the loop sleeps until the next task is due and wakes early when a task
is added, spawned, resumed, removed or finishes a run, so runs start on their slot.
`sleep` now only bounds how long the loop sleeps without checking the clock, which
matters after the system clock jumps forward. A small value such as 50 ms, chosen in 0.5
for precision, is no longer needed; the 1000 ms default of `TaskScheduler::default` is
enough for most programs.

**`OverlapPolicy::Queue` queues only real overlaps.** In 0.5 a task with
`OverlapPolicy::Queue` queued an extra run whenever a run lasted longer than one polling
period, even if no schedule slot came due during the run. In 0.6 a run is queued only
when a slot actually came due while the previous run was in progress (at most one).

**Late runs follow a `MissedRunPolicy`.** The default, `MissedRunPolicy::RunOnce`, keeps
the 0.5 behaviour: a run that starts late (for example after the task was paused over
its slot) runs once, then the task continues with its next future slot. Set
`MissedRunPolicy::Skip { grace }` with `TaskBuilder::missed_runs` to drop such runs
instead. See [Scheduling](scheduling.md#late-runs).

**Tasks are initialized when they are added.** `add_task` and `add_task_get_id` compute
the first execution time straight away, so `SchedulerHandle::statuses()` reports the task
as `Status::Scheduled` with its `next_exec` set before `run()` is called. In 0.5 the
status stayed `Status::Init` until the task's driver started. `add_task` also works
outside a Tokio runtime now; such tasks start when the scheduler runs.

**A panic no longer ends the task.** In 0.5 a panic in a step or a callback ended the
task's driver. In 0.6 a panicking step counts as a retryable failure with the reason
`step panicked: <message>`, and a panicking callback is logged at `error` level and
ignored.

**The handle is empty after the scheduler stops.** When `run()` or `run_until()`
returns, the handle has no registered tasks: `statuses()`, `history(id)` and
`step_states(id)` return empty vectors. Read a task's last run from
`FinishReport::last_run` in `on_finish`, or from `SchedulerEvent::RunFinished`.
`TaskSpawner::spawn` and `spawn_get_id` return `TaskError::ExecutionError` from then on.

**Rejected generated and spawned tasks are reported.** A task from a `TaskGenerator` or
a fire-and-forget `TaskSpawner::spawn` that cannot be added (duplicate name, unknown
pool) used to be dropped silently. It is now logged at `warn` level and published as
`SchedulerEvent::TaskRejected`.

### New in 0.6.0

These additions need no migration. Each links to its guide.

- Event stream: `SchedulerHandle::subscribe()` returns a broadcast receiver of
  `SchedulerEvent`s. See [Observability](observability.md#events).
- Concurrency limits: `TaskScheduler::max_concurrent_runs`, named pools with
  `TaskScheduler::add_pool` and `TaskBuilder::pool`. See
  [Scheduling](scheduling.md#concurrency-limits).
- Missed-run policy: `TaskBuilder::missed_runs`. See [Scheduling](scheduling.md#late-runs).
- Cooperative cancellation and a configurable grace period:
  `TaskContext::is_cancelled`, `TaskContext::cancelled`, `TaskScheduler::grace_period`.
  See [Control and shutdown](control-and-shutdown.md).
- `TaskScheduler` is `Send` and can run in a spawned Tokio task.

## 0.4.x to 0.5.0

**Steps receive a `TaskContext`.** The step closure signature changed from
`FnMut() -> Future` to `FnMut(TaskContext) -> Future`. Add a parameter to every step; if
you do not need it, ignore it with `|_ctx|`.

Before (0.4):

```rust,ignore
// tasklet 0.4
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every("* * * * * * *")
    .add_step("Step", || async { Ok(Success) })
    .build();
```

After (0.5):

```rust,ignore
// tasklet 0.5
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every("* * * * * * *")
    .add_step("Step", |_ctx| async { Ok(Success) })
    .build();
```

In 0.5 the lifecycle callbacks (`on_success`, `on_failure`, `on_finish`) still took
`|| async { ... }`; 0.6 changed them (see above). The context gives steps access to a
shared `Blackboard` and a per-run store; see
[Tasks and steps](tasks-and-steps.md#step-context-and-data-flow).

Additions in 0.5.0 that need no migration: `TaskBuilder::blackboard(...)` attaches a
shared blackboard, `TaskScheduler::spawner()` returns a `TaskSpawner` for adding tasks to
a running scheduler, and the handle's task registry is filled when `add_task` returns.

## 0.2.x to 0.3.0

**Steps are async.** A step closure must return a future. Wrap synchronous bodies in an
`async` block.

Before (0.2):

```rust,ignore
// tasklet 0.2
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every("* * * * * * *")
    .add_step("Step", || Ok(Success))
    .build();
```

After (0.3 and 0.4; 0.5 added the `|_ctx|` parameter):

```rust,ignore
// tasklet 0.4
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every("* * * * * * *")
    .add_step("Step", || async { Ok(Success) })
    .build();
```

For state that changes between runs, snapshot it in the (`FnMut`) closure and `move` the
snapshot into the `async move` block so the future stays `'static`.

**`TaskGenerator::new` returns a `Result`.** It no longer panics on an invalid cron
expression; call `?` or `.unwrap()` on the result.

**`TaskScheduler::run` can stop.** It returns when a shutdown is requested through a
`SchedulerHandle`. If you never request one, it runs forever as before.
