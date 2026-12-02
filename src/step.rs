//! Reusable, typed steps.
//!
//! A [`Step`] is a unit of work with a name, an optional per-step configuration and a
//! [`StepSignature`] describing the typed values it reads and writes. Steps are usually
//! generated from an `async fn` by the `#[tasklet::step]` attribute (feature `macros`),
//! but the trait can be implemented by hand.
//!
//! Typed values move between the steps of one run through the run's value store: a
//! step's output is stored under its type, and later steps of the same run borrow it
//! by type. Long-lived objects such as connection pools are registered once on the
//! scheduler as resources and handed to steps as [`Shared<T>`].

use crate::retry::RetryPolicy;
use crate::task::{StepFuture, TaskContext, TaskStepStatusErr, TaskStepStatusOk};
use std::any::{type_name, Any, TypeId};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// The identity of a type used in a [`StepSignature`]: its `TypeId` for matching and its
/// name for error messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeRef {
    id: TypeId,
    name: &'static str,
}

impl TypeRef {
    /// The `TypeRef` of `T`.
    pub fn of<T: 'static>() -> Self {
        TypeRef {
            id: TypeId::of::<T>(),
            name: type_name::<T>(),
        }
    }

    /// The type's name, as reported by [`std::any::type_name`].
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// The typed values a step reads and writes, used to check a task's steps before it is
/// scheduled.
///
/// [`TaskScheduler::add_task`](crate::TaskScheduler::add_task) rejects a task whose step
/// reads a value that no earlier step writes, and [`Scheduler::run`](crate::Scheduler::run)
/// also rejects a step that uses a resource nobody registered.
///
/// # Examples
///
/// ```
/// use tasklet::step::StepSignature;
///
/// struct Rows(Vec<u32>);
/// struct Total(u64);
///
/// let signature = StepSignature::new().reads::<Rows>().writes::<Total>();
/// assert_eq!(signature.inputs().len(), 1);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepSignature {
    inputs: Vec<TypeRef>,
    resources: Vec<TypeRef>,
    output: Option<TypeRef>,
}

impl StepSignature {
    /// An empty signature: the step reads and writes nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// The step reads a value of type `T` written by an earlier step.
    pub fn reads<T: 'static>(mut self) -> Self {
        self.inputs.push(TypeRef::of::<T>());
        self
    }

    /// The step uses the resource `T`, registered on the scheduler.
    pub fn uses<T: 'static>(mut self) -> Self {
        self.resources.push(TypeRef::of::<T>());
        self
    }

    /// The step writes a value of type `T` for later steps. `()` writes nothing.
    pub fn writes<T: 'static>(mut self) -> Self {
        if TypeId::of::<T>() != TypeId::of::<()>() {
            self.output = Some(TypeRef::of::<T>());
        }
        self
    }

    /// The values the step reads.
    pub fn inputs(&self) -> &[TypeRef] {
        &self.inputs
    }

    /// The resources the step uses.
    pub fn resources(&self) -> &[TypeRef] {
        &self.resources
    }

    /// The value the step writes, if any.
    pub fn output(&self) -> Option<TypeRef> {
        self.output
    }
}

/// Per-step settings that override the task's settings for one step.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use tasklet::step::StepConfig;
/// use tasklet::RetryPolicy;
///
/// let config = StepConfig::new()
///     .timeout(Duration::from_secs(5))
///     .retry(RetryPolicy::fixed(3, Duration::from_secs(1)));
/// assert_eq!(config.timeout_value(), Some(Duration::from_secs(5)));
/// ```
#[derive(Debug, Clone, Default)]
pub struct StepConfig {
    timeout: Option<Duration>,
    retry: Option<RetryPolicy>,
}

impl StepConfig {
    /// No overrides: the step uses the task's timeout and retry policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Per-attempt timeout for this step, replacing the task's
    /// [`timeout`](crate::TaskBuilder::timeout).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Retry policy for this step, replacing the task's
    /// [`retry`](crate::TaskBuilder::retry) policy.
    pub fn retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// The configured timeout, if any.
    pub fn timeout_value(&self) -> Option<Duration> {
        self.timeout
    }

    /// The configured retry policy, if any.
    pub fn retry_value(&self) -> Option<&RetryPolicy> {
        self.retry.as_ref()
    }
}

/// A reusable unit of work.
///
/// Implemented by the types `#[tasklet::step]` generates, and by hand for steps that need
/// full control. Add a step to a task with [`TaskBuilder::step`](crate::TaskBuilder::step)
/// or [`Pipeline::step`](crate::Pipeline::step).
///
/// # Examples
///
/// ```
/// use std::borrow::Cow;
/// use tasklet::step::{Step, StepSignature};
/// use tasklet::task::{StepFuture, TaskContext, TaskStepStatusOk};
///
/// struct Answer;
///
/// struct Produce;
///
/// impl Step for Produce {
///     fn name(&self) -> Cow<'static, str> {
///         "produce".into()
///     }
///
///     fn signature(&self) -> Option<StepSignature> {
///         Some(StepSignature::new().writes::<Answer>())
///     }
///
///     fn call(&mut self, ctx: TaskContext) -> StepFuture {
///         Box::pin(async move {
///             ctx.set_value(Answer);
///             Ok(TaskStepStatusOk::Success)
///         })
///     }
/// }
///
/// let _task = tasklet::TaskBuilder::new(chrono::Utc)
///     .every_minutes(1)
///     .step(Produce)
///     .build();
/// ```
pub trait Step: Send + 'static {
    /// The step's name, used as its description in logs, events and step states.
    fn name(&self) -> Cow<'static, str>;

    /// Start one attempt of the step.
    fn call(&mut self, ctx: TaskContext) -> StepFuture;

    /// The typed values and resources the step uses, for the checks the scheduler runs
    /// when a task is added and when [`Scheduler::run`](crate::Scheduler::run) starts.
    ///
    /// Defaults to `None`: the step is not checked and may read and write any value,
    /// like a closure step. Return `Some` to have its inputs and resources checked;
    /// `Some(StepSignature::new())` declares that the step uses nothing.
    fn signature(&self) -> Option<StepSignature> {
        None
    }

    /// Per-step timeout and retry overrides. Defaults to none.
    fn config(&self) -> StepConfig {
        StepConfig::new()
    }
}

/// The argument of the functions `#[tasklet::step]` generates. It cannot be built
/// outside tasklet, which keeps those functions from being called directly; their only
/// use is to be passed as a step.
pub struct StepToken(());

/// A function generated by `#[tasklet::step]`, passed by name, is a step: tasklet builds
/// the step it returns.
impl<F, S> Step for F
where
    F: Fn(StepToken) -> S + Send + 'static,
    S: Step,
{
    fn name(&self) -> Cow<'static, str> {
        self(StepToken(())).name()
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        self(StepToken(())).call(ctx)
    }

    fn signature(&self) -> Option<StepSignature> {
        self(StepToken(())).signature()
    }

    fn config(&self) -> StepConfig {
        self(StepToken(())).config()
    }
}

/// A step that only runs when its predicate holds; see
/// [`TaskBuilder::step_if`](crate::TaskBuilder::step_if).
pub(crate) struct Conditional<S, P> {
    pub(crate) step: S,
    pub(crate) predicate: Arc<P>,
}

impl<S, P> Step for Conditional<S, P>
where
    S: Step,
    P: Fn(&TaskContext) -> bool + Send + Sync + 'static,
{
    fn name(&self) -> Cow<'static, str> {
        self.step.name()
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        if (self.predicate)(&ctx) {
            self.step.call(ctx)
        } else {
            Box::pin(async { Ok(TaskStepStatusOk::Skipped) })
        }
    }

    fn signature(&self) -> Option<StepSignature> {
        self.step.signature()
    }

    fn config(&self) -> StepConfig {
        self.step.config()
    }
}

/// The error a `#[tasklet::step]` function returns.
///
/// Any `std::error::Error + Send + Sync + 'static` converts into it, so `?` works on the
/// usual error types. Like `anyhow::Error`, it does not implement `std::error::Error`
/// itself; that is what makes the blanket conversion possible.
///
/// # Examples
///
/// ```
/// use tasklet::step::StepError;
///
/// fn parse(input: &str) -> Result<u32, StepError> {
///     let value: u32 = input.parse()?;
///     if value == 0 {
///         return Err(StepError::msg("zero is not allowed"));
///     }
///     Ok(value)
/// }
///
/// assert_eq!(parse("7").unwrap(), 7);
/// assert!(parse("x").is_err());
/// ```
pub struct StepError {
    inner: TaskStepStatusErr,
}

impl StepError {
    /// A retryable failure with the given reason.
    pub fn msg(reason: impl Into<String>) -> Self {
        StepError {
            inner: TaskStepStatusErr::error(reason),
        }
    }

    /// A fatal failure: no retry, and the task is removed from the scheduler (see
    /// [`TaskStepStatusErr::ErrorDelete`]).
    pub fn fatal(reason: impl Into<String>) -> Self {
        StepError {
            inner: TaskStepStatusErr::error_delete(reason),
        }
    }

    /// The failure's reason.
    pub fn reason(&self) -> &str {
        self.inner.reason()
    }

    /// Whether the failure removes the task.
    pub fn is_fatal(&self) -> bool {
        self.inner.is_fatal()
    }
}

impl fmt::Debug for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.inner, f)
    }
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.inner, f)
    }
}

impl<E> From<E> for StepError
where
    E: std::error::Error + Send + Sync + 'static,
{
    fn from(error: E) -> Self {
        StepError::msg(error.to_string())
    }
}

impl From<StepError> for TaskStepStatusErr {
    fn from(error: StepError) -> Self {
        error.inner
    }
}

/// The result type of a `#[tasklet::step]` function.
pub type StepResult<T = ()> = Result<T, StepError>;

/// The return types a `#[tasklet::step]` function may have: `()` or `Result<T, E>` with
/// `E: Into<TaskStepStatusErr>` (for example [`StepError`] or [`TaskStepStatusErr`]).
pub trait StepOutput {
    /// The value stored for later steps.
    type Value: Send + 'static;

    /// Split into the stored value or the step's failure.
    fn into_step_result(self) -> Result<Self::Value, TaskStepStatusErr>;
}

impl StepOutput for () {
    type Value = ();

    fn into_step_result(self) -> Result<(), TaskStepStatusErr> {
        Ok(())
    }
}

impl<T, E> StepOutput for Result<T, E>
where
    T: Send + 'static,
    E: Into<TaskStepStatusErr>,
{
    type Value = T;

    fn into_step_result(self) -> Result<T, TaskStepStatusErr> {
        self.map_err(Into::into)
    }
}

/// A resource registered on the scheduler, handed to steps by type.
///
/// Register with [`Scheduler::resource`](crate::Scheduler::resource) or
/// [`TaskScheduler::add_resource`](crate::TaskScheduler::add_resource); read in a step
/// with a `Shared<T>` argument or [`TaskContext::resource`]. Cloning is cheap (an `Arc`).
pub struct Shared<T: ?Sized>(Arc<T>);

impl<T: ?Sized> Shared<T> {
    /// The underlying `Arc`.
    pub fn into_arc(self) -> Arc<T> {
        self.0
    }
}

impl<T: ?Sized> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared(self.0.clone())
    }
}

impl<T: ?Sized> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

type AnyArc = Arc<dyn Any + Send + Sync>;

/// Scheduler-wide resources keyed by type, shared with every task of the scheduler.
#[derive(Clone, Default)]
pub(crate) struct Resources(Arc<RwLock<HashMap<TypeId, AnyArc>>>);

impl Resources {
    pub(crate) fn insert<T: Send + Sync + 'static>(&self, value: T) {
        self.0
            .write()
            .unwrap()
            .insert(TypeId::of::<T>(), Arc::new(value));
    }

    pub(crate) fn get<T: Send + Sync + 'static>(&self) -> Option<Shared<T>> {
        let value = self.0.read().unwrap().get(&TypeId::of::<T>())?.clone();
        value.downcast::<T>().ok().map(Shared)
    }

    pub(crate) fn contains(&self, ty: &TypeRef) -> bool {
        self.0.read().unwrap().contains_key(&ty.id)
    }
}

impl fmt::Debug for Resources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resources")
            .field("len", &self.0.read().unwrap().len())
            .finish()
    }
}

/// A slot holding one typed value of a run. A `tokio` mutex, so a step can hold the
/// value across `.await` points and the value survives a step that is timed out or
/// panics while borrowing it.
pub(crate) type Slot<T> = Arc<tokio::sync::Mutex<T>>;

/// The typed values of one run, keyed by type. Created fresh for every run.
#[derive(Clone, Default)]
pub(crate) struct RunValues(Arc<Mutex<HashMap<TypeId, AnyArc>>>);

impl RunValues {
    pub(crate) fn insert<T: Send + 'static>(&self, value: T) {
        let slot: Slot<T> = Arc::new(tokio::sync::Mutex::new(value));
        self.0.lock().unwrap().insert(TypeId::of::<T>(), slot);
    }

    pub(crate) fn slot<T: Send + 'static>(&self) -> Option<Slot<T>> {
        let slot = self.0.lock().unwrap().get(&TypeId::of::<T>())?.clone();
        slot.downcast::<tokio::sync::Mutex<T>>().ok()
    }
}

/// Validate a task's steps: every value a step reads must be written by an earlier
/// step, and, when `resources` is given, every resource must be registered.
///
/// Steps without a signature (closures, and `Step`s that do not declare one) may read
/// and write anything through [`TaskContext`], so after the first such step missing
/// inputs are no longer reported.
pub(crate) fn check_steps(
    task: &str,
    steps: &[crate::task::TaskStep],
    resources: Option<&Resources>,
) -> Result<(), crate::TaskError> {
    let mut written: Vec<TypeRef> = Vec::new();
    let mut opaque = false;
    for step in steps {
        match &step.signature {
            Some(signature) => {
                if let Some(resources) = resources {
                    if let Some(missing) = signature
                        .resources()
                        .iter()
                        .find(|r| !resources.contains(r))
                    {
                        return Err(crate::TaskError::MissingResource {
                            task: task.to_string(),
                            step: step.to_string(),
                            resource: missing.name().to_string(),
                        });
                    }
                }
                if !opaque {
                    if let Some(missing) = signature.inputs().iter().find(|i| !written.contains(i))
                    {
                        return Err(crate::TaskError::MissingStepInput {
                            task: task.to_string(),
                            step: step.to_string(),
                            input: missing.name().to_string(),
                        });
                    }
                }
                written.extend(signature.output());
            }
            None => opaque = true,
        }
    }
    Ok(())
}

/// Support code for the code `tasklet-macros` generates. Not a public API: it may change
/// in any release.
#[doc(hidden)]
pub mod __private {
    use super::*;

    pub use chrono;
    pub use tokio;

    /// The slot of an input value, or a failure naming the missing type.
    pub fn input<T: Send + 'static>(ctx: &TaskContext) -> Result<Slot<T>, TaskStepStatusErr> {
        ctx.values().slot::<T>().ok_or_else(|| {
            TaskStepStatusErr::error(format!(
                "missing input `{}`: no earlier step of this run produced it",
                type_name::<T>()
            ))
        })
    }

    /// Borrow a run value for the duration of a step. Steps run one after the other, so
    /// the value is only ever locked twice when one step takes the same type in two
    /// arguments (spelled differently, for example through an alias); that fails
    /// instead of waiting forever.
    pub fn borrow<T: Send + 'static>(
        slot: &Slot<T>,
    ) -> Result<tokio::sync::MutexGuard<'_, T>, TaskStepStatusErr> {
        slot.try_lock().map_err(|_| {
            TaskStepStatusErr::error(format!(
                "the value `{}` is borrowed twice by this step; a step can take each type once",
                type_name::<T>()
            ))
        })
    }

    /// A registered resource, or a failure naming the missing type.
    pub fn resource<T: Send + Sync + 'static>(
        ctx: &TaskContext,
    ) -> Result<Shared<T>, TaskStepStatusErr> {
        ctx.resource::<T>().ok_or_else(|| {
            TaskStepStatusErr::error(format!(
                "missing resource `{}`: register it on the scheduler",
                type_name::<T>()
            ))
        })
    }

    /// Store a step's output for later steps and turn it into a step status.
    pub fn finish<O: StepOutput>(
        ctx: &TaskContext,
        output: O,
    ) -> Result<TaskStepStatusOk, TaskStepStatusErr> {
        let value = output.into_step_result()?;
        if TypeId::of::<O::Value>() != TypeId::of::<()>() {
            ctx.values().insert(value);
        }
        Ok(TaskStepStatusOk::Success)
    }

    /// The signature entry for a step's output type.
    pub fn writes<O: StepOutput>(signature: StepSignature) -> StepSignature {
        signature.writes::<O::Value>()
    }

    /// Run the user's `async fn main` body on a multi-thread Tokio runtime.
    #[cfg(feature = "macros")]
    pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build the Tokio runtime")
            .block_on(future)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Conn(u32);

    #[test]
    fn test_run_values_round_trip() {
        let values = RunValues::default();
        assert!(values.slot::<Conn>().is_none());
        values.insert(Conn(1));
        let slot = values.slot::<Conn>().unwrap();
        assert_eq!(*slot.try_lock().unwrap(), Conn(1));
        // A new value of the same type replaces the old one.
        values.insert(Conn(2));
        assert_eq!(*values.slot::<Conn>().unwrap().try_lock().unwrap(), Conn(2));
    }

    #[test]
    fn test_resources_round_trip() {
        let resources = Resources::default();
        assert!(resources.get::<Conn>().is_none());
        resources.insert(Conn(7));
        assert_eq!(*resources.get::<Conn>().unwrap(), Conn(7));
        assert!(resources.contains(&TypeRef::of::<Conn>()));
    }

    #[test]
    fn test_signature_ignores_unit_output() {
        assert_eq!(StepSignature::new().writes::<()>().output(), None);
        assert_eq!(
            StepSignature::new().writes::<Conn>().output(),
            Some(TypeRef::of::<Conn>())
        );
    }

    #[test]
    fn test_step_error_conversions() {
        let parse: Result<u32, StepError> = "x".parse::<u32>().map_err(StepError::from);
        let err: TaskStepStatusErr = parse.unwrap_err().into();
        assert!(!err.is_fatal());
        assert!(err.reason().contains("invalid digit"));
        let fatal: TaskStepStatusErr = StepError::fatal("gone").into();
        assert!(fatal.is_fatal());
    }
}
