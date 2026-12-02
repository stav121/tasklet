//! Error types for the tasklet library.

use thiserror::Error;

/// Errors that can occur when working with tasks.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum TaskError {
    /// The task is not initialized yet.
    #[error("Task not initialized yet")]
    NotInitialized,

    /// The task has already been executed and must be rescheduled.
    #[error("Task already executed and must be rescheduled")]
    AlreadyExecuted,

    /// The task has failed and must be rescheduled.
    #[error("Task failed and must be rescheduled")]
    Failed,

    /// The task has finished and must be removed.
    #[error("Task has finished and must be removed")]
    Finished,

    /// The task has been force removed.
    #[error("Task has been force removed")]
    ForceRemoved,

    /// The task's schedule could not be parsed.
    #[error("Invalid cron expression: {0}")]
    InvalidCronExpression(String),

    /// A task with the same name is already registered with the scheduler.
    #[error("A task named '{0}' is already registered")]
    DuplicateTaskName(String),

    /// The task names a concurrency pool that was not created with
    /// [`TaskScheduler::add_pool`](crate::TaskScheduler::add_pool).
    #[error("No concurrency pool named '{0}'")]
    UnknownPool(String),

    /// A step reads a typed value that no earlier step of the task writes.
    #[error("Task '{task}': step '{step}' needs a `{input}`, but no earlier step produces one")]
    MissingStepInput {
        /// The task's name, or its description when it has no name.
        task: String,
        /// The step's name.
        step: String,
        /// The type name of the missing value.
        input: String,
    },

    /// A step uses a resource that was not registered on the scheduler.
    #[error(
        "Task '{task}': step '{step}' uses the resource `{resource}`, which is not registered"
    )]
    MissingResource {
        /// The task's name, or its description when it has no name.
        task: String,
        /// The step's name.
        step: String,
        /// The type name of the missing resource.
        resource: String,
    },

    /// The scheduler could not process a request, for example because it has stopped.
    #[error("Task execution error: {0}")]
    ExecutionError(String),
}

/// Result type for task operations.
pub type TaskResult<T> = Result<T, TaskError>;

/// Lets `?` turn a [`TaskError`] into an `std::io::Error`, so a `main` returning
/// `std::io::Result<()>` can propagate scheduler errors.
impl From<TaskError> for std::io::Error {
    fn from(error: TaskError) -> Self {
        std::io::Error::other(error)
    }
}
