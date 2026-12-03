# Tasks and steps

A task is a schedule plus an ordered list of async steps. Each run executes the steps
one after the other; a step's result decides whether the run continues, retries the
step, fails, or removes the task. This page covers building tasks, writing steps,
handling failures and the lifecycle callbacks.

## Building a task

`TaskBuilder::new(timezone)` starts a task and `build()` returns a
`TaskResult<Task<T>>`. `TaskScheduler::add_task` accepts that `Result` directly, so an
invalid schedule surfaces when the task is added.

```rust
use std::time::Duration;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{RetryPolicy, TaskBuilder, TaskScheduler};

let mut scheduler = TaskScheduler::default(chrono::Utc);
scheduler
    .add_task(
        TaskBuilder::new(chrono::Utc)
            .name("cleanup")
            .description("Delete expired sessions")
            .daily_at(3, 0)
            .timeout(Duration::from_secs(30))
            .retry(RetryPolicy::fixed(2, Duration::from_secs(5)))
            .add_step("delete", |_ctx| async { Ok(Success) })
            .build(),
    )
    .unwrap();
```

| Builder method | Purpose | Default |
|---|---|---|
| `every(cron)` and the helpers in [Scheduling](scheduling.md) | When the task runs | Every second (`* * * * * * *`) |
| `name(name)` | Unique name for runtime control | None |
| `description(text)` | Free text, used in logs | `-` |
| `repeat(n)` | Stop after `n` runs | Run forever |
| `add_step(description, step)`, `add_step_default(step)` | Append a step | No steps |
| `timeout(duration)` | Limit for each step attempt | None |
| `retry(policy)` | Retry failing steps | No retries |
| `on_success`, `on_failure`, `on_finish` | Lifecycle callbacks | None |
| `blackboard(board)` | Task-level shared store | A fresh, empty store |
| `overlap(policy)` | A slot comes due while a run is in progress | `OverlapPolicy::Skip` |
| `missed_runs(policy)` | A scheduled run starts late | `MissedRunPolicy::RunOnce` |
| `pool(name)` | Concurrency pool | None |
| `history_limit(n)` | Run records kept | 20 |

`repeat(n)` counts every run, failed ones included. After the `n`-th run the task leaves
the scheduler and `on_finish` fires with `FinishReason::Completed`. A run cancelled by
removal or shutdown does not count, so removing a task during its last run reports
`FinishReason::Removed` (or `Shutdown`), not `Completed`.

## Writing steps

A step is a closure that takes a `TaskContext` and returns a future resolving to
`Result<TaskStepStatusOk, TaskStepStatusErr>`. The closure is `FnMut + Send + 'static`
and the future must be `Send + 'static`, so the step can `.await` I/O and timers without
blocking the runtime. Write `|_ctx|` when the step does not need the context.

The closure is called once per attempt. To keep state between runs, hold it in the
closure, take a snapshot when the closure is called, and move the snapshot into the
`async move` block:

```rust
use tasklet::task::TaskStepStatusErr;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

let mut exec_count = 0;
let _task = TaskBuilder::new(chrono::Utc)
    .every_seconds(10)
    .add_step("flaky", move |_ctx| {
        let count = exec_count;
        exec_count += 1;
        async move {
            if count % 2 == 0 {
                Err(TaskStepStatusErr::error(format!("run {count} is even")))
            } else {
                Ok(Success)
            }
        }
    })
    .build();
```

## Step results

| Step returns | Step status | Effect on the run and the task |
|---|---|---|
| `Ok(Success)` | `Succeeded` | The next step runs |
| `Ok(HadErrors)` | `HadErrors` | The next step runs; the run's outcome is `HadErrors` and `on_success` fires |
| `Ok(Skipped)` | `Skipped` | The step decided not to run, for example a [`step_if`](#conditional-and-optional-steps) condition that did not hold. The next step runs; the outcome is not affected |
| `Err(Error(reason))` | `Failed` after the last attempt | Retried under the task's `RetryPolicy`. After the last attempt the remaining steps are `Skipped`, the run's outcome is `Failed`, `on_failure` fires and the task stays scheduled |
| `Err(Permanent(reason))` | `Failed` | No retries: retrying cannot fix the cause, for example bad input or a missing value. Otherwise as for `Error`: the run fails and the task stays scheduled |
| `Err(ErrorDelete(reason))` | `Failed` | No retries. The run's outcome is `ForceRemoved`, `on_failure` fires, then `on_finish` with `FinishReason::ForceRemoved`, and the task is removed |
| The step panics | As for `Err(Error(..))` | The panic is caught and treated as a retryable failure with the reason `step panicked: <message>` |

Build errors with `TaskStepStatusErr::error(reason)`, `TaskStepStatusErr::permanent(reason)`
and `TaskStepStatusErr::error_delete(reason)`. The reason is stored in the step's
`StepState::error` and in `RunRecord::error`, next to `RunRecord::failed_step`.
`err.reason()` returns it, `err.is_fatal()` is true for `ErrorDelete`,
`err.is_retryable()` is true only for `Error`, and `Display` prints the reason.
`TaskStepStatusErr` is `#[non_exhaustive]`, so a `match` on it needs a wildcard arm.

When the task is being removed or the scheduler is shutting down, different rules apply;
see [Control and shutdown](control-and-shutdown.md#cooperative-cancellation).

## Step context and data flow

Every step attempt receives a `TaskContext`:

| Method | Returns |
|---|---|
| `task_id()` | The id the scheduler assigned to the task |
| `task_name()` | The task's name, if set |
| `run_id()` | The run's id, counting from 0 for each task |
| `step_index()` | The step's zero-based index |
| `attempt()` | The attempt number, starting at 1 |
| `blackboard()` | The task-level `Blackboard`, shared across runs |
| `run_store()` | A `Blackboard` created fresh for each run |
| `set_value(v)`, `value::<T>()`, `with_value(\|t: &T\| ..)` | Typed values of the run, one per type; see [Reusable steps](#reusable-steps-and-typed-values) |
| `resource::<T>()` | A resource registered on the scheduler, as `Shared<T>` |
| `is_cancelled()`, `cancelled()` | Whether the task is being stopped; see [Control and shutdown](control-and-shutdown.md#cooperative-cancellation) |

The task-level blackboard keeps values across runs. Attach one with `.blackboard(...)`,
or attach the same blackboard to several tasks to pass data between them. The run store
lets a step hand values to later steps of the same run without leaking them into the
next run.

```rust
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{Blackboard, TaskBuilder};

let board = Blackboard::new();
let _task = TaskBuilder::new(chrono::Local)
    .every("* * * * * * *")
    .blackboard(board.clone())
    .add_step("produce", |ctx| async move {
        ctx.run_store().set("value", (ctx.run_id() as u32 + 1) * 10);
        Ok(Success)
    })
    .add_step("consume", |ctx| async move {
        let value = ctx.run_store().get::<u32>("value").unwrap_or(0);
        // Task-level state survives across runs.
        let total = ctx.blackboard().get_or_insert("runs", 0u32) + 1;
        ctx.blackboard().set("runs", total);
        println!("run {} produced/consumed {} (total runs: {})", ctx.run_id(), value, total);
        Ok(Success)
    })
    .build();
```

A `Blackboard` is a cheaply clonable, typed key/value store. Every clone reads and writes
the same storage. `get::<T>(key)` returns `Some` only when the value under `key` was
stored as type `T`.

```rust
use tasklet::Blackboard;

let board = Blackboard::new();
board.set("attempts", 0u32);

let shared = board.clone();
shared.set("attempts", 3u32);

assert_eq!(board.get::<u32>("attempts"), Some(3));
assert_eq!(board.get::<String>("attempts"), None);
```

## Timeouts and retries

`timeout(duration)` limits each step attempt. An attempt that runs longer is cancelled
and counts as a retryable failure with a reason such as `timed out after 5s`.

`retry(policy)` re-attempts a step that returns `Err(Error(..))` or times out.
`ErrorDelete` is never retried.

```rust
use std::time::Duration;
use tasklet::retry::Jitter;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{RetryPolicy, TaskBuilder};

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(1)
    .timeout(Duration::from_secs(5))
    // Up to 3 retries, waiting 100 ms, 200 ms and 400 ms, never more than 2 s,
    // each delay picked at random between 0 and the computed value.
    .retry(
        RetryPolicy::exponential(3, Duration::from_millis(100), 2)
            .with_max_delay(Duration::from_secs(2))
            .with_jitter(Jitter::Full),
    )
    .add_step("call API", |_ctx| async { Ok(Success) })
    .build();
```

| Policy | Delay before retry `n` (counting from 0) |
|---|---|
| `RetryPolicy::fixed(max_retries, delay)` | `delay` |
| `RetryPolicy::exponential(max_retries, base, factor)` | `base * factor^n`, capped by `with_max_delay` if set |

A step written as a [`Step`](#reusable-steps-and-typed-values) can carry its own timeout
and retry policy (`StepConfig`, or the `timeout` and `retry` arguments of
`#[tasklet::step]`). They replace the task's settings for that step only.

`max_retries` counts attempts after the first one, so `fixed(2, ..)` makes at most three
attempts. `with_jitter` spreads the delays: `Jitter::Full` picks a value between 0 and
the computed delay, `Jitter::Equal` between half the delay and the delay, and
`Jitter::None` (the default) uses the delay as computed.

## Reusable steps and typed values

A closure step belongs to the task it is written in. A `Step` is a value that any task
can use: it has a name, an optional `StepConfig` with its own timeout and retry policy,
and a `StepSignature` that declares the typed values it reads and writes and the
resources it uses. `TaskBuilder::step` and `Pipeline::step` add one.

The usual way to write a step is an `async fn` with `#[tasklet::step]` (feature
`macros`), described in [Writing tasks with the attribute macros](macros.md). The trait
can also be implemented by hand, as in the example there.

Typed values are the run's second store, next to `run_store()`. A value is stored under
its type with `ctx.set_value(v)`, or by returning it from a `#[tasklet::step]` function,
and read back with `ctx.value::<T>()` (a clone) or `ctx.with_value(|t: &T| ..)`. The
store is created fresh for each run. Values must be `Send + Sync + 'static`, because
steps of a [parallel](#parallel-steps) task can read the same value at the same time.

```rust
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

struct Batch(Vec<u32>);

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(1)
    .add_step("load", |ctx| async move {
        ctx.set_value(Batch(vec![1, 2, 3]));
        Ok(Success)
    })
    .add_step("count", |ctx| async move {
        let size = ctx.with_value(|b: &Batch| b.0.len()).unwrap_or(0);
        println!("batch of {size}");
        Ok(Success)
    })
    .build();
```

When a task is added, the scheduler checks that every value a `Step` reads is written by
an earlier `Step` of the task, and rejects the task with `TaskError::MissingStepInput`
otherwise. A closure step can write anything, so the check stops at the first closure
step.

Code that moves values between tasks without knowing their types, such as an
orchestrator passing one task's outputs to the next, uses the type-erased form:
`ctx.erased_value(&TypeRef::of::<T>())` returns a `RunValue` and
`ctx.set_erased_value(value)` stores one. A `RunValue` shares the value; moving it into
another run does not copy it.

```rust
use tasklet::step::{RunValue, TypeRef};
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

struct Batch(Vec<u32>);

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(1)
    .add_step("receive", |ctx| async move {
        // A value handed over from elsewhere, for example another task's output.
        let incoming = RunValue::new(Batch(vec![4, 5]));
        assert_eq!(incoming.type_ref(), TypeRef::of::<Batch>());
        ctx.set_erased_value(incoming);
        Ok(Success)
    })
    .add_step("count", |ctx| async move {
        assert_eq!(ctx.with_value(|b: &Batch| b.0.len()), Some(2));
        Ok(Success)
    })
    .build();
```

## Conditional and optional steps

`step_if(predicate, step)` runs a `Step` only when the predicate holds for the run's
context; otherwise the step is recorded as `Skipped` and the run continues.
`optional(step)` runs a `Step` whose final failure is recorded as `HadErrors` instead of
failing the run; the run's outcome is then `HadErrors`. A fatal `ErrorDelete` from an
optional step still removes the task. Both are on `TaskBuilder` and `Pipeline`; see
[the macro guide](macros.md#conditional-and-optional-steps) for an example.

A `step_if` condition is decided on the step's first attempt. If the step then fails
and is retried, the condition is not checked again.

## Parallel steps

By default a task's steps run one after the other. `TaskBuilder::parallel()` (or
`Pipeline::parallel()`, or `parallel` in `#[tasklet::task]`) starts each step as soon as
the steps it depends on have finished. Dependencies come from the steps' signatures:

| Earlier step | Later step | The later step waits? |
|---|---|---|
| Writes `T` | Reads, changes (`&mut`) or writes `T` | Yes |
| Reads `T` | Changes or writes `T` | Yes |
| Reads `T` | Reads `T` | No, both run at the same time |
| Uses resource `R` | Uses resource `R` | No; a resource is shared by design |
| Has no signature (a closure, or a `Step` returning `None`) | Any | Yes, and every later step waits for it |
| Any | Has no signature | Yes |
| Any | Added with `step_if` | Yes; its condition can read any value. Later steps depend on it through its signature |

Order in the task still matters: a step only ever waits for steps added before it. The
`#[tasklet::step]` attribute writes the signature from the argument and return types; a
hand-written `Step` declares it with `StepSignature::reads`, `modifies`, `writes` and
`uses`.

```rust
use std::borrow::Cow;
use std::time::Duration;
use tasklet::step::{Step, StepSignature};
use tasklet::task::{StepFuture, TaskContext, TaskStepStatusOk::Success};
use tasklet::TaskBuilder;

struct Orders(Vec<u32>);

/// Reads `Orders` and takes a while; two of these run at the same time.
struct Report(&'static str);

impl Step for Report {
    fn name(&self) -> Cow<'static, str> {
        self.0.into()
    }

    fn signature(&self) -> Option<StepSignature> {
        Some(StepSignature::new().reads::<Orders>())
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        Box::pin(async move {
            let count = ctx.with_value(|o: &Orders| o.0.len()).unwrap_or(0);
            tokio::time::sleep(Duration::from_millis(10)).await;
            println!("{count} orders");
            Ok(Success)
        })
    }
}

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .parallel()
    .add_step("load", |ctx| async move {
        ctx.set_value(Orders(vec![1, 2, 3]));
        Ok(Success)
    })
    .step(Report("daily totals"))
    .step(Report("per customer"))
    .build();
```

In this task "load" is a closure, so both reports wait for it; they then run together.

When a step fails in a parallel task, no further step starts. Steps already running
finish, the steps never started are `Skipped`, and the run fails with the first failure.
Each step keeps its own timeout and retry policy. Steps of one run share its
cancellation: cancelling the run stops all of them.

## Lifecycle callbacks

Callbacks are async closures. They are `FnMut + Send + 'static` and return a future that
is `Send + 'static`.

| Callback | Argument | Fires when |
|---|---|---|
| `on_success` | `RunReport` | A run ends with outcome `Success` or `HadErrors` |
| `on_failure` | `RunReport` | A run ends with outcome `Failed` or `ForceRemoved` |
| `on_finish` | `FinishReport` | The task leaves the scheduler, once |

A `RunReport` holds `task_id`, `task_name`, `record` (the finished `RunRecord`) and
`steps` (each step's final `StepState`). A `FinishReport` holds `task_id`, `task_name`,
`reason` and `last_run`. `FinishReason` is `Completed` (repeat count used up or no
further schedule slot), `ForceRemoved` (`ErrorDelete`), `Removed` (removed through the
handle) or `Shutdown`. A fifth reason, `Panicked`, means the task's driver stopped
unexpectedly. Step and callback panics are caught, so only a bug in tasklet can cause it;
such a task is reported through `SchedulerEvent::TaskRemoved` and does not run
`on_finish`.

```rust
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{FinishReason, TaskBuilder};

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(5)
    .on_success(|report| async move {
        println!("run {} took {} attempt(s)", report.record.run_id, report.record.attempts);
    })
    .on_failure(|report| async move {
        eprintln!(
            "step {:?} failed: {}",
            report.record.failed_step,
            report.record.error.as_deref().unwrap_or("unknown")
        );
    })
    .on_finish(|report| async move {
        if report.reason != FinishReason::Shutdown {
            println!("task {} left: {:?}", report.task_id, report.reason);
        }
    })
    .add_step("work", |_ctx| async { Ok(Success) })
    .build();
```

Points to keep in mind:

- `on_success` and `on_failure` run after the run's record and its `RunFinished` event
  are published and its concurrency permits are released. Until they return, the task
  counts as running, so its next run waits for them. Keep them short or hand slow work
  to `tokio::spawn`. Inside a callback, `handle.history(id)` already contains the
  finished run.
- A panic in a callback is caught and logged at `error` level; the task keeps running.
- A run interrupted by removal or shutdown has the outcome `Cancelled` and fires neither
  `on_success` nor `on_failure`.
- On removal and shutdown, `on_finish` runs within the scheduler's grace period. A task
  aborted at the end of the grace period does not run `on_finish`.
- To use a captured value in every call, clone it inside the closure before the
  `async move` block, as in the [migration example](MIGRATION.md#callbacks-receive-a-report).

## Runnable examples

- [`examples/context_and_spawner.rs`](../examples/context_and_spawner.rs): the step context, the per-run store and a shared blackboard.
- [`examples/retry_timeout_example.rs`](../examples/retry_timeout_example.rs): timeouts, retries and lifecycle callbacks.
- [`examples/force_remove_example.rs`](../examples/force_remove_example.rs): a step that removes its task with `ErrorDelete`.
