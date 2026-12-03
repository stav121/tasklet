# Writing tasks with the attribute macros

With the `macros` feature, a step is an ordinary `async fn` marked `#[tasklet::step]`, a
task is a function marked `#[tasklet::task]` that lists its steps, and `main` registers
the tasks on a `Scheduler`. Steps pass typed values to each other, and long-lived
objects such as connection pools are registered once as resources. The scheduler checks
every task when it starts and refuses to run one whose steps cannot be satisfied.

The macros generate the same `Task` values the builder API produces, so everything in
the other guides (retries, overlap and missed-run policies, pools, the handle, events)
applies unchanged.

## Setup

```toml
[dependencies]
tasklet = { version = "0.8", features = ["macros"] }
```

The feature adds the `tasklet-macros` crate and a multi-thread Tokio runtime for
`#[tasklet::main]`. A project that uses `#[tokio::main]` itself still needs `tokio` as
a direct dependency; with `#[tasklet::main]` it does not.

## A first application

The example below is a complete program. It is split into the three parts a real
project would keep in separate modules: steps, tasks and `main`. The runnable version
of this layout is [`examples/macros_app`](../examples/macros_app).

```rust,no_run
use tasklet::prelude::*;

// Steps: reusable units of work.

/// A resource, registered once on the scheduler.
struct Database {
    url: String,
}

/// A value one step produces and later steps use.
struct Connection {
    queries: u32,
}

#[derive(Clone)]
struct NewOrders(Vec<u32>);

#[tasklet::step(timeout = "5s")]
async fn open_connection(db: Shared<Database>) -> StepResult<Connection> {
    log::info!("connecting to {}", db.url);
    Ok(Connection { queries: 0 })
}

#[tasklet::step(retry = RetryPolicy::fixed(3, Duration::from_secs(1)))]
async fn fetch_new_orders(conn: &mut Connection) -> StepResult<NewOrders> {
    conn.queries += 1;
    Ok(NewOrders(vec![1, 2, 3]))
}

#[tasklet::step]
async fn mark_exported(conn: &mut Connection, orders: &NewOrders) -> StepResult {
    conn.queries += 1;
    log::info!("exported {} orders", orders.0.len());
    Ok(())
}

// Tasks: a schedule and a list of steps.

#[tasklet::task("0 * * * * *")]
fn export_orders() -> Pipeline {
    Pipeline::new()
        .step(open_connection)
        .step(fetch_new_orders)
        .step(mark_exported)
        .overlap(OverlapPolicy::Skip)
}

// The program.

#[tasklet::main]
async fn main() -> std::io::Result<()> {
    Scheduler::new()
        .add(export_orders)
        .resource(Database { url: "postgres://localhost/shop".into() })
        .run_until_ctrl_c()
        .await?;
    Ok(())
}
```

`run_until_ctrl_c` first checks every task. If `export_orders` asked for a value no
earlier step produces, or for a resource nobody registered, `run_until_ctrl_c` returns
the error at once and no task runs. Otherwise the scheduler runs until Ctrl-C and then
shuts down gracefully: runs in progress get the grace period to finish.

## Steps

`#[tasklet::step]` goes on a free `async fn`. The function cannot be generic, a method,
or use `Self`. The attribute moves the body into a hidden type that implements
`tasklet::Step` and leaves a function of the same name, which is what you pass to
`Pipeline::step`. Like any function name, it can be shadowed by a local variable or
parameter of the same name without conflict.

### Arguments

A step receives its arguments by type:

| Argument | Supplied from |
|---|---|
| `&T` | The value of type `T` an earlier step of the same run produced, borrowed |
| `&mut T` | The same value, mutably borrowed. Later steps see the changes. In a [parallel](#parallel-tasks) task no other step using `T` runs at the same time |
| `T` | A clone of that value. `T` must implement `Clone` |
| `Shared<T>` | The resource of type `T` registered on the scheduler |
| `&TaskContext` or `TaskContext` | The step's context: ids, attempt number, cancellation. `Ctx` is a shorter alias |

The attribute recognises the context and resources by the last segment of the type's
name, so `Ctx`, `TaskContext` and `Shared` are reserved in step arguments: a struct of
your own called `Ctx` cannot be passed as a run value.

Values are stored by type, one value per type per run. Two values of the same type, for
example two `u64` counters, need newtypes (`struct Exported(u64)`, `struct Skipped(u64)`).
Argument types must be sized and owned: take `&String`, not `&str`.

A step can take each value type once. `fn f(a: &Conn, b: &mut Conn)` does not compile.
The attribute compares the types as written, so the same type spelled two ways (`Conn`
and an alias of it) gets through; such a step fails at run time with "the value is
already borrowed" instead of waiting forever. Value types must be `Send + Sync`.

A borrowed value returns to the run when the step ends, including when the step fails,
times out or panics. A retried attempt therefore finds its inputs again. Values do not
carry over to the next run: each run starts with an empty store.

### Return values

A step returns `()` or a `Result<T, E>`:

* The `Ok` value is stored under its type for the later steps of the run. A new value
  of a type replaces the old one. `()` stores nothing.
* `E` is usually `StepError`. `StepResult<T>` is shorthand for `Result<T, StepError>`,
  and `StepResult` alone is `Result<(), StepError>`. `TaskStepStatusErr` works too.

The returned type must be named. `-> impl Trait` does not compile, because later steps
look the value up by its type.

### Errors

Any type implementing `std::error::Error + Send + Sync` converts into `StepError` with
`?`. For other failures, build one directly:

```rust
use tasklet::prelude::*;

#[tasklet::step]
async fn parse_limit(text: &String) -> StepResult<u32> {
    let limit: u32 = text.trim().parse()?;
    if limit == 0 {
        // Retried under the step's or the task's retry policy.
        return Err(StepError::msg("limit must be positive"));
    }
    if limit % 2 == 1 {
        // Not retried, because retrying cannot fix it; the task stays scheduled.
        return Err(StepError::permanent("limit must be even"));
    }
    if limit > 1_000_000 {
        // Not retried; the task is removed from the scheduler.
        return Err(StepError::fatal("limit is out of range, fix the configuration"));
    }
    Ok(limit)
}
```

The reason ends up in the step's `StepState::error`, the run's `RunRecord::error` and
the `RunReport` handed to `on_failure`, exactly as with closure steps.

### Settings

| Attribute argument | Effect |
|---|---|
| `name = "fetch orders"` | The step's name in logs, events and step states. Defaults to the function name |
| `timeout = "30s"` | Per-attempt timeout for this step. Units `ms`, `s`, `m`, `h`; any `Duration` expression also works |
| `retry = RetryPolicy::exponential(3, Duration::from_secs(1), 2)` | Retry policy for this step |

A step's own timeout and retry policy replace the task's for that step only. Steps
without them use the task's settings.

### Testing steps

The function the attribute leaves behind only serves as a step; it cannot be called
directly. Keep logic you want to unit test in a plain function and call it from the
step:

```rust
use tasklet::prelude::*;

struct Counter(u32);

/// The logic, testable on its own.
fn advance(counter: &mut Counter) -> u32 {
    counter.0 += 1;
    counter.0
}

#[tasklet::step]
async fn increment(counter: &mut Counter) -> StepResult<u32> {
    Ok(advance(counter))
}

#[test]
fn advances() {
    let mut counter = Counter(1);
    assert_eq!(advance(&mut counter), 2);
}
```

To run a step itself in a test, with its inputs and resources, use
`tasklet::testing::TestRun`; [Testing](testing.md) describes it:

```rust
use tasklet::prelude::*;
use tasklet::testing::TestRun;

#[derive(Clone, Debug, PartialEq)]
struct Doubled(u32);

#[tasklet::step]
async fn double(input: &u32) -> StepResult<Doubled> {
    Ok(Doubled(input * 2))
}

# tokio_test::block_on(async {
let report = TestRun::new().value(21u32).run_step(double).await.unwrap();
assert_eq!(report.value::<Doubled>(), Some(Doubled(42)));
# });
```

## Tasks

`#[tasklet::task]` goes on a plain `fn` without arguments that returns a `Pipeline`. The
function runs once, when the task is added, to describe the task; the work happens in
the steps. As with steps, the attribute leaves a function of the same name, which
`Scheduler::add` accepts.

### Schedules

Each task takes exactly one schedule:

| Attribute | Runs |
|---|---|
| `#[tasklet::task("0 */5 * * * *")]` or `cron = "..."` | On the cron expression: 6 fields with seconds, or 7 with a year. Checked at compile time |
| `every_seconds = 30` | Every 30 seconds (1 to 59) |
| `every_minutes = 5` | Every 5 minutes, on the minute (1 to 59) |
| `every_hours = 2` | Every 2 hours, on the hour (1 to 23) |
| `hourly_at = 15` | At minute 15 of every hour (0 to 59) |
| `daily_at = "02:30"` | Every day at 02:30 |
| `once` | One time, as soon as the scheduler starts; the task then leaves |

Every schedule is checked at compile time. Schedules are read in the scheduler's timezone: local time for `Scheduler::new()`, or
the zone given to `Scheduler::with_timezone`.

### Parallel tasks

Add `parallel` to start each step as soon as the steps it depends on have finished,
instead of one after the other. The attribute already knows what each step reads and
writes from its argument and return types, so two steps that only read a value run at
the same time:

```rust
use tasklet::prelude::*;

#[derive(Clone)]
struct Orders(Vec<u32>);
struct Revenue(u32);
struct Count(usize);

#[tasklet::step]
async fn load() -> StepResult<Orders> {
    Ok(Orders(vec![120, 80, 45]))
}

#[tasklet::step]
async fn revenue(orders: &Orders) -> StepResult<Revenue> {
    Ok(Revenue(orders.0.iter().sum()))
}

#[tasklet::step]
async fn count(orders: &Orders) -> StepResult<Count> {
    Ok(Count(orders.0.len()))
}

// `revenue` and `count` both wait for `load`, then run together.
#[tasklet::task(every_minutes = 15, parallel)]
fn order_stats() -> Pipeline {
    Pipeline::new().step(load).step(revenue).step(count)
}
# let _ = order_stats;
```

The dependency rules are in [Parallel steps](tasks-and-steps.md#parallel-steps).

### Name and description

The task's name defaults to the function name and must be unique per scheduler; set
another with `name = "..."`. The description defaults to the name; set it with
`description = "..."` or `Pipeline::description`.

```rust
use tasklet::prelude::*;

#[tasklet::step]
async fn vacuum() {}

/// Reclaims space every night.
#[tasklet::task(daily_at = "03:00", name = "db-maintenance", description = "Nightly vacuum")]
fn maintenance() -> Pipeline {
    Pipeline::new().step(vacuum).missed_runs(MissedRunPolicy::Skip {
        grace: Duration::from_secs(600),
    })
}

let scheduler = Scheduler::new().add(maintenance);
```

### Pipeline settings

`Pipeline` accepts every task setting except the schedule and the name: `repeat`,
`timeout`, `retry`, `overlap`, `missed_runs`, `pool`, `history_limit`, `blackboard`,
`on_success`, `on_failure` and `on_finish`. They behave as the `TaskBuilder` methods of
the same name, described in [Tasks and steps](tasks-and-steps.md) and
[Scheduling and concurrency](scheduling.md).

## Conditional and optional steps

`step_if(predicate, step)` runs the step only when the predicate returns `true`. The
predicate receives the run's context and usually inspects an earlier step's output with
`TaskContext::with_value`. A step that does not run is recorded as
`StepStatus::Skipped`, and the run continues.

`optional(step)` runs the step normally, retries included, but a final failure does not
fail the run. The step is recorded as `StepStatus::HadErrors` with its reason, the run
continues, and the run's outcome is `RunOutcome::HadErrors`. A fatal error
(`StepError::fatal`) still removes the task.

```rust
use tasklet::prelude::*;

#[derive(Clone)]
struct Reading(u32);

#[tasklet::step]
async fn measure() -> StepResult<Reading> {
    Ok(Reading(42))
}

#[tasklet::step]
async fn raise_alarm(reading: &Reading) {
    log::warn!("reading {} is high", reading.0);
}

#[tasklet::step]
async fn upload_metrics(reading: Reading) -> StepResult {
    let _ = reading;
    Err(StepError::msg("metrics endpoint unreachable"))
}

#[tasklet::task(every_minutes = 1)]
fn monitor() -> Pipeline {
    Pipeline::new()
        .step(measure)
        .step_if(
            |ctx| ctx.with_value(|r: &Reading| r.0 > 40).unwrap_or(false),
            raise_alarm,
        )
        .optional(upload_metrics)
}
```

A step that is skipped or fails as optional produces no output. A later step that needs
that output fails with a "missing input" error at run time. The start-up check cannot
report this case, because the earlier step does produce the value on other runs.

## Resources

A resource is an object shared by every task of a scheduler for its whole lifetime:
a database pool, an HTTP client, configuration. Register it with
`Scheduler::resource(value)`; steps receive it as `Shared<T>`, a cheap `Arc` handle that
dereferences to `T`. Registering a second value of the same type replaces the first.

Resources are read-only. For state that changes, put a synchronised type inside, for
example `tokio::sync::Mutex<T>` or an atomic, as the `Database` in
[`examples/macros_app/steps.rs`](../examples/macros_app/steps.rs) does.

Closure steps and hand-written steps reach resources through `TaskContext::resource`.

## The `Scheduler` front end

`Scheduler` is configured by chaining and started with one of three methods:

| Method | Runs until |
|---|---|
| `run()` | `SchedulerHandle::shutdown` is called |
| `run_until(future)` | The future resolves, or a handle shuts the scheduler down |
| `run_until_ctrl_c()` | Ctrl-C, or a handle shuts the scheduler down. Needs the `macros` or `signal` feature |

Before starting, each of them checks the collected tasks and returns the first error.
Nothing is registered and no event is published when a check fails:

| Problem | Error |
|---|---|
| A task failed to build, for example an invalid cron expression in a builder task | The builder's error |
| Two tasks have the same name | `TaskError::DuplicateTaskName` |
| A task names a pool that was not created with `Scheduler::pool` | `TaskError::UnknownPool` |
| A step reads a value no earlier step of the task writes | `TaskError::MissingStepInput` |
| A step uses a resource that is not registered | `TaskError::MissingResource` |

The input check follows the declared types of `#[tasklet::step]` functions and of
hand-written `Step`s that return a signature. A closure step, or a `Step` without a
signature, can write any value, so after the first such step the input check stops for
that task.

Tasks added later through `Scheduler::spawner` get the same checks, resources included;
a rejected task is reported to `spawn_get_id` and as a `TaskRejected` event.

`TaskError` converts into `std::io::Error`, so a `main` returning `std::io::Result<()>`
can use `?` on the result.

The other methods mirror `TaskScheduler`: `max_concurrent_runs`, `pool`,
`grace_period`, `handle` and `spawner`. `add_task` takes a task built with
`TaskBuilder`, so both styles can share one scheduler:

```rust
use tasklet::prelude::*;

#[tasklet::step]
async fn ping() {}

#[tasklet::task(every_minutes = 1)]
fn heartbeat() -> Pipeline {
    Pipeline::new().step(ping)
}

let scheduler = Scheduler::with_timezone(chrono::Utc)
    .add(heartbeat)
    .add_task(
        TaskBuilder::new(chrono::Utc)
            .every_hours(1)
            .name("hourly")
            .add_step("tick", |_ctx| async { Ok(TaskStepStatusOk::Success) })
            .build(),
    )
    .pool("database", 2)
    .max_concurrent_runs(8);
let _handle = scheduler.handle();
```

## Rules and limits

* **Crate name.** The generated code refers to `::tasklet`. A crate that re-exports
  tasklet, or a renamed dependency, passes the path with `crate`:
  `#[tasklet::step(crate = "::my_framework::tasklet")]`. `#[tasklet::task]` and
  `#[tasklet::main]` take the same argument.
* **One value per type.** Values and resources are keyed by type. Use newtypes to keep
  two values of the same type apart.
* **Missing inputs at run time.** A value that a skipped or failed optional step did not
  produce makes the later step fail with "missing input". The failure is permanent: the
  step is not retried, and the run fails (or continues, for an optional step).
* **Lifetimes.** Values live for one run, resources for the scheduler's lifetime, and
  the task-level `Blackboard` across runs.

## Without the macros

Typed steps, `Pipeline`, resources, `step_if`, `optional` and `Scheduler` are all
available without the `macros` feature. A step is any type implementing `Step`: `call`
starts one attempt, and `signature` declares what it reads, uses and writes. A step that
returns `None` from `signature` (the default) is not checked, like a closure step:

```rust
use std::borrow::Cow;
use tasklet::prelude::*;
use tasklet::step::StepSignature;
use tasklet::task::StepFuture;

struct Prices(Vec<u32>);
struct TaxRate(u32);

struct AddTax;

impl Step for AddTax {
    fn name(&self) -> Cow<'static, str> {
        "add tax".into()
    }

    fn signature(&self) -> Option<StepSignature> {
        Some(StepSignature::new().reads::<Prices>().uses::<TaxRate>().writes::<u32>())
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        Box::pin(async move {
            let rate = ctx.resource::<TaxRate>().map(|r| r.0).unwrap_or(0);
            let net: u32 = ctx
                .with_value(|p: &Prices| p.0.iter().sum())
                .ok_or_else(|| TaskStepStatusErr::error("no prices"))?;
            ctx.set_value(net + net * rate / 100);
            Ok(TaskStepStatusOk::Success)
        })
    }
}

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(10)
    .add_step("load", |ctx| async move {
        ctx.set_value(Prices(vec![100, 250]));
        Ok(TaskStepStatusOk::Success)
    })
    .step(AddTax)
    .build();
```

A runnable version is [`examples/steps_without_macros.rs`](../examples/steps_without_macros.rs).

## Runnable examples

| Example | Shows |
|---|---|
| [`macros_app`](../examples/macros_app) | An application split into `steps.rs`, `tasks.rs` and `main.rs`, with a shared resource, conditional and optional steps |
| [`typed_steps_and_resources`](../examples/typed_steps_and_resources.rs) | Each kind of step argument and the `?` operator |
| [`conditional_and_optional_steps`](../examples/conditional_and_optional_steps.rs) | `step_if` and `optional`, and how they appear in run reports |
| [`steps_without_macros`](../examples/steps_without_macros.rs) | A hand-written `Step`, a `Pipeline` and the `Scheduler` front end without the `macros` feature |
| [`parallel_steps`](../examples/parallel_steps.rs) | A `parallel` task whose independent steps run at the same time |
| [`testing_steps`](../examples/testing_steps.rs) | `TestRun` on a step, a pipeline and a `#[tasklet::task]` |

Run all but `steps_without_macros` with `--features macros`, for example
`cargo run --example macros_app --features macros`.
