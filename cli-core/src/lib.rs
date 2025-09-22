#[macro_use]
extern crate log;
#[macro_use]
extern crate bitflags;

mod data;
mod exporter_fxprof;
mod frame;
mod loader;
mod reader;
mod threaded_lz4_stream;
mod util;
mod vecvec;

pub use crate::data::{
    Allocation, AllocationId, BacktraceId, CodePointer, CountAndSize, Data, DataId, DataPointer,
    FrameId, Mallopt, MalloptKind, Map, MapId, MapUsage, Operation, OperationId, RegionFlags,
    StringId, Timestamp, UsageDelta,
};
pub use crate::exporter_fxprof::{
    export_as_fxprof, export_as_fxprof_with_timestamp,
    export_as_fxprof_with_timestamp_and_debug_symbols,
};
pub use crate::frame::Frame;
pub use crate::loader::Loader;
pub use crate::reader::parse_events;
pub use crate::vecvec::VecVec;

pub use common::event;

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

    let data = Loader::load_from_stream(fp, debug_symbols.clone())?;
    let data_out = File::create(output_path)?;
    let data_out = BufWriter::new(data_out);

    export_as_fxprof_with_timestamp_and_debug_symbols(
        &data,
        None, /*Some(0.000005)*/
        data_out,
        |_, _| true,
        file_timestamp,
        debug_symbols,
    )?;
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
        assert!(
            input_path.exists(),
            "Input file {:?} does not exist",
            input_path
        );

        // Run our function with debug symbols pointing to samples directory
        let debug_symbols = vec![std::path::PathBuf::from("../samples")];
        let result = export_fxprof_command(&input_path, &test_output_path, debug_symbols);
        assert!(result.is_ok(), "export_fxprof_command failed: {:?}", result);

        // Verify the output file was created
        assert!(
            test_output_path.exists(),
            "Output file {:?} was not created",
            test_output_path
        );

        // Read the generated JSON and parse it
        let actual_json_str =
            std::fs::read_to_string(&test_output_path).expect("Failed to read actual output file");
        let actual_json: serde_json::Value =
            serde_json::from_str(&actual_json_str).expect("Actual output is not valid JSON");

        // Use insta to snapshot test the JSON output
        insta::assert_json_snapshot!(actual_json);

        // Clean up the test file
        let _ = std::fs::remove_file(&test_output_path);
    }
}
