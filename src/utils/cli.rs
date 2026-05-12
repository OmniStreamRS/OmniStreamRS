use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(version, about)]
pub struct Cli {
    #[arg(short = 'c', long = "config")]
    pub config: PathBuf,
}
