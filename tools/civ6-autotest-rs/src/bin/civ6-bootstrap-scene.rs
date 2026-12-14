use civ6_autotest_rs::bootstrap_scene_prefix::prepare_prefix;
use clap::Parser;
use serde_json::Value;
use std::{
    fs::File,
    io::{self, BufReader, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(about = "Prepare the leading setup steps for a bootstrap scene")]
struct Args {
    /// Validate and emit the leading setup actions from this scenario JSON.
    #[arg(long, value_name = "SCENE_JSON")]
    prepare_prefix: PathBuf,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let scene: Value = serde_json::from_reader(BufReader::new(File::open(args.prepare_prefix)?))?;
    let prefix = prepare_prefix(&scene)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &prefix)?;
    writeln!(stdout)?;
    Ok(())
}
