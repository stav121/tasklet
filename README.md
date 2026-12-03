<p align="center">
    <img src="tasklet-logo.png">
</p>

[![CircleCI](https://img.shields.io/circleci/build/github/stav121/tasklet?style=for-the-badge&logo=circleci)](https://circleci.com/gh/stav121/tasklet)
![Crates.io](https://img.shields.io/crates/d/tasklet?style=for-the-badge&color=blue&logo=owncloud)
![Crates.io](https://img.shields.io/crates/v/tasklet?style=for-the-badge&color=orange&logo=rust)
![GitHub last commit](https://img.shields.io/github/last-commit/stav121/tasklet?style=for-the-badge&color=purple&logo=git&logoColor=white)
[![Codecov](https://img.shields.io/codecov/c/github/stav121/tasklet?style=for-the-badge&logo=codecov&logoColor=white)](https://codecov.io/gh/stav121/tasklet)
[![License](https://img.shields.io/github/license/stav121/tasklet?style=for-the-badge&color=lightgrey&logo=amazoniam&logoColor=white)](https://github.com/stav121/tasklet/blob/main/LICENSE)
[![GitHub issues](https://img.shields.io/github/issues/stav121/tasklet?style=for-the-badge&color=yellow&logo=github)](https://github.com/stav121/tasklet/issues)

An asynchronous, cron-style task scheduler for Tokio.

## About

`tasklet` runs scheduled tasks inside a Tokio runtime. A task is a cron schedule plus a
list of async steps; each task runs in its own Tokio task, so a slow task never delays
the others. Tasks can retry, time out, report what happened through callbacks and
events, and be paused, triggered or removed while the scheduler runs.

With the `macros` feature, steps are plain `async fn`s that any task can reuse, pass
typed values to each other and receive shared resources such as a connection pool.

> **Upgrading from 0.7.x?** 0.8.0 adds parallel steps, one-shot tasks, cancelling a
> single run, tracing and metrics, and a test harness. Run values must now be `Sync`, and
> a few matches need a wildcard. Follow the [migration guide](docs/MIGRATION.md).

## Installation

In your `Cargo.toml` add:

```toml
[dependencies]
tasklet = "0.8.0"
```

To write steps and tasks with the attribute macros `#[tasklet::step]`,
`#[tasklet::task]` and `#[tasklet::main]`, enable the `macros` feature:

```toml
[dependencies]
tasklet = { version = "0.8.0", features = ["macros"] }
```

To derive `serde` on the observable state types and events (`TaskState`, `RunRecord`,
`StepState`, `SchedulerEvent`, ...) for a control plane or API, enable the optional
`serde` feature:

```toml
[dependencies]
tasklet = { version = "0.8.0", features = ["serde"] }
```

`tasklet` needs a Tokio runtime but enables only the Tokio features it uses itself. With
the `macros` feature, `#[tasklet::main]` starts the runtime and no direct Tokio
dependency is needed. The builder examples below also need Tokio's `macros` and `rt-multi-thread` features
(`signal` for Ctrl-C handling), and `chrono` for the timezone:

```toml
[dependencies]
chrono = "0.4"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

The minimum supported Rust version is set by `rust-version` in `Cargo.toml`.

### Dependencies

| library   | version  |
|-----------|----------|
| cron      | 0.15.0   |
| chrono    | 0.4.42   |
| log       | 0.4.29   |
| tokio     | 1.48.0   |
| thiserror | 2.0.17   |
| fastrand  | 2.3      |
| serde     | 1.0 (optional, `serde` feature) |
| tasklet-macros | 0.8.0 (optional, `macros` feature) |
| tracing   | 0.1 (optional, `tracing` feature) |
| metrics   | 0.24 (optional, `metrics` feature) |

Features: `macros` (the attribute macros, a multi-thread Tokio runtime and Ctrl-C
handling), `signal` (Ctrl-C handling only, for `Scheduler::run_until_ctrl_c`), `serde`,
`tracing` (a span per run and per step attempt) and `metrics` (run and step counters and
histograms).

## Example

Steps are `async fn`s; their arguments come from earlier steps (by type) or from
resources registered on the scheduler. A task lists its steps and carries its schedule.
`run_until_ctrl_c` checks every task before starting: a step that needs a value no
earlier step produces, or a resource nobody registered, is reported as an error before
anything runs.

```rust
use tasklet::prelude::*;

struct Database {
    url: String,
}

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

#[tasklet::step]
async fn notify_team(orders: &NewOrders) -> StepResult {
    log::info!("{} orders exported", orders.0.len());
    Ok(())
}

/// Every minute, at second 0.
#[tasklet::task("0 * * * * *")]
fn export_orders() -> Pipeline {
    Pipeline::new()
        .step(open_connection)
        .step(fetch_new_orders)
        // Runs only when there is something to export.
        .step_if(
            |ctx| ctx.with_value(|o: &NewOrders| !o.0.is_empty()).unwrap_or(false),
            mark_exported,
        )
        // A failed notification does not fail the run.
        .optional(notify_team)
        .overlap(OverlapPolicy::Skip)
}

#[tasklet::main]
async fn main() -> std::io::Result<()> {
    Scheduler::new()
        .add(export_orders)
        .resource(Database { url: "postgres://localhost/shop".into() })
        .max_concurrent_runs(4)
        .run_until_ctrl_c()
        .await?;
    Ok(())
}
```

The [macro guide](docs/macros.md) explains every argument kind, the attributes, and the
checks. [`examples/macros_app`](examples/macros_app) is the same idea split into
`steps.rs`, `tasks.rs` and `main.rs`.

### Without the macros

The builder API underneath works without the `macros` feature. A task with two steps
that runs at second 1 of every minute; the second step fails on every other run. More
programs are in the [examples](examples) folder.

```rust
use log::info;
use simple_logger::SimpleLogger;
use tasklet::task::TaskStepStatusErr::Error;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{TaskBuilder, TaskScheduler};

#[tokio::main]
async fn main() {
    SimpleLogger::new().init().unwrap();

    let mut exec_count = 0;
    let mut scheduler = TaskScheduler::default(chrono::Local);

    scheduler
        .add_task(
            TaskBuilder::new(chrono::Local)
                .every("1 * * * * * *")
                .description("A simple task")
                .add_step("Step 1", |_ctx| async {
                    info!("Hello from step 1");
                    Ok(Success)
                })
                .add_step("Step 2", move |_ctx| {
                    // Snapshot the counter for this run, then advance it. The async block
                    // owns the snapshot, so the returned future is `'static`.
                    let count = exec_count;
                    exec_count += 1;
                    async move {
                        if count % 2 == 0 {
                            Err(Error("even run".into()))
                        } else {
                            info!("Hello from step 2");
                            Ok(Success)
                        }
                    }
                })
                .build(),
        )
        .unwrap();

    // Runs until a shutdown is requested through a `SchedulerHandle`.
    scheduler.run().await;
}
```

## Features

### Reusable, typed steps

A `Step` is a value any task can use: an `async fn` marked `#[tasklet::step]`, or a type
implementing the trait. Steps pass typed values to each other (`&T`, `&mut T` or a
clone), receive scheduler resources as `Shared<T>`, and can carry their own timeout and
retry policy. `step_if` runs a step only when a condition holds, and `optional` keeps a
failing step from failing the run. See the [macro guide](docs/macros.md).

### Parallel steps

Mark a task `parallel` and each step starts as soon as the steps it depends on have
finished. Dependencies come from the step signatures: steps that only read a value run
at the same time, and a step that writes or changes a value waits for the steps before
it that use the value. See [Parallel steps](docs/tasks-and-steps.md#parallel-steps).

```rust
use tasklet::prelude::*;

#[derive(Clone)]
struct Orders(Vec<u32>);

#[tasklet::step]
async fn load() -> StepResult<Orders> {
    Ok(Orders(vec![120, 80]))
}

#[tasklet::step]
async fn revenue(orders: &Orders) -> StepResult<u32> {
    Ok(orders.0.iter().sum())
}

#[tasklet::step]
async fn count(orders: &Orders) -> StepResult<usize> {
    Ok(orders.0.len())
}

// `revenue` and `count` run together once `load` has finished.
#[tasklet::task(every_minutes = 15, parallel)]
fn order_stats() -> Pipeline {
    Pipeline::new().step(load).step(revenue).step(count)
}
```

### Async steps with context

Every step is a closure that returns a future, so it can `.await` I/O and timers. It
receives a `TaskContext` with the task id and name, the run id, the step index, the
attempt number, a task-level `Blackboard` shared across runs and a per-run store for
passing values between steps. Details: [Tasks and steps](docs/tasks-and-steps.md).

```rust
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::TaskBuilder;

let _task = TaskBuilder::new(chrono::Utc)
    .every_seconds(30)
    .add_step("produce", |ctx| async move {
        ctx.run_store().set("rows", 42u32);
        Ok(Success)
    })
    .add_step("consume", |ctx| async move {
        let rows = ctx.run_store().get::<u32>("rows").unwrap_or(0);
        println!("run {} attempt {}: {} rows", ctx.run_id(), ctx.attempt(), rows);
        Ok(Success)
    })
    .build();
```

### Failures, retries, timeouts and callbacks

A step fails with `TaskStepStatusErr::error(reason)` (retryable),
`TaskStepStatusErr::permanent(reason)` (not retried) or
`TaskStepStatusErr::error_delete(reason)` (removes the task). Timeouts apply to each step
attempt; a `RetryPolicy` retries failed attempts with fixed or exponential backoff and
optional jitter. Callbacks receive a report of the run or of why the task left.

```rust
use std::time::Duration;
use tasklet::task::TaskStepStatusErr;
use tasklet::{RetryPolicy, TaskBuilder};

let _task = TaskBuilder::new(chrono::Utc)
    .every_minutes(1)
    .timeout(Duration::from_secs(5))
    .retry(RetryPolicy::exponential(3, Duration::from_millis(100), 2))
    .add_step("call API", |_ctx| async {
        Err(TaskStepStatusErr::error("upstream returned 503"))
    })
    .on_success(|report| async move { println!("run {} ok", report.record.run_id) })
    .on_failure(|report| async move { eprintln!("failed: {:?}", report.record.error) })
    .on_finish(|report| async move { println!("task left: {:?}", report.reason) })
    .build();
```

### Scheduling

Use a cron expression with `every(..)`, or a helper: `every_seconds`, `every_minutes`,
`every_hours`, `hourly_at` and `daily_at`. The scheduler sleeps until the next task is
due, so runs start on their slot. `OverlapPolicy` decides what happens when a slot comes
due while the previous run is still going, and `MissedRunPolicy` what happens to a run
that starts late. `once()` runs a task one time as soon as possible and `at(time)` one
time at a given moment. Details: [Scheduling and concurrency](docs/scheduling.md).

```rust
use std::time::Duration;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{MissedRunPolicy, OverlapPolicy, TaskBuilder};

let _task = TaskBuilder::new(chrono::Local)
    .daily_at(9, 30)
    .overlap(OverlapPolicy::Queue)
    .missed_runs(MissedRunPolicy::Skip { grace: Duration::from_secs(60) })
    .add_step("report", |_ctx| async { Ok(Success) })
    .build();
```

### Concurrency limits

Cap the runs in progress across the scheduler, or per named pool.

```rust
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{TaskBuilder, TaskScheduler};

let mut scheduler = TaskScheduler::default(chrono::Utc);
scheduler.max_concurrent_runs(8).add_pool("database", 2);
scheduler
    .add_task(
        TaskBuilder::new(chrono::Utc)
            .every_minutes(5)
            .pool("database")
            .add_step("vacuum", |_ctx| async { Ok(Success) })
            .build(),
    )
    .unwrap();
```

### Runtime control and graceful shutdown

A `SchedulerHandle` pauses, resumes, triggers, cancels the current run of, and removes
tasks by id or name, and shuts the scheduler down. Removal and shutdown are cooperative: steps see the request through
`ctx.is_cancelled()` or `ctx.cancelled().await`, runs in progress get a grace period
(5 seconds by default, set with `TaskScheduler::grace_period`) and are aborted after it.
Details: [Control and shutdown](docs/control-and-shutdown.md).

```rust
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{TaskBuilder, TaskScheduler};

#[tokio::main]
async fn main() {
    let mut scheduler = TaskScheduler::default(chrono::Utc);
    scheduler
        .add_task(
            TaskBuilder::new(chrono::Utc)
                .name("report")
                .every_minutes(1)
                .add_step("Step", |_ctx| async { Ok(Success) })
                .build(),
        )
        .unwrap();

    let handle = scheduler.handle();
    tokio::spawn(async move {
        handle.trigger_name("report"); // run once now, off-schedule
        tokio::signal::ctrl_c().await.ok();
        handle.shutdown();
    });

    scheduler.run().await; // returns once the shutdown has completed
}
```

`TaskScheduler` is `Send`, so it can also run in a spawned Tokio task. Use
`scheduler.run_until(future)` to stop on any future, such as a timer or an OS signal.

### Observability

The handle reports each task's state, its recent run history and the live state of its
steps. `handle.subscribe()` returns a broadcast receiver of `SchedulerEvent`s (task
added, run started, step finished, run finished, task removed, ...). Details:
[Observability](docs/observability.md).

```rust
use tasklet::{SchedulerEvent, TaskScheduler};

let scheduler = TaskScheduler::default(chrono::Utc);
let handle = scheduler.handle();

for state in handle.statuses() {
    println!("task {} is {:?} (running: {})", state.id, state.status, state.running);
}

let mut events = handle.subscribe();
tokio::spawn(async move {
    while let Ok(event) = events.recv().await {
        if let SchedulerEvent::RunFinished { report } = event {
            println!("task {} finished run {}", report.task_id, report.record.run_id);
        }
    }
});
```

With the `tracing` feature, every run and every step attempt gets a span, so a step's own
logs and traces carry the task, run, step and attempt. With the `metrics` feature, run
and step counts and durations are recorded through the `metrics` facade for any
exporter, such as Prometheus. Each `StepState` and `RunRecord` also carries its start
and end times.

### Testing

`tasklet::testing::TestRun` runs a step, a pipeline or a task once in a test, with the
values and resources you give it, and returns each step's final state and the values the
run produced. See [Testing](docs/testing.md).

```rust
use tasklet::prelude::*;
use tasklet::testing::TestRun;

#[tasklet::step]
async fn double(input: &u32) -> StepResult<u64> {
    Ok(u64::from(*input) * 2)
}

#[tokio::test]
async fn doubles() {
    let report = TestRun::new().value(21u32).run_step(double).await.unwrap();
    assert_eq!(report.value::<u64>(), Some(42));
}
```

### Adding tasks at runtime

`scheduler.spawner()` returns a cloneable, `Send` `TaskSpawner` that adds fully built
tasks to a running scheduler. A `TaskGenerator` adds tasks from a discovery closure on
its own schedule. See [Adding tasks](docs/scheduling.md#adding-tasks).

## Documentation

- [Guides](docs/README.md): the attribute macros, tasks and steps, scheduling and
  concurrency, control and shutdown, observability, testing.
- [Migration guide](docs/MIGRATION.md): code changes for 0.7.x to 0.8.0 and earlier
  breaking releases.
- [API reference](https://docs.rs/tasklet) on docs.rs.
- [Examples](examples): runnable programs, started with `cargo run --example <name>`
  (add `--features macros` for the ones that use the macros).

## Author

Stavros Grigoriou ([stav121](https://github.com/stav121))
