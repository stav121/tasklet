#[tasklet::task("0 61 * * * *")]
fn bad_minute() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

#[tasklet::task("* * * * *")]
fn five_fields() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
