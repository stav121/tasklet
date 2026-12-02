//! Typed data between steps and scheduler resources, in one file.
//!
//! Shows each kind of step argument: `&T` and `&mut T` borrow a value an earlier step
//! produced, `T` clones it, `Shared<T>` is a resource and `&Ctx` the step's context.
//!
//! Run with `cargo run --example typed_steps_and_resources --features macros`.

use simple_logger::SimpleLogger;
use tasklet::prelude::*;

/// A resource: configuration shared by every task.
struct Settings {
    greeting: String,
    repeat: usize,
}

/// A value one step produces and later steps use.
#[derive(Clone, Debug)]
struct Message(String);

/// Builds the message from the shared settings.
#[tasklet::step]
async fn compose(settings: Shared<Settings>, ctx: &Ctx) -> StepResult<Message> {
    Ok(Message(format!(
        "{} (run {})",
        settings.greeting,
        ctx.run_id()
    )))
}

/// Changes the message in place; later steps see the change.
#[tasklet::step]
async fn shout(message: &mut Message) {
    message.0 = message.0.to_uppercase();
}

/// Takes a clone of the message and returns its length for the next step.
#[tasklet::step]
async fn measure(message: Message) -> StepResult<usize> {
    Ok(message.0.len())
}

/// Reads both earlier values. `?` converts any error type into a step failure.
#[tasklet::step]
async fn print(message: &Message, length: &usize, settings: Shared<Settings>) -> StepResult {
    let width: u8 = (*length).try_into()?;
    for _ in 0..settings.repeat {
        log::info!("{} ({width} characters)", message.0);
    }
    Ok(())
}

#[tasklet::task(every_seconds = 2, name = "greeter")]
fn greeter() -> Pipeline {
    Pipeline::new()
        .step(compose)
        .step(shout)
        .step(measure)
        .step(print)
        .repeat(3)
}

#[tasklet::main]
async fn main() -> std::io::Result<()> {
    SimpleLogger::new()
        .with_level(log::LevelFilter::Info)
        .init()
        .unwrap();

    let scheduler = Scheduler::new().add(greeter).resource(Settings {
        greeting: "hello from tasklet".into(),
        repeat: 2,
    });

    // Stop once the task has used up its three runs.
    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if let tasklet::SchedulerEvent::TaskRemoved { .. } = event {
                handle.shutdown();
            }
        }
    });

    scheduler.run_until_ctrl_c().await?;
    Ok(())
}
