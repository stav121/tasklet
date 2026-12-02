#[tasklet::task(every_seconds = 90)]
fn too_slow() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

#[tasklet::task(every_hours = 0)]
fn never() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

#[tasklet::task(hourly_at = 75)]
fn past_the_hour() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
