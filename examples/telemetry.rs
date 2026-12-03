//! The `tracing` and `metrics` features: every run and step attempt gets a span, and run
//! and step counts and durations are recorded through the `metrics` facade.
//!
//! The example prints spans with `tracing-subscriber` and installs a small recorder that
//! prints every metric update; a real application would install an exporter such as
//! `metrics-exporter-prometheus` instead.
//!
//! Run with `cargo run --example telemetry --features tracing,metrics`.

use metrics::{
    Counter, CounterFn, Gauge, GaugeFn, Histogram, HistogramFn, Key, KeyName, Metadata, Recorder,
    SharedString, Unit,
};
use std::sync::Arc;
use std::time::Duration;
use tasklet::task::TaskStepStatusErr;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{RetryPolicy, Scheduler, SchedulerEvent, TaskBuilder};

/// Prints each metric update as `name{labels} value`.
struct PrintRecorder;

struct Printer(String);

impl CounterFn for Printer {
    fn increment(&self, value: u64) {
        println!("metric {} += {value}", self.0);
    }
    fn absolute(&self, value: u64) {
        println!("metric {} = {value}", self.0);
    }
}

impl GaugeFn for Printer {
    fn increment(&self, value: f64) {
        println!("metric {} += {value}", self.0);
    }
    fn decrement(&self, value: f64) {
        println!("metric {} -= {value}", self.0);
    }
    fn set(&self, value: f64) {
        println!("metric {} = {value}", self.0);
    }
}

impl HistogramFn for Printer {
    fn record(&self, value: f64) {
        println!("metric {} observed {value:.4}", self.0);
    }
}

fn printer(key: &Key) -> Arc<Printer> {
    let labels: Vec<String> = key
        .labels()
        .map(|label| format!("{}={}", label.key(), label.value()))
        .collect();
    Arc::new(Printer(format!("{}{{{}}}", key.name(), labels.join(","))))
}

impl Recorder for PrintRecorder {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
        Counter::from_arc(printer(key))
    }
    fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
        Gauge::from_arc(printer(key))
    }
    fn register_histogram(&self, key: &Key, _: &Metadata<'_>) -> Histogram {
        Histogram::from_arc(printer(key))
    }
}

#[tokio::main]
async fn main() {
    // Spans and events from tasklet and from the steps' own `tracing` calls.
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_target(false)
        .init();
    metrics::set_global_recorder(PrintRecorder).expect("no other recorder installed");

    let scheduler = Scheduler::with_timezone(chrono::Utc).add_task(
        TaskBuilder::new(chrono::Utc)
            .once()
            .name("sync")
            .retry(RetryPolicy::fixed(1, Duration::from_millis(50)))
            .add_step("fetch", |ctx| async move {
                // Logged inside the `tasklet.step` span, with task, run and attempt.
                tracing::info!("fetching, attempt {}", ctx.attempt());
                if ctx.attempt() == 1 {
                    return Err(TaskStepStatusErr::error("upstream busy"));
                }
                Ok(Success)
            })
            .add_step("store", |_ctx| async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                tracing::info!("stored");
                Ok(Success)
            })
            .build(),
    );

    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());
    while let Ok(event) = events.recv().await {
        if let SchedulerEvent::RunFinished { report } = event {
            println!(
                "run finished: {:?} in {:?}",
                report.record.outcome,
                report.record.duration()
            );
            break;
        }
    }
    handle.shutdown();
    runner.await.unwrap().unwrap();
}
