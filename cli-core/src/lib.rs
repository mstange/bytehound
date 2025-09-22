#[macro_use]
extern crate log;
#[macro_use]
extern crate bitflags;

#[cfg(test)]
#[macro_use]
extern crate quickcheck;

pub mod cmd_analyze_size;
pub mod cmd_extract;
pub mod cmd_gather;

mod data;
mod exporter_flamegraph;
mod exporter_flamegraph_pl;
mod exporter_fxprof;
mod exporter_heaptrack;
mod exporter_replay;
mod filter;
mod frame;
mod io_adapter;
mod loader;
mod postprocessor;
mod reader;
mod repack;
pub mod script;
mod script_virtual;
mod squeeze;
mod threaded_lz4_stream;
mod timeline;
mod tree;
mod tree_printer;
mod util;
mod vecvec;

pub use crate::data::{
    Allocation, AllocationId, BacktraceId, CodePointer, CountAndSize, Data, DataId, DataPointer,
    FrameId, Mallopt, MalloptKind, Map, MapId, MapUsage, Operation, OperationId, RegionFlags,
    StringId, Timestamp, UsageDelta,
};
pub use crate::exporter_flamegraph::export_as_flamegraph;
pub use crate::exporter_flamegraph_pl::export_as_flamegraph_pl;
pub use crate::exporter_fxprof::{export_as_fxprof, export_as_fxprof_with_timestamp};
pub use crate::exporter_heaptrack::export_as_heaptrack;
pub use crate::exporter_replay::export_as_replay;
pub use crate::frame::Frame;
pub use crate::loader::Loader;
pub use crate::postprocessor::{postprocess, Anonymize};
pub use crate::reader::parse_events;
pub use crate::repack::repack;
pub use crate::script::{run_script, EvalOutput};
pub use crate::squeeze::squeeze_data;
pub use crate::timeline::{build_allocation_timeline, build_map_timeline};
pub use crate::tree::{Node, NodeId, Tree};
pub use crate::util::table_to_string;
pub use crate::vecvec::VecVec;

pub use common::event;

pub use crate::filter::{
    AllocationFilter, Compile, CompiledAllocationFilter, CompiledMapFilter, Duration, Filter,
    MapFilter, NumberOrFractionOfTotal, RawAllocationFilter, RawCompiledAllocationFilter,
    RawCompiledMapFilter, RawMapFilter, TryMatch,
};

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

/// Export allocation data to Firefox Profiler format (.json)
///
/// This function combines the entire export-fxprof command functionality into a single function.
/// It loads the input .dat file with debug symbols and exports it to Firefox Profiler JSON format.
///
/// # Arguments
/// * `input_path` - Path to the input .dat file
/// * `output_path` - Path where the output .json file will be written
/// * `debug_symbols` - Paths to debug symbol files or directories
///
/// # Returns
/// * `Ok(())` on success
/// * `Err(Box<dyn Error>)` on failure
pub fn export_fxprof_command<P: AsRef<Path>>(
    input_path: P,
    output_path: P,
    debug_symbols: Vec<std::path::PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let input_path = input_path.as_ref();
    let fp = File::open(input_path)?;

    // Get the file's modified time to use as a deterministic timestamp
    let file_timestamp = input_path.metadata()?.modified().ok();

    let data = Loader::load_from_stream(fp, debug_symbols)?;
    let data_out = File::create(output_path)?;
    let data_out = BufWriter::new(data_out);

    export_as_fxprof_with_timestamp(&data, None /*Some(0.000005)*/, data_out, |_, _| true, file_timestamp)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_export_fxprof_command() {
        // Use the sample files from the repository
        let input_path = PathBuf::from("../samples/sample-sep15.dat");
        let test_output_path = PathBuf::from("../target/test-output.json");

        // Make sure the input file exists
        assert!(input_path.exists(), "Input file {:?} does not exist", input_path);

        // Run our function
        let result = export_fxprof_command(&input_path, &test_output_path, vec![]);
        assert!(result.is_ok(), "export_fxprof_command failed: {:?}", result);

        // Verify the output file was created
        assert!(test_output_path.exists(), "Output file {:?} was not created", test_output_path);

        // Read the generated JSON and parse it
        let actual_json_str = std::fs::read_to_string(&test_output_path)
            .expect("Failed to read actual output file");
        let actual_json: serde_json::Value = serde_json::from_str(&actual_json_str)
            .expect("Actual output is not valid JSON");

        // Use insta to snapshot test the JSON output
        insta::assert_json_snapshot!(actual_json);

        // Clean up the test file
        let _ = std::fs::remove_file(&test_output_path);
    }
}
