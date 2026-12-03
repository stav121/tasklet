//! Run a task's steps once in a test, without a scheduler.
//!
//! [`TestRun`] builds the task, registers the resources and starting values you give
//! it, checks the steps the way [`Scheduler::run`](crate::Scheduler::run) does, runs
//! every step once (with the task's timeouts, retries, conditions and optional steps),
//! and returns a [`TestReport`] with each step's final state and the values the run
//! produced.
//!
//! Lifecycle callbacks (`on_success`, `on_failure`, `on_finish`) are not fired, and the
//! schedule is ignored: the run starts immediately. To test time-dependent code without
//! waiting, run the test on a paused clock, for example with
//! `#[tokio::test(start_paused = true)]`; retry backoff and timeouts then advance
//! instantly.
//!
//! # Examples
//!
//! ```
//! use tasklet::task::TaskStepStatusOk::Success;
//! use tasklet::testing::TestRun;
//! use tasklet::{Pipeline, RunOutcome};
//!
//! #[derive(Clone)]
//! struct Rate(u32);
//! #[derive(Clone, Debug, PartialEq)]
//! struct Total(u32);
//!
//! fn pricing() -> Pipeline {
//!     Pipeline::new().add_step("price", |ctx| async move {
//!         let rate = ctx.value::<Rate>().unwrap();
//!         ctx.set_value(Total(rate.0 * 3));
//!         Ok(Success)
//!     })
//! }
//!
//! # tokio_test::block_on(async {
//! let report = TestRun::new().value(Rate(7)).run_pipeline(pricing()).await.unwrap();
//! assert_eq!(report.outcome(), RunOutcome::Success);
//! assert_eq!(report.value::<Total>(), Some(Total(21)));
//! # });
//! ```

use crate::errors::TaskResult;
use crate::pipeline::{IntoTask, Pipeline};
use crate::step::{check_steps_with, Resources, RunValue, RunValues, Step, TypeRef};
use crate::task::{RunOutcome, RunReport, Status, StepState, Task};
use crate::TaskBuilder;
use chrono::{TimeZone, Utc};

/// A one-off run of a task's steps, for tests. See the [module docs](self).
#[derive(Default)]
pub struct TestRun {
    resources: Resources,
    values: RunValues,
    provided: Vec<TypeRef>,
}

impl TestRun {
    /// A run with no resources and no starting values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a resource, as [`Scheduler::resource`](crate::Scheduler::resource) would.
    pub fn resource<R: Send + Sync + 'static>(self, resource: R) -> Self {
        self.resources.insert(resource);
        self
    }

    /// Start the run with a value, as if an earlier step had written it. Steps that read
    /// `V` pass the start-up check.
    pub fn value<V: Send + Sync + 'static>(mut self, value: V) -> Self {
        self.values.insert(value);
        self.provided.push(TypeRef::of::<V>());
        self
    }

    /// Start the run with a type-erased value; see [`value`](Self::value).
    pub fn erased_value(mut self, value: RunValue) -> Self {
        self.provided.push(value.type_ref());
        self.values.insert_erased(value);
        self
    }

    /// Run a task defined with `#[tasklet::task]` (or anything else that implements
    /// [`IntoTask`]).
    pub async fn run(self, task: impl IntoTask) -> TaskResult<TestReport> {
        let task = task.into_task(Utc)?;
        self.run_task(task).await
    }

    /// Run the steps of a [`Pipeline`].
    pub async fn run_pipeline(self, pipeline: Pipeline) -> TaskResult<TestReport> {
        let task = TaskBuilder::new(Utc)
            .name("test")
            .pipeline(pipeline)
            .build()?;
        self.run_task(task).await
    }

    /// Run a single step.
    pub async fn run_step(self, step: impl Step) -> TaskResult<TestReport> {
        self.run_pipeline(Pipeline::new().step(step)).await
    }

    /// Run a task built with [`TaskBuilder`].
    ///
    /// Fails with the same errors the scheduler reports when a step reads a value that
    /// no earlier step writes and no [`value`](Self::value) provides
    /// ([`TaskError::MissingStepInput`](crate::TaskError::MissingStepInput)), or uses
    /// an unregistered resource
    /// ([`TaskError::MissingResource`](crate::TaskError::MissingResource)).
    pub async fn run_task<T>(self, mut task: Task<T>) -> TaskResult<TestReport>
    where
        T: TimeZone + Send + 'static,
        <T as TimeZone>::Offset: Send,
    {
        check_steps_with(
            &task.label(),
            &task.steps,
            Some(&self.resources),
            &self.provided,
        )?;
        task.init();
        // The schedule does not matter here: the run starts now, even for a task whose
        // schedule has no upcoming slot.
        task.status = Status::Scheduled;
        task.seed_values = Some(self.values.clone());
        task.resources_override = Some(self.resources);
        task.run_task(0).await?;
        let report = task
            .last_report()
            .expect("a completed run always leaves a report");
        Ok(TestReport {
            report,
            values: self.values,
        })
    }
}

/// The result of a [`TestRun`]: the run's report and the values it left behind.
pub struct TestReport {
    report: RunReport,
    values: RunValues,
}

impl TestReport {
    /// The run's outcome.
    pub fn outcome(&self) -> RunOutcome {
        self.report
            .record
            .outcome
            .clone()
            .expect("a finished run has an outcome")
    }

    /// Whether every step succeeded or was skipped.
    pub fn is_success(&self) -> bool {
        self.outcome() == RunOutcome::Success
    }

    /// The full report, as `on_success` and `on_failure` would receive it.
    pub fn report(&self) -> &RunReport {
        &self.report
    }

    /// Every step's final state, in the order the steps were added.
    pub fn steps(&self) -> &[StepState] {
        &self.report.steps
    }

    /// The final state of the first step with the given name (its description).
    pub fn step(&self, name: &str) -> Option<&StepState> {
        self.report
            .steps
            .iter()
            .find(|s| s.description.as_deref() == Some(name))
    }

    /// The reason the run failed, if it did.
    pub fn error(&self) -> Option<&str> {
        self.report.record.error.as_deref()
    }

    /// A clone of the value of type `V` the run ended with: one a step wrote, or one
    /// given to [`TestRun::value`].
    pub fn value<V: Clone + Send + Sync + 'static>(&self) -> Option<V> {
        self.with_value(|value: &V| value.clone())
    }

    /// The value of the given type the run ended with, type-erased.
    pub fn erased_value(&self, ty: &TypeRef) -> Option<RunValue> {
        self.values.get_erased(ty)
    }

    /// Call `f` with the value of type `V` the run ended with, for values that are not
    /// `Clone`.
    pub fn with_value<V: Send + Sync + 'static, R>(&self, f: impl FnOnce(&V) -> R) -> Option<R> {
        let slot = self.values.slot::<V>()?;
        let guard = slot.try_read().ok()?;
        Some(f(&guard))
    }
}

impl std::fmt::Debug for TestReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestReport")
            .field("report", &self.report)
            .finish_non_exhaustive()
    }
}
