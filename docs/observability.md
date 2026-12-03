# Observability

A `SchedulerHandle` answers two kinds of questions: what the tasks look like now
(snapshots) and what has changed (events). This page also lists the types involved and
how to serialize them.

## Snapshots

The handle reads each task's shared state directly; no call waits for the scheduler
loop. Every method also works before `run()` is called, because tasks are registered
when `add_task` returns.

| Method | Returns |
|---|---|
| `task_count()` | Number of registered tasks |
| `statuses()` | A `TaskState` for every registered task |
| `state_of(id)` | `Option<TaskState>` |
| `status_of(id)`, `status_of_name(name)` | `Option<Status>` |
| `id_of_name(name)` | `Option<usize>` |
| `history(id)` | `Vec<RunRecord>`, oldest first |
| `step_states(id)` | `Vec<StepState>`, one per step |

```rust
use tasklet::TaskScheduler;

let scheduler = TaskScheduler::default(chrono::Utc);
let handle = scheduler.handle();

// From anywhere, for example a metrics endpoint:
println!("{} task(s) live", handle.task_count());
for state in handle.statuses() {
    println!(
        "task {} ({:?}) is {:?}, running: {}, waiting: {}, paused: {}, runs: {}, next: {:?}",
        state.id,
        state.name,
        state.status,
        state.running,
        state.waiting,
        state.paused,
        state.run_count,
        state.next_exec
    );
}
```

### Task state

| `TaskState` field | Meaning |
|---|---|
| `id` | Id assigned by the scheduler |
| `name` | Name, if set |
| `status` | Lifecycle `Status` (`Scheduled` once added) |
| `next_exec` | Next execution time in UTC, or `None` |
| `running` | A run is in progress |
| `waiting` | A run waits for a concurrency permit |
| `paused` | The task is paused |
| `last_outcome` | `RunOutcome` of the most recent finished run, kept even when history is disabled |
| `run_count` | Runs started over the task's lifetime |

### Run history

Each task keeps its most recent runs as `RunRecord`s: 20 by default, set with
`TaskBuilder::history_limit(n)`. Once `run()` returns, the handle has no registered
tasks and `history(id)` is empty; keep `FinishReport::last_run` or the `RunFinished`
events if you need the last run after that. A limit of 0 disables history; `run_count` and
`last_outcome` are still updated. A run in progress appears with `finished_at` and
`outcome` set to `None`.

| `RunRecord` field | Meaning |
|---|---|
| `run_id` | Per-task run counter, from 0 |
| `started_at`, `finished_at` | UTC times; `finished_at` is `None` while running |
| `outcome` | `Success`, `HadErrors`, `Failed`, `ForceRemoved` or `Cancelled`; `None` while running |
| `attempts` | Step attempts in the run, summed over all steps and retries included (a successful two-step run reports 2) |
| `error` | Reason of the failure that ended the run |
| `failed_step` | Index of the step that failed |
| `trigger` | What started the run: `RunTrigger::Scheduled`, `Triggered` (through the handle) or `Queued` (requested or due while the previous run was in progress) |
| `scheduled_for` | The schedule slot of a scheduled run, in UTC; `None` for triggered and queued runs |

`record.duration()` is the run's wall-clock time (`None` while it runs), and
`record.delay()` how late a scheduled run started after its slot: time spent waiting for
a concurrency permit, for the previous run, or for a busy process.

### Step states

`step_states(id)` changes live while a run is in progress: a finished early step shows
`Succeeded` while a later step is still `Pending`. Between runs it holds the final state
of the most recent run. Before the first run every step is `Pending`.

| `StepState` field | Meaning |
|---|---|
| `index` | Zero-based position |
| `description` | Text passed to `add_step`, if any |
| `status` | `Pending`, `Running`, `Succeeded`, `HadErrors`, `Failed`, `Skipped` or `Cancelled` |
| `attempts` | Attempts in this run, 0 if the step has not started |
| `error` | Reason of the step's last failed attempt in this run |
| `started_at` | When the step's first attempt started (UTC); `None` if it did not start |
| `finished_at` | When the step reached its final state (UTC); `None` while it runs and for steps that never started |

`state.duration()` is the time from the first attempt to the final state, retries and
backoff included. `Skipped` means an earlier step failed or a `step_if` condition did
not hold; `Cancelled` means the run was cancelled or the task was being stopped. See
[Control and shutdown](control-and-shutdown.md#cooperative-cancellation).

## Events

`handle.subscribe()` returns a `tokio::sync::broadcast::Receiver<SchedulerEvent>`. The
receiver gets every event published after the call; subscribe before `add_task` to see
the `TaskAdded` events.

```rust
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{SchedulerEvent, TaskBuilder, TaskScheduler};
use tokio::sync::broadcast::error::RecvError;

#[tokio::main]
async fn main() {
    let mut scheduler = TaskScheduler::default(chrono::Utc);
    let mut events = scheduler.handle().subscribe();

    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(SchedulerEvent::RunFinished { report }) => {
                    println!(
                        "task {} run {}: {:?}",
                        report.task_id, report.record.run_id, report.record.outcome
                    );
                }
                Ok(SchedulerEvent::TaskRejected { task_name, reason }) => {
                    eprintln!("rejected {task_name:?}: {reason}");
                }
                // The last event of a scheduler run.
                Ok(SchedulerEvent::SchedulerStopped) => break,
                Ok(_) => {}
                Err(RecvError::Lagged(missed)) => eprintln!("missed {missed} event(s)"),
                Err(RecvError::Closed) => break,
            }
        }
    });

    scheduler
        .add_task(
            TaskBuilder::new(chrono::Utc)
                .every_seconds(2)
                .add_step("work", |_ctx| async { Ok(Success) })
                .build(),
        )
        .unwrap();
    scheduler.run().await;
}
```

| Event | Published when |
|---|---|
| `SchedulerStarted` | `run()` or `run_until()` started |
| `SchedulerStopped` | Every task has stopped and `run()` or `run_until()` is about to return; the last event of a scheduler run |
| `TaskAdded { task_id, task_name }` | A task is registered |
| `TaskRejected { task_name, reason }` | A task from a `TaskGenerator` or `TaskSpawner` could not be added |
| `TaskPaused`, `TaskResumed`, `TaskTriggered` `{ task_id, task_name }` | The handle paused, resumed or triggered the task |
| `RunStarted { task_id, task_name, run_id, trigger, scheduled_for }` | A run started (after any wait for a permit); `trigger` and `scheduled_for` as in `RunRecord` |
| `RunSkipped { task_id, task_name, scheduled_for }` | The missed-run policy skipped a late run |
| `StepStarted { task_id, task_name, run_id, step_index, attempt }` | A step attempt started |
| `StepFinished { task_id, task_name, run_id, step }` | A step that started reached its final state for the run, including a step cancelled during a retry backoff |
| `RunFinished { report }` | A run finished; `report` is the same `RunReport` the callbacks receive |
| `TaskRemoved { task_id, task_name, reason }` | The task left the scheduler, with its `FinishReason`; published once per task. `FinishReason::Panicked` means the task's driver stopped unexpectedly, which only an internal bug can cause |

Order within a run: `RunStarted`, then `StepStarted` for each attempt and `StepFinished`
for each step that ran, then `RunFinished`. In a [parallel](tasks-and-steps.md#parallel-steps) task the step events of
different steps interleave. `on_success` or `on_failure` runs after `RunFinished` is
published.
Steps that never started (`Skipped`, or `Cancelled` before starting) get no step event;
their final state is in `report.steps`. A run cancelled with `SchedulerHandle::cancel`
always publishes `RunFinished`, with outcome `Cancelled`. When a whole task is stopped and
its run is aborted at the end of the grace period, no `RunFinished` is published; its
`TaskRemoved` still arrives.

`SchedulerEvent::task_id()` returns the event's task id, or `None` for `TaskRejected`,
`SchedulerStarted` and `SchedulerStopped`.

### Delivery

- Each subscriber can fall up to `tasklet::events::EVENT_CAPACITY` (1024) events behind.
  A subscriber that falls further behind gets `RecvError::Lagged(n)` with the number of
  events it missed, then continues with the oldest event still buffered.
- `recv()` returns `RecvError::Closed` once the scheduler, every handle and every task
  have been dropped.
- Publishing with no subscriber costs almost nothing, so there is no switch to turn
  events off.

## Serialization

With the `serde` feature, these types implement `Serialize` and `Deserialize`:
`TaskState`, `Status`, `StepState`, `StepStatus`, `RunRecord`, `RunOutcome`,
`RunTrigger`, `RunReport`, `FinishReport`, `FinishReason` and `SchedulerEvent`. A control plane can
forward them as they are, for example as JSON over Server-Sent Events.

```toml
[dependencies]
tasklet = { version = "0.8.0", features = ["serde"] }
serde_json = "1"
```

```rust
use tasklet::TaskScheduler;

let scheduler = TaskScheduler::default(chrono::Utc);
let handle = scheduler.handle();
let body = serde_json::to_string(&handle.statuses()).unwrap();
println!("{body}");

let mut events = handle.subscribe();
while let Ok(event) = events.recv().await {
    println!("{}", serde_json::to_string(&event).unwrap());
}
```

## Matching on these types

`TaskState`, `StepState`, `RunRecord`, `RunReport`, `FinishReport`, `StepStatus`,
`RunOutcome`, `RunTrigger`, `FinishReason`, `MissedRunPolicy`, `TaskStepStatusErr` and
`SchedulerEvent` are
`#[non_exhaustive]`. Read their fields freely, but add a wildcard arm (`_ => ..`) when
matching on the enums, and use `..` when destructuring the structs. Later releases can
then add fields and variants without breaking your code.

## Logging

The crate logs through the [`log`](https://docs.rs/log) facade; install a logger such as
`simple_logger` or `env_logger` to see the output. Failed steps log at `error`, retries,
timeouts and rejected tasks at `warn`, and scheduler start and stop at `info`. Per-run
detail is at `debug`.

## Tracing

With the `tracing` feature, every run opens a `tasklet.run` span and every step attempt a
`tasklet.step` span inside it. Anything a step logs or traces through
[`tracing`](https://docs.rs/tracing) is then attributed to its task, run, step and
attempt, and an OpenTelemetry layer (`tracing-opentelemetry`) turns the spans into
traces without tasklet depending on OpenTelemetry.

| Span | Fields |
|---|---|
| `tasklet.run` | `task_id`, `task_name` (empty if unset), `run_id`, `trigger`, `outcome` (recorded when the run ends) |
| `tasklet.step` | `step_index`, `step` (its name), `attempt` |

Each run also emits two `DEBUG` events inside its span: `step finished` (with `status`,
`attempts`, `duration_ms` and `error`) and `run finished` (with `attempts`, `duration_ms`
and `error`).

```toml
[dependencies]
tasklet = { version = "0.8.0", features = ["tracing"] }
tracing-subscriber = "0.3"
```

## Metrics

With the `metrics` feature, tasklet records runs and steps through the
[`metrics`](https://docs.rs/metrics) facade. Install any recorder, for example
`metrics-exporter-prometheus`, to collect them; without one, recording costs almost
nothing. The `task` label is the task's name, or its id when it has none.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `tasklet_runs_total` | counter | `task`, `outcome` | Finished runs |
| `tasklet_run_duration_seconds` | histogram | `task`, `outcome` | Run duration |
| `tasklet_run_delay_seconds` | histogram | `task` | How late scheduled runs started after their slot |
| `tasklet_runs_in_progress` | gauge | `task` | Runs executing now |
| `tasklet_step_attempts_total` | counter | `task`, `step` | Step attempts, retries included |
| `tasklet_steps_total` | counter | `task`, `step`, `status` | Steps that reached a final state |
| `tasklet_step_duration_seconds` | histogram | `task`, `step`, `status` | Step duration, from first attempt to final state |

`outcome` and `status` hold the `Debug` names of `RunOutcome` and `StepStatus`, for
example `Success` and `Succeeded`. Keep the number of distinct task and step names
bounded: each name is a label value, and a task created per request with a unique name
would create a new series every time.

## Runnable examples

- [`examples/events_and_cancellation.rs`](../examples/events_and_cancellation.rs): following a scheduler through its event stream.
- [`examples/control_and_observability.rs`](../examples/control_and_observability.rs): task states and run history.
- [`examples/schedule_helpers_and_streaming.rs`](../examples/schedule_helpers_and_streaming.rs): live step states during a run.
- [`examples/telemetry.rs`](../examples/telemetry.rs): tracing spans and metrics (`--features tracing,metrics`).
