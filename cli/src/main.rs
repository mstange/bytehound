#![allow(unexpected_cfgs)]

use std::error::Error;
use std::path::PathBuf;
use std::process;
use std::env;

use log::{error, log_enabled};

use structopt::StructOpt;

use cli_core::export_fxprof_command;

#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;


#[derive(StructOpt, Debug)]
struct Opt {
    /// A file or directory with extra debugging symbols; can be specified multiple times
    #[structopt(short = "d", long = "debug-symbols", parse(from_os_str))]
    debug_symbols: Vec<PathBuf>,
    /// The output file path for the Firefox Profiler JSON
    #[structopt(short = "o", long = "output", parse(from_os_str))]
    output: PathBuf,
    /// The input .dat file to process
    #[structopt(parse(from_os_str))]
    input: PathBuf,
}

fn run(opt: Opt) -> Result<(), Box<dyn Error>> {
    export_fxprof_command(&opt.input, &opt.output, opt.debug_symbols)?;
    Ok(())
}

fn main() {
    if env::var("RUST_LOG").is_err() {
        env::set_var("RUST_LOG", "info");
    }

    env_logger::init();

    let opt = Opt::from_args();
    let result = run(opt);
    if let Err(error) = result {
        error!("{}", error);
        if !log_enabled!(log::Level::Error) {
            println!("ERROR: {}", error);
        }

        process::exit(1);
    }
}
