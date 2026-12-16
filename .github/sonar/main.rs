//! Build only from the workflow's trusted revision. No Cargo workspace, build
//! scripts or dependencies are loaded from the source under analysis.
mod measure;
mod report;
mod target;
#[cfg(test)]
mod tests;

use std::{env, process::Command};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn command(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program).args(args).output()?;
    if !output.status.success() {
        return Err(format!("{program} failed ({})", output.status).into());
    }
    Ok(String::from_utf8(output.stdout)?.replace("\r\n", "\n"))
}

fn sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn main() -> Result<()> {
    match env::args().nth(1).as_deref() {
        Some("target") => target::resolve(),
        Some("report") => report::read(),
        Some("measure") => measure::check(),
        _ => Err("expected target, report or measure".into()),
    }
}
