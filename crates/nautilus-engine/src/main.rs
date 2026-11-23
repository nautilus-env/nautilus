use std::error::Error;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let Err(err) = nautilus_engine::run_engine_from_cli().await else {
        return ExitCode::SUCCESS;
    };
    let mut message = err.to_string();
    let mut cause = err.source();
    while let Some(source) = cause {
        message.push_str(": ");
        message.push_str(&source.to_string());
        cause = source.source();
    }
    eprintln!("Error: {message}");
    ExitCode::FAILURE
}
