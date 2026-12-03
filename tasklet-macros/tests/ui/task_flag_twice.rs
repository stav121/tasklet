#[tasklet::task(once, parallel, parallel)]
fn job() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
