//! [`Scheduler`], a by-value front end over [`TaskScheduler`].

use crate::errors::{TaskError, TaskResult};
use crate::pipeline::IntoTask;
use crate::scheduler::{SchedulerHandle, TaskScheduler, TaskSpawner};
use crate::step::check_steps;
use crate::task::Task;
use chrono::{Local, TimeZone};
use std::future::Future;
use std::time::Duration;

/// A scheduler configured by chaining and started with [`run`](Self::run).
///
/// `Scheduler` wraps a [`TaskScheduler`]. It collects tasks and resources first and
/// checks them all when it starts: a task that failed to build, a duplicate name, an
/// unknown pool, a step input no earlier step produces and a resource nobody registered
/// are reported as an error from `run` before any task runs.
///
/// # Examples
///
/// ```no_run
/// use tasklet::task::TaskStepStatusOk::Success;
/// use tasklet::{Scheduler, TaskBuilder};
///
/// # async fn example() -> Result<(), tasklet::TaskError> {
/// let scheduler = Scheduler::new()
///     .add_task(
///         TaskBuilder::new(chrono::Local)
///             .every_minutes(1)
///             .add_step("ping", |_ctx| async { Ok(Success) })
///             .build(),
///     )
///     .max_concurrent_runs(4);
///
/// let handle = scheduler.handle();
/// tokio::spawn(async move {
///     tokio::time::sleep(std::time::Duration::from_secs(60)).await;
///     handle.shutdown();
/// });
/// scheduler.run().await
/// # }
/// ```
pub struct Scheduler<T = Local>
where
    T: TimeZone + Clone + Send + 'static,
    <T as TimeZone>::Offset: Send,
{
    inner: TaskScheduler<T>,
    timezone: T,
    tasks: Vec<TaskResult<Task<T>>>,
}

impl Scheduler<Local> {
    /// A scheduler in the local timezone.
    pub fn new() -> Self {
        Scheduler::with_timezone(Local)
    }
}

impl Default for Scheduler<Local> {
    fn default() -> Self {
        Scheduler::new()
    }
}

impl<T> Scheduler<T>
where
    T: TimeZone + Clone + Send + 'static,
    <T as TimeZone>::Offset: Send,
{
    /// A scheduler in the given timezone. Every task's schedule is read in it.
    pub fn with_timezone(timezone: T) -> Self {
        Scheduler {
            inner: TaskScheduler::default(timezone.clone()),
            timezone,
            tasks: Vec::new(),
        }
    }

    /// Add a task defined with `#[tasklet::task]`, or anything else that implements
    /// [`IntoTask`]. Errors are reported by [`run`](Self::run).
    // `add` reads naturally in a chain and `Scheduler` does not implement `std::ops::Add`,
    // so there is nothing to confuse it with.
    #[allow(clippy::should_implement_trait)]
    pub fn add(mut self, task: impl IntoTask) -> Self {
        self.tasks.push(task.into_task(self.timezone.clone()));
        self
    }

    /// Add a task built with a [`TaskBuilder`](crate::TaskBuilder). Errors are reported
    /// by [`run`](Self::run).
    pub fn add_task(mut self, task: TaskResult<Task<T>>) -> Self {
        self.tasks.push(task);
        self
    }

    /// Register a resource; see [`TaskScheduler::add_resource`].
    pub fn resource<R: Send + Sync + 'static>(mut self, resource: R) -> Self {
        self.inner.add_resource(resource);
        self
    }

    /// See [`TaskScheduler::max_concurrent_runs`].
    pub fn max_concurrent_runs(mut self, max: usize) -> Self {
        self.inner.max_concurrent_runs(max);
        self
    }

    /// Create a named concurrency pool; see [`TaskScheduler::add_pool`].
    pub fn pool(mut self, name: &str, max: usize) -> Self {
        self.inner.add_pool(name, max);
        self
    }

    /// See [`TaskScheduler::grace_period`].
    pub fn grace_period(mut self, grace: Duration) -> Self {
        self.inner.grace_period(grace);
        self
    }

    /// A handle to observe and control the scheduler; see [`TaskScheduler::handle`].
    pub fn handle(&self) -> SchedulerHandle {
        self.inner.handle()
    }

    /// A spawner to add tasks while the scheduler runs; see [`TaskScheduler::spawner`].
    pub fn spawner(&self) -> TaskSpawner<T> {
        self.inner.spawner()
    }

    /// Check every task, then run until [`SchedulerHandle::shutdown`] is called.
    pub async fn run(mut self) -> TaskResult<()> {
        self.start()?;
        self.inner.run().await;
        Ok(())
    }

    /// Check every task, then run until `signal` resolves or the scheduler is shut down
    /// through a handle. Shutdown is graceful (see [`TaskScheduler::grace_period`]).
    pub async fn run_until<F: Future<Output = ()>>(mut self, signal: F) -> TaskResult<()> {
        self.start()?;
        let shutdown = self.inner.shutdown_signal();
        self.inner
            .run_until(async move {
                tokio::select! {
                    _ = signal => {}
                    _ = shutdown.notified() => {}
                }
            })
            .await;
        Ok(())
    }

    /// Check every task, then run until Ctrl-C (or a handle's shutdown).
    #[cfg(feature = "signal")]
    pub async fn run_until_ctrl_c(self) -> TaskResult<()> {
        self.run_until(async {
            if tokio::signal::ctrl_c().await.is_err() {
                // No signal handler could be installed; keep running until a handle
                // shuts the scheduler down.
                std::future::pending::<()>().await;
            }
        })
        .await
    }

    /// Check every collected task, then register them all. Nothing is registered when
    /// a check fails, so an error leaves no task running and publishes no event.
    fn start(&mut self) -> TaskResult<()> {
        let tasks = std::mem::take(&mut self.tasks);
        let mut built: Vec<Task<T>> = Vec::with_capacity(tasks.len());
        for task in tasks {
            let task = task?;
            if let Some(name) = task.name.as_deref() {
                if built.iter().any(|t| t.name.as_deref() == Some(name)) {
                    return Err(TaskError::DuplicateTaskName(name.to_string()));
                }
            }
            if let Some(pool) = task.pool.as_deref() {
                if !self.inner.has_pool(pool) {
                    return Err(TaskError::UnknownPool(pool.to_string()));
                }
            }
            check_steps(&task.label(), &task.steps, Some(self.inner.resources()))?;
            built.push(task);
        }
        // From here on every task is checked against the resources too, including tasks
        // added later through a spawner.
        self.inner.check_resources(true);
        for task in built {
            // Cannot fail: names, pools and steps were checked above.
            self.inner.add_task_get_id(Ok(task))?;
        }
        Ok(())
    }
}
