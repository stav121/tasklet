#[tasklet::step]
async fn builds() -> tasklet::StepResult<u32> {
    Ok(Self::default_value())
}

fn main() {}
