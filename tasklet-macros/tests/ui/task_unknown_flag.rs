#[tasklet::task(once, fast)]
fn job() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
