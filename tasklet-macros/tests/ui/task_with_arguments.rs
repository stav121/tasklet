#[tasklet::task(every_minutes = 1)]
fn job(limit: u32) -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
