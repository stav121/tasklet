#[tasklet::task(daily_at = "25:00")]
fn job() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
