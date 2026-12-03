//! Optional `tracing` spans and `metrics` measurements for runs and steps.
//!
//! With the `tracing` feature, every run gets a `tasklet.run` span and every step
//! attempt a `tasklet.step` span inside it, so logs and traces from a step's own code are
//! attributed to the task, run, step and attempt. With the `metrics` feature, run and
//! step counts and durations are recorded through the [`metrics`] facade; install any
//! recorder (for example a Prometheus exporter) to collect them. Without either feature
//! this module compiles to nothing.
//!
//! Metric names and labels are listed in the
//! [observability guide](https://github.com/stav121/tasklet/blob/main/docs/observability.md).

use crate::task::{RunInfo, RunRecord, StepState};
use std::future::Future;

/// The telemetry of one run.
pub(crate) struct RunTelemetry {
    /// Set by [`run_finished`](Self::run_finished); a run dropped before that (its
    /// driver was aborted) still takes itself out of the in-progress gauge.
    #[cfg(feature = "metrics")]
    finished: std::sync::atomic::AtomicBool,
    #[cfg(feature = "tracing")]
    span: tracing::Span,
    #[cfg(feature = "metrics")]
    task: String,
}

impl RunTelemetry {
    /// Open the run's span and count it as started.
    #[allow(unused_variables)]
    pub(crate) fn start(
        task_id: usize,
        task_name: Option<&str>,
        run_id: usize,
        info: &RunInfo,
    ) -> Self {
        #[cfg(feature = "metrics")]
        let task = task_name
            .map(str::to_string)
            .unwrap_or_else(|| task_id.to_string());
        #[cfg(feature = "metrics")]
        {
            metrics::gauge!("tasklet_runs_in_progress", "task" => task.clone()).increment(1.0);
            if let Some(slot) = info.scheduled_for {
                let delay = chrono::Utc::now()
                    .signed_duration_since(slot)
                    .to_std()
                    .unwrap_or_default();
                metrics::histogram!("tasklet_run_delay_seconds", "task" => task.clone())
                    .record(delay.as_secs_f64());
            }
        }
        RunTelemetry {
            #[cfg(feature = "tracing")]
            span: tracing::info_span!(
                "tasklet.run",
                task_id,
                task_name = task_name.unwrap_or(""),
                run_id,
                trigger = ?info.trigger,
                outcome = tracing::field::Empty,
            ),
            #[cfg(feature = "metrics")]
            finished: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "metrics")]
            task,
        }
    }

    /// Wrap one attempt of the step at `index` in its `tasklet.step` span and count the
    /// attempt.
    #[cfg(feature = "tracing")]
    pub(crate) fn instrument_step<F: Future>(
        &self,
        future: F,
        index: usize,
        step: &str,
        attempt: u32,
    ) -> impl Future<Output = F::Output> {
        self.count_attempt(step);
        let span = tracing::info_span!(
            parent: &self.span,
            "tasklet.step",
            step_index = index,
            step,
            attempt,
        );
        tracing::Instrument::instrument(future, span)
    }

    /// Count one attempt of the step at `index` (no `tracing` feature: no span).
    #[cfg(not(feature = "tracing"))]
    pub(crate) fn instrument_step<F: Future>(
        &self,
        future: F,
        _index: usize,
        step: &str,
        _attempt: u32,
    ) -> F {
        self.count_attempt(step);
        future
    }

    #[allow(unused_variables)]
    fn count_attempt(&self, step: &str) {
        #[cfg(feature = "metrics")]
        metrics::counter!(
            "tasklet_step_attempts_total",
            "task" => self.task.clone(),
            "step" => step.to_string(),
        )
        .increment(1);
    }

    /// Record a step's final state.
    #[allow(unused_variables)]
    pub(crate) fn step_finished(&self, step: &str, state: &StepState) {
        #[cfg(feature = "tracing")]
        tracing::event!(
            parent: &self.span,
            tracing::Level::DEBUG,
            step_index = state.index,
            step,
            status = ?state.status,
            attempts = state.attempts,
            duration_ms = state.duration().map(|d| d.as_millis() as u64),
            error = state.error.as_deref(),
            "step finished"
        );
        #[cfg(feature = "metrics")]
        {
            let status = format!("{:?}", state.status);
            metrics::counter!(
                "tasklet_steps_total",
                "task" => self.task.clone(),
                "step" => step.to_string(),
                "status" => status.clone(),
            )
            .increment(1);
            if let Some(duration) = state.duration() {
                metrics::histogram!(
                    "tasklet_step_duration_seconds",
                    "task" => self.task.clone(),
                    "step" => step.to_string(),
                    "status" => status,
                )
                .record(duration.as_secs_f64());
            }
        }
    }

    /// Record the run's outcome and close its span.
    #[allow(unused_variables)]
    pub(crate) fn run_finished(&self, record: &RunRecord) {
        #[cfg(feature = "tracing")]
        {
            if let Some(outcome) = &record.outcome {
                self.span.record("outcome", format!("{outcome:?}").as_str());
            }
            tracing::event!(
                parent: &self.span,
                tracing::Level::DEBUG,
                attempts = record.attempts,
                duration_ms = record.duration().map(|d| d.as_millis() as u64),
                error = record.error.as_deref(),
                "run finished"
            );
        }
        #[cfg(feature = "metrics")]
        {
            let outcome = record
                .outcome
                .as_ref()
                .map(|o| format!("{o:?}"))
                .unwrap_or_default();
            self.leave_in_progress();
            metrics::counter!(
                "tasklet_runs_total",
                "task" => self.task.clone(),
                "outcome" => outcome.clone(),
            )
            .increment(1);
            if let Some(duration) = record.duration() {
                metrics::histogram!(
                    "tasklet_run_duration_seconds",
                    "task" => self.task.clone(),
                    "outcome" => outcome,
                )
                .record(duration.as_secs_f64());
            }
        }
    }
}

#[cfg(feature = "metrics")]
impl RunTelemetry {
    /// Take the run out of the in-progress gauge, once.
    fn leave_in_progress(&self) {
        if !self
            .finished
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            metrics::gauge!("tasklet_runs_in_progress", "task" => self.task.clone()).decrement(1.0);
        }
    }
}

#[cfg(feature = "metrics")]
impl Drop for RunTelemetry {
    fn drop(&mut self) {
        self.leave_in_progress();
    }
}
