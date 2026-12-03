use crate::blackboard::Blackboard;
use crate::errors::{TaskError, TaskResult};
use crate::pipeline::Pipeline;
use crate::retry::RetryPolicy;
use crate::step::{Conditional, Step};
use crate::task::{
    boxed_callback, CallbackFn, FinishReport, MissedRunPolicy, OverlapPolicy, RunReport, Task,
    TaskContext, TaskStep, TaskStepStatusErr, TaskStepStatusOk, Timing, DEFAULT_HISTORY_LIMIT,
};
use chrono::{DateTime, TimeZone, Utc};
use cron::Schedule;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// Task builder function.
///
/// Used to generate/build a `TaskStep` instance.
pub struct TaskBuilder<T>
where
    T: TimeZone + Send + 'static,
{
    /// An optional task description.
    description: Option<String>,
    /// An optional unique name used to address the task at runtime.
    name: Option<String>,
    /// The maximum number of run records to retain for the task.
    history_limit: usize,
    /// The provided `TaskStep` vector.
    steps: Vec<TaskStep>,
    /// The provided `Schedule`. Without one, the expression below is parsed at build
    /// time; it defaults to every second.
    schedule: Option<Schedule>,
    /// The original expression string, for error reporting
    expression: String,
    /// A one-shot timing set by [`once`](Self::once) or [`at`](Self::at); replaces the
    /// cron schedule.
    timing: Option<Timing>,
    /// Whether independent steps run at the same time.
    parallel: bool,
    /// Max number of repeats.
    repeats: Option<usize>,
    /// (Optional) per-step execution timeout.
    timeout: Option<Duration>,
    /// (Optional) retry policy for failing steps.
    retry_policy: Option<RetryPolicy>,
    /// (Optional) callback invoked after a successful execution.
    on_success: Option<Box<CallbackFn<RunReport>>>,
    /// (Optional) callback invoked after a failed execution.
    on_failure: Option<Box<CallbackFn<RunReport>>>,
    /// (Optional) callback invoked once the task leaves the scheduler.
    on_finish: Option<Box<CallbackFn<FinishReport>>>,
    /// Behaviour when a run overlaps a still-running one.
    overlap: OverlapPolicy,
    /// Behaviour when a scheduled run starts late.
    missed_runs: MissedRunPolicy,
    /// (Optional) the concurrency pool the task runs in.
    pool: Option<String>,
    /// (Optional) task-level blackboard shared with every step through its context.
    blackboard: Option<Blackboard>,
    /// The Task/Scheduler timezone.
    timezone: T,
}

impl<T> TaskBuilder<T>
where
    T: TimeZone + Send + 'static,
{
    /// Create a new `TaskBuilder` instance.
    ///
    /// # Arguments
    ///
    /// * timezone  - A valid timezone for the generated `Task`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task_builder = TaskBuilder::new(chrono::Utc);
    /// ```
    pub fn new(timezone: T) -> TaskBuilder<T> {
        TaskBuilder {
            steps: Vec::new(),
            description: None,
            name: None,
            history_limit: DEFAULT_HISTORY_LIMIT,
            schedule: None,
            expression: "* * * * * * *".to_string(), // Default expression
            timing: None,
            parallel: false,
            repeats: None,
            timeout: None,
            retry_policy: None,
            on_success: None,
            on_failure: None,
            on_finish: None,
            overlap: OverlapPolicy::default(),
            missed_runs: MissedRunPolicy::default(),
            pool: None,
            blackboard: None,
            timezone,
        }
    }

    /// Set the optional description of the generated `Task`.
    ///
    /// # Arguments
    ///
    /// - description   - A description for the task.
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local).every("* * * * * * *").description("Description").build().unwrap();
    /// ```
    pub fn description(mut self, description: &str) -> TaskBuilder<T> {
        self.description = Some(description.to_string());
        self
    }

    /// Set a unique name for the generated `Task`.
    ///
    /// A name is a stable, human-friendly identifier that can be used to address the
    /// task at runtime through a [`SchedulerHandle`](crate::SchedulerHandle) (pause,
    /// resume, trigger, remove, query). Names must be unique within a scheduler:
    /// [`add_task`](crate::TaskScheduler::add_task) rejects a duplicate with
    /// [`TaskError::DuplicateTaskName`](crate::TaskError::DuplicateTaskName).
    ///
    /// # Arguments
    ///
    /// * name  - A unique name for the task.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .name("nightly-report")
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn name(mut self, name: &str) -> TaskBuilder<T> {
        self.name = Some(name.to_string());
        self
    }

    /// Set how many recent run records the generated `Task` retains.
    ///
    /// The scheduler keeps a bounded, per-task history of
    /// [`RunRecord`](crate::task::RunRecord)s observable through a
    /// [`SchedulerHandle`](crate::SchedulerHandle). The default is
    /// 20; a value of `0` disables history (runs are still counted).
    ///
    /// # Arguments
    ///
    /// * limit - The maximum number of run records to keep.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .history_limit(100)
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn history_limit(mut self, limit: usize) -> TaskBuilder<T> {
        self.history_limit = limit;
        self
    }

    /// Set the execution schedule of the task to be generated.
    ///
    /// # Arguments
    ///
    /// * expression  - A valid cron expression.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::{TaskBuilder, Task};
    /// let _task = TaskBuilder::new(chrono::Local).every("* * * * * * *").build().unwrap();
    /// ```
    pub fn every(mut self, expression: &str) -> TaskBuilder<T> {
        self.timing = None;
        self.expression = expression.to_string();
        match expression.parse() {
            Ok(schedule) => {
                self.schedule = Some(schedule);
            }
            Err(_) => {
                // We'll validate at build time
                self.schedule = None;
            }
        };
        self
    }

    /// Run every `n` seconds.
    ///
    /// A convenience wrapper over [`every`](Self::every) that builds the equivalent
    /// cron expression, so you do not have to write one by hand. `n` must be between 1
    /// and 59; other values produce an invalid schedule that is rejected by
    /// [`build`](Self::build).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local).every_seconds(5).build().unwrap();
    /// ```
    pub fn every_seconds(self, n: u32) -> TaskBuilder<T> {
        self.every(&format!("*/{} * * * * * *", n))
    }

    /// Run every `n` minutes (at second 0).
    ///
    /// A convenience wrapper over [`every`](Self::every). `n` must be between 1 and 59;
    /// other values produce an invalid schedule that is rejected by
    /// [`build`](Self::build).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local).every_minutes(15).build().unwrap();
    /// ```
    pub fn every_minutes(self, n: u32) -> TaskBuilder<T> {
        self.every(&format!("0 */{} * * * * *", n))
    }

    /// Run every `n` hours (at minute 0, second 0).
    ///
    /// A convenience wrapper over [`every`](Self::every). `n` must be between 1 and 23;
    /// other values produce an invalid schedule that is rejected by
    /// [`build`](Self::build).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local).every_hours(6).build().unwrap();
    /// ```
    pub fn every_hours(self, n: u32) -> TaskBuilder<T> {
        self.every(&format!("0 0 */{} * * * *", n))
    }

    /// Run once a day at the given `hour` and `minute` (24-hour clock, second 0).
    ///
    /// A convenience wrapper over [`every`](Self::every). `hour` must be 0-23 and
    /// `minute` 0-59; other values produce an invalid schedule that is rejected by
    /// [`build`](Self::build). The time is interpreted in the builder's timezone.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// // Every day at 09:30.
    /// let _task = TaskBuilder::new(chrono::Local).daily_at(9, 30).build().unwrap();
    /// ```
    pub fn daily_at(self, hour: u32, minute: u32) -> TaskBuilder<T> {
        self.every(&format!("0 {} {} * * * *", minute, hour))
    }

    /// Run once an hour at the given `minute` (second 0).
    ///
    /// A convenience wrapper over [`every`](Self::every). `minute` must be 0-59; other
    /// values produce an invalid schedule that is rejected by [`build`](Self::build).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// // At minute 15 of every hour.
    /// let _task = TaskBuilder::new(chrono::Local).hourly_at(15).build().unwrap();
    /// ```
    pub fn hourly_at(self, minute: u32) -> TaskBuilder<T> {
        self.every(&format!("0 {} * * * * *", minute))
    }

    /// Run the task once, as soon as the scheduler dispatches it, then remove it.
    ///
    /// Replaces any schedule set with [`every`](Self::every) or a helper, and implies
    /// [`repeat(1)`](Self::repeat): the task leaves the scheduler after its run, whether
    /// the run succeeded, failed or was cancelled. Useful for work that has to happen
    /// once at startup, or for one-off jobs added at runtime through a
    /// [`TaskSpawner`](crate::TaskSpawner).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// # use tasklet::task::TaskStepStatusOk::Success;
    /// let _task = TaskBuilder::new(chrono::Utc)
    ///     .once()
    ///     .name("warm-cache")
    ///     .add_step("load", |_ctx| async { Ok(Success) })
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn once(mut self) -> TaskBuilder<T> {
        self.timing = Some(Timing::Once);
        self.schedule = None;
        self.expression = "* * * * * * *".to_string();
        self
    }

    /// Run the task once at `when`, then remove it.
    ///
    /// `when` may be in any timezone. A time in the past runs as soon as the scheduler
    /// dispatches the task, subject to the task's [`MissedRunPolicy`]:
    /// [`MissedRunPolicy::Skip`] drops it if it is later than the grace period, and the
    /// task then leaves without running. Like [`once`](Self::once), this replaces any
    /// cron schedule and implies [`repeat(1)`](Self::repeat).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// # use tasklet::task::TaskStepStatusOk::Success;
    /// let in_ten_minutes = chrono::Utc::now() + chrono::Duration::minutes(10);
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .at(in_ten_minutes)
    ///     .add_step("send reminder", |_ctx| async { Ok(Success) })
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn at<Tz: TimeZone>(mut self, when: DateTime<Tz>) -> TaskBuilder<T> {
        self.timing = Some(Timing::At(when.with_timezone(&Utc)));
        self.schedule = None;
        self.expression = "* * * * * * *".to_string();
        self
    }

    /// Run steps as soon as the steps they depend on have finished, instead of one after
    /// the other.
    ///
    /// Dependencies come from the steps' [`StepSignature`](crate::step::StepSignature)s,
    /// which `#[tasklet::step]` generates from the argument and return types. A step
    /// waits for every earlier step that uses a value of the same type when either of
    /// them writes the value or takes it as `&mut`; steps that only read a value run at
    /// the same time. A step without a signature (a closure added with
    /// [`add_step`](Self::add_step), or a [`Step`] that does not declare one) waits for
    /// every earlier step, and every later step waits for it.
    ///
    /// When a step fails, no further step starts; steps already running finish, and the
    /// run fails with the first failure. Without this setting steps run in the order
    /// they were added.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use tasklet::step::{Step, StepSignature};
    /// use tasklet::task::{StepFuture, TaskContext, TaskStepStatusOk::Success};
    /// use std::borrow::Cow;
    ///
    /// struct Rows(Vec<u32>);
    ///
    /// /// A step that reads `Rows` and writes nothing.
    /// struct Report(&'static str);
    ///
    /// impl Step for Report {
    ///     fn name(&self) -> Cow<'static, str> { self.0.into() }
    ///     fn signature(&self) -> Option<StepSignature> {
    ///         Some(StepSignature::new().reads::<Rows>())
    ///     }
    ///     fn call(&mut self, _ctx: TaskContext) -> StepFuture {
    ///         Box::pin(async { Ok(Success) })
    ///     }
    /// }
    ///
    /// // "sum" and "count" both only read `Rows`, so they run at the same time.
    /// let _task = tasklet::TaskBuilder::new(chrono::Utc)
    ///     .every_minutes(5)
    ///     .parallel()
    ///     .add_step("load", |ctx| async move {
    ///         ctx.set_value(Rows(vec![1, 2, 3]));
    ///         Ok(Success)
    ///     })
    ///     .step(Report("sum"))
    ///     .step(Report("count"))
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn parallel(mut self) -> TaskBuilder<T> {
        self.parallel = true;
        self
    }

    /// Set the max repeats for the generated `Task`.
    ///
    /// # Arguments
    ///
    /// * repeats   - The max amount of repeats.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local).repeat(5);
    /// ```
    pub fn repeat(mut self, repeat: usize) -> TaskBuilder<T> {
        self.repeats = Some(repeat);
        self
    }

    /// Set a per-step execution timeout for the generated `Task`.
    ///
    /// A step whose future does not resolve within `timeout` is cancelled and
    /// treated as a (retryable) failure.
    ///
    /// # Arguments
    ///
    /// * timeout   - The maximum duration allowed for a single step attempt.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use std::time::Duration;
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .timeout(Duration::from_secs(5))
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn timeout(mut self, timeout: Duration) -> TaskBuilder<T> {
        self.timeout = Some(timeout);
        self
    }

    /// Set the retry policy applied to failing steps of the generated `Task`.
    ///
    /// Only steps returning [`TaskStepStatusErr::Error`] (or timing out) are retried;
    /// [`TaskStepStatusErr::ErrorDelete`] bypasses retries.
    ///
    /// # Arguments
    ///
    /// * policy    - The [`RetryPolicy`] to apply.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use std::time::Duration;
    /// # use tasklet::{RetryPolicy, TaskBuilder};
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .retry(RetryPolicy::fixed(3, Duration::from_millis(100)))
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn retry(mut self, policy: RetryPolicy) -> TaskBuilder<T> {
        self.retry_policy = Some(policy);
        self
    }

    /// Attach a task-level [`Blackboard`] to the generated task.
    ///
    /// Every step receives it through its [`TaskContext`]
    /// ([`ctx.blackboard()`](TaskContext::blackboard)), so steps can share state across
    /// runs without capturing their own clone. Attaching the *same* blackboard to
    /// several tasks lets those tasks share data. If not set, each task gets a fresh,
    /// empty blackboard.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::task::TaskStepStatusOk::Success;
    /// # use tasklet::{Blackboard, TaskBuilder};
    /// let board = Blackboard::new();
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .blackboard(board.clone())
    ///     .add_step("use it", |ctx| async move {
    ///         let n: u32 = ctx.blackboard().get_or_insert("runs", 0);
    ///         ctx.blackboard().set("runs", n + 1);
    ///         Ok(Success)
    ///     })
    ///     .build();
    /// ```
    pub fn blackboard(mut self, blackboard: Blackboard) -> TaskBuilder<T> {
        self.blackboard = Some(blackboard);
        self
    }

    /// Set the overlap policy: what to do when a scheduled run comes due while a
    /// previous run of this task is still in progress.
    ///
    /// # Arguments
    ///
    /// * overlap   - The [`OverlapPolicy`] to apply (defaults to `Skip`).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::{OverlapPolicy, TaskBuilder};
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .overlap(OverlapPolicy::Queue)
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn overlap(mut self, overlap: OverlapPolicy) -> TaskBuilder<T> {
        self.overlap = overlap;
        self
    }

    /// Set the missed-run policy: what to do with a scheduled run that starts late,
    /// because the task was paused when it came due or the process was busy or
    /// suspended. Defaults to [`MissedRunPolicy::RunOnce`].
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use std::time::Duration;
    /// # use tasklet::{MissedRunPolicy, TaskBuilder};
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every_minutes(1)
    ///     .missed_runs(MissedRunPolicy::Skip { grace: Duration::from_secs(10) })
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn missed_runs(mut self, policy: MissedRunPolicy) -> TaskBuilder<T> {
        self.missed_runs = policy;
        self
    }

    /// Run the task in a named concurrency pool.
    ///
    /// At most the pool's limit of runs from tasks in the same pool execute at once. The
    /// pool must be created with [`TaskScheduler::add_pool`](crate::TaskScheduler::add_pool)
    /// before the task is added, otherwise adding it fails with
    /// [`TaskError::UnknownPool`](crate::TaskError::UnknownPool).
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::{TaskBuilder, TaskScheduler};
    /// let mut scheduler = TaskScheduler::default(chrono::Utc);
    /// scheduler.add_pool("database", 2);
    /// scheduler
    ///     .add_task(TaskBuilder::new(chrono::Utc).every_minutes(5).pool("database").build())
    ///     .unwrap();
    /// ```
    pub fn pool(mut self, pool: &str) -> TaskBuilder<T> {
        self.pool = Some(pool.to_string());
        self
    }

    /// Register a callback invoked after each successful run of the task (including runs
    /// where a step reported [`TaskStepStatusOk::HadErrors`]).
    ///
    /// The callback receives the run's [`RunReport`].
    ///
    /// # Arguments
    ///
    /// * callback  - An async closure invoked when a run completes successfully.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .on_success(|report| async move {
    ///         println!("run {} succeeded", report.record.run_id);
    ///     })
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn on_success<F, Fut>(mut self, callback: F) -> TaskBuilder<T>
    where
        F: (FnMut(RunReport) -> Fut) + 'static + Send,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_success = Some(boxed_callback(callback));
        self
    }

    /// Register a callback invoked after a failed run of the task: a step failed after
    /// its last attempt, or returned [`TaskStepStatusErr::ErrorDelete`].
    ///
    /// The callback receives the run's [`RunReport`]; `report.record.error` holds the
    /// failing step's reason and `report.record.failed_step` its index. A run interrupted
    /// by removal or shutdown fires no `on_failure`, unless a step returned
    /// [`TaskStepStatusErr::ErrorDelete`], which always counts as a failure. A panicking
    /// step counts as a failed attempt with the panic message as its reason.
    ///
    /// # Arguments
    ///
    /// * callback  - An async closure invoked when a run fails.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .on_failure(|report| async move {
    ///         eprintln!("task failed: {:?}", report.record.error);
    ///     })
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn on_failure<F, Fut>(mut self, callback: F) -> TaskBuilder<T>
    where
        F: (FnMut(RunReport) -> Fut) + 'static + Send,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_failure = Some(boxed_callback(callback));
        self
    }

    /// Register a callback invoked once when the task leaves the scheduler: its repeat
    /// cycle is exhausted or its schedule ends, a step force-removed it, it was removed
    /// through the handle, or the scheduler shut down.
    ///
    /// The callback receives a [`FinishReport`] with the [`FinishReason`](crate::FinishReason)
    /// and the task's last run. On removal and shutdown it runs within the scheduler's
    /// [grace period](crate::TaskScheduler::grace_period).
    ///
    /// # Arguments
    ///
    /// * callback  - An async closure invoked when the task finishes.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::TaskBuilder;
    /// let _task = TaskBuilder::new(chrono::Local)
    ///     .every("* * * * * * *")
    ///     .repeat(1)
    ///     .on_finish(|report| async move {
    ///         println!("task finished: {:?}", report.reason);
    ///     })
    ///     .build()
    ///     .unwrap();
    /// ```
    pub fn on_finish<F, Fut>(mut self, callback: F) -> TaskBuilder<T>
    where
        F: (FnMut(FinishReport) -> Fut) + 'static + Send,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_finish = Some(boxed_callback(callback));
        self
    }

    /// Add a new step for the generated task.
    ///
    /// # Arguments
    ///
    /// * description   - An optional description for the task's step.
    /// * function      - The executable body of the task's step.
    ///
    /// # Examples
    ///
    /// Each step is handed a [`TaskContext`] identifying the run and giving access to
    /// the task-level [`Blackboard`] and a per-run store; ignore it with `|_ctx|` if the
    /// step does not need it.
    ///
    /// ```rust
    /// # use tasklet::task::TaskStepStatusErr::Error;
    /// # use tasklet::TaskBuilder;
    /// let _ = TaskBuilder::new(chrono::Utc).add_step("A step that fails.", |_ctx| async { Err(Error("boom".to_string())) });
    /// ```
    pub fn add_step<F, Fut>(mut self, description: &str, function: F) -> TaskBuilder<T>
    where
        F: (FnMut(TaskContext) -> Fut) + Send + 'static,
        Fut: std::future::Future<Output = Result<TaskStepStatusOk, TaskStepStatusErr>>
            + Send
            + 'static,
    {
        self.steps.push(TaskStep::new(description, function));
        self
    }

    /// Add a new step to the generated task (without description).
    ///
    /// # Arguments
    ///
    /// * function  - The executable body of the task's step.
    ///
    /// ```
    /// # use tasklet::task::TaskStepStatusOk::Success;
    /// use tasklet::TaskBuilder;
    /// let _ = TaskBuilder::new(chrono::Local).add_step_default(|_ctx| async { Ok(Success) });
    /// ```
    pub fn add_step_default<F, Fut>(mut self, function: F) -> TaskBuilder<T>
    where
        F: (FnMut(TaskContext) -> Fut) + 'static + Send,
        Fut: std::future::Future<Output = Result<TaskStepStatusOk, TaskStepStatusErr>>
            + Send
            + 'static,
    {
        self.steps.push(TaskStep::default(function));
        self
    }

    /// Append a [`Step`], usually a `#[tasklet::step]` function. Its name becomes the
    /// step's description, and its own timeout and retry policy, if any, replace the
    /// task's for this step.
    pub fn step<S: Step>(mut self, step: S) -> TaskBuilder<T> {
        self.steps.push(TaskStep::from_step(step));
        self
    }

    /// Append a step that runs only when `predicate` holds; see [`Pipeline::step_if`].
    pub fn step_if<S, P>(mut self, predicate: P, step: S) -> TaskBuilder<T>
    where
        S: Step,
        P: Fn(&TaskContext) -> bool + Send + Sync + 'static,
    {
        let mut conditional = TaskStep::from_step(Conditional {
            step,
            predicate: Arc::new(predicate),
        });
        conditional.conditional = true;
        self.steps.push(conditional);
        self
    }

    /// Append a step whose failure does not fail the run; see [`Pipeline::optional`].
    pub fn optional<S: Step>(mut self, step: S) -> TaskBuilder<T> {
        let mut step = TaskStep::from_step(step);
        step.optional = true;
        self.steps.push(step);
        self
    }

    /// Append a [`Pipeline`]'s steps and apply every setting the pipeline sets,
    /// replacing the builder's value for that setting.
    ///
    /// # Examples
    ///
    /// ```
    /// use tasklet::task::TaskStepStatusOk::Success;
    /// use tasklet::{Pipeline, TaskBuilder};
    ///
    /// let task = TaskBuilder::new(chrono::Utc)
    ///     .every_minutes(10)
    ///     .name("sync")
    ///     .pipeline(Pipeline::new().add_step("sync", |_ctx| async { Ok(Success) }).repeat(3))
    ///     .build();
    /// assert!(task.is_ok());
    /// ```
    pub fn pipeline(mut self, pipeline: Pipeline) -> TaskBuilder<T> {
        self.steps.extend(pipeline.steps);
        if pipeline.parallel {
            self.parallel = true;
        }
        if pipeline.description.is_some() {
            self.description = pipeline.description;
        }
        if pipeline.repeats.is_some() {
            self.repeats = pipeline.repeats;
        }
        if pipeline.timeout.is_some() {
            self.timeout = pipeline.timeout;
        }
        if pipeline.retry.is_some() {
            self.retry_policy = pipeline.retry;
        }
        if let Some(overlap) = pipeline.overlap {
            self.overlap = overlap;
        }
        if let Some(missed_runs) = pipeline.missed_runs {
            self.missed_runs = missed_runs;
        }
        if pipeline.pool.is_some() {
            self.pool = pipeline.pool;
        }
        if let Some(limit) = pipeline.history_limit {
            self.history_limit = limit;
        }
        if pipeline.blackboard.is_some() {
            self.blackboard = pipeline.blackboard;
        }
        if pipeline.on_success.is_some() {
            self.on_success = pipeline.on_success;
        }
        if pipeline.on_failure.is_some() {
            self.on_failure = pipeline.on_failure;
        }
        if pipeline.on_finish.is_some() {
            self.on_finish = pipeline.on_finish;
        }
        self
    }

    /// Build a new `Task` instance from the current configuration.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use tasklet::{TaskBuilder, Task};
    /// let mut _task = TaskBuilder::new(chrono::Utc).build().unwrap();
    /// ```
    pub fn build(self) -> TaskResult<Task<T>> {
        // Validate schedule if provided
        let schedule = match self.schedule {
            Some(s) => s,
            None => {
                // Try to parse the expression
                self.expression.parse().map_err(|e| {
                    TaskError::InvalidCronExpression(format!(
                        "Invalid cron expression '{}': {}",
                        self.expression, e
                    ))
                })?
            }
        };

        // Create the task with default expression - we'll replace the schedule after
        let mut task = Task::new(
            "* * * * * * *", // This is just a placeholder, we'll set the real schedule next
            self.description.as_deref(),
            self.repeats,
            self.timezone,
        )?;

        // Set the validated schedule, or the one-shot timing that replaces it.
        task.set_schedule(schedule);
        let repeats = match self.timing {
            Some(timing) => {
                task.set_timing(timing);
                Some(1)
            }
            None => self.repeats,
        };
        task.repeats = repeats;
        task.set_parallel(self.parallel);

        // Set the steps
        task.set_steps(self.steps);

        // Transfer the identity / history configuration.
        if let Some(name) = self.name.as_deref() {
            task.set_name(name);
        }
        task.set_history_limit(self.history_limit);

        // Transfer the optional timeout / retry configuration.
        if let Some(timeout) = self.timeout {
            task.set_timeout(timeout);
        }
        if let Some(policy) = self.retry_policy {
            task.set_retry_policy(policy);
        }
        task.set_overlap(self.overlap);
        task.set_missed_runs(self.missed_runs);
        if let Some(pool) = self.pool.as_deref() {
            task.set_pool(pool);
        }

        // Attach the task-level blackboard, if one was provided.
        if let Some(blackboard) = self.blackboard {
            task.set_blackboard(blackboard);
        }

        // Transfer the lifecycle callbacks.
        task.set_callbacks(self.on_success, self.on_failure, self.on_finish);

        Ok(task)
    }
}

/// Module's tests.
#[cfg(test)]
mod test {
    use super::*;
    use crate::task::TaskStepStatusOk::Success;

    /// Test helper macros.
    ///
    /// Assert a given list of `Option<>` is `None`.
    macro_rules! assert_none {
      ($x:expr) => (assert_eq!($x.is_some(), false););
      ($x:expr, $($y:expr),+) => (
            assert_none!($x);
            assert_none!($($y),+);
            );
    }

    /// Test helper macros.
    ///
    /// Assert a given list of `Option<>` is `Some`
    macro_rules! assert_some {
        ($x:expr) => (assert_eq!($x.is_some(), true););
        ($x:expr, $($y:expr),+) => (
            assert_some!($x);
            assert_some!($($y),+);
          );
    }

    /// Test the normal initialization of a `TaskBuilder`.
    #[test]
    pub fn test_task_builder_init() {
        let builder = TaskBuilder::new(chrono::Utc);
        assert_none!(builder.repeats);
        assert_eq!(builder.steps.len(), 0);
        assert_eq!(builder.timezone, chrono::Utc);
    }

    /// Test the normal functionality of the description() function of `TaskBuilder`.
    #[test]
    pub fn test_task_builder_with_description() {
        let builder = TaskBuilder::new(chrono::Utc).description("Some description");
        assert_none!(builder.repeats);
        assert_eq!(builder.steps.len(), 0);
        assert_some!(builder.description);
        assert_eq!(builder.timezone, chrono::Utc);
    }

    /// Test the normal initialization of a task with a schedule.
    #[test]
    pub fn test_task_builder_with_schedule() {
        let builder = TaskBuilder::new(chrono::Utc).every("* * * * * * *");
        assert_eq!(builder.timezone, chrono::Utc);
        assert_none!(builder.repeats, builder.description);
        assert_eq!(builder.steps.len(), 0);
        assert_some!(builder.schedule);
    }

    /// Test the normal functionality of the repeat() function of the `TaskBuilder`.
    #[test]
    pub fn test_task_builder_repeat() {
        let builder = TaskBuilder::new(chrono::Utc).repeat(5);
        assert_eq!(builder.timezone, chrono::Utc);
        assert_eq!(builder.steps.len(), 0);
        assert_some!(builder.repeats);
    }

    /// Test the normal functionality of the add_step() function of the `TaskBuilder`.
    #[test]
    pub fn test_task_builder_add_step() {
        let builder = TaskBuilder::new(chrono::Utc).add_step_default(|_ctx| async { Ok(Success) });
        assert_eq!(builder.timezone, chrono::Utc);
        assert_eq!(builder.steps.len(), 1);
    }

    /// Test the normal functionality of build() function of the `TaskBuilder`.
    #[test]
    pub fn test_task_builder_build() {
        let task = TaskBuilder::new(chrono::Utc)
            .every("* * * * * * *")
            .repeat(5)
            .description("Some description")
            .add_step("Step 1", |_ctx| async { Ok(Success) })
            .build()
            .unwrap();
        assert_some!(task.repeats);
        assert_eq!(task.description, "Some description");
        assert_eq!(task.timezone, chrono::Utc);
        assert_eq!(task.steps.len(), 1);
    }

    /// Test the normal functionality of build() function of the `TaskBuilder`.
    #[test]
    pub fn test_task_builder_build_default() {
        let task = TaskBuilder::new(chrono::Utc)
            .repeat(5)
            .add_step("Step 1", |_ctx| async { Ok(Success) })
            .build()
            .unwrap();
        assert_some!(task.repeats);
        assert_eq!(task.timezone, chrono::Utc);
        assert_eq!(task.steps.len(), 1);
    }

    /// Test building with an invalid cron expression
    #[test]
    pub fn test_task_builder_invalid_expression() {
        let result = TaskBuilder::new(chrono::Utc)
            .every("invalid expression")
            .build();
        assert!(result.is_err());
    }

    #[test]
    fn test_task_builder_invalid_schedule() {
        // Test with valid schedule
        let result = TaskBuilder::new(chrono::Utc).every("* * * * * * *").build();
        assert!(result.is_ok());

        // Test with invalid schedule
        let result = TaskBuilder::new(chrono::Utc).every("invalid cron").build();
        assert!(result.is_err());

        // Test that the error is the correct type
        match result {
            Err(TaskError::InvalidCronExpression(_)) => {} // Expected
            _ => panic!("Expected InvalidCronExpression error"),
        }
    }

    /// `name` and `history_limit` are transferred onto the built task. (Layer 0)
    #[test]
    fn test_task_builder_name_and_history_limit() {
        let task = TaskBuilder::new(chrono::Utc)
            .every("* * * * * * *")
            .name("my-task")
            .history_limit(5)
            .build()
            .unwrap();
        assert_eq!(task.name.as_deref(), Some("my-task"));
        assert_eq!(task.history_limit, 5);
    }

    /// The default history limit is applied when not overridden. (Layer 0)
    #[test]
    fn test_task_builder_default_history_limit() {
        let task = TaskBuilder::new(chrono::Utc)
            .every("* * * * * * *")
            .build()
            .unwrap();
        assert_eq!(task.history_limit, DEFAULT_HISTORY_LIMIT);
        assert!(task.name.is_none());
    }

    /// The schedule-helper builders produce valid, buildable cron expressions. (E1)
    #[test]
    fn test_schedule_helpers_build_valid_expressions() {
        let cases = [
            (
                TaskBuilder::new(chrono::Utc).every_seconds(5),
                "*/5 * * * * * *",
            ),
            (
                TaskBuilder::new(chrono::Utc).every_minutes(15),
                "0 */15 * * * * *",
            ),
            (
                TaskBuilder::new(chrono::Utc).every_hours(6),
                "0 0 */6 * * * *",
            ),
            (
                TaskBuilder::new(chrono::Utc).daily_at(9, 30),
                "0 30 9 * * * *",
            ),
            (
                TaskBuilder::new(chrono::Utc).hourly_at(15),
                "0 15 * * * * *",
            ),
        ];
        for (builder, expected) in cases {
            assert_eq!(builder.expression, expected);
            // The helper parsed the expression eagerly, and it builds.
            assert!(builder.schedule.is_some());
            assert!(builder.build().is_ok());
        }
    }

    /// A schedule helper given an out-of-range value fails at build time. (E1)
    #[test]
    fn test_schedule_helper_invalid_value_rejected() {
        // Second 60 is out of range, so the generated expression is invalid.
        let result = TaskBuilder::new(chrono::Utc).every_seconds(60).build();
        assert!(matches!(result, Err(TaskError::InvalidCronExpression(_))));
    }

    /// A blackboard attached via the builder reaches the step's context. (0.5.0)
    #[tokio::test]
    async fn test_builder_blackboard_reaches_step_context() {
        let board = Blackboard::new();
        board.set("seed", 41u32);
        let mut task = TaskBuilder::new(chrono::Local)
            .every("* * * * * * *")
            .blackboard(board.clone())
            .add_step("bump", |ctx| async move {
                let seed: u32 = ctx.blackboard().get("seed").unwrap_or(0);
                ctx.blackboard().set("seed", seed + 1);
                Ok(Success)
            })
            .build()
            .unwrap();
        task.set_id(0);
        task.init();
        assert!(task.run_task(0).await.is_ok());
        // The step saw the attached blackboard and wrote back through it.
        assert_eq!(board.get::<u32>("seed"), Some(42));
    }
}
