//! Schedule-free task definitions: [`Pipeline`] and [`IntoTask`].

use crate::blackboard::Blackboard;
use crate::errors::TaskResult;
use crate::retry::RetryPolicy;
use crate::step::{Conditional, Step};
use crate::task::{
    boxed_callback, CallbackFn, FinishReport, MissedRunPolicy, OverlapPolicy, RunReport, Task,
    TaskContext, TaskStep, TaskStepStatusErr, TaskStepStatusOk,
};
use chrono::TimeZone;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// The steps and policies of a task, without its schedule, name or timezone.
///
/// A `#[tasklet::task]` function returns a `Pipeline`; the attribute adds the schedule
/// and the name. A pipeline can also be attached to a [`TaskBuilder`](crate::TaskBuilder)
/// with [`TaskBuilder::pipeline`](crate::TaskBuilder::pipeline), so one list of steps can
/// back several tasks.
///
/// Every setting left unset keeps the builder's value.
///
/// # Examples
///
/// ```
/// use tasklet::task::TaskStepStatusOk::Success;
/// use tasklet::{OverlapPolicy, Pipeline, TaskBuilder};
///
/// fn cleanup() -> Pipeline {
///     Pipeline::new()
///         .add_step("delete old files", |_ctx| async { Ok(Success) })
///         .overlap(OverlapPolicy::Skip)
/// }
///
/// let hourly = TaskBuilder::new(chrono::Utc).every_hours(1).pipeline(cleanup()).build();
/// let nightly = TaskBuilder::new(chrono::Utc).daily_at(2, 0).pipeline(cleanup()).build();
/// assert!(hourly.is_ok() && nightly.is_ok());
/// ```
#[derive(Default)]
pub struct Pipeline {
    pub(crate) steps: Vec<TaskStep>,
    pub(crate) description: Option<String>,
    pub(crate) repeats: Option<usize>,
    pub(crate) timeout: Option<Duration>,
    pub(crate) retry: Option<RetryPolicy>,
    pub(crate) overlap: Option<OverlapPolicy>,
    pub(crate) missed_runs: Option<MissedRunPolicy>,
    pub(crate) pool: Option<String>,
    pub(crate) history_limit: Option<usize>,
    pub(crate) blackboard: Option<Blackboard>,
    pub(crate) on_success: Option<Box<CallbackFn<RunReport>>>,
    pub(crate) on_failure: Option<Box<CallbackFn<RunReport>>>,
    pub(crate) on_finish: Option<Box<CallbackFn<FinishReport>>>,
    pub(crate) parallel: bool,
}

impl Pipeline {
    /// An empty pipeline.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a [`Step`], usually a `#[tasklet::step]` function.
    pub fn step<S: Step>(mut self, step: S) -> Self {
        self.steps.push(TaskStep::from_step(step));
        self
    }

    /// Append a step that runs only when `predicate` returns true for the run's
    /// context; otherwise it is recorded as [`StepStatus::Skipped`](crate::StepStatus::Skipped)
    /// and the run continues. The predicate usually inspects an earlier step's output
    /// with [`TaskContext::with_value`].
    ///
    /// A later step may not rely on a value only this step writes: when the step is
    /// skipped, that later step fails with a "missing input" error.
    pub fn step_if<S, P>(mut self, predicate: P, step: S) -> Self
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

    /// Append a step whose failure does not fail the run. After its last attempt a
    /// failing optional step is recorded as [`StepStatus::HadErrors`](crate::StepStatus::HadErrors)
    /// with its reason, and the run continues with an outcome of
    /// [`RunOutcome::HadErrors`](crate::RunOutcome::HadErrors). A fatal error
    /// ([`StepError::fatal`](crate::StepError::fatal)) still removes the task.
    pub fn optional<S: Step>(mut self, step: S) -> Self {
        let mut step = TaskStep::from_step(step);
        step.optional = true;
        self.steps.push(step);
        self
    }

    /// Append a closure step, as [`TaskBuilder::add_step`](crate::TaskBuilder::add_step).
    pub fn add_step<F, Fut>(mut self, description: &str, function: F) -> Self
    where
        F: (FnMut(TaskContext) -> Fut) + Send + 'static,
        Fut: Future<Output = Result<TaskStepStatusOk, TaskStepStatusErr>> + Send + 'static,
    {
        self.steps.push(TaskStep::new(description, function));
        self
    }

    /// See [`TaskBuilder::description`](crate::TaskBuilder::description).
    pub fn description(mut self, description: &str) -> Self {
        self.description = Some(description.to_string());
        self
    }

    /// See [`TaskBuilder::repeat`](crate::TaskBuilder::repeat).
    pub fn repeat(mut self, repeat: usize) -> Self {
        self.repeats = Some(repeat);
        self
    }

    /// See [`TaskBuilder::timeout`](crate::TaskBuilder::timeout). A step's own timeout
    /// takes precedence.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// See [`TaskBuilder::retry`](crate::TaskBuilder::retry). A step's own policy takes
    /// precedence.
    pub fn retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// See [`TaskBuilder::overlap`](crate::TaskBuilder::overlap).
    pub fn overlap(mut self, overlap: OverlapPolicy) -> Self {
        self.overlap = Some(overlap);
        self
    }

    /// See [`TaskBuilder::missed_runs`](crate::TaskBuilder::missed_runs).
    pub fn missed_runs(mut self, policy: MissedRunPolicy) -> Self {
        self.missed_runs = Some(policy);
        self
    }

    /// See [`TaskBuilder::pool`](crate::TaskBuilder::pool).
    pub fn pool(mut self, pool: &str) -> Self {
        self.pool = Some(pool.to_string());
        self
    }

    /// Run steps as soon as the steps they depend on have finished; see
    /// [`TaskBuilder::parallel`](crate::TaskBuilder::parallel).
    pub fn parallel(mut self) -> Self {
        self.parallel = true;
        self
    }

    /// See [`TaskBuilder::history_limit`](crate::TaskBuilder::history_limit).
    pub fn history_limit(mut self, limit: usize) -> Self {
        self.history_limit = Some(limit);
        self
    }

    /// See [`TaskBuilder::blackboard`](crate::TaskBuilder::blackboard).
    pub fn blackboard(mut self, blackboard: Blackboard) -> Self {
        self.blackboard = Some(blackboard);
        self
    }

    /// See [`TaskBuilder::on_success`](crate::TaskBuilder::on_success).
    pub fn on_success<F, Fut>(mut self, callback: F) -> Self
    where
        F: (FnMut(RunReport) -> Fut) + 'static + Send,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_success = Some(boxed_callback(callback));
        self
    }

    /// See [`TaskBuilder::on_failure`](crate::TaskBuilder::on_failure).
    pub fn on_failure<F, Fut>(mut self, callback: F) -> Self
    where
        F: (FnMut(RunReport) -> Fut) + 'static + Send,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_failure = Some(boxed_callback(callback));
        self
    }

    /// See [`TaskBuilder::on_finish`](crate::TaskBuilder::on_finish).
    pub fn on_finish<F, Fut>(mut self, callback: F) -> Self
    where
        F: (FnMut(FinishReport) -> Fut) + 'static + Send,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.on_finish = Some(boxed_callback(callback));
        self
    }
}

/// The argument of the functions `#[tasklet::task]` generates. It cannot be built
/// outside tasklet; those functions are only meant to be passed to
/// [`Scheduler::add`](crate::Scheduler::add).
pub struct TaskToken(());

/// A function generated by `#[tasklet::task]`, passed by name, is a task definition.
impl<F, D> IntoTask for F
where
    F: FnOnce(TaskToken) -> D,
    D: IntoTask,
{
    fn into_task<T>(self, timezone: T) -> TaskResult<Task<T>>
    where
        T: TimeZone + Clone + Send + 'static,
        <T as TimeZone>::Offset: Send,
    {
        self(TaskToken(())).into_task(timezone)
    }
}

/// Something that becomes a [`Task`] once the scheduler's timezone is known.
///
/// `#[tasklet::task]` implements it for the type it generates, which is what
/// [`Scheduler::add`](crate::Scheduler::add) takes.
pub trait IntoTask {
    /// Build the task in the given timezone.
    fn into_task<T>(self, timezone: T) -> TaskResult<Task<T>>
    where
        T: TimeZone + Clone + Send + 'static,
        <T as TimeZone>::Offset: Send;
}
