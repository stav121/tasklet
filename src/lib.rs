//! An asynchronous, cron-style task scheduler for Tokio.
//!
//! A task is a cron schedule plus a list of async steps. [`TaskBuilder`] builds tasks,
//! [`TaskScheduler`] runs them (each task in its own Tokio task, so a slow task never
//! delays the others), and a [`SchedulerHandle`] observes and controls the scheduler
//! while it runs.
//!
//! # Highlights
//!
//! * **Async steps.** Every step is a closure returning a future, so it can `.await`
//!   I/O and timers without blocking the runtime. Each step receives a [`TaskContext`]
//!   with the task id and name, run id, step index and attempt, a task-level
//!   [`Blackboard`] shared across runs, and a per-run store for passing values between
//!   steps.
//! * **Failures with reasons.** A step fails with
//!   [`TaskStepStatusErr::error`](task::TaskStepStatusErr::error) (retryable) or
//!   [`TaskStepStatusErr::error_delete`](task::TaskStepStatusErr::error_delete)
//!   (removes the task). The reason is kept in [`StepState::error`] and
//!   [`RunRecord::error`].
//! * **Timeouts, retries and callbacks.** Set a per-attempt [`TaskBuilder::timeout`], a
//!   [`RetryPolicy`] (with optional [`Jitter`]) through [`TaskBuilder::retry`], and async
//!   callbacks: [`TaskBuilder::on_success`] and [`on_failure`](TaskBuilder::on_failure)
//!   receive a [`RunReport`], [`on_finish`](TaskBuilder::on_finish) receives a
//!   [`FinishReport`] with the [`FinishReason`].
//! * **Scheduling.** Use cron expressions or the helpers [`TaskBuilder::every_seconds`],
//!   [`every_minutes`](TaskBuilder::every_minutes), [`every_hours`](TaskBuilder::every_hours),
//!   [`hourly_at`](TaskBuilder::hourly_at) and [`daily_at`](TaskBuilder::daily_at). The
//!   scheduler sleeps until the next task is due, so runs start on their slot. An
//!   [`OverlapPolicy`] decides what happens when a slot comes due during a run, and a
//!   [`MissedRunPolicy`] what happens to a run that starts late. [`TaskBuilder::once`]
//!   and [`TaskBuilder::at`] run a task one time.
//! * **Parallel steps.** [`TaskBuilder::parallel`] starts each step as soon as the steps
//!   it depends on have finished; dependencies come from the steps'
//!   [`StepSignature`](step::StepSignature)s.
//! * **Concurrency limits.** Cap runs in progress with
//!   [`TaskScheduler::max_concurrent_runs`], or per named pool with
//!   [`TaskScheduler::add_pool`] and [`TaskBuilder::pool`].
//! * **Runtime control.** Name a task with [`TaskBuilder::name`] and pause, resume,
//!   trigger or remove it through a [`SchedulerHandle`], by id or by name, or cancel only
//!   its current run with [`SchedulerHandle::cancel`]. Add tasks to
//!   a running scheduler with a [`TaskSpawner`] from [`TaskScheduler::spawner`], or from
//!   a [`TaskGenerator`].
//! * **Graceful shutdown.** [`SchedulerHandle::shutdown`] or
//!   [`TaskScheduler::run_until`] stop the scheduler. Removed and stopping tasks see the
//!   request through [`TaskContext::is_cancelled`] and [`TaskContext::cancelled`]; runs
//!   in progress get a [grace period](TaskScheduler::grace_period) (5 seconds by default)
//!   and are aborted after it. `TaskScheduler` is `Send`, so it can run inside
//!   `tokio::spawn`.
//! * **Observability.** Read task snapshots ([`SchedulerHandle::statuses`]), run history
//!   ([`SchedulerHandle::history`]) and live step states
//!   ([`SchedulerHandle::step_states`]), or subscribe to a stream of [`SchedulerEvent`]s
//!   with [`SchedulerHandle::subscribe`]. With the `serde` feature, these types implement
//!   `Serialize` and `Deserialize`. The `tracing` feature adds a span per run and per
//!   step attempt, and the `metrics` feature records run and step counts and durations.
//! * **Testing.** [`testing::TestRun`] runs a step, a pipeline or a task once in a test.
//!
//! Guides and the migration guide for each breaking release are in the
//! [`docs` folder](https://github.com/stav121/tasklet/tree/main/docs) of the repository.
//!
//! # Example
//!
//! ```no_run
//! use tasklet::task::TaskStepStatusErr;
//! use tasklet::task::TaskStepStatusOk::Success;
//! use tasklet::{TaskBuilder, TaskScheduler};
//!
//! #[tokio::main]
//! async fn main() {
//!     let mut scheduler = TaskScheduler::default(chrono::Local);
//!     scheduler
//!         .add_task(
//!             TaskBuilder::new(chrono::Local)
//!                 .every("1 * * * * * *")
//!                 .description("A simple task")
//!                 .add_step("Step 1", |_ctx| async { Ok(Success) })
//!                 .add_step("Step 2", |ctx| async move {
//!                     if ctx.run_id() % 2 == 0 {
//!                         Ok(Success)
//!                     } else {
//!                         Err(TaskStepStatusErr::error("odd run"))
//!                     }
//!                 })
//!                 .on_failure(|report| async move {
//!                     eprintln!("run failed: {:?}", report.record.error);
//!                 })
//!                 .build(),
//!         )
//!         .unwrap();
//!
//!     // Stop after an hour; a run in progress gets the grace period to finish.
//!     let handle = scheduler.handle();
//!     tokio::spawn(async move {
//!         tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
//!         handle.shutdown();
//!     });
//!
//!     scheduler.run().await;
//! }
//! ```

mod app;
mod blackboard;
mod builders;
mod cancel;
pub mod errors;
pub mod events;
mod generator;
mod limits;
mod pipeline;
pub mod retry;
mod scheduler;
pub mod step;
pub mod task;
pub mod testing;

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod step_tests;
mod telemetry;

pub use app::Scheduler;
pub use blackboard::Blackboard;
pub use builders::TaskBuilder;
pub use errors::{TaskError, TaskResult};
pub use events::SchedulerEvent;
pub use generator::TaskGenerator;
pub use pipeline::{IntoTask, Pipeline, TaskToken};
pub use retry::{Backoff, Jitter, RetryPolicy};
pub use scheduler::{SchedulerHandle, TaskScheduler, TaskSpawner, TaskState};
pub use step::{Shared, Step, StepError, StepResult};

#[doc(hidden)]
pub use step::__private;

/// Turn an `async fn` into a reusable [`Step`] (feature `macros`).
///
/// The attribute moves the function's body into a hidden type that implements [`Step`]
/// and leaves a function of the same name in its place, so the name is passed to
/// [`Pipeline::step`] or [`TaskBuilder::step`] like any value. That function only
/// serves as a step (its argument, [`StepToken`](step::StepToken), cannot be built
/// outside tasklet). To unit test a step's logic, put it in a plain function and call
/// that from the step.
///
/// # Arguments of the function
///
/// | Argument | Supplied from |
/// |---|---|
/// | `&T` | the value of type `T` an earlier step of the run produced, borrowed |
/// | `&mut T` | the same value, mutably borrowed; changes are seen by later steps |
/// | `T` | a clone of that value (`T: Clone`) |
/// | [`Shared<T>`] | the resource of type `T` registered on the scheduler |
/// | `&TaskContext` or `TaskContext` (also spelled `Ctx`) | the step's [`TaskContext`] |
///
/// Borrowed values are handed back to the run when the step ends, also when it fails,
/// times out or panics, so a retried step finds its inputs again. A step can take each
/// value type once: the attribute rejects the same type written twice, and a step that
/// still borrows one value twice (through a type alias, for example) fails with an
/// error instead of waiting. Arguments must be sized, owned types (`String`, not
/// `&str`), and the type names `Ctx` and `TaskContext` always mean the context.
///
/// # Return type
///
/// `()`, or `Result<T, E>` where `E` converts into
/// [`TaskStepStatusErr`](task::TaskStepStatusErr) ([`StepError`] and `TaskStepStatusErr`
/// do). The `Ok` value is stored under its type for later steps; `()` stores nothing.
/// [`StepResult<T>`] is `Result<T, StepError>`, and any `std::error::Error` converts
/// into [`StepError`] with `?`.
///
/// # Attribute arguments
///
/// * `name = "..."`: the step's name in logs, events and step states. Defaults to the
///   function name.
/// * `timeout = "5s"`: a per-attempt timeout for this step. A string with the unit `ms`,
///   `s`, `m` or `h`, or any `Duration` expression.
/// * `retry = <expr>`: a [`RetryPolicy`] for this step.
///
/// # Examples
///
/// ```
/// use tasklet::prelude::*;
///
/// #[derive(Clone)]
/// struct Orders(Vec<u32>);
///
/// #[tasklet::step(timeout = "5s")]
/// async fn load() -> StepResult<Orders> {
///     Ok(Orders(vec![3, 4]))
/// }
///
/// #[tasklet::step(name = "sum orders", retry = RetryPolicy::fixed(2, Duration::from_millis(10)))]
/// async fn total(orders: &Orders, ctx: &Ctx) -> StepResult<u32> {
///     if ctx.is_cancelled() {
///         return Err(StepError::msg("stopped"));
///     }
///     Ok(orders.0.iter().sum())
/// }
///
/// let _pipeline = Pipeline::new().step(load).step(total);
/// ```
#[cfg(feature = "macros")]
pub use tasklet_macros::step;

/// Turn a function returning a [`Pipeline`] into a scheduled task (feature `macros`).
///
/// The function is a plain `fn` without arguments. It describes the task and runs once,
/// when the task is added. As with steps, the attribute leaves a function of the same
/// name that implements [`IntoTask`], which [`Scheduler::add`] takes.
///
/// # Attribute arguments
///
/// Exactly one schedule:
///
/// * a leading cron string, `#[task("0 */5 * * * *")]`, or `cron = "..."`. Six fields
///   (with seconds) or seven (with year). Checked at compile time.
/// * `every_seconds = N`, `every_minutes = N`, `every_hours = N`, `hourly_at = M`,
///   `daily_at = "HH:MM"`: the [`TaskBuilder`] schedule helpers.
///
/// And optionally:
///
/// * `name = "..."`: the task's unique name. Defaults to the function name.
/// * `description = "..."`: defaults to the name; [`Pipeline::description`] overrides it.
///
/// The timezone is the scheduler's (see [`Scheduler::with_timezone`]).
///
/// # Examples
///
/// ```
/// use tasklet::prelude::*;
///
/// #[tasklet::step]
/// async fn ping() {}
///
/// /// Pings every five minutes, skipping a slot if the previous ping still runs.
/// #[tasklet::task("0 */5 * * * *")]
/// fn heartbeat() -> Pipeline {
///     Pipeline::new().step(ping).overlap(OverlapPolicy::Skip)
/// }
///
/// #[tasklet::task(daily_at = "02:30", name = "nightly-ping")]
/// fn nightly() -> Pipeline {
///     Pipeline::new().step(ping)
/// }
///
/// let _scheduler = Scheduler::new().add(heartbeat).add(nightly);
/// ```
#[cfg(feature = "macros")]
pub use tasklet_macros::task;

/// Run an `async fn main` on a multi-thread Tokio runtime (feature `macros`).
///
/// The same as `#[tokio::main]`, without a direct `tokio` dependency. The function may
/// return any type `main` can return.
///
/// # Examples
///
/// ```no_run
/// use tasklet::prelude::*;
///
/// #[tasklet::main]
/// async fn main() -> std::io::Result<()> {
///     Scheduler::new().run_until_ctrl_c().await?;
///     Ok(())
/// }
/// ```
#[cfg(feature = "macros")]
pub use tasklet_macros::main;

/// The items most programs need, for a single `use tasklet::prelude::*;`.
///
/// Also brings `std::time::Duration` into scope, since step and task settings take it.
pub mod prelude {
    pub use crate::step::Step;
    pub use crate::task::{TaskStepStatusErr, TaskStepStatusOk};
    pub use crate::{
        Backoff, Blackboard, IntoTask, Jitter, MissedRunPolicy, OverlapPolicy, Pipeline,
        RetryPolicy, Scheduler, SchedulerHandle, Shared, StepError, StepResult, TaskBuilder,
        TaskContext, TaskError, TaskResult,
    };
    pub use std::time::Duration;

    /// A shorter name for [`TaskContext`], for step arguments.
    pub type Ctx = TaskContext;
}

// Lets the code the attribute macros generate, which names `::tasklet`, compile inside
// this crate's own tests.
extern crate self as tasklet;

pub use task::{
    FinishReason, FinishReport, MissedRunPolicy, OverlapPolicy, RunOutcome, RunRecord, RunReport,
    RunTrigger, Status, StepState, StepStatus, Task, TaskContext,
};

/// Macro for consistent task-related logging
///
/// # Examples
///
/// ```
/// use tasklet::task_log;
/// use log::Level;
///
/// // Log an info message for task 1
/// task_log!(1, Level::Info, "Task started with parameter: {}", "example");
/// ```
#[macro_export]
macro_rules! task_log {
    ($task_id:expr, $level:expr, $message:expr $(, $args:expr)*) => {
        match $level {
            log::Level::Error => log::error!("[Task {}] {}", $task_id, format!($message $(, $args)*)),
            log::Level::Warn => log::warn!("[Task {}] {}", $task_id, format!($message $(, $args)*)),
            log::Level::Info => log::info!("[Task {}] {}", $task_id, format!($message $(, $args)*)),
            log::Level::Debug => log::debug!("[Task {}] {}", $task_id, format!($message $(, $args)*)),
            log::Level::Trace => log::trace!("[Task {}] {}", $task_id, format!($message $(, $args)*)),
        }
    };
}

/// Macro for consistent task step logging
///
/// # Examples
///
/// ```
/// use tasklet::step_log;
/// use log::Level;
///
/// // Log a debug message for task 1, step 2
/// step_log!(1, 2, Level::Debug, "Step completed successfully with result: {}", "success");
/// ```
#[macro_export]
macro_rules! step_log {
    ($task_id:expr, $step_idx:expr, $level:expr, $message:expr $(, $args:expr)*) => {
        match $level {
            log::Level::Error => log::error!("[Task {}-Step {}] {}", $task_id, $step_idx, format!($message $(, $args)*)),
            log::Level::Warn => log::warn!("[Task {}-Step {}] {}", $task_id, $step_idx, format!($message $(, $args)*)),
            log::Level::Info => log::info!("[Task {}-Step {}] {}", $task_id, $step_idx, format!($message $(, $args)*)),
            log::Level::Debug => log::debug!("[Task {}-Step {}] {}", $task_id, $step_idx, format!($message $(, $args)*)),
            log::Level::Trace => log::trace!("[Task {}-Step {}] {}", $task_id, $step_idx, format!($message $(, $args)*)),
        }
    };
}

/// Macro for consistent scheduler logging
///
/// # Examples
///
/// ```
/// use tasklet::scheduler_log;
/// use log::Level;
///
/// // Log a warning message from the scheduler
/// scheduler_log!(Level::Warn, "Failed to execute task with ID: {}", 5);
/// ```
#[macro_export]
macro_rules! scheduler_log {
    ($level:expr, $message:expr $(, $args:expr)*) => {
        match $level {
            log::Level::Error => log::error!("[Scheduler] {}", format!($message $(, $args)*)),
            log::Level::Warn => log::warn!("[Scheduler] {}", format!($message $(, $args)*)),
            log::Level::Info => log::info!("[Scheduler] {}", format!($message $(, $args)*)),
            log::Level::Debug => log::debug!("[Scheduler] {}", format!($message $(, $args)*)),
            log::Level::Trace => log::trace!("[Scheduler] {}", format!($message $(, $args)*)),
        }
    };
}

// The guides below are compiled as doctests so they cannot drift from the API. They are
// left out of coverage runs (`cargo tarpaulin` sets `--cfg=tarpaulin`): tarpaulin skips a
// `no_run` block by finding `no_run` on the reported source line, and for an included
// file that line is in this file, so it would run examples that never stop.

/// Compiles the Rust blocks of the attribute macro guide as doctests.
#[cfg(all(doctest, feature = "macros", not(tarpaulin)))]
#[doc = include_str!("../docs/macros.md")]
pub struct MacrosGuide;
#[cfg(all(doctest, feature = "macros", not(tarpaulin)))]
#[doc = include_str!("../docs/testing.md")]
pub struct TestingGuide;

/// Compiles the Rust blocks of the tasks and steps guide as doctests.
#[cfg(all(doctest, not(tarpaulin)))]
#[doc = include_str!("../docs/tasks-and-steps.md")]
pub struct TasksAndStepsGuide;

/// Compiles the Rust blocks of the scheduling guide as doctests.
#[cfg(all(doctest, not(tarpaulin)))]
#[doc = include_str!("../docs/scheduling.md")]
pub struct SchedulingGuide;
